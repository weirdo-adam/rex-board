# Architecture

```
                    ┌─────────────────── one process ───────────────────┐
 rex CLI (local) ──►│                                                   │
 rex -S host CLI ──►│  collector  ──►  RwLock<BoardState>  ──►  /api/state
                    │      │                    │               /api/health
                    │      │                    └──► broadcast ─► /api/events (SSE)
                    │      └─ per host: scanner + event watcher      │
                    └────────────────────────────────────────────────┼──┘
                                                                     │
                                     ┌───────────────────────────────┴──────────┐
                                     │                                          │
                            browser board (web/index.html)             rex-board panel
```

The board has exactly one source of truth — the `BoardState` in memory — and two
renderers. Both reach it the same way: the browser opens an `EventSource` on
`/api/events`, and the panel opens its own SSE connection to that same endpoint
and falls back to a 1s `GET /api/state` poll. That is why the two never
disagree, and why the panel automatically inherits multi-host aggregation.

## Collection (`src/collector.rs`)

Per host, two tasks:

1. **Event watcher** — `rex events --all --json`. Every relevant event
   (`program_status_changed`, `process_changed`, `block_closed`, …) sends a
   trigger.
2. **Scanner loop** — sleeps until the next refresh tick or a trigger, then
   runs one `rex do` Lua snapshot (`SNAPSHOT_LUA`) that walks every session,
   attaches, and reports for each terminal block: the block's program status
   records plus the foreground process (`argv0`, `name`, `cwd`).

A trigger starts the scan **immediately** — no leading debounce. Batching
happens on the other side of the snapshot instead: everything that arrived
while the scan was in flight is drained by `coalesce_triggers()` and turned into
at most **one** follow-up scan, and two scan starts are never closer than
`MIN_SCAN_GAP` (1s), so a host whose agents report continuously cannot become a
tight loop of `rex do`. Measured against the old 120ms leading debounce: a
`session_created` event went from 232ms to 82ms to appear in `/api/state`.

The loop re-reads `poll_ms` each iteration, and `set_refresh_ms` (from
`rex-board refresh`, the refresh popup, or `POST /api/refresh`) wakes every
sleeping scanner through a `Notify`, so a new interval applies at once instead
of after the old one elapses. The event stream is restarted after 3s if it ends;
the refresh timer is the safety net for missed events.

The host set lives in one growable list of runtime cells. `set_hosts` (from
`POST /api/hosts` or `rex-board hosts`) adds and removes entries live: a new host
starts its scanner immediately, a removed host's scanner and watcher notice on
their next check and exit, and a host that stays keeps its cards. Logging is
rate-limited per host: identical successes print at most once a minute, failures
and stream restarts once every five minutes, and a changed message always prints.

After each scan the host's runtime cell is updated and `republish()` rebuilds the
whole `BoardState`, sorts cards, stores it, and broadcasts the JSON to every SSE
subscriber. If a client keeps up, it gets the same JSON on the wire; if it lags,
it gets the newest snapshot instead (`broadcast` lag handling in `api_events`).

A host that fails keeps its error string and is reported with `ok: false`, so
the board shows an error strip rather than silently dropping that machine. Its
last cards stay for `STALE_GRACE_MS` (two minutes) so a reconnect blip does not
empty a lane, and are then dropped — a live board must not keep showing agents
that may be gone.

## Model (`src/model.rs`)

`RawBlock` → `card_from_block` → `Card`:

- **Detection, two levels.** A `program_status` app name that matches an agent
  wins (`detected: "program_status"`). Otherwise the foreground `argv0` is
  matched (`detected: "process"`). Blocks matching neither are skipped.
- **Representative record.** If a block reports several records, `clear` is
  filtered out and the winner is ranked blocked > error > working > done > idle,
  ties broken by the newest `updated_at`.
- **Lane.** `working`→Working, `blocked`→Needs you, `error`→Failed,
  `done`/`idle`→Done, everything else→Unknown. `LANES` holds display order.
- **Sort.** lane order, then newest report first, then session name.
- **Host keys.** The home server has an empty label in `rex hosts --json`; the
  internal key is `local` and the display name is `本机`.
- **Refresh parsing.** `parse_refresh_ms` accepts `500ms`, `5s`, `2.5s`, `2m`,
  `1h` or a bare number of seconds, clamped to 500ms–1h.

## Distribution

`install.sh` downloads the matching `rex-board-<version>-<target>.tar.gz` from
GitHub Releases, verifies it against `SHA256SUMS`, installs the binary into
`~/.local/bin` (or `$REX_BOARD_BIN_DIR`) and runs `rex-board install`. Release
archives are built by `.github/workflows/release.yml` on `v*` tags for macOS
and Linux (arm64 and x86_64).

## HTTP layer (`src/main.rs`)

`axum` with the routes in [api.md](api.md); anything else is 404. Every `/api/*`
response rejects a non-loopback `Host` header, and the write routes also reject a
cross-origin `Origin`. `schema: 1` rides on every payload. See [api.md](api.md).

SSE reframes the broadcast into a channel with capacity 8. A slow reader drops
the oldest items and receives the current snapshot on the next recv — the board
only ever wants the newest state.

`include_str!` embeds both `src/web/index.html` and `src/rex_board.lua`.

## Terminal panel (`src/panel.rs`)

Pure functions, no I/O, no dependencies:

- `render(&BoardState, width, height)` draws one frame with a fresh animation
  state; `render_frame(..., &mut Animated)` carries animation across frames.
- **Nothing is clipped.** Text wraps by cell width (`wrap_cells`), preferring
  space/`·`/`/`/`-` boundaries; the title line and footer wrap too. The board is
  five lane panes side by side when a pane can be ≥22 cells, otherwise lanes
  stacked top to bottom — it never drops a lane to make room, so no card is
  hidden by the layout itself.
- One card keeps the web card's field order: agent name + title + age, wrapped
  status (`wrap_status` hangs continuation lines under the word), the progress
  bar only when the agent reported a number, then `cwd` and `session · host`.
- `Animated` keys animation on the card's `block_id` plus lane/state: brand-new
  cards flash once, cards that changed lane flash once, and a braille spinner
  ticks per frame. Flashes are reverse video (`\x1b[7m`) — no new colours.
- `parse_iso_ms` parses Rex's ISO-8601 `updated_at` in-house so the age wording
  matches the web `relTime`.
- Emits exactly `height` lines. Tests cover an 11×6 size matrix (line widths and
  row counts), field presence and timestamp parsing.

`main.rs` drives it: alternate screen on, cursor hidden, `SIGWINCH` re-measures,
`SIGINT`/`SIGTERM` exit, a 110ms animation tick that repaints without re-fetching
state, an SSE subscription (`feed_state` → `read_events`) that hands every
published snapshot straight to the loop plus a 1s `/api/state` poll as the
fallback, and a `ScreenGuard` that restores the terminal on every exit path
including panics.

The SSE feed is what makes the panel as fast as the browser: without it a state
change had to wait for the poll beat (up to a second). It reconnects every 700ms
for ever and never gives up, so a restarting or briefly wedged server degrades
to the poll instead of a frozen board. `paused` still means paused — a pushed
snapshot is dropped while the user holds the frame.

Keys (stdin is put in non-canonical, no-echo mode and restored on drop): `q`
quits, `r` polls right now, `f` cycles the host filter (applied to the state
before rendering, so the panel shows exactly that host's lanes), space pauses the
refreshes and holds the spinner. The footer lists the keys.

## Actions and install (`src/rex_board.lua`, `main.rs`)

`rex-board install`:

1. writes `rex_board.lua` into the Rex config dir with `__BIN__` and `__PORT__`
   filled in, so the actions do not need `rex-board` on `PATH`;
2. appends a marked `require("rex_board")` block to `init.lua` unless one is
   already present (inside or outside the markers);
3. runs `rex config reload` and fails loudly (exit 1) if it does not reload.

`uninstall` reverses all three: deletes the module, strips the marked block line
by line (tolerating an older marker wording and a missing end marker), and reloads.
On an existing install, `install` refreshes a stale opening marker in place
instead of leaving the old wording behind. With nothing left to remove it prints
`nothing to uninstall` and exits 0.

The actions call the binary rather than reimplementing collection:

- `board` — `ensure`, then ask the Rex app to open the URL;
- `board_tab` — `ensure`, then `rex.session.new_window` running
  `rex-board panel` in a shell-less block (no prompt, no shell startup files),
  with `exit.on_completion = false` so Ctrl-C leaves the tab readable;
- `board_url` — `ensure`, copy the URL to the clipboard (`pbcopy`/`wl-copy`/
  `xclip`/`xsel`, first that works) and show it in a one-item `rex.ui.pick`;
- `board_refresh` — `rex-board refresh [value]`. With no `value` from the
  palette or a key, it first reads the current interval and prompts with
  `rex.ui.input`, then confirms the applied value with `rex.ui.pick`. From the
  CLI an empty argument just reports the current interval, as before.
- `board_focus` — `rex-board cards` for the picker, then focus the chosen
  `session_id` / `block_id` on its `host`. With no `value` the palette lists
  the cards that report a session; `value=<session_id|block_id>` jumps straight
  there.

### Focusing a card

There is one implementation, in `focus_card()`, and three ways in: the
`rex-board focus` CLI, the `board_focus` action, and `POST /api/focus` (which
the web card and the terminal panel both call). All three end up doing the same
two things, and the second one is the half that people forget:

1. `session.focus_block` on the server that owns the session — server-side
   state only, it moves the focus inside the window but no desktop app switches
   tabs because of it;
2. the desktop app's own `session.select {session_id, window_id}` — this is
   what actually raises the window.

The window id comes from `session.view`. The session has to be attached first
(`session.attach`), or `focus_block` answers `409 stream is not attached to
session`.

**The two halves are sent differently depending on where they run.** From the
CLI there is no Rex app in the way, so `focus_card()` collects the app clients
on the server (`client.list` with `kinds = {"app"}`) and calls `client.perform`
on each, reporting how many answered as `shown_in`. Inside a Rex action the app
is blocked waiting for the action to return, so a nested `client.perform` for
*the same* app times out after 5s: `board_focus` therefore uses
`rex.client.queue("session.select", {session_id, window_id})` instead, which
hands the action back to the app to run once it is free — the server returns it
as `client_actions`.

A remote card has a further wrinkle: `client.queue` only reaches the app
attached to the *local* server, and the session lives on another host's server.
So `board_focus` returns immediately for a remote card (`deferred: true`,
`shown_in: 0`) and hands the work to a detached shell — `rex.exec` with
`nohup … &`, because a plain child dies when the action returns — that waits a
beat for the action to finish and then runs `rex-board focus --host H`. That
CLI path runs `rex -S H do -e …` and can reach the remote app, which is why the
action itself cannot: a config-loaded action's request lists no remote servers
(`rex.server("remote-vm")` says *the request being handled did not list one*)
and `rex.session.attach` is not exposed on the action's table (`rex.call(
"session.attach", …)` works).

`shown_in: 0` on a CLI/HTTP focus means no app client answered — the pane was
focused server-side but the session is not open in an attached window.

## Terminal panel

`rex-board panel` renders the same `/api/state` the web board does, so the two
never disagree. The panel is a full-screen alternate-buffer app that redraws on
a 110ms tick: no libc termios struct games beyond clearing `ICANON|ECHO`, and
every line is measured in cells (CJK counts as two) so nothing is ever clipped
or wrapped.

Keys: `↑↓` move the cursor through the cards in board order (lane order, then
newest first — the same order the renderer lays out), `Enter` focuses the
selected card through `POST /api/focus`, `q`/Ctrl-C quits, `r` rescans now, `f`
cycles the host filter, space pauses the refreshes.

The cursor inverts the whole card block, not just its marker: `reverse_row()`
wraps each padded row in `\x1b[7m … \x1b[0m` and re-issues the reverse attribute
after every inner reset, so a row's own semantic colour survives and the pane
borders stay outside the span. `selected` is a panel-only field
(`#[serde(skip)]` on `BoardState`) and never reaches `/api/state`. Enter focuses
whatever the frame on screen highlights, not a freshly polled snapshot, and the
focus call runs on a task so the panel keeps animating while rex answers; the
outcome arrives over a channel and is shown as a one-shot notice above the
hints (cleared after 6s, painted in the failed colour when it failed).

A lane that cannot fit all its cards slides its window so the cursor is always
on screen — `↑↓` can reach a card the pane could not show, and focusing an
off-screen card is a jump the user never saw themselves choose. The hidden
cards are accounted for with a `… 另外 N 张` note, whose rows are reserved
before the window is sized so the note can never push a card off the bottom.

stdin is owned by a dedicated thread that pushes byte bursts down a channel.
`tokio::io::stdin()` reads on a blocking pool and is not cancellation safe: a
read cancelled by the animation tick swallows the keys that arrived with it.
Bursts are decoded by `parse_keys()`, which walks the whole burst — so `↑↑` or
`↑` followed by Enter are two keys, not one.

## Frontend (`src/web/index.html`)

One file: design tokens, markup, and one IIFE. State arrives over SSE; the first
paint comes from a plain `GET /api/state` so the board is never blank while the
stream warms up. There is exactly one `EventSource` for the life of the page: a
reconnect timer is cleared before it is re-armed and the old source is closed
first, so a flapping server cannot stack connections. Changing the refresh
interval does not reconnect — the server pushes the new value on the stream.
Relative times are re-rendered every 10s if no event arrived.

Theme resolves to `data-theme="light" | "dark"` on `<html>`. A tiny inline script
in `<head>` sets it before first paint from `localStorage["rex-board-theme"]`
(`auto` | `dark` | `light`, default `auto` following
`prefers-color-scheme`), so there is no flash of the wrong surface. The light
token block is `:root[data-theme="light"]`; the avatar `invert()` rule is scoped
the same way.

Both toolbar dropdowns (refresh interval, theme) are custom `NSPopUpButton`-like
buttons — a `.popup` button plus a `.menu` that is absolutely positioned at
`top: calc(100% + 5px); right: 0` so it always opens **downward**, one menu open
at a time, closing on item pick, outside click or Esc. The refresh change POSTs
to `/api/refresh` and reconnects.

Cards render agent brand marks as bare inline SVG (no tile, no ring); brands
without a mark fall back to a two-letter tile.