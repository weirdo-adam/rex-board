# Design

The board is an **operations overview, not a KPI dashboard**. It answers one
question — "what are my agents doing right now, and which ones need me?" — and
nothing else. The visual rules come from Orchestrator's `DESIGN.md`, which is
the authority for anything ambiguous here.

## Shape

Five lanes, in fixed order, chosen because *attention* is the primary axis:

| Lane | Meaning | Color token |
| --- | --- | --- |
| Working | reported `working` | `--status-working` |
| Needs you | reported `blocked` (permission / question / auth) | `--status-needs-you` |
| Failed | reported `error` | `--status-exited` |
| Done | reported `done` or `idle` | `--status-ready` |
| Unknown | an agent process with no OSC 7501 report | `--text-muted` |

"Needs you" sits next to "Working" on purpose: a blocked agent is the thing a
person must act on, so it must be visible without scrolling or hovering.

## Rules

Do:

- Use **semantic color** for status only — lane swatches, lane names, status
  words and their glyphs.
- Use **hairline borders** (`--border`, `--border-strong`) to separate surfaces.
- Keep the **card flat**: one background, one border, one radius.
- Let **state names be words**: "Working", "Permission", "Failed", "Done",
  "No status".
- Keep the **panel and the page in agreement** — same lanes, same wording.
- Let a card **breathe**: a slow hairline breath over its own surface, tinted by
  its lane, each card out of phase (see below).

Don't:

- No colored edge bars on cards, no colored card backgrounds.
- No shadows, glows, decorative gradients, or blur.
- No all-caps labels or wide letter-spacing.
- No KPI tiles, sparklines, counters-as-heroes, or timers as content.
- No legend at the bottom of the page — the lanes are labeled, a legend is
  noise. Only the data-source line stays.

## Typography & density

- System stack: `-apple-system` / SF Pro Text, with PingFang SC for Chinese.
- 13px base, 13px card titles at 600, 11–11.5px for metadata.
- Monospace (`SF Mono` / `ui-monospace`) only for paths, `argv0` and host keys.
- Tabular numerals for counts and elapsed times.
- Card padding 11px, gap 8px, lane gutter 10px — dense enough to fit eight
  cards on one screen at 1000px height.

## Card breathing

Every lane card carries a slow, low-contrast breath so the board reads as live
without a single moving widget or counter:

- painted on `.card::after` (`inset: -1px`, inherited radius) as a 1px border
  plus a 4% wash of the lane's semantic token — the flat card surface, the hover
  state and the status border are untouched;
- `breathe` goes `opacity 0 → 1 → 0` with `ease-in-out`; duration is per lane —
  Working 3.4s, Needs you 2.4s (the fastest, because it wants attention),
  Failed 3s, Done 6s, Unknown 7s;
- each card gets a negative `--breath-delay` hashed from its `block_id`, so
  neighbours are never in step;
- `prefers-reduced-motion: reduce` turns the animation off and leaves the card
  static.

## Chrome (macOS-native)

The page is dressed as a document window, not a web app:

- a unified toolbar (no traffic lights — the page is not a window frame) holding
  the brand mark, host segment control, refresh popup, and the live indicator;
- a 26px inset status bar at the bottom for the data-source line;
- system surface tokens with a light-mode variant:
  `#1c1c1e / #262629 / #303034` dark, `#f4f4f6 / #ffffff / #e9e9ec` light;
- focus rings use the system accent (`#0a84ff`) as a 3px halo.

## Completion pop

When a card moves into the Done lane, the finished card itself is shown again —
enlarged and centred for 1.9s:

- a dimming veil over the board (`--bg-primary` at 62%);
- the card at `min(460px, 100vw - 48px)` with the same fields and wording as the
  lane card: agent mark, title, cwd, session · host, and a green `Done` footer
  row carrying the `msg` detail and elapsed time. Its hairline border is tinted
  with `--status-ready`; still no drop shadow, no accent strip, no new hue;
- a small scale-in (`0.9 → 1.015 → 1`) then a fade out;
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

The panel is the same board compressed to one line per card:

```
  ● pi         Working                          ~/Developer/github  本机 · quick-terminal
```

- Left: status glyph + agent name (10 columns) + status word + detail.
- Right: degrades `cwd · host · session` → `cwd` → nothing as width shrinks.
- Colors are 256-color approximations of the same tokens (111 working, 209
  needs, 203 failed, 114 done, 245 unknown).
- CJK is measured as two cells everywhere; `…` marks truncation.
- Fits `height` lines exactly, ending in `… 还有 N 张卡片` when cards overflow.
- Uses the alternate screen so the terminal history is untouched, and restores
  the cursor and screen on every exit path.