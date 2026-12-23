# AGENTS.md

Notes for anyone (human or agent) working on this repo.

## What this is

A Rust single binary that reads live agent status from the `rex` CLI and shows
it two ways: an HTTP board on `127.0.0.1:4737` (browser) and a terminal panel.
No persistence, no history, no provenance — only what is running right now.

## Build & run

```sh
cargo build --release                                  # ~3s
./target/release/rex-board serve --port 4737           # foreground server
./target/release/rex-board ensure --port 4737          # background, prints URL
./target/release/rex-board panel --once                # one panel frame
./target/release/rex-board install                     # Rex actions + reload
./target/release/rex-board refresh 5s                  # live interval change
./target/release/rex-board hosts                       # read the aggregated hosts
./target/release/rex-board hosts local,remote-vm       # replace them live
./target/release/rex-board cards                       # live cards as JSON
./target/release/rex-board focus --session S --block B # focus a pane
```

Useful while developing:

```sh
pkill -f "rex-board serve"; (./target/release/rex-board serve --port 4737 >/tmp/rb.log 2>&1 &)
curl -s http://127.0.0.1:4737/api/state | python3 -m json.tool | head -40
COLUMNS=100 LINES=30 ./target/release/rex-board panel --once | sed 's/\x1b\[[0-9;]*[A-Za-z]//g'
```

## Layout

| File | Role |
| --- | --- |
| `src/main.rs` | CLI dispatch, axum routes, SSE, `ensure`, `refresh`, `panel` loop, `install`/`uninstall` |
| `src/collector.rs` | Per-host scanner (`rex do` Lua snapshot) + event watcher (`rex events`), in-memory `BoardState`, broadcast |
| `src/model.rs` | `RawBlock`/`Record`/`Card`/`BoardState`, lane derivation, agent matching, refresh parsing |
| `src/panel.rs` | Pure terminal renderer: `render(&BoardState, width, height) -> String` |
| `src/rex_board.lua` | Rex action module; `__BIN__`/`__PORT__` substituted at install time |
| `src/web/index.html` | Whole frontend: CSS tokens, markup, and one IIFE of JS |

`src/web/index.html` is included with `include_str!`, so a frontend change needs
a rebuild. It has no dependencies and no build step — keep it that way.

## Conventions

- **Event triggers scan at once, and bursts are coalesced after the scan.**
  Never re-introduce a leading sleep before a scan: it added 120ms to every
  real state change. `MIN_SCAN_GAP` is the only floor, and it is on scan
  *starts*.
- **The panel subscribes to `/api/events` and polls `/api/state` as fallback.**
  Both renderers consume the same in-memory `BoardState`; never add a second
  source. The SSE reader must keep reconnecting and must not panic on a dead
  server — the poll is what keeps the panel alive then.
- **The panel and the web board read the same `/api/state`.** Never add
  collection logic to `panel.rs` or the page; if the two disagree, the bug is in
  the JSON or in one renderer.
- **Lane semantics live in one place**: `lane_for()` in `model.rs`. Both UIs
  only map lane ids to words. A new state belongs there, not in CSS.
- **Status wording is shared** — panel `status_text`/`blocked_word` must match
  the web board's `statusLine`.
- **Arrays from Lua need `#[serde(deserialize_with = "lenient_vec")]`.**
  Lua's empty table encodes as `{}`, not `[]`.
- **Rex action `keywords` must be a string** (`"a b c"`), never a Lua array —
  a table there makes `rex config reload` fail and leaves the actions missing.
- **Loopback only.** The server binds `127.0.0.1`, `host_is_local()` rejects
  foreign `Host` headers (DNS rebinding) on every `/api/*` route, and
  `origin_is_local()` rejects a cross-origin `Origin` on the write routes. Do not
  add a bind address flag.
- **One focus implementation, three callers.** `focus_card()` serves the CLI,
  the `/api/focus` route and (for a remote card) the detached CLI run the action
  schedules. Web and terminal both POST `/api/focus`; neither shells out to
  `rex`. Never add a fourth copy.
- **Focus is two calls, not one.** `session.focus_block` only moves the focus
  server-side; the desktop app switches tabs only when its own
  `session.select {session_id, window_id}` runs. The window id comes from
  `session.view`; the session must be attached first (`session.attach`) or
  `focus_block` answers 409.
- **Inside an action, wake the app with `rex.client.queue`, never
  `client.perform`.** The app is blocked waiting for the action to return, so a
  nested `client.perform` to it times out at 5s. `client.queue(action_name,
  args)` hands the call back to the app and the server returns it as
  `client_actions`. It only reaches the app on the *local* server, so a remote
  card must be deferred: return at once, then `rex.exec` a detached
  `nohup /bin/sh -c 'sleep 1.5; rex-board focus --host H …' &` (a plain
  `rex.exec.start` child dies with the action; the CLI can reach the remote app
  because `rex -S H do` runs there).
- **stdin belongs to a thread, not `tokio::io::stdin()`.** The async stdin is
  not cancellation safe, so a read cancelled by the animation tick silently
  drops the keys. Bursts are parsed by `parse_keys()` — walk the whole burst, or
  `↑↑` collapses to one key.
- **The panel cursor inverts the whole card block, plus a `▸` marker.** No new
  colour: the flash and the selection share `\x1b[7m`, and `reverse_row()` must
  re-issue it after every inner `\x1b[0m` or the rest of the row goes plain.
  `selected` / `notice` / `notice_bad` are `#[serde(skip)]` panel-only fields
  and must not leak into `/api/state`.
- **The panel cursor may never leave the screen.** A lane that overflows slides
  its window to include the selected card and prints `… 另外 N 张`; reserve the
  note's rows before sizing the window. The notice row is likewise reserved
  whether or not there is a notice, so pressing Enter never shifts the board.
- **The panel never assumes a size.** `render_frame` clamps width and height to
  `1`, layout degrades (panes → stacked → bare list) and `fit_cells` is the only
  last resort. Never reintroduce a minimum width.
- **No colored bars, no shadows, no gradients, no all-caps** on cards. Semantic
  color only — see `docs/design.md`. This comes from the Orchestrator
  `DESIGN.md` the board follows.
- **Panel math is CJK-aware**: use `char_w`/`text_w`/`clip` in `panel.rs`, never
  `len()`/`chars().count()`. Every line must fit the reported width.
- **Terminal restore is mandatory**: everything the panel prints goes through
  the `ScreenGuard` alternate-screen handshake.

## Traps (learned the hard way)

**Rex CLI**

- `session.view` / `list_blocks` fail unless `rex.session.attach` was called
  first — the snapshot script attaches per session for that reason.
- `program_status` on a block with no report returns `{records = {}}`; handle it.
- One `rex do <script>` per host takes ~30ms local, ~470ms remote. Looping
  per block over the CLI takes seconds — keep the snapshot a single script.
- `rex events --all --json` prints one JSON object per line, with the event
  nested under `payload.event`; match on both `session_event`/`event` and
  `block_event`/`payload.name`.
- The event stream ends without warning when a host reconnects; the watcher
  restarts every 3s and the refresh timer heals missed events.
- `rex do` to a remote host uses `rex -S <host> ...`.

**Test hygiene**

- **Clean up every rex session you create.** `rex.call("session.create", {})`
  is the easy way to make a real event (`session_created`) fire, but the
  sessions stay behind — one round of A/B latency runs left 26 empty sessions
  in the user's `rex ls`. Wrap the test in `try/finally`, or collect the ids
  and `rex kill <ids...>` at the end, and verify with `rex ls` before moving on.
  The board itself never creates sessions; it is read-only.
- The same goes for any probe file under `/tmp` (`/tmp/snap*.lua`,
  `/tmp/ev*.jsonl`, `/tmp/sse.txt`, `/tmp/rb*.log`) — delete it when the check
  is done.

**Screenshots**

Headless Chrome's `--virtual-time-budget` waits for network idle, which an SSE
stream never reaches — it hangs. Use `--timeout=N` instead:

```sh
timeout 30 "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
  --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
  --window-size=1600,1000 --timeout=7000 \
  --screenshot=/tmp/rex-dash/shot.png http://127.0.0.1:4737/
```

Add `--blink-settings=preferredColorScheme=1` to check the light theme.

**Install/uninstall**

Both markers must be handled symmetrically: `install` writes
`INIT_MARKER_START`/`INIT_MARKER_END`, and `is_marker_start()` also accepts the
older wording so an older install still uninstalls cleanly. On an existing
install, `refresh_marker_start()` rewrites just the opening marker line when it
is stale, so a wording change reaches old configs without a second `require`.
The wording is the shared `(managed block)` form; keep it in step with
`rex-browser`'s `scripts/install.sh`. If the end marker is
missing, uninstall drops through to EOF rather than leaving a half block behind.

## Release & listing

`install.sh` is the public `sh` installer: it resolves the latest GitHub
release, checks `SHA256SUMS`, installs into `~/.local/bin` and runs
`rex-board install`. `.github/workflows/release.yml` publishes one tarball per
target (macOS/Linux, arm64/x86_64) on a `v*` tag. Listing copy and the
publish checklist live in `docs/listing.md`; never put real hosts, tokens or
home paths in the repo or its history before publishing.

## Checks before committing

1. `cargo build --release` is warning-free.
2. `./target/release/rex-board serve`, then `/api/health` and `/api/state` look
   right, and `/api/events` streams.
3. `panel --once` at 120, 80 and 60 columns — no line overflows, no garbling.
4. Screenshot the board (dark + light) so a visual regression is obvious.
5. `install` twice (idempotent) and `uninstall` twice (second says
   `nothing to uninstall`, exit 0).