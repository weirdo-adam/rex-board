# rex-board

Live agent status board for Rex. One screen for every agent session across your
machines — a browser board plus a full-screen terminal panel, both fed by the
same `/api/events` SSE stream collected through the `rex` CLI.

Nothing is persisted and nothing needs to be started by Rex: the board reads
whatever is running right now and reports what it sees.

```
┌ ● ● ●  ▣ Agent Board                                  [All hosts 9] 刷新 [15s ⌃⌄] ● connected ─┐
│ ● Working  7      ● Needs you  0   ● Failed  0   ● Done  2          ● Unknown  0              │
│ ┌───────────────────┐                                                                          │
│ │ ⬢ quick-terminal │                                                                          │
│ │ ~/code/rex-board │                                                                          │
│ │ quick-terminal 本机│                                                                          │
│ │ ◔ Working     7m ago│                                                                        │
│ └───────────────────┘                                                                          │
│ 数据来自 OSC 7501 program_status + process.argv0 · rex events --all --json 实时推送 · 2/2 hosts │
└────────────────────────────────────────────────────────────────────────────────────────────────┘
```

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/weirdo-adam/rex-board/master/install.sh | sh
```

This downloads the release for your platform, verifies its checksum, puts
`rex-board` in `~/.local/bin` (`$REX_BOARD_BIN_DIR` overrides it) and runs
`rex-board install`. `REX_BOARD_VERSION` picks a release tag and
`REX_BOARD_SKIP_REX_INSTALL=1` only installs the binary.

From source:

```sh
cargo build --release
./target/release/rex-board install
```

`install` writes `rex_board.lua` into the Rex config directory (`~/.config/rex`,
or `$REX_CONFIG_DIR`), appends a marked `require("rex_board")` block to
`init.lua`, and runs `rex config reload`. It is idempotent and leaves any
hand-written lines alone. `rex-board uninstall` removes both again — including
a half-written block that is missing its end marker.

After installing, six Rex actions exist:

| Action | What it does |
| --- | --- |
| `board` | Starts the server if needed and opens the board in the Rex client browser |
| `board_tab` | Opens a new tab in the current session running `rex-board panel` (optional `value=5s` sets the scan interval) |
| `board_url` | Starts the server, copies its address to the clipboard and shows it |
| `board_refresh` | Prompts for or sets the rescan interval (`rex do board_refresh value=5s`) |
| `board_focus` | Picks a live agent and focuses the Rex session/pane it runs in, on any aggregated host (`rex do board_focus value=<session_id|block_id>`) |
| `board_stop` | Stops the background board server (`rex do board_stop`) |

Clicking a web card (or pressing `Enter` on it) focuses that pane, and the
same thing is available as `POST /api/focus` for anything that can reach the
port. Neither surface blocks on rex: a remote card is focused by a detached
`rex-board focus --host H` that runs just after the request returns.

They are also in the command palette under **Agent Board**.

## Commands

```
rex-board serve      [--port N] [--hosts a,b] [--extra-agents name,...] [--refresh VALUE]
rex-board ensure     [--port N] [--refresh VALUE]     # background start, prints URL
rex-board panel      [--port N] [--once]              # terminal view; --once = one frame
rex-board refresh    [VALUE]                          # read/change the interval on a live server
rex-board hosts      [a,b]                            # read/replace the aggregated hosts, live
rex-board cards      [--port N]                       # print the live cards as JSON
rex-board focus      --session SID --block BID [--host H]   # focus that pane
rex-board install    [--port N]
rex-board uninstall
rex-board status
rex-board stop       [--port N]                       # stop the background server
```

`--poll` is a compatibility alias for `--refresh` (seconds). `--refresh` accepts
`500ms`, `5s`, `2.5s`, `2m`, `1h` or a bare number of seconds. It is clamped to
500ms–1h; the default is 15s. The interval only paces
the safety-net rescan — event pushes still land within a few hundred
milliseconds. A bad `--port` is an error (exit 2), not a silent fallback.

Focusing works the same way on both surfaces: **the whole card is the button**.
On the web board a card that can be focused gets a `聚焦` pill in its footer —
it is always visible (dimmed at rest, full strength on hover or keyboard focus)
rather than appearing only under the pointer — and clicking anywhere on the card
or pressing `Enter`/`Space` on it calls the same `POST /api/focus`. The outcome
lands in the status bar as `正在聚焦 … / 已聚焦 … / 聚焦失败 …`, and a failed
focus is painted in the failed colour. Clicks on a host pill, a link, or a text
drag-select are not treated as a focus.

The terminal panel takes keys: `↑↓` pick a card (the selected card is inverted
as a whole and always kept on screen), `Enter` focuses it in Rex, `q` quits, `r`
rescans right now, `f` cycles the host filter, space pauses the refreshes. The
outcome is printed above the hints in the same words the web toast uses.

### Environment

| Variable | Meaning |
| --- | --- |
| `REX_BOARD_PORT` | Port to listen on (default `4737`) |
| `REX_BOARD_HOSTS` | Comma-separated Rex host labels to aggregate (default: every host from `rex hosts`) |
| `REX_BOARD_AGENTS` | Extra process names to treat as agents |
| `REX_BOARD_REFRESH` | Default rescan interval |

## How it works

```
rex events --all --json ──┐ (per host, triggers a rescan)
                          ├─► collector ──► in-memory BoardState ──► GET /api/state
rex do <snapshot.lua> ────┘                        │                    GET /api/events (SSE)
     (per host, every refresh)                     └──► broadcast ──► /api/events (SSE)
                                                                          ├──► browser board
                                                                          └──► rex-board panel
```

- **Detection** is two-level: OSC 7501 `program_status` first, then
  `process.foreground.argv0` for agents that never reported a status. A block
  that matches neither is not a card.
- **Lanes** are derived from the reported state: `working` → Working,
  `blocked` → Needs you, `error` → Failed, `done`/`idle` → Done, anything else
  → Unknown. When a block reports several records, the one needing a human most
  wins.
- **Multi-host**: `local` plus every host in `rex hosts --json` (e.g. an
  `ssh://` host). Each host has its own scanner and event watcher, so one
  unreachable machine shows as an error strip instead of emptying the board.
  The set can be replaced without a restart (`rex-board hosts`,
  `POST /api/hosts`). A host that stops answering keeps its cards for two
  minutes and then drops them, so stale agents do not linger.
- **Logs**: the background server writes to `~/Library/Logs/rex-board.log`
  (or `$TMPDIR`), rotates once at 1 MiB, and thins identical scan results so a
  failing host cannot flood it.
- **No database**. The state lives in one `RwLock<BoardState>`; the browser and
  the terminal panel render the same JSON, which is why they always agree.

See [docs/architecture.md](docs/architecture.md) for the module map and
[docs/api.md](docs/api.md) for the HTTP surface.

## Development

```sh
cargo build --release          # ~3s, single binary
./target/release/rex-board serve --port 4737
./target/release/rex-board panel --once
```

The frontend is a single hand-written `src/web/index.html` embedded with
`include_str!` — no bundler, no npm, no build step. Visual rules live in
[docs/design.md](docs/design.md); [AGENTS.md](AGENTS.md) covers conventions and
the traps in the Rex CLI.

## License

MIT