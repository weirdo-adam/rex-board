# Troubleshooting

## The board is empty

1. `rex-board status` — is a server actually running? If not, `rex-board ensure`
   and check the printed URL.
2. `curl -s http://127.0.0.1:4737/api/state | python3 -m json.tool | head -30`
   - `hosts[].ok: false` → that host's collector failed; the `error` string has
     the reason (usually `rex` not reachable over SSH, or an expired connection).
   - `hosts[].ok: true` but `cards: []` → nothing matched. Agents are detected by
     OSC 7501 `program_status` first, then by `argv0`. An agent that reports
     neither is not a card.
3. Add the process name to the matcher if it is an agent we do not know:
   `REX_BOARD_AGENTS=my-agent rex-board ensure`, or `--extra-agents my-agent`.

Note: an agent found only by process shows in **Unknown**, because no status
was reported. That is expected — the board does not invent one.

## "cannot run rex: No such file or directory"

The server was started from a Rex action (or any GUI/launchd context), where
`PATH` is only `/usr/bin:/bin:/usr/sbin:/sbin` — the `rex` CLI lives inside the
app bundle and is not on that path. The board resolves it in this order and
caches the result:

1. `REX_BOARD_REX` (set it to pin an explicit binary),
2. `rex` on `PATH` (your shell, `rex-board serve` run by hand),
3. the bundle installs:
   `~/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex`,
   then the unversioned `RexServer` path, then
   `/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex`.

`rex-board ensure` passes the resolved path to the server it starts, so a
server spawned from a Rex action keeps working. Check which binary a running
server picked with `ps eww -p $(pgrep -f "rex-board serve") | tr ' ' '\n' | grep
REX_BOARD_REX`.

## A host shows an error strip

Remote hosts run `rex -S <host> do - --json` and `rex -S <host> events --all
--json`. Common causes:

- the SSH connection Rex uses for that host is down — run `rex hosts --json` and
  try `rex -S <host> do -e 'return 1'` by hand;
- the remote `rex` is older and lacks `program_status` (the `pcall` in the
  snapshot script falls back to the process check, so this degrades rather than
  fails);
- a slow machine and a 40s snapshot timeout. Raise `--refresh` so scans overlap
  less, or pin the host list: a non-empty `--hosts` value replaces auto-discovery
  from `rex hosts` (the home server is always included), so `--hosts local`
  gives a local-only board.

## The page says "reconnecting…"

The SSE stream dropped. The page closes and retries every 2s with a fresh
snapshot, so a server restart heals itself. If it stays offline, the server is
gone — `rex-board status` / `ps -ef | grep "rex-board serve"`.

## `rex do board` says "no action named board"

The Rex actions are not loaded:

```sh
rex-board install        # rewrites rex_board.lua and reloads the config
rex actions | grep board
```

If `install` reports that the config did not reload, the message from `rex
config reload` is on stderr — usually a Lua syntax error in `init.lua`. The
module file itself is written; fix `init.lua` and run `rex config reload`.

## The panel looks garbled or wraps

The panel measures CJK as two cells and asks the terminal for its size via
`TIOCGWINSZ`. If the terminal reports the wrong size (common inside a
multiplexer), set it explicitly for a one-off frame:

```sh
COLUMNS=80 LINES=28 rex-board panel --once
```

Otherwise resize the window — `SIGWINCH` re-measures live. The five-pane grid
needs about 118 columns (each pane at least 22 wide); narrower terminals get the
stacked layout, which is intended, not a wrap bug. Nothing is ever truncated:
long text wraps, and the footer grows onto extra lines when it has to.

If a Ctrl-C left the terminal in a strange state, `reset` restores it. The panel
uses a `ScreenGuard` that restores on normal exit and on panics, so this should
not happen. Key handling (`q`/`r`/`f`/space) also restores the tty mode on drop;
if stdin is not a terminal the panel simply ignores keys, so `panel --once | head`
still works.

A pane that cannot fit every card says how many are left (`… 还有 N 张`) and
points at the full-screen board. Press `f` to cycle hosts if the missing cards
are on another machine.

## `board_focus` cannot find or focus a session

- `session ... not found` means the card belongs to another host; the action
  should have routed it through `rex-board focus --host <host>`, which runs
  `rex -S <host> do`. Re-run `rex-board install` after upgrading so the installed
  Lua module matches the binary.
- `stream is not attached to session` (409) means the control stream has not
  attached yet; `rex-board focus` attaches first, so this only shows up if you
  call `session.focus_block` yourself from a script.
- `the request being handled did not list one` means a config-loaded action tried
  `rex.server("<label>")` for a host its request did not carry. Use the CLI.
- Check `rex hosts --json` and `rex-board hosts` list the same labels.
- `rex-board focus` prints `shown_in: 0` when the pane was focused server-side
  but no desktop app answered `session.select` (a headless or CLI-only server,
  or the app is busy). The focus still took effect; open the session manually.

## Screenshots hang

Headless Chrome with `--virtual-time-budget` waits for network idle; an SSE
connection never goes idle. Use `--timeout=N` instead (see `AGENTS.md`).

## Refresh changes do nothing

- `rex-board refresh` reports `no board server on port N` — nothing is running,
  or it is on another port (`--port`).
- The value is clamped to 500ms–1h; `rex-board refresh 1ms` reports `500ms`.
  `h` is accepted (`1h`), and changing the interval on a running server takes
  effect at once — the sleeping scanners are woken, so you do not wait out the
  old interval.
- `rex-board ensure --refresh 9s` also applies to an already-running server
  (it POSTs `/api/refresh`), so a Rex action passing `value=` is never silently
  ignored.
- A host that stops answering keeps its last cards for two minutes, then
  clears them; the error strip stays as long as the failure does.
- The background log lives at `~/Library/Logs/rex-board.log` (else `$TMPDIR`),
  rotates once at 1 MiB, and identical scan results are thinned to one line a
  minute (failures every five) so a broken host cannot flood it.
- The interval only paces the **safety-net rescan**. Status changes still arrive
  immediately over `rex events`, so a slow interval does not make the board feel
  slow — only a missed event takes that long to heal.

## The server is still running after uninstall

`rex-board uninstall` only removes the Rex actions and module; it leaves a
running server alone on purpose (you may still have the board open in a tab).
Stop it with `pkill -f "rex-board serve"`.

## Port 4737 is taken

`--port N` (or `REX_BOARD_PORT`) on `serve`, `ensure`, `panel`, `refresh`,
`hosts`, `cards` and `install`. A value outside 1–65535 is refused with exit 2
instead of silently binding 4737. `install` bakes the chosen port into the action
module, so re-run `install --port N` after changing it.

## Adding or removing a host without a restart

`rex-board hosts local,remote-vm` (or `POST /api/hosts`) replaces the aggregated
set live; an empty list re-discovers it from `rex hosts --json`. A removed host's
scanner and event watcher stop, and a host that stays keeps its cards.