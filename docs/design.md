# Design

The board is an **operations overview, not a KPI dashboard**. It answers one
question — "what are my agents doing right now, and which ones need me?" — and
nothing else. The visual rules come from Orchestrator's `DESIGN.md`, which is
the authority for anything ambiguous here; the surface palette, shape and
motion come from superlogical.com/rex (paper/ink, panes lifted off the paper,
white pill controls, two easing curves and no loops).

## Shape

Five lanes, in fixed order, chosen because *attention* is the primary axis:

| Lane | Meaning | Color token |
| --- | --- | --- |
| Working | reported `working` | `--status-working` |
| Needs you | reported `blocked` (permission / question / auth) | `--status-needs-you` (amber) |
| Failed | reported `error` | `--status-exited` |
| Done | reported `done` or `idle` | `--status-ready` |
| Unknown | an agent process with no OSC 7501 report | `--status-unknown` |

"Needs you" sits next to "Working" on purpose: a blocked agent is the thing a
person must act on, so it must be visible without scrolling or hovering.

## Rules

Do:

- Use **semantic color** for status only — lane swatches, lane names, status
  words and their glyphs.
- Use **hairline borders** (`--rule`, `--rule-soft`) to separate surfaces.
- Keep the **card flat**: one background, one border, one radius.
- Let **state names be words**: "Working", "Permission", "Failed", "Done",
  "No status".
- Keep the **panel and the page in agreement** — same lanes, same wording.
- Let motion be **entrance-only and short**: a new card rises in once; nothing
  on the board loops (see below). Motion follows the Rex site: one fade curve
  plus one spring curve, never an overshoot past 1.0.

Don't:

- No colored edge bars on cards, no colored card backgrounds.
- No shadows, glows, decorative gradients, or blur.
- No all-caps labels or wide letter-spacing.
- No KPI tiles, sparklines, counters-as-heroes, or timers as content.
- No legend at the bottom of the page — the lanes are labeled, a legend is
  noise. Only the data-source line stays.

## Typography & density

- System stack: `-apple-system` / SF Pro Text, with PingFang SC for Chinese.
- 13px base, 13px card titles at 600, 11–11.5px for metadata, tight tracking
  (`-0.01em`–`-0.022em`) as on the Rex site.
- Monospace (`JetBrains Mono` / `SF Mono` / `ui-monospace`) only for paths,
  `argv0` and host keys.
- Tabular numerals for counts and elapsed times.
- Card padding 11px 12px, gap 6px between cards, lane gutter 8px, panes over
  6px gaps — dense enough to fit eight cards on one screen at 1000px height.

## Motion

Timing is taken from superlogical.com/rex, where the whole page uses two
curves: `cubic-bezier(.32, .72, 0, 1)` for transforms and
`cubic-bezier(.16, 1, .3, 1)` / `cubic-bezier(.2, 0, 0, 1)` for fades. Nothing
on that page loops, and no scale ever goes past 1.0. The board follows that:

- **Entrance.** A card that appears for the first time plays `cardRise` once —
  `opacity 0 → 1` with a 6px rise, 480ms, `cubic-bezier(.16, 1, .3, 1)`,
  staggered 40ms down its lane (capped at 6 positions). Cards already on the
  board never re-animate on a repaint, so an SSE update that only changes a
  timestamp moves nothing. `seenCards` tracks which `block_id`s have been
  painted.
- **No loop.** There is no idle animation on a card, and no synthetic gauge or
  derived timer. Live state is carried by the spinner and the status word;
  the footer shows when the agent last reported (`12s ago`, `刚刚`). A
  breathing border read as decoration, and a "heat" bar or a lane-duration
  clock would have been invented data the agent never reported.
- **Hover.** `background` / `border-color` only, 150ms, instant enough to feel
  like a native control.
- `prefers-reduced-motion: reduce` drops the entrance.

## Chrome

The page is a flat board on one paper surface — no window frame, no traffic
lights, no glass:

- `--paper` full-bleed; lanes sit on it as panes (`--pane`, 1.5% ink over
  paper) with a 14px radius and a 6px gap between them, so the only structure
  is the gutters;
- a 54px masthead on the paper, hairline under it, holding the brand mark, the
  host segment control, the refresh popup, the theme popup and the live
  indicator;
- a 28px status bar at the bottom for the data-source line, hairline above it;
- tokens are a single paper/ink pair mixed with `color-mix`, so dark and light
  are the same design inverted rather than two palettes:
  `--paper #10120f` / `--ink #ececea` dark, `--paper #f5f5f4` / `--ink #181d16`
  light. Light is selected by `data-theme` on `<html>`, driven by the theme
  popup (`跟随系统` / `深色` / `浅色`, persisted in `localStorage`);
- **pill controls**: the host filter is an ink pill inside a soft track
  (`--control`), secondary controls (refresh, theme) are soft pills; the host
  capsule on a card is the same object at a smaller size, so one tap filters;
- **menus** (refresh, theme) open downward under their button — never upward,
  never a native `<select>` — 12px radius, `--menu-bg` surface, one open at a
  time, accent-filled hover, check mark on the current item;
- focus rings use the system accent (`#0a84ff`) as a 3px halo.

## Completion pop

When a card moves into the Done lane, the finished card itself is shown again —
enlarged and centred for 2.2s:

- a dimming veil over the board (`--paper` at 60%, `cubic-bezier(.45, 0, .25, 1)`);
- the card at `min(460px, 100vw - 48px)` with the same fields and wording as the
  lane card: agent mark, title, cwd, session · host capsule, and a green `Done`
  footer row carrying the `msg` detail and elapsed time. Its hairline border is
  tinted with `--status-ready`; still no drop shadow, no accent strip, no new
  hue;
- two curves, no overshoot: the fade runs `popFade` (2.2s, `.2 0 0 1`), the
  scale runs `popScale` (0.86 → 1, 900ms, `.32 .72 0 1`) — it settles at 1.0
  and stays there while the veil dims, then both fade out;
- several cards finishing together show the first one plus `还有 N 个任务完成`.

It is skipped for cards already in Done on first paint, and
`prefers-reduced-motion: reduce` drops the scale travel, leaving a plain
appear/fade. Implementation is `celebrate()` in `src/web/index.html`.

Agent brand marks render **bare** — no tile, no ring, no background — exactly as
in Orchestrator's `AgentAvatar`. Only brands without a mark fall back to a
lettered tile. Marks drawn in white are inverted in light mode so they do not
disappear.

## Responsive behavior

- `≥1180px`: five equal columns.
- `<1180px`: lanes become a horizontally paged strip
  (`grid-auto-flow: column`, `grid-auto-columns: minmax(268px, 1fr)`,
  scroll-snap). Every lane keeps a usable width and the strip scrolls; nothing
  gets clipped into an invisible second row.
- `<900px`: the brand subtitle and the refresh label drop, leaving the controls
  that still mean something.

## Terminal panel

The panel is the web board in a terminal: the same title line, the same five
lane panes side by side, the same card field order, the same words.

```
  ▍ Agent Board  本机 1 · remote-vm 4                 5 张卡片 · 每 15s 扫描 · 实时 · 更新于 刚刚
╭─────────────────────────╮ ╭─────────────────────────╮ ...
│ ● Working             5 │ │ ● Needs you           0 │
├─────────────────────────┤ ├─────────────────────────┤
│ ▍ pi  quick-terminal    │ │ 空                      │
│       (wraps, never …)  │ │                         │
│   ⠇ Working             │ │                         │
│   ██████████░░░░░░░░░░  │ │                         │
│   ~/code/rex-board      │ │                         │
│   quick-terminal · 本机 │ │                         │
```

- **Nothing is ever clipped.** Titles, statuses, cwds, session · host, the
  title line and the footer all wrap onto as many lines as they need; the
  ellipsis only ever marks real overflow of *cards* (`… 还有 N 张`, pointing at
  the full-screen board). A pane whose text cannot fit vertically stops at a
  card boundary rather than cutting one in half. The web card title is not
  clamped either — it wraps.
- The board is either five lane panes side by side (when a pane can be at
  least 22 cells wide) or lanes stacked top to bottom. It never drops a lane to
  make room — that would hide cards.
- Lane pane: box-drawing hairlines (no fill, no shadow), one-cell gap, head
  with a coloured dot, name and right-aligned count — the terminal twin of the
  web's `--r-pane` radius.
- Card: agent name leading the title row (the terminal stand-in for the
  avatar), age right-aligned, status word + detail on their own wrapped rows,
  the progress bar only when the agent reported a percentage, then `cwd` and
  `session · host`.
- Colors are the 256-colour twins of the web tokens: 111 working, 185 needs
  (amber), 203 failed, 78 done, 245 unknown; neutrals 240/242/245 for the
  border and meta ladder.
- Keys: `q` quits, `r` rescans now, `f` cycles the host filter, space pauses. The
  footer lists them so the panel is usable without documentation.
- Relative times use the web `relTime` wording (`刚刚`, `12s ago`, `3m ago`,
  `1h ago`, wall-clock `HH:MM` past a day) so the two views never disagree
  about how stale a card is.
- Fits `height` lines exactly: title, host-error strips, board, one blank row,
  footer. CJK is measured as two cells everywhere; every line is clipped to the
  terminal width by construction (it wraps instead of overflowing).
- Uses the alternate screen so terminal history is untouched, and restores the
  cursor and screen on every exit path.
- Each row clears itself *before* it prints and never after: a row that exactly
  fills the terminal leaves the cursor pending-wrap on its last cell, and
  erasing to end-of-line from there deletes that cell — the right pane border
  would go missing. Rows end with `\r\n` so the next row starts at column 0
  whatever the wrap state.
- The terminal is re-measured on every animation tick, not only on `SIGWINCH`:
  Rex sets a new pane's pty size from the client after the program starts, so a
  panel opened from the palette can begin at the fallback width and would
  otherwise draw five panes into a narrow pane. A changed shape wipes the
  screen and repaints.

### Panel motion

The terminal has no CSS, so the panel animates with the two things a terminal
can do without inventing colour or data — a glyph and reverse video:

- **Spinner** — a working card's glyph is a ten-frame braille spinner (`⠋⠙⠹…`)
  ticking on a 110ms frame clock. This is the terminal twin of the web card's
  spinner and the only *looping* motion, exactly like the web: live state is
  carried by the spinner and the status word, never by a breathing border.
- **Enter flash** — a card seen for the first time flashes in reverse video for
  four frames (~440ms), the twin of the web `cardRise`. The very first frame
  never flashes, so opening the panel does not strobe the whole board.
- **Cursor** — the selected card is inverted *whole*: every row of the card
  block is wrapped in reverse video (`reverse_row` re-issues `\x1b[7m` after
  each inner reset, so the pane borders stay outside the span). A lone `▸`
  marker is too easy to miss in a 22-cell pane, and it does not read as
  "this card is what Enter will focus". The marker stays as a typing cue.
- **Lane-change flash** — a card whose lane or state changed flashes in reverse
  video for three frames, the twin of the web `laneFlash`.
- Everything else is static, and a frame is only repainted when its text
  actually changed, so an idle board sends no bytes to the terminal.

The footer leads with the keys and ends with the data source — the same order
the web board uses, where the source line sits at the far right of the status
bar. The notice row above the hints exists whether or not a message is showing:
a row that appeared only while a message was up would shift the whole board by
one line on every Enter.

