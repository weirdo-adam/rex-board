# HTTP API

Bound to `127.0.0.1` only (default port `4737`). Every `/api/*` route returns
`403` when the request's `Host` header is not loopback — this defeats DNS
rebinding, since the listener itself is already local. Write routes (`POST
/api/refresh`, `POST /api/hosts`) additionally refuse a cross-origin `Origin`
header: a page on another site can still POST to a local port, and the port is
guessable.

Every payload carries `"schema": 1` — the shape version, bumped when a field
changes meaning so an open tab or an installed action can notice it is stale.

## `GET /`

The board page: a single self-contained HTML document (CSS, markup and JS
inline, no external requests).

## `GET /api/health`

Used by `rex-board ensure` / `status` / `panel` to detect a running server.

```json
{
  "ok": true,
  "app": "rex-board",
  "version": "0.1.0",
  "schema": 1,
  "port": 4737,
  "refresh_ms": 15000,
  "hosts": [
    { "host": "local", "display": "本机", "ok": true, "cards": 2,
      "latency_ms": 29, "scanned_at": 1730000000000, "error": null },
    { "host": "remote-vm", "display": "remote-vm", "ok": true, "cards": 6,
      "latency_ms": 470, "scanned_at": 1730000000000, "error": null }
  ]
}
```

The per-host entries carry latency, card count and the last error, so this one
call is also the diagnostics endpoint.

`app` is the identity check — anything else on the port is not treated as a
board.

## `GET /api/state`

The whole board: hosts, cards and the current refresh interval.

```json
{
  "schema": 1,
  "generated_at": 1730000000000,
  "refresh_ms": 15000,
  "hosts": [
    {
      "host": "remote-vm",
      "display": "remote-vm",
      "ok": true,
      "error": null,
      "cards": 8,
      "latency_ms": 470,
      "scanned_at": 1730000000000
    }
  ],
  "cards": [
    {
      "host": "remote-vm",
      "host_display": "remote-vm",
      "session_id": "session:…",
      "session": "bold-isle",
      "window": "shell",
      "block_id": "block:…",
      "block": null,
      "app": "claude",
      "cwd": "/home/ubuntu/otto",
      "argv0": "/usr/local/bin/claude",
      "proc_name": "claude",
      "state": "blocked",
      "lane": "needs",
      "kind": "question",
      "msg": "May I run cargo build?",
      "title": null,
      "progress": null,
      "owner": { "pid": 1234, "name": "claude" },
      "updated_at": "2025-06-01T10:00:00Z",
      "detected": "program_status",
      "record_count": 1
    }
  ]
}
```

Field notes:

| Field | Meaning |
| --- | --- |
| `generated_at` | Milliseconds since epoch when the snapshot was assembled |
| `refresh_ms` | Current rescan interval; both UIs pace themselves by it |
| `hosts[].ok` | `false` means collection failed — see `error` |
| `hosts[].latency_ms` | How long the last snapshot took |
| `cards[].state` | Raw OSC 7501 state, or `null` when the agent was found by process only |
| `cards[].lane` | One of `working`, `needs`, `failed`, `done`, `unknown` |
| `cards[].detected` | `program_status` (reported) or `process` (argv0 fallback) |
| `cards[].kind` | Blocked sub-type: `permission`, `question`, `auth` |
| `cards[].updated_at` | RFC 3339 report time, if the program gave one |

Cards are sorted by lane order (`working`, `needs`, `failed`, `done`,
`unknown`), then newest report first, then session name.

## `GET /api/hosts`

```json
{ "ok": true, "hosts": ["local", "remote-vm"] }
```

## `POST /api/hosts`

Replaces the aggregated host set live, without a restart. Accepts
`?hosts=local,remote-vm`, a JSON body `{"hosts": "local,remote-vm"}` or
`{"hosts": ["local", "remote-vm"]}`. An empty list re-discovers hosts from
`rex hosts --json`. `local` is always kept. A removed host stops its scanner and
event watcher; a host that stays keeps its cards, so its lanes do not blink.

```json
{ "ok": true, "hosts": ["local", "remote-vm"] }
```

## `GET /favicon.ico`

A tiny inline SVG, so page loads do not log a 404 in the console.

## `GET /api/events`

Server-Sent Events. Each message is a complete `BoardState` JSON object, so a
client needs no diffing: apply the latest and repaint. The first event is sent
immediately on connect; a keep-alive comment goes out every 15s.

A slow client does not buffer a backlog — it receives the newest snapshot on the
next broadcast, which is all the board needs.

```sh
curl -sN http://127.0.0.1:4737/api/events
```

## `GET /api/refresh`

```json
{ "ok": true, "refresh_ms": 15000 }
```

## `POST /api/refresh`

Changes the rescan interval for every host, immediately and for the running
process only (a restart returns to `--refresh` / `REX_BOARD_REFRESH` / 15s).
Values are clamped to 500ms–1h.

Accepted forms (pick one):

- `?ms=2000` — literal milliseconds
- `?refresh=5s` — human value (`500ms`, `5s`, `2.5s`, `2m`, `1h`, or bare seconds)
- JSON body `{"ms": 2000}` or `{"refresh": "5s"}`

```json
{ "ok": true, "refresh_ms": 5000 }
```

Bad input returns `400`:

```json
{ "ok": false, "error": "give ?ms=<milliseconds> or ?refresh=<5s|500ms|2m>" }
```

Succeeding pushes a fresh state over SSE, so connected boards update the
displayed interval without a reload.

## Errors

| Status | When |
| --- | --- |
| `400` | Unparseable refresh value |
| `403` | Non-loopback `Host` header on any `/api/*` route, or a cross-origin `Origin` on a write route |
| `404` | Any other path |