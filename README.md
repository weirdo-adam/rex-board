# rex-board

Live agent status board for Rex. One screen for every agent session across your
machines — a browser board plus a full-screen terminal panel, both fed by the
same `/api/state` snapshot collected through the `rex` CLI.

Nothing is persisted and nothing needs to be started by Rex: the board reads
whatever is running right now and reports what it sees.

```
┌ ● ● ●  ▣ Agent Board                                  [All hosts 9] 刷新 [15s ⌃⌄] ● connected ─┐
│ ● Working  7      ● Needs you  0   ● Failed  0   ● Done  2          ● Unknown  0              │
│ ┌───────────────────┐                                                                          │
│ │ ⬢ quick-terminal │                                                                          │
│ │ ~/Developer/github│                                                                          │
│ │ quick-terminal 本机│                                                                          │
│ │ ◔ Working     7m ago│                                                                        │
│ └───────────────────┘                                                                          │
│ 数据来自 OSC 7501 program_status + process.argv0 · rex events --all --json 实时推送 · 2/2 hosts │
└────────────────────────────────────────────────────────────────────────────────────────────────┘
```

## Install

```sh
cargo build --release
./target/release/rex-board install
```

`install` writes `rex_board.lua` into the Rex config directory (`~/.config/rex`,
or `$REX_CONFIG_DIR`), appends a marked `require("rex_board")` block to
`init.lua`, and runs `rex config reload`. It is idempotent and leaves any
hand-written lines alone. `rex-board uninstall` removes both again — including
a half-written block that is missing its end marker.

After installing, three Rex actions exist:

| Action | What it does |
| --- | --- |
| `board` | Starts the server if needed and opens the board in the Rex client browser |
| `board_tab` | Opens a new tab in the current session running `rex-board panel` (optional `value=5s` sets the scan interval) |
| `board_url` | Starts the server, copies its address to the clipboard and shows it |
| `board_refresh` | Prompts for or sets the rescan interval (`rex do board_refresh value=5s`) |

They are also in the command palette under **Agent Board**.

## Commands

```
rex-board serve      [--port N] [--hosts a,b] [--extra-agents name,...] [--refresh VALUE]
rex-board ensure     [--port N] [--refresh VALUE]     # background start, prints URL
rex-board panel      [--port N] [--once]              # terminal view; --once = one frame
rex-board refresh    [VALUE]                          # read/change the interval on a live server
rex-board install    [--port N]
rex-board uninstall
rex-board status
```

`--refresh` accepts `500ms`, `5s`, `2.5s`, `2m` or a bare number of seconds.
It is clamped to 500ms–1h; the default is 15s. The interval only paces the
safety-net rescan — event pushes still land within a few hundred milliseconds.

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
     (per host, every refresh)                     └──► broadcast ──► browser board
                                                                     ──► rex-board panel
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