//! The terminal twin of the web board: a full-screen, live-updating panel
//! drawn with ANSI color. It reads the same `/api/state` snapshot the browser
//! does, so both views always agree.
//!
//! The layout mirrors the web board: one title line, then five lane panes side
//! by side, each holding hairline cards. Colours are the 256-colour twins of
//! the web tokens, so a lane looks the same in both places.

use crate::model::{BoardState, Card};
use std::collections::HashMap;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const REV: &str = "\x1b[7m";

// Semantic colours, the 256-colour twins of the web tokens.
const C_WORKING: &str = "\x1b[38;5;111m";
const C_NEEDS: &str = "\x1b[38;5;185m";
const C_FAILED: &str = "\x1b[38;5;203m";
const C_DONE: &str = "\x1b[38;5;78m";
const C_UNKNOWN: &str = "\x1b[38;5;245m";

// Neutrals: the ink ladder (border, faint, meta).
const C_RULE: &str = "\x1b[38;5;240m";
const C_META: &str = "\x1b[38;5;245m";
const C_FAINT: &str = "\x1b[38;5;242m";

/// How many frames an entering / lane-changing card stays highlighted.
const ENTER_FLASH: u8 = 4;
const CHANGE_FLASH: u8 = 3;

/// The braille spinner for working cards (the web card's spinner, in cells).
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const LANES: [(&str, &str, &str); 5] = [
    ("working", "Working", C_WORKING),
    ("needs", "Needs you", C_NEEDS),
    ("failed", "Failed", C_FAILED),
    ("done", "Done", C_DONE),
    ("unknown", "Unknown", C_UNKNOWN),
];

/// Terminal cell width of one character: wide (CJK, emoji-ish) counts as 2.
fn char_w(c: char) -> usize {
    let u = c as u32;
    if u < 0x20 {
        return 0;
    }
    let wide = matches!(u,
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFD
    );
    if wide {
        2
    } else {
        1
    }
}

fn text_w(s: &str) -> usize {
    s.chars().map(char_w).sum()
}

/// Wrap plain text to cell widths, never truncating: line 0 gets `first`
/// cells, later lines `rest`. Breaks prefer a space, `·`, `/` or `-` boundary
/// and fall back to a hard cell cut when a single word is wider than the line.
fn wrap_cells(s: &str, first: usize, rest: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for para in s.split('\n') {
        let chars: Vec<char> = para.chars().collect();
        let mut i = 0usize;
        while i < chars.len() {
            let room = if out.is_empty() { first } else { rest }.max(1);
            let mut w = 0usize;
            let mut j = i;
            let mut last_break: Option<usize> = None;
            while j < chars.len() {
                let cw = char_w(chars[j]);
                if w + cw > room {
                    break;
                }
                w += cw;
                j += 1;
                if matches!(chars[j - 1], ' ' | '·' | '/' | '-') {
                    last_break = Some(j);
                }
            }
            if j < chars.len() {
                if let Some(b) = last_break {
                    if b > i {
                        j = b;
                    }
                }
                if j == i {
                    j = i + 1; // a single wide char that cannot fit: emit it anyway
                }
            }
            let line: String = chars[i..j].iter().collect();
            let line = line.trim_end().to_string();
            let mut next = j;
            while next < chars.len() && chars[next] == ' ' {
                next += 1;
            }
            if !line.is_empty() || j >= chars.len() {
                out.push(line);
            }
            i = next;
        }
        if chars.is_empty() {
            out.push(String::new());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn short_path(p: &str) -> String {
    let mut s = p.to_string();
    if let Some(rest) = s.strip_prefix("/Users/") {
        if let Some(i) = rest.find('/') {
            s = format!("~{}", &rest[i..]);
            return s;
        }
    }
    if let Some(rest) = s.strip_prefix("/home/") {
        if let Some(i) = rest.find('/') {
            s = format!("~{}", &rest[i..]);
            return s;
        }
    }
    s
}

fn blocked_word(kind: Option<&str>) -> &'static str {
    match kind {
        Some("permission") => "Permission",
        Some("question") => "Question",
        Some("auth") => "Auth",
        _ => "Blocked",
    }
}

/// Status word and detail, split so the layout can wrap them independently.
fn status_parts(card: &Card) -> (String, String) {
    let detail = |msg: &Option<String>, progress: Option<i64>| {
        let mut bits: Vec<String> = Vec::new();
        if let Some(p) = progress {
            bits.push(format!("{p}%"));
        }
        if let Some(m) = msg {
            bits.push(m.clone());
        }
        bits.join(" · ")
    };
    match card.lane.as_str() {
        "working" => ("Working".into(), detail(&card.msg, card.progress)),
        "needs" => (
            blocked_word(card.kind.as_deref()).to_string(),
            detail(&card.msg, None),
        ),
        "failed" => ("Failed".into(), detail(&card.msg, None)),
        "done" => ("Done".into(), detail(&card.msg, None)),
        _ => ("No status".into(), "无 OSC 7501 报告".into()),
    }
}

/// `glyph word · detail` wrapped to `width` cells. Nothing is ever cut: when the
/// pane is too narrow the detail continues on hanging lines under the word.
fn wrap_status(glyph: &str, word: &str, detail: &str, width: usize) -> Vec<String> {
    let head = format!("{glyph} {word}");
    if detail.is_empty() {
        return wrap_cells(&head, width, width);
    }
    let joined = format!("{head} · {detail}");
    if text_w(&joined) <= width {
        return vec![joined];
    }
    let mut out = wrap_cells(&head, width, width);
    // The bullet sits two cells in, so continuation lines align under it.
    const HANG: usize = 5;
    if width < HANG + 4 {
        // No room for the hanging column: let the wrap run to the edge.
        out.extend(wrap_cells(detail, width, width));
        return out;
    }
    let avail = width - HANG;
    for (i, piece) in wrap_cells(detail, avail, avail).iter().enumerate() {
        let marker = if i == 0 { "   · " } else { "     " };
        out.push(format!("{marker}{piece}"));
    }
    out
}

/// A card's title, falling back the way the web card does.
fn card_title(card: &Card) -> String {
    card.title
        .clone()
        .or_else(|| card.msg.clone())
        .or_else(|| Some(card.session.clone()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| card.app.clone())
}

/// What an animation pass knows about the cards it is drawing.
///
/// The panel redraws every tick, so animation state has to be keyed on
/// something stable: `block_id` when the card has one, plus its lane so a card
/// that changed lane flashes once.
#[derive(Default, Clone)]
pub struct Animated {
    /// Frames left in a one-shot highlight, keyed by `key@state`.
    flashes: HashMap<String, u8>,
    /// A snapshot of the previous frame's keys, to seed `seen` and `flashes`.
    prev_key: HashMap<String, String>,
    /// Whether any frame has been drawn yet (the first frame never flashes).
    saw_any: bool,
    /// Spinner phase, so a paused board holds it and a test can pin it.
    spin: usize,
}

fn card_key(card: &Card) -> String {
    if !card.block_id.is_empty() {
        card.block_id.clone()
    } else {
        format!("{}:{}:{}", card.host, card.session, card.app)
    }
}

impl Animated {
    /// Fold this frame's cards in: brand-new cards start an enter flash, cards
    /// that moved lane start a lane flash, and the spinner phase advances.
    pub fn observe(&mut self, cards: &[Card]) {
        let mut next_key = HashMap::new();
        for c in cards {
            let id = card_key(c);
            let state = format!("{}|{}", c.lane, c.state.as_deref().unwrap_or(""));
            let flash_key = format!("{id}@{state}");
            match self.prev_key.get(&id) {
                None => {
                    if self.saw_any {
                        self.flashes.insert(flash_key.clone(), ENTER_FLASH);
                    }
                }
                Some(prev) if prev != &state => {
                    self.flashes.insert(flash_key.clone(), CHANGE_FLASH);
                }
                Some(_) => {}
            }
            next_key.insert(id.clone(), state);
        }
        self.prev_key = next_key;
        self.saw_any = true;

        // Step the active flashes; anything at zero is dropped.
        self.flashes.retain(|_, n| {
            *n = n.saturating_sub(1);
            *n > 0
        });
    }

    fn flash_for(&self, card: &Card) -> u8 {
        let state = format!("{}|{}", card.lane, card.state.as_deref().unwrap_or(""));
        self.flashes
            .get(&format!("{}@{}", card_key(card), state))
            .copied()
            .unwrap_or(0)
    }

    /// The spinner advances once per frame; 110ms frames keep it smooth. The
    /// phase lives in `Animated` so rendering stays a pure function of its
    /// inputs (no global counter), and a paused board simply holds the phase.
    pub fn spinner(&self) -> &'static str {
        SPINNER[self.spin % SPINNER.len()]
    }

    /// Advance the spinner phase, unless the board is paused.
    pub fn advance_spinner(&mut self, paused: bool) {
        if !paused {
            self.spin = self.spin.wrapping_add(1);
        }
    }
}

/// One styled card row: a title row and its wrapped status / bar / meta rows.
fn card_rows(
    card: &Card,
    color: &str,
    cw: usize,
    now: u64,
    an: &Animated,
    spinner: &str,
    selected_key: &str,
) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let selected = selected_key == card_key(card);

    // A one-shot highlight on enter / lane change. `[7m` reverse video is
    // the terminal's version of the web card's lane flash and needs no new
    // colour. The keyboard cursor reuses the same reverse video so a focused
    // card is marked without inventing a colour; a `▸` marker tells the two
    // apart at a glance.
    let flash = an.flash_for(card) > 0;
    let marker = if selected { "▸" } else { "▍" };

    // 1. Title row: the agent name leads (the web card's avatar), the title
    // follows, and the age rides at the right edge. Everything wraps: the pane
    // is a quarter of a web card, so the age drops to its own line rather than
    // pushing the title out.
    let age_text = ago_at(card.updated_at.as_deref(), now);
    let age_w = text_w(&age_text);
    let app = card.app.as_str();
    let app_w = text_w(app);
    let reserve = if age_w > 0 { age_w + 1 } else { 0 };
    let head_w = 2 + app_w + 2;
    let title_room = cw.saturating_sub(head_w + reserve);

    if title_room >= 8 {
        let title_lines = wrap_cells(&card_title(card), title_room, cw.saturating_sub(head_w));
        let first = title_lines.first().cloned().unwrap_or_default();
        rows.push(justify(
            format!("{color}{marker}{RESET} {C_META}{app}{RESET}  {BOLD}{first}{RESET}"),
            2 + app_w + 2 + text_w(&first),
            &format!("{C_FAINT}{age_text}{RESET}"),
            age_w,
            cw,
        ));
        for extra in title_lines.iter().skip(1) {
            rows.push(format!("{}{BOLD}{extra}{RESET}", " ".repeat(head_w)));
        }
    } else {
        // Too narrow for a title beside the name: name + age first, then the
        // title on its own lines, indented under the name. The name itself
        // wraps rather than reaching past the pane border.
        let mut first = true;
        for line in wrap_cells(app, cw.saturating_sub(2), cw.saturating_sub(2)) {
            let lead = if first {
                format!("{color}{marker}{RESET} ")
            } else {
                "  ".to_string()
            };
            let lw = 2 + text_w(&line);
            if first {
                rows.push(justify(
                    format!("{lead}{C_META}{line}{RESET}"),
                    lw,
                    &format!("{C_FAINT}{age_text}{RESET}"),
                    age_w,
                    cw,
                ));
            } else {
                rows.push(format!("{lead}{C_META}{line}{RESET}"));
            }
            first = false;
        }
        for line in wrap_cells(&card_title(card), cw, cw) {
            rows.push(format!("  {BOLD}{line}{RESET}"));
        }
    }

    // 2. Status line, the same words and glyphs as the web card foot. The
    // glyph is a live spinner for working cards, mirroring the web spinner.
    let (word, detail) = status_parts(card);
    let glyph = match card.lane.as_str() {
        "working" => spinner,
        other => status_glyph_of(other),
    };
    for line in wrap_status(glyph, &word, &detail, cw.saturating_sub(2)) {
        rows.push(pad_end(
            format!("  {color}{line}{RESET}"),
            2 + visible_w(&line),
            cw,
        ));
    }

    // 3. The progress bar, only when the agent reports a real percentage.
    if let Some(p) = card.progress {
        let p = p.clamp(0, 100) as usize;
        let bar_w = cw.saturating_sub(2);
        let filled = bar_w * p / 100;
        rows.push(format!(
            "  {color}{}{RESET}{C_RULE}{}{RESET}",
            "█".repeat(filled),
            "░".repeat(bar_w - filled)
        ));
    }

    // 4. Where (cwd), wrapped rather than clipped.
    let cwd = card
        .cwd
        .as_deref()
        .map(short_path)
        .unwrap_or_else(|| "（无工作目录）".into());
    for line in wrap_cells(&cwd, cw.saturating_sub(2), cw.saturating_sub(2)) {
        rows.push(pad_end(
            format!("{C_META}  {line}{RESET}"),
            2 + text_w(&line),
            cw,
        ));
    }

    // 5. Who (session · host), matching the web meta row order.
    let who = match (card.session.is_empty(), card.host_display.is_empty()) {
        (false, false) => format!("{} · {}", card.session, card.host_display),
        (false, true) => card.session.clone(),
        (true, false) => card.host_display.clone(),
        (true, true) => String::new(),
    };
    if !who.is_empty() {
        for line in wrap_cells(&who, cw.saturating_sub(2), cw.saturating_sub(2)) {
            rows.push(pad_end(
                format!("{C_FAINT}  {line}{RESET}"),
                2 + text_w(&line),
                cw,
            ));
        }
    }

    // The cursor inverts the whole card, so the keyboard's position is a lit
    // card rather than a lit glyph. A one-shot flash keeps to the title row,
    // which is enough to catch the eye without strobing the pane.
    if selected {
        rows = rows.into_iter().map(reverse_row).collect();
    } else if flash {
        if let Some(first) = rows.first_mut() {
            *first = reverse_row(std::mem::take(first));
        }
    }

    rows
}

/// Narrow-terminal fallback: lanes stacked top to bottom with the same fields
/// as the columnar board, wrapped instead of clipped.
fn stacked_body(
    by_lane: &HashMap<&str, Vec<&Card>>,
    width: usize,
    rows: usize,
    now: u64,
    an: &Animated,
    spinner: &str,
    selected_key: &str,
) -> Vec<String> {
    // Narrow terminals shrink every indent so nothing spills past `width`;
    // the stacked layout is the last resort and must survive a 10-column pane.
    let indent = if width >= 16 { 6 } else { 2 };
    let ind = " ".repeat(indent);
    let lane_indent = if width >= 16 { 4 } else { 0 };
    let inner = width.saturating_sub(indent).max(1);

    let mut out: Vec<String> = Vec::new();
    for (id, name, color) in LANES {
        if out.len() >= rows {
            break;
        }
        let cards = by_lane.get(id).cloned().unwrap_or_default();
        // "  ● " is four cells before the label starts; below six columns
        // there is no room for it, so the label starts at column 0.
        let bullet = width >= 6;
        let gutter = if bullet { 4 } else { 0 };
        let head = format!("{name} {}", cards.len());
        let head_room = width.saturating_sub(lane_indent + gutter).max(1);
        for (n, line) in wrap_cells(&head, head_room, head_room).iter().enumerate() {
            if n == 0 {
                out.push(if bullet {
                    format!("{}  {color}● {line}{RESET}", " ".repeat(lane_indent))
                } else {
                    format!("{color}{line}{RESET}")
                });
            } else {
                out.push(format!(
                    "{}{color}{line}{RESET}",
                    " ".repeat(lane_indent + gutter)
                ));
            }
        }
        if cards.is_empty() {
            if out.len() < rows {
                out.push(format!("{C_FAINT}{ind}空{RESET}"));
            }
            continue;
        }

        for (i, card) in cards.iter().enumerate() {
            let key = card_key(card);
            let flash = an.flash_for(card) > 0;
            // The keyboard cursor is the `▸` marker plus a reverse-video pass
            // over the card's whole block at the end, so it reads as selected
            // rather than as one more glyph.
            let selected = selected_key == key;
            let marker = if selected { "▸" } else { "▍" };

            let age = ago_at(card.updated_at.as_deref(), now);
            let age_w = text_w(&age);
            let app = card.app.as_str();
            let app_w = text_w(app);
            let head_w = 2 + app_w + 2;
            let reserve = if age_w > 0 { age_w + 1 } else { 0 };

            let mut block: Vec<String> = Vec::new();
            if inner >= head_w + reserve + 8 {
                let title_lines = wrap_cells(
                    &card_title(card),
                    inner.saturating_sub(head_w + reserve),
                    inner.saturating_sub(head_w),
                );
                let first = title_lines.first().cloned().unwrap_or_default();
                block.push(justify(
                    format!(
                        "{ind}{color}{marker}{RESET} {C_META}{app}{RESET}  {BOLD}{first}{RESET}"
                    ),
                    indent + head_w + text_w(&first),
                    &format!("{C_FAINT}{age}{RESET}"),
                    age_w,
                    width,
                ));
                for extra in title_lines.iter().skip(1) {
                    block.push(format!(
                        "{}{BOLD}{extra}{RESET}",
                        " ".repeat(indent + head_w)
                    ));
                }
            } else {
                // Not enough room for a title beside the name: name + age
                // first, then the title on its own lines under it.
                let mut first = true;
                for line in wrap_cells(app, inner.saturating_sub(2), inner.saturating_sub(2)) {
                    let lead = if first {
                        format!("{ind}{color}{marker}{RESET} ")
                    } else {
                        " ".repeat(indent + 2)
                    };
                    let lw = indent + 2 + text_w(&line);
                    if first {
                        block.push(justify(
                            format!("{lead}{C_META}{line}{RESET}"),
                            lw,
                            &format!("{C_FAINT}{age}{RESET}"),
                            age_w,
                            width,
                        ));
                    } else {
                        block.push(format!("{lead}{C_META}{line}{RESET}"));
                    }
                    first = false;
                }
                let title_room = inner.saturating_sub(2).max(1);
                for line in wrap_cells(&card_title(card), title_room, title_room) {
                    block.push(format!("{ind}  {BOLD}{line}{RESET}"));
                }
            }

            let (word, detail) = status_parts(card);
            let glyph = match card.lane.as_str() {
                "working" => spinner,
                other => status_glyph_of(other),
            };
            for line in wrap_status(glyph, &word, &detail, inner) {
                block.push(pad_end(
                    format!("{ind}{color}{line}{RESET}"),
                    indent + visible_w(&line),
                    width,
                ));
            }

            if let Some(p) = card.progress {
                let p = p.clamp(0, 100) as usize;
                let bar_w = inner;
                let filled = bar_w * p / 100;
                block.push(format!(
                    "{ind}{color}{}{RESET}{C_RULE}{}{RESET}",
                    "█".repeat(filled),
                    "░".repeat(bar_w - filled)
                ));
            }

            let cwd = card
                .cwd
                .as_deref()
                .map(short_path)
                .unwrap_or_else(|| "（无工作目录）".into());
            for line in wrap_cells(&cwd, inner, inner) {
                block.push(pad_end(
                    format!("{C_META}{ind}{line}{RESET}"),
                    indent + text_w(&line),
                    width,
                ));
            }
            let who = match (card.session.is_empty(), card.host_display.is_empty()) {
                (false, false) => format!("{} · {}", card.session, card.host_display),
                (false, true) => card.session.clone(),
                (true, false) => card.host_display.clone(),
                (true, true) => String::new(),
            };
            if !who.is_empty() {
                for line in wrap_cells(&who, inner, inner) {
                    block.push(pad_end(
                        format!("{C_FAINT}{ind}{line}{RESET}"),
                        indent + text_w(&line),
                        width,
                    ));
                }
            }

            if selected {
                block = block.into_iter().map(reverse_row).collect();
            } else if flash {
                if let Some(first) = block.first_mut() {
                    *first = reverse_row(std::mem::take(first));
                }
            }

            if out.len() + block.len() > rows {
                if out.len() < rows {
                    let more = format!("… 还有 {} 张（终端放不下，见全屏看板）", cards.len() - i);
                    for line in wrap_cells(
                        &more,
                        width.saturating_sub(2).max(1),
                        width.saturating_sub(2).max(1),
                    ) {
                        if out.len() < rows {
                            out.push(format!("{C_FAINT}  {line}{RESET}"));
                        }
                    }
                }
                out.truncate(rows);
                return out;
            }
            out.extend(block);
        }
        if out.len() < rows {
            out.push(String::new());
        }
    }
    out
}

fn visible_w(styled: &str) -> usize {
    let mut w = 0usize;
    let mut chars = styled.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        w += char_w(c);
    }
    w
}

/// Wrap one already-padded row in reverse video so the *whole* row is the
/// cursor, not just its first glyph.
///
/// A `▸` reverse-video'd on its own reads as one more icon in a pane column; a
/// row that inverts reads as "the keyboard is here". It costs no new colour —
/// `\x1b[7m` inverts whatever the row already is — and it is the terminal twin
/// of the web card's hover/press state, so the two surfaces behave alike.
fn reverse_row(row: String) -> String {
    if row.is_empty() {
        return row;
    }
    // A row carries its own colours, and each of them ends in `\x1b[0m`, which
    // clears reverse video too. Re-issuing `\x1b[7m` after every reset keeps the
    // whole line inverted instead of only the cells before the first reset.
    let mut out = String::from(REV);
    for (i, part) in row.split("\x1b[0m").enumerate() {
        if i > 0 {
            out.push_str(RESET);
            out.push_str(REV);
        }
        out.push_str(part);
    }
    out.push_str(RESET);
    out
}

/// The status glyph per lane, matching the web board.
fn status_glyph_of(lane: &str) -> &'static str {
    match lane {
        "working" => "●",
        "needs" => "?",
        "failed" => "!",
        "done" => "✓",
        _ => "·",
    }
}

// ── time ──────────────────────────────────────────────────────────────────

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse the ISO-8601 timestamps Rex reports (`2026-12-18T11:36:09.29+08:00`,
/// `...Z`) to epoch milliseconds. Kept in-house to avoid a date dependency.
fn parse_iso_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let tpos = s.find(['T', 't', ' '])?;
    let (date, rest) = s.split_at(tpos);
    let rest = &rest[1..];

    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;

    let mut offset: i64 = 0;
    let mut time_part = rest;
    if let Some(i) = rest.find(['Z', 'z']) {
        time_part = &rest[..i];
    } else if let Some(i) = rest.find(['+', '-']) {
        let (t, off) = rest.split_at(i);
        time_part = t;
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let off = &off[1..];
        let (hh, mm) = match off.split_once(':') {
            Some((a, b)) => (a, b),
            None => (&off[..off.len().min(2)], &off[off.len().min(2)..]),
        };
        offset = sign * (hh.parse::<i64>().ok()? * 3600 + mm.parse::<i64>().ok()? * 60);
    }

    let mut tp = time_part.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let mi: i64 = tp.next()?.parse().ok()?;
    let sec_part = tp.next().unwrap_or("0");
    let (whole, frac) = match sec_part.split_once('.') {
        Some((a, b)) => (a, b),
        None => (sec_part, ""),
    };
    let secs: i64 = whole.parse().ok()?;
    let mut millis: i64 = 0;
    for (i, c) in frac.chars().take(3).enumerate() {
        let d = c.to_digit(10)? as i64;
        millis += d * 10i64.pow(2 - i as u32);
    }

    let days = days_from_civil(y, mo, d);
    let epoch = days * 86_400 + h * 3600 + mi * 60 + secs - offset;
    if epoch < 0 {
        None
    } else {
        Some(epoch as u64 * 1000 + millis as u64)
    }
}

/// The age of a report, worded exactly like the web board's `relTime`.
fn ago_at(iso: Option<&str>, now: u64) -> String {
    let Some(ms) = iso.and_then(parse_iso_ms) else {
        return String::new();
    };
    let secs = now.saturating_sub(ms) / 1000;
    if secs < 5 {
        "刚刚".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else {
        let mins = (secs + 30) / 60;
        if mins < 60 {
            format!("{mins}m ago")
        } else {
            let hrs = (mins + 30) / 60;
            if hrs < 24 {
                format!("{hrs}h ago")
            } else {
                let t = (ms / 1000) as i64;
                let local = t + local_offset_secs(t);
                let rem = local.rem_euclid(86_400);
                format!("{:02}:{:02}", rem / 3600, (rem % 3600) / 60)
            }
        }
    }
}

/// Local timezone offset in seconds, read once (the panel is short-lived and
/// spawning `date` per card would be wasteful).
fn local_offset_secs(_epoch: i64) -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::process::Command::new("date")
            .arg("+%z")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| {
                let s = s.trim().to_string();
                if s.len() < 5 {
                    return None;
                }
                let sign = if s.starts_with('-') { -1 } else { 1 };
                let hh: i64 = s[1..3].parse().ok()?;
                let mm: i64 = s[3..5].parse().ok()?;
                Some(sign * (hh * 3600 + mm * 60))
            })
            .unwrap_or(0)
    })
}

/// Human label for the scan interval, same wording as the web `refreshLabel`.
fn refresh_label(ms: u64) -> String {
    if ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

// ── row helpers ───────────────────────────────────────────────────────────

/// Pad a styled string (whose visible width is `vis`) out to `width`.
fn pad_end(styled: String, vis: usize, width: usize) -> String {
    if vis >= width {
        return styled;
    }
    format!("{styled}{}", " ".repeat(width - vis))
}

/// One full row of `width` cells: a left block, then a right-aligned block,
/// or just the left block when both do not fit.
fn justify(left: String, left_w: usize, right: &str, right_w: usize, width: usize) -> String {
    if left_w + right_w < width {
        format!("{left}{}{right}", " ".repeat(width - left_w - right_w))
    } else {
        pad_end(left, left_w, width)
    }
}

// ── renderer ──────────────────────────────────────────────────────────────

/// Draw the whole board for a terminal of `width` × `height` cells. The result
/// is plain lines joined with `\n`; each line fits within `width`. Nothing is
/// truncated to make a line fit: long titles, statuses and paths wrap, and the
/// chrome (title, footer) takes as many lines as it needs, never clipped.
pub fn render(state: &BoardState, width: usize, height: usize) -> String {
    render_frame(state, width, height, &mut Animated::default())
}

/// The cards in board order: lane by lane, newest first inside a lane. The
/// keyboard cursor walks this list, so what the eye reads top-left to
/// bottom-right is exactly the order the arrow keys follow.
pub fn board_keys(state: &BoardState) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for (id, ..) in LANES {
        let mut list: Vec<&Card> = state.cards.iter().filter(|c| c.lane == id).collect();
        list.sort_by(|a, b| {
            b.updated_at
                .as_deref()
                .unwrap_or("")
                .cmp(a.updated_at.as_deref().unwrap_or(""))
        });
        keys.extend(list.into_iter().map(card_key));
    }
    keys
}

/// Where the cursor lands after a move by `step` (signed): clamped to the
/// current list, and pulled back onto a real card when the selected one is
/// gone. `None` means nothing is selected yet.
pub fn move_selection(state: &BoardState, cur: Option<&str>, step: isize) -> Option<String> {
    let keys = board_keys(state);
    if keys.is_empty() {
        return None;
    }
    let last = keys.len() as isize - 1;
    let next = match cur {
        None => {
            if step >= 0 {
                0
            } else {
                last
            }
        }
        Some(c) => {
            let at = keys.iter().position(|k| k == c);
            let base = match at {
                Some(i) => i as isize + step,
                None => 0,
            };
            base.clamp(0, last)
        }
    };
    keys.get(next as usize).cloned()
}

/// The card the panel's Enter key would focus, if any.
pub fn selected_card(state: &BoardState) -> Option<&Card> {
    let key = state.selected.as_deref()?;
    state.cards.iter().find(|c| card_key(c) == key)
}

/// Like [`render`], but keeps animation state across frames so newly seen cards
/// flash once, cards that change lane flash once, and the spinner ticks.
pub fn render_frame(state: &BoardState, width: usize, height: usize, an: &mut Animated) -> String {
    // No minimum here: a narrow pane must still draw within its columns. The
    // layout itself degrades (a pane per lane -> stacked -> a bare list), but
    // every width the terminal actually has is honoured.
    let width = width.max(1);
    let height = height.max(1);
    let now = now_ms();
    let sel = state.selected.as_deref().unwrap_or("");
    an.observe(&state.cards);
    an.advance_spinner(state.paused);
    let spinner = an.spinner();

    // ── chrome: title and footer wrap to as many lines as they need ───────
    let title = title_lines(state, width, now);
    let footer = footer_lines(state, width, now);
    let mut out: Vec<String> = title;

    // ── host errors and banner ────────────────────────────────────────────
    let mut strips: Vec<String> = Vec::new();
    for h in state.hosts.iter().filter(|h| !h.ok) {
        let err = h
            .error
            .as_deref()
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        let text = format!("  ⚠ {} 采集失败：{}", h.display, err);
        for line in wrap_cells(&text, width, width) {
            strips.push(format!("{C_FAILED}{line}{RESET}"));
        }
    }
    if state.cards.is_empty() && state.generated_at > 0 {
        let msg = if state.hosts.iter().any(|h| !h.ok) {
            "  还没有采集到 agent；有 host 采集失败，见上。"
        } else {
            "  还没有检测到正在运行的 agent（rex-cli 会话里没有 OSC 7501 报告，也没有匹配的 agent 进程）。"
        };
        for line in wrap_cells(msg, width, width) {
            strips.push(format!("{C_META}{line}{RESET}"));
        }
    }
    for s in strips {
        out.push(s);
    }

    // Reserve the chrome and the gap above the footer for the board.
    let chrome = out.len() + footer.len() + 1;
    let body_rows = height.saturating_sub(chrome).max(3);

    if state.generated_at == 0 {
        out.push(String::new());
        out.push(format!("{C_META}  连接 rex-board…{RESET}"));
    } else {
        let mut by_lane: HashMap<&str, Vec<&Card>> = Default::default();
        for c in &state.cards {
            by_lane.entry(c.lane.as_str()).or_default().push(c);
        }
        for (id, ..) in LANES {
            if let Some(list) = by_lane.get_mut(id) {
                list.sort_by(|a, b| {
                    b.updated_at
                        .as_deref()
                        .unwrap_or("")
                        .cmp(a.updated_at.as_deref().unwrap_or(""))
                });
            }
        }

        // Either all five lanes fit side by side, or the board stacks them.
        // Dropping a lane to make room would hide cards, and the whole point
        // is that nothing is ever cut off.
        const MIN_PANE: usize = 22;
        const MIN_INNER: usize = 16;
        let gap = 1usize;
        let panes = LANES.len();
        let fit = (width + gap) / (MIN_PANE + gap);

        if fit >= panes && body_rows >= 6 {
            let lane_w = (width - gap * (panes - 1)) / panes;
            // Distribute the remainder so the right edge lands on `width`.
            let mut widths = vec![lane_w; panes];
            let mut left = width - (lane_w * panes + gap * (panes - 1));
            let mut i = 0;
            while left > 0 && i < panes {
                widths[i] += 1;
                left -= 1;
                i += 1;
            }
            let mut columns: Vec<Vec<String>> = Vec::new();
            for (idx, (id, name, color)) in LANES.iter().enumerate().take(panes) {
                let cards = by_lane.get(id).cloned().unwrap_or_default();
                let col_w = widths[idx];
                let cw = col_w
                    .saturating_sub(4)
                    .max(MIN_INNER.min(col_w.saturating_sub(2)));
                columns.push(lane_column(
                    id, name, color, &cards, cw, col_w, body_rows, now, an, spinner, sel,
                ));
            }
            for row in 0..body_rows {
                let mut line = String::new();
                for (i, col) in columns.iter().enumerate() {
                    if i > 0 {
                        line.push_str(&" ".repeat(gap));
                    }
                    line.push_str(&col[row]);
                }
                out.push(line);
            }
        } else {
            // Narrow terminal: one lane per block, compact card lines.
            for r in stacked_body(&by_lane, width, body_rows, now, an, spinner, sel) {
                out.push(r);
            }
        }
    }

    // ── footer ────────────────────────────────────────────────────────────
    // One blank row separates the board from the footer; the last line is the
    // last footer line, so the frame is always exactly `height` rows.
    let blank = if out.len() + footer.len() < height {
        1
    } else {
        0
    };
    while out.len() + footer.len() + blank < height {
        out.push(String::new());
    }
    out.extend(footer);
    while out.len() < height {
        out.push(String::new());
    }
    out.truncate(height);
    out.into_iter()
        // Clear *before* writing, never after: a line that exactly fills the
        // terminal leaves the cursor pending-wrap on its last cell, so an
        // erase-to-end-of-line issued afterwards eats that last cell — which
        // is how the right pane border used to go missing. `\r\n` starts every
        // row at column 0 whatever the wrap state, and the frame ends without
        // an erase-to-end-of-display for the same reason.
        .map(|l| format!("\x1b[K{}{RESET}", fit_cells(l.trim_end_matches(' '), width)))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// Last-resort width guard: drop whole characters past `width` cells, keeping
/// escape sequences intact. Layout already wraps, so this only ever fires for
/// a terminal too narrow to hold even one wide (CJK) character.
fn fit_cells(line: &str, width: usize) -> String {
    if text_w(&plain_ansi(line)) <= width {
        return line.to_string();
    }
    let mut out = String::new();
    let mut w = 0usize;
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            out.push(c);
            if it.peek() == Some(&'[') {
                out.push(it.next().unwrap());
                for n in it.by_ref() {
                    out.push(n);
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        let cw = char_w(c);
        if w + cw > width {
            break;
        }
        w += cw;
        out.push(c);
    }
    out
}

/// A styled line without its escape sequences, for width checks.
fn plain_ansi(line: &str) -> String {
    let mut out = String::new();
    let mut it = line.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                for n in it.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Age of an epoch-millisecond stamp, for the chrome lines.
fn age_label(at: u64, now: u64) -> String {
    if at == 0 {
        return "—".to_string();
    }
    let secs = now.saturating_sub(at) / 1000;
    if secs < 5 {
        "刚刚".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else {
        format!("{}m ago", secs / 60)
    }
}

/// The title block: brand, then per-host card counts, then the right-hand
/// summary. Wraps onto extra lines when the terminal is narrow instead of
/// cutting the summary off.
fn title_lines(state: &BoardState, width: usize, now: u64) -> Vec<String> {
    let brand = "Agent Board";
    let brand_plain = format!("▍ {brand}");
    let brand_styled = format!("  {C_FAINT}▍{RESET} {BOLD}{brand}{RESET}");
    let brand_w = 2 + text_w(&brand_plain);

    let mut host_bits: Vec<String> = Vec::new();
    for h in &state.hosts {
        if h.ok {
            host_bits.push(format!("{} {}", h.display, h.cards));
        } else {
            host_bits.push(format!("{} 采集失败", h.display));
        }
    }
    let hosts = host_bits.join(" · ");

    let live = if state.paused {
        "已暂停"
    } else if state.generated_at > 0 {
        "实时"
    } else {
        "连接中"
    };
    let right = format!(
        "{} 张卡片 · 每 {} 扫描 · {} · 更新于 {}",
        state.cards.len(),
        refresh_label(state.refresh_ms),
        live,
        age_label(state.generated_at, now)
    );
    let right_w = text_w(&right);
    let hosts_w = text_w(&hosts);

    // Roomy terminal: brand + hosts on the left, summary on the right.
    if brand_w + 2 + hosts_w + 2 + right_w <= width {
        let left = if hosts.is_empty() {
            brand_styled
        } else {
            format!("{brand_styled}  {C_META}{hosts}{RESET}")
        };
        let left_w = if hosts.is_empty() {
            brand_w
        } else {
            brand_w + 2 + hosts_w
        };
        return vec![justify(
            left,
            left_w,
            &format!("{C_META}{right}{RESET}"),
            right_w,
            width,
        )];
    }

    // Narrow: brand, hosts and summary wrap onto their own lines. The indent
    // shrinks with the terminal so even a 10-column pane keeps every cell
    // inside its border instead of spilling past it.
    let indent = if width >= 16 {
        4
    } else if width >= 4 {
        2
    } else {
        0
    };
    let pad = " ".repeat(indent);
    let mut out: Vec<String> = if brand_w <= width {
        vec![brand_styled]
    } else {
        wrap_cells(&brand_plain, width, width)
            .into_iter()
            .map(|l| format!("{C_FAINT}{l}{RESET}"))
            .collect()
    };
    let room = width.saturating_sub(indent).max(1);
    if !hosts.is_empty() {
        for line in wrap_cells(&hosts, room, room) {
            out.push(format!("{C_META}{pad}{line}{RESET}"));
        }
    }
    for line in wrap_cells(&right, room, room) {
        out.push(format!("{C_FAINT}{pad}{line}{RESET}"));
    }
    out
}

/// The footer: one wrapped paragraph, never clipped.
fn footer_lines(state: &BoardState, width: usize, now: u64) -> Vec<String> {
    let ok = state.hosts.iter().filter(|h| h.ok).count();
    let total = state.hosts.len();
    let age = age_label(state.generated_at, now);
    // The keys are the part of the footer a person actually acts on, so they
    // lead and the data-source prose follows — the web board puts the source
    // line last too, and the two surfaces read the same way round.
    let keys = "↑↓ 选卡片 · Enter 聚焦 · q 退出 · r 刷新 · f 过滤 host · 空格 暂停";
    let text = format!(
        "{keys}{} · {}/{} hosts · 每 {} 兜底扫描 · 更新于 {} · 数据来自 OSC 7501 program_status + process.argv0 · rex events --all --json 推送",
        if state.paused { " · 已暂停" } else { "" },
        ok,
        total,
        refresh_label(state.refresh_ms),
        age,
    );
    // A 2-cell gutter, dropped when the terminal is narrower than that: at
    // 3 columns even one wide character would not fit after the indent.
    let indent = if width >= 4 { 2 } else { 0 };
    let pad = " ".repeat(indent);
    let room = width.saturating_sub(indent).max(1);
    let mut out: Vec<String> = Vec::new();
    // The outcome of the last focus attempt rides above the hints, so a
    // failure is visible instead of silent, and it is painted in the failed
    // colour when it failed — the same distinction the web toast makes.
    // The row is reserved whether or not a notice is showing: a status line
    // that only exists while a message is up would push the whole board up and
    // down by a row every time someone pressed Enter.
    let note = state
        .notice
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let note_color = if state.notice_bad { C_FAILED } else { C_META };
    match note {
        Some(n) => {
            for line in wrap_cells(n, room, room) {
                out.push(format!("{note_color}{pad}{line}{RESET}"));
            }
        }
        None => out.push(String::new()),
    }
    for l in wrap_cells(&text, room, room) {
        out.push(format!("{C_FAINT}{pad}{l}{RESET}"));
    }
    out
}

/// One lane pane, drawn as a full-height column of `col_w` cells with hairline
/// rounded corners — the terminal twin of the web pane.
#[allow(clippy::too_many_arguments)]
fn lane_column(
    _id: &str,
    name: &str,
    color: &str,
    cards: &[&Card],
    cw: usize,
    col_w: usize,
    body_rows: usize,
    now: u64,
    an: &Animated,
    spinner: &str,
    selected_key: &str,
) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let border = |s: &str| format!("{C_RULE}{s}{RESET}");

    rows.push(border(&format!("╭{}╮", "─".repeat(col_w - 2))));

    // Lane head: coloured dot + name on the left, count on the right.
    let left_plain = format!("● {name}");
    let head = justify(
        format!("{color}{left_plain}{RESET}"),
        text_w(&left_plain),
        &format!("{C_META}{}{RESET}", cards.len()),
        text_w(&cards.len().to_string()),
        cw,
    );
    rows.push(format!("{} {head} {}", border("│"), border("│")));
    rows.push(border(&format!("├{}┤", "─".repeat(col_w - 2))));

    let content_rows = body_rows.saturating_sub(4);
    let mut content: Vec<String> = Vec::new();

    if cards.is_empty() {
        content.push(format!("{C_FAINT}空{RESET}"));
    } else {
        // Every card is laid out once, so the window below can be chosen on
        // card boundaries instead of cutting a card in half.
        let blocks: Vec<Vec<String>> = cards
            .iter()
            .map(|c| card_rows(c, color, cw, now, an, spinner, selected_key))
            .collect();
        let total = blocks.len();
        let sep = 1usize;
        let full: usize = blocks.iter().map(|b| b.len()).sum::<usize>() + total.saturating_sub(1);

        let note = |hidden: usize| format!("… 另外 {hidden} 张（终端放不下，见全屏看板）");
        let (start, end, hidden);
        if full <= content_rows {
            start = 0;
            end = total;
            hidden = 0;
        } else {
            // One row (or more, in a very narrow pane) for the overflow note.
            // Its width is known up front, so the note can never push a card
            // off the bottom of the pane.
            let note_rows = wrap_cells(&note(total), cw, cw).len().max(1);
            let cap = content_rows.saturating_sub(note_rows);
            // Walk the window from the first card, then — if the keyboard
            // cursor is on a card this pane cannot show — slide the window so
            // it does. The cursor must never focus something off screen.
            let mut s0 = 0usize;
            if let Some(si) = cards.iter().position(|c| card_key(c) == selected_key) {
                s0 = si;
            }
            let mut used = 0usize;
            let mut e0 = s0;
            while e0 < total {
                let add = blocks[e0].len() + if e0 > s0 { sep } else { 0 };
                if used + add > cap && e0 > s0 {
                    break;
                }
                used += add;
                e0 += 1;
            }
            // Grow upwards so the rows above the cursor are used too.
            while s0 > 0 {
                let add = blocks[s0 - 1].len() + sep;
                if used + add > cap {
                    break;
                }
                used += add;
                s0 -= 1;
            }
            start = s0;
            end = e0;
            hidden = total - (end - start);
        }

        for (i, block) in blocks.iter().enumerate().take(end).skip(start) {
            content.extend(block.iter().cloned());
            if i + 1 < end {
                content.push(String::new());
            }
        }
        if hidden > 0 {
            let note_lines = wrap_cells(&note(hidden), cw, cw);
            // Bottom-align the note under the cards that are shown.
            while content.len() + note_lines.len() < content_rows {
                content.push(String::new());
            }
            for line in note_lines {
                content.push(format!("{C_FAINT}{line}{RESET}"));
            }
        }
    }
    while content.len() < content_rows {
        content.push(String::new());
    }
    content.truncate(content_rows);

    for row in content {
        let vis = visible_w(&row);
        let padded = pad_end(row, vis, cw);
        rows.push(format!("{} {padded} {}", border("│"), border("│")));
    }

    rows.push(border(&format!("╰{}╯", "─".repeat(col_w - 2))));
    rows
}

/// Ask the terminal how big it is. Falls back to $COLUMNS/$LINES, then 100×30.
pub fn term_size() -> (usize, usize) {
    #[repr(C)]
    struct WinSize {
        ws_row: u16,
        ws_col: u16,
        ws_xpixel: u16,
        ws_ypixel: u16,
    }
    #[cfg(target_os = "macos")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x4008_7468;
    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: std::ffi::c_ulong = 0x5413;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    const TIOCGWINSZ: std::ffi::c_ulong = 0;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        extern "C" {
            fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        }
        let mut ws = WinSize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // stdout is the terminal we draw on.
        let rc = unsafe { ioctl(1, TIOCGWINSZ, &mut ws as *mut WinSize) };
        if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            return (ws.ws_col as usize, ws.ws_row as usize);
        }
    }
    let _ = TIOCGWINSZ;

    let env = |k: &str| -> Option<usize> {
        std::env::var(k)
            .ok()?
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
    };
    (env("COLUMNS").unwrap_or(100), env("LINES").unwrap_or(30))
}
/// Raw mode for the panel's keys: no echo and no line buffering, so a single
/// `q` / `f` / `r` / space is seen the moment it is pressed. Signals (Ctrl-C
/// included) are left alone, so the usual way out still works. Restored on
/// drop, even if the panel panics.
pub struct EnterKeys {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    saved: Option<(Termios, i32)>,
}

/// The parts of `struct termios` we touch. The layout differs between macOS
/// and Linux, so it is spelled out per target instead of guessing offsets.
#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    c_iflag: u64,
    c_oflag: u64,
    c_cflag: u64,
    c_lflag: u64,
    c_cc: [u8; 20],
    c_ispeed: u64,
    c_ospeed: u64,
}

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    c_iflag: u32,
    c_oflag: u32,
    c_cflag: u32,
    c_lflag: u32,
    c_line: u8,
    c_cc: [u8; 32],
    c_ispeed: u32,
    c_ospeed: u32,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod tty {
    use super::Termios;

    extern "C" {
        pub fn tcgetattr(fd: i32, termios: *mut Termios) -> i32;
        pub fn tcsetattr(fd: i32, action: i32, termios: *const Termios) -> i32;
    }

    #[cfg(target_os = "macos")]
    pub const ICANON: u64 = 0x0000_0100;
    #[cfg(target_os = "macos")]
    pub const ECHO: u64 = 0x0000_0008;
    #[cfg(target_os = "linux")]
    pub const ICANON: u32 = 0x0000_0002;
    #[cfg(target_os = "linux")]
    pub const ECHO: u32 = 0x0000_0008;
}

/// Type of the `c_lflag` field: `u64` on macOS, `u32` on Linux.
#[cfg(any(target_os = "macos", target_os = "linux"))]
type LFlag = <Termios as LFlagField>::Field;

#[cfg(any(target_os = "macos", target_os = "linux"))]
trait LFlagField {
    type Field;
}
#[cfg(target_os = "macos")]
impl LFlagField for Termios {
    type Field = u64;
}
#[cfg(target_os = "linux")]
impl LFlagField for Termios {
    type Field = u32;
}

impl EnterKeys {
    /// The type of `c_lflag` and its ICANON/ECHO bits: `u64` on macOS and
    /// `u32` on Linux. Choosing it here keeps the callers free of cfg noise.
    /// `raw` takes the bits as `u64` so both platforms pass the same values.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub fn raw(cancel: u64, echo: u64) -> Self {
        // SAFETY: `Termios` is a plain C struct and 0 is stdin, which the
        // panel is reading keys from.
        let mut orig = unsafe { std::mem::zeroed::<Termios>() };
        if unsafe { tty::tcgetattr(0, &mut orig) } != 0 {
            return Self { saved: None };
        }
        let mut raw = orig;
        raw.c_lflag &= !((cancel as LFlag) | (echo as LFlag));
        if unsafe { tty::tcsetattr(0, 0, &raw) } != 0 {
            return Self { saved: None };
        }
        Self {
            saved: Some((orig, 0)),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn raw(cancel: u64, echo: u64) -> Self {
        let _ = (cancel, echo);
        Self {}
    }

    /// Turn off line buffering and echo on stdin.
    pub fn enable() -> Self {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            Self::raw(tty::ICANON as u64, tty::ECHO as u64)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Self {}
        }
    }
}

impl Drop for EnterKeys {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            if let Some((orig, fd)) = self.saved {
                unsafe {
                    tty::tcsetattr(fd, 0, &orig);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BoardState, Card, HostStatus};

    fn card(
        lane: &str,
        app: &str,
        title: Option<&str>,
        msg: Option<&str>,
        prog: Option<i64>,
    ) -> Card {
        Card {
            host: "local".into(),
            host_display: "本机".into(),
            session_id: "s1".into(),
            session: "quick-terminal".into(),
            window: None,
            block_id: format!("b-{app}-{lane}"),
            block: Some("shell".into()),
            app: app.into(),
            cwd: Some("/Users/someone/Developer/github/rex-board".into()),
            argv0: None,
            proc_name: None,
            state: Some("working".into()),
            lane: lane.into(),
            kind: if lane == "needs" {
                Some("permission".into())
            } else {
                None
            },
            msg: msg.map(|s| s.into()),
            title: title.map(|s| s.into()),
            progress: prog,
            owner: None,
            updated_at: Some("2026-12-18T11:36:09.290242+08:00".into()),
            detected: "program_status".into(),
            record_count: 1,
        }
    }

    fn state() -> BoardState {
        let now = now_ms();
        BoardState {
            schema: crate::SCHEMA,
            paused: false,
            generated_at: now,
            refresh_ms: 15_000,
            hosts: vec![
                HostStatus {
                    host: "local".into(),
                    display: "本机".into(),
                    ok: true,
                    error: None,
                    cards: 3,
                    latency_ms: 30,
                    scanned_at: now,
                },
                HostStatus {
                    host: "remote-vm".into(),
                    display: "remote-vm".into(),
                    ok: false,
                    error: Some("rex failed: connection closed".into()),
                    cards: 0,
                    latency_ms: 400,
                    scanned_at: now,
                },
            ],
            selected: None,
            notice: None,
            notice_bad: false,
            cards: vec![
                card(
                    "working",
                    "pi",
                    Some("refactor the collector"),
                    Some("reading collector.rs"),
                    Some(42),
                ),
                card("working", "claude-code", None, None, None),
                card(
                    "needs",
                    "codex",
                    Some("may I delete this branch?"),
                    None,
                    None,
                ),
                card("failed", "pi", Some("build"), Some("exit code 101"), None),
                card("done", "opencode", None, Some("all tests green"), None),
                card("unknown", "some-long-agent-name", None, None, None),
            ],
        }
    }

    fn plain(s: &str) -> Vec<String> {
        s.split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .map(|l| {
                let mut out = String::new();
                let mut it = l.chars().peekable();
                while let Some(c) = it.next() {
                    if c == '\x1b' {
                        if it.peek() == Some(&'[') {
                            it.next();
                            for n in it.by_ref() {
                                if n.is_ascii_alphabetic() {
                                    break;
                                }
                            }
                        }
                        continue;
                    }
                    out.push(c);
                }
                out
            })
            .collect()
    }

    #[test]
    fn every_line_fits_the_terminal() {
        let st = state();
        for w in [
            1usize, 2, 3, 4, 5, 8, 12, 16, 20, 30, 40, 60, 76, 80, 100, 120, 140, 160, 180, 200,
            260,
        ] {
            for h in [1usize, 2, 3, 4, 5, 6, 8, 12, 20, 26, 34, 44] {
                let frame = render(&st, w, h);
                let lines = plain(&frame);
                assert_eq!(lines.len(), h, "row count for {w}x{h}");
                for (i, l) in lines.iter().enumerate() {
                    assert!(
                        text_w(l) <= w,
                        "line {i} of {w}x{h} is {} cells: {l:?}",
                        text_w(l)
                    );
                }
            }
        }
    }

    /// A line that fills the terminal leaves the cursor pending-wrap on the
    /// last cell, so an erase-to-end-of-line issued *after* the text eats that
    /// cell — the right pane border used to vanish in real terminals because of
    /// exactly that. Every row must clear first and then print, never the
    /// reverse, and the frame must not end with an erase.
    #[test]
    fn the_cursor_marks_exactly_one_card() {
        let mut st = state();
        let keys = board_keys(&st);
        assert!(keys.len() >= 2, "the fixture needs two cards");
        st.selected = Some(keys[1].clone());
        let frame = render_frame(&st, 120, 40, &mut Animated::default());
        let plain: String = frame
            .split('\n')
            .map(plain_ansi)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(plain.matches('▸').count(), 1);
        // The selected card's row carries reverse video.
        assert!(frame.contains("\x1b[7m"));
        // The selected card is the one selected_card hands back, and it is the
        // card the cursor stayed on.
        assert_eq!(card_key(selected_card(&st).unwrap()), keys[1]);
    }

    /// The cursor lights the whole card, not one glyph: a `▸` alone is easy to
    /// miss in a 22-cell pane. Every row of the selected card carries reverse
    /// video, and no row of any other card does.
    #[test]
    fn the_cursor_inverts_the_whole_card() {
        let mut st = state();
        let keys = board_keys(&st);
        st.selected = Some(keys[0].clone());
        let frame = render_frame(&st, 120, 40, &mut Animated::default());
        let lit: Vec<usize> = frame
            .split("\r\n")
            .enumerate()
            .filter(|(_, l)| l.contains("\x1b[7m"))
            .map(|(i, _)| i)
            .collect();
        let body: Vec<usize> = frame
            .split("\r\n")
            .enumerate()
            .filter(|(_, l)| plain_ansi(l).contains('▸'))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(body.len(), 1, "one cursor row");
        assert!(lit.contains(&body[0]), "the cursor row is lit");
        // A card is several rows, so the cursor covers more than the one row
        // that carries the marker — that is the point of the change.
        assert!(lit.len() > 1, "only the marker row was inverted");
        // The lit rows all belong to the same card: no pane border is ever
        // inside a reverse-video span (a lit border would merge two panes).
        // Walk the escape stream with a tiny state machine rather than
        // splitting on REV, because a row holds five panes and several RESETs.
        for i in &lit {
            let row = frame.split("\r\n").nth(*i).unwrap();
            let mut rev = false;
            let mut it = row.chars().peekable();
            while let Some(c) = it.next() {
                if c == '\x1b' && it.peek() == Some(&'[') {
                    let mut seq = String::new();
                    it.next();
                    for n in it.by_ref() {
                        seq.push(n);
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                    match seq.as_str() {
                        "7m" => rev = true,
                        "0m" | "27m" => rev = false,
                        _ => {}
                    }
                    continue;
                }
                assert!(!(rev && c == '│'), "the pane border was inverted: {row:?}");
            }
        }
    }

    /// A notice must not move the board: the notice row exists whether or not
    /// there is a message, so pressing Enter never shifts a single card.
    #[test]
    fn a_notice_does_not_move_the_board() {
        let quiet = render(&state(), 120, 30);
        let mut st = state();
        st.notice = Some("正在聚焦 pi…".into());
        let noisy = render(&st, 120, 30);
        let rows = |f: &str| -> Vec<String> { f.split("\r\n").map(plain_ansi).collect::<Vec<_>>() };
        let (a, b) = (rows(&quiet), rows(&noisy));
        assert_eq!(a.len(), b.len());
        // Same number of rows, same board: the only row that may differ is the
        // notice row itself.
        let diff: Vec<usize> = (0..a.len()).filter(|i| a[*i] != b[*i]).collect();
        assert_eq!(diff.len(), 1, "the notice moved other rows: {diff:?}");
        assert!(b[diff[0]].contains("正在聚焦"));
        // A failure paints that row in the failed colour.
        let mut bad = state();
        bad.notice = Some("聚焦失败：nope".into());
        bad.notice_bad = true;
        let frame = render(&bad, 120, 30);
        let line = frame
            .split("\r\n")
            .find(|l| plain_ansi(l).contains("聚焦失败"))
            .unwrap();
        assert!(line.contains("\x1b[38;5;203m"), "{line:?}");
    }

    #[test]
    fn the_cursor_moves_in_board_order_and_clamps() {
        let st = state();
        let keys = board_keys(&st);
        let last = keys.len() as isize - 1;
        assert_eq!(
            move_selection(&st, None, 1).as_deref(),
            Some(keys[0].as_str())
        );
        assert_eq!(
            move_selection(&st, None, -1).as_deref(),
            Some(keys[last as usize].as_str())
        );
        assert_eq!(
            move_selection(&st, Some(&keys[0]), 1).as_deref(),
            Some(keys[1].as_str())
        );
        assert_eq!(
            move_selection(&st, Some(&keys[last as usize]), 1).as_deref(),
            Some(keys[last as usize].as_str())
        );
        assert_eq!(
            move_selection(&st, Some(&keys[0]), -1).as_deref(),
            Some(keys[0].as_str())
        );
        // A key that no longer exists lands on the first card rather than
        // leaving nothing selected.
        assert_eq!(
            move_selection(&st, Some("block:gone"), 1).as_deref(),
            Some(keys[0].as_str())
        );
        let empty = BoardState::default();
        assert_eq!(move_selection(&empty, None, 1), None);
    }

    #[test]
    fn clears_before_writing_not_after() {
        let frame = render(&state(), 149, 53);
        for (i, line) in frame.split("\r\n").enumerate() {
            assert!(
                line.starts_with("\x1b[K"),
                "row {i} must clear before writing: {line:?}"
            );
            assert_eq!(
                line.matches("\x1b[K").count(),
                1,
                "row {i} clears more than once: {line:?}"
            );
            assert!(
                !line.ends_with("\x1b[K") && !line.ends_with("\x1b[J"),
                "row {i} must not clear after writing: {line:?}"
            );
        }
        // Full-width rows keep their last cell, border or not.
        let plain = plain(&frame);
        let widest = plain.iter().map(|l| text_w(l)).max().unwrap_or(0);
        assert_eq!(widest, 149, "{plain:#?}");
        assert!(
            plain.iter().any(|l| l.ends_with('╮')),
            "the right pane border must survive: {plain:#?}"
        );
    }

    #[test]
    fn lanes_and_fields_are_present() {
        let frame = plain(&render(&state(), 200, 40)).join("\n");
        for needle in [
            "Agent Board",
            "Working",
            "Needs you",
            "Failed",
            "Done",
            "Unknown",
            "refactor the collector",
            "Working",
            "42%",
            "reading collector.rs",
            "Permission",
            "exit code 101",
            "all tests green",
            "No status",
            "quick-terminal · 本机",
            "采集失败",
            "rex failed: connection closed",
        ] {
            if !frame.contains(needle) {
                panic!("missing {needle:?} in\n{frame}");
            }
        }
        // The progress bar is drawn only when the agent reported a number.
        assert!(frame.contains('█'));
        // A roomy terminal shows the whole status without clipping.
        let wide = plain(&render(&state(), 280, 40)).join("\n");
        assert!(
            wide.contains("Working · 42% · reading collector.rs"),
            "{wide}"
        );
    }

    /// A lane that overflows must slide so the cursor is always on screen:
    /// arrows can reach a card the pane cannot show, and focusing an off-screen
    /// card is a jump the user never saw themselves choose.
    #[test]
    fn the_cursor_is_always_on_screen() {
        let mut st = state();
        let mut cards = Vec::new();
        for n in 0..14 {
            let mut c = card("working", "pi", Some(&format!("task-{n:02}")), None, None);
            c.block_id = format!("block:w{n}");
            c.updated_at = Some(format!("2026-12-18T04:{:02}:00Z", 59 - n));
            cards.push(c);
        }
        st.cards = cards;
        let keys = board_keys(&st);
        // Last card of the overflowing lane, in a pane that can show ~3 cards.
        let last = keys.last().unwrap().clone();
        st.selected = Some(last);
        let frame = render(&st, 120, 20);
        let text: String = plain(&frame).join("\n");
        assert!(
            text.contains("task-13"),
            "the selected card is off screen:\n{text}"
        );
        // And the cards that scrolled off are accounted for, not silently gone.
        assert!(text.contains("另外"), "{text}");
    }

    #[test]
    fn parses_rex_timestamps() {
        let utc = parse_iso_ms("2026-12-18T04:00:40.228863727Z").unwrap();
        let off = parse_iso_ms("2026-12-18T11:36:09.290242+08:00").unwrap();
        assert_eq!(utc % 1000, 228);
        assert_eq!(off % 1000, 290);
        // 11:36 +08:00 is 03:36 UTC; 04:00:40Z is 24m31s later.
        assert_eq!((utc - off) / 1000, 24 * 60 + 30);
        assert_eq!(
            ago_at(Some("2026-12-18T04:00:40Z"), utc + 20 * 1000),
            "20s ago"
        );
        assert_eq!(
            ago_at(Some("2026-12-18T04:00:40Z"), utc + 90 * 1000),
            "2m ago"
        );
    }
}
