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
renderers. The browser reaches it through HTTP; the terminal panel just GETs the
same `/api/state` on a short beat. That is why the two never disagree, and why
the panel automatically inherits multi-host aggregation.

## Collection (`src/collector.rs`)

Per host, two tasks:

1. **Event watcher** — `rex events --all --json`. Every relevant event
   (`program_status_changed`, `process_changed`, `block_closed`, …) sends a
   trigger. The scanner coalesces bursts over 120ms.
2. **Scanner loop** — sleeps until the next refresh tick or a trigger, then
   runs one `rex do` Lua snapshot (`SNAPSHOT_LUA`) that walks every session,
   attaches, and reports for each terminal block: the block's program status
   records plus the foreground process (`argv0`, `name`, `cwd`).

The loop re-reads `poll_ms` each iteration, so `set_refresh_ms` (from
`rex-board refresh`, the refresh popup, or `POST /api/refresh`) takes effect
without a restart. The event stream is restarted after 3s if it ends; the refresh
timer is the safety net for missed events.

After each scan the host's runtime cell is updated and `republish()` rebuilds the
whole `BoardState`, sorts cards, stores it, and broadcasts the JSON to every SSE
subscriber. If a client keeps up, it gets the same JSON on the wire; if it lags,
it gets the newest snapshot instead (`broadcast` lag handling in `api_events`).

A host that fails keeps its error string and is reported with `ok: false`, so
the board shows an error strip rather than silently dropping that machine.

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
  or a bare number of seconds, clamped to 500ms–1h.

## HTTP layer (`src/main.rs`)

`axum` with five routes; anything else is 404. All `/api/*` responses reject a
non-loopback `Host` header. See [api.md](api.md).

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
state, `/api/state` polled on the refresh interval's beat, and a `ScreenGuard`
that restores the terminal on every exit path including panics.

## Actions and install (`src/rex_board.lua`, `main.rs`)

`rex-board install`:

1. writes `rex_board.lua` into the Rex config dir with `__BIN__` and `__PORT__`
   filled in, so the actions do not need `rex-board` on `PATH`;
2. appends a marked `require("rex_board")` block to `init.lua` unless one is
   already present (inside or outside the markers);
3. runs `rex config reload` and fails loudly (exit 1) if it does not reload.

`uninstall` reverses all three: deletes the module, strips the marked block line
by line (tolerating an older marker wording and a missing end marker), and reloads.
With nothing left to remove it prints `nothing to uninstall` and exits 0.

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

## Frontend (`src/web/index.html`)

One file: design tokens, markup, and one IIFE. State arrives over SSE; the first
paint comes from a plain `GET /api/state` so the board is never blank while the
stream warms up. Relative times are re-rendered every 10s if no event arrived.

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