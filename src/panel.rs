//! The terminal twin of the web board: a full-screen, live-updating panel
//! drawn with ANSI color. It reads the same `/api/state` snapshot the browser
//! does, so both views always agree.
//!
//! The layout mirrors the web board: one title line, then five lane panes side
//! by side, each holding hairline cards. Colours are the 256-colour twins of
//! the web tokens, so a lane looks the same in both places.

use crate::model::{BoardState, Card};

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";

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
    if wide { 2 } else { 1 }
}

fn text_w(s: &str) -> usize {
    s.chars().map(char_w).sum()
}

/// Cut `s` to at most `width` cells, marking the cut with an ellipsis.
fn clip(s: &str, width: usize) -> String {
    if text_w(s) <= width {
        return s.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = char_w(c);
        if used + w > width.saturating_sub(1) {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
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

/// `glyph word · detail`, wrapped onto continuation lines (indented by three)
/// when the pane is too narrow. Detail is kept whenever it can fit at all.
fn wrap_status(glyph: &str, word: &str, detail: &str, width: usize) -> Vec<String> {
    let head = format!("{glyph} {word}");
    if detail.is_empty() {
        return vec![clip(&head, width)];
    }
    let joined = format!("{head} · {detail}");
    if text_w(&joined) <= width {
        return vec![joined];
    }
    // Word on its own line, then the detail wrapped underneath.
    let mut out = vec![clip(&head, width)];
    let avail = width.saturating_sub(3);
    if avail < 4 {
        out.push(clip(&format!("   · {detail}"), width));
        return out;
    }
    let mut rest = detail.to_string();
    let mut first = true;
    while !rest.is_empty() && out.len() < 3 {
        let prefix = if first { "   " } else { "   " };
        let piece = clip(&rest, avail);
        let taken = piece.chars().count() - if piece.ends_with('…') { 1 } else { 0 };
        let mut shown = String::new();
        let mut used = 0usize;
        for c in rest.chars() {
            let w = char_w(c);
            if used + w > avail {
                break;
            }
            shown.push(c);
            used += w;
        }
        if first {
            out.push(clip(&format!("{prefix}· {shown}"), width));
            first = false;
        } else {
            out.push(clip(&format!("{prefix}  {shown}"), width));
        }
        let _ = (piece, taken);
        rest = rest.chars().skip(shown.chars().count()).collect();
    }
    if !rest.is_empty() {
        if let Some(last) = out.last_mut() {
            *last = clip(&format!("{last}…"), width);
        }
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

/// Rows of one card, each `cw` cells wide: title with the agent name leading
/// (the web card's avatar), then status + age, the progress bar when the agent
/// reports one, then cwd and session · host — the web card's field order.
fn card_rows(card: &Card, color: &str, cw: usize, now: u64) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();

    // 1. Title, with the agent name standing in for the web card's avatar and
    // the report age right-aligned. In a five-column terminal the pane is far
    // narrower than a web card, so the age rides here to keep the status line
    // whole.
    let age_text = ago_at(card.updated_at.as_deref(), now);
    let age_w = text_w(&age_text);
    let app = clip(card.app.as_str(), 8);
    let app_w = text_w(&app);
    let lead = if app_w > 0 { app_w + 2 } else { 0 };
    let reserve = if age_w > 0 { age_w + 1 } else { 0 };
    let title = clip(&card_title(card), cw.saturating_sub(2 + lead + reserve));
    rows.push(justify(
        format!("{color}▍{RESET} {C_META}{app}{RESET}  {BOLD}{title}{RESET}"),
        2 + lead + text_w(&title),
        &format!("{C_FAINT}{age_text}{RESET}"),
        age_w,
        cw,
    ));

    // 2. Status line, the same words and glyphs as the web card foot. When the
    // detail does not fit, the word and its detail wrap instead of losing the
    // detail — the terminal pane is a quarter of a web card's width.
    let (word, detail) = status_parts(card);
    for line in wrap_status(status_glyph(card), &word, &detail, cw.saturating_sub(2)) {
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

    // 4. Where (cwd).
    let cwd = card
        .cwd
        .as_deref()
        .map(short_path)
        .unwrap_or_else(|| "（无工作目录）".into());
    let cwd = clip(&cwd, cw.saturating_sub(2));
    rows.push(pad_end(
        format!("{C_META}  {cwd}{RESET}"),
        2 + text_w(&cwd),
        cw,
    ));

    // 5. Who (session · host), matching the web meta row order.
    let who = match (card.session.is_empty(), card.host_display.is_empty()) {
        (false, false) => format!("{} · {}", card.session, card.host_display),
        (false, true) => card.session.clone(),
        (true, false) => card.host_display.clone(),
        (true, true) => String::new(),
    };
    if !who.is_empty() {
        let who = clip(&who, cw.saturating_sub(2));
        rows.push(pad_end(
            format!("{C_FAINT}  {who}{RESET}"),
            2 + text_w(&who),
            cw,
        ));
    }

    rows
}

/// Narrow-terminal fallback: lanes stacked top to bottom, each card as a title
/// row, a status row, an optional bar, and one cwd · who row.
fn stacked_body(
    by_lane: &std::collections::HashMap<&str, Vec<&Card>>,
    width: usize,
    rows: usize,
    now: u64,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (id, name, color) in LANES {
        if out.len() >= rows {
            break;
        }
        let cards = by_lane.get(id).cloned().unwrap_or_default();
        out.push(format!(
            "  {color}● {name}{RESET} {C_FAINT}{}{RESET}",
            cards.len()
        ));
        if cards.is_empty() {
            if out.len() < rows {
                out.push(format!("{C_FAINT}    空{RESET}"));
            }
            continue;
        }
        for (i, card) in cards.iter().enumerate() {
            let (w, d) = status_parts(card);
            let status_lines =
                wrap_status(status_glyph(card), &w, &d, width.saturating_sub(6)).len();
            let needed = status_lines + 2 + if card.progress.is_some() { 1 } else { 0 };
            if out.len() + needed > rows {
                if out.len() < rows {
                    out.push(format!("{C_FAINT}    … 还有 {} 张{RESET}", cards.len() - i));
                }
                break;
            }
            // Title row: lane block, agent name, title, age at the far right.
            let age = ago_at(card.updated_at.as_deref(), now);
            let age_w = text_w(&age);
            let app = clip(card.app.as_str(), 10);
            let app_w = text_w(&app);
            let lead = 2 + app_w + 2;
            let title = clip(
                &card_title(card),
                width.saturating_sub(4 + lead + if age_w > 0 { age_w + 1 } else { 0 }),
            );
            out.push(justify(
                format!("    {color}▍{RESET} {C_META}{app}{RESET}  {BOLD}{title}{RESET}"),
                4 + lead + text_w(&title),
                &format!("{C_FAINT}{age}{RESET}"),
                age_w,
                width,
            ));

            // Status rows: the lane's own words, wrapped rather than clipped.
            let (word, detail) = status_parts(card);
            for line in wrap_status(status_glyph(card), &word, &detail, width.saturating_sub(6)) {
                out.push(pad_end(
                    format!("      {color}{line}{RESET}"),
                    6 + visible_w(&line),
                    width,
                ));
            }

            if let Some(p) = card.progress {
                let p = p.clamp(0, 100) as usize;
                let bar_w = width.saturating_sub(6);
                let filled = bar_w * p / 100;
                out.push(format!(
                    "      {color}{}{RESET}{C_RULE}{}{RESET}",
                    "█".repeat(filled),
                    "░".repeat(bar_w - filled)
                ));
            }

            // Where + who on one quiet row.
            let cwd = card
                .cwd
                .as_deref()
                .map(short_path)
                .unwrap_or_else(|| "（无工作目录）".into());
            let tail = match (card.session.is_empty(), card.host_display.is_empty()) {
                (false, false) => format!("  {} · {}", card.session, card.host_display),
                (false, true) => format!("  {}", card.session),
                (true, false) => format!("  {}", card.host_display),
                (true, true) => String::new(),
            };
            let line = clip(&format!("{cwd}{tail}"), width.saturating_sub(6));
            out.push(pad_end(
                format!("{C_FAINT}      {line}{RESET}"),
                6 + text_w(&line),
                width,
            ));
        }
        if out.len() < rows {
            out.push(String::new());
        }
    }
    while out.len() < rows {
        out.push(String::new());
    }
    out.truncate(rows);
    out
}

/// Visible width of an ANSI-styled string: escape sequences take no cells.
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

/// The one-line status wording for a card, matching the web board: percent
/// before message, and the same words per lane.
fn status_glyph(card: &Card) -> &'static str {
    match card.lane.as_str() {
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
    let tpos = s.find(|c| c == 'T' || c == 't' || c == ' ')?;
    let (date, rest) = s.split_at(tpos);
    let rest = &rest[1..];

    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;

    let mut offset: i64 = 0;
    let mut time_part = rest;
    if let Some(i) = rest.find(|c| c == 'Z' || c == 'z') {
        time_part = &rest[..i];
    } else if let Some(i) = rest.find(|c| c == '+' || c == '-') {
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
    if ms % 60_000 == 0 {
        format!("{}m", ms / 60_000)
    } else if ms % 1000 == 0 {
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
    if left_w + right_w + 1 <= width {
        format!("{left}{}{right}", " ".repeat(width - left_w - right_w))
    } else {
        pad_end(left, left_w, width)
    }
}

// ── renderer ──────────────────────────────────────────────────────────────

/// Draw the whole board for a terminal of `width` × `height` cells. The result
/// is plain lines joined with `\n`; each line fits within `width`.
pub fn render(state: &BoardState, width: usize, height: usize) -> String {
    let width = width.max(40);
    let height = height.max(8);
    let now = now_ms();
    let mut out: Vec<String> = Vec::new();

    // ── title line ────────────────────────────────────────────────────────
    out.push(title_line(state, width, now));

    // ── host errors and banner ────────────────────────────────────────────
    let mut strips: Vec<String> = Vec::new();
    for h in state.hosts.iter().filter(|h| !h.ok) {
        let err = h.error.as_deref().unwrap_or("").lines().next().unwrap_or("");
        let text = format!("  ⚠ {} 采集失败：{}", h.display, err);
        strips.push(format!("{C_FAILED}{}{RESET}", clip(&text, width)));
    }
    if state.cards.is_empty() && state.generated_at > 0 {
        let msg = if state.hosts.iter().any(|h| !h.ok) {
            "  还没有采集到 agent；有 host 采集失败，见上。"
        } else {
            "  还没有检测到正在运行的 agent（rex-cli 会话里没有 OSC 7501 报告，也没有匹配的 agent 进程）。"
        };
        strips.push(format!("{C_META}{}{RESET}", clip(msg, width)));
    }
    let strip_rows = strips.len();
    for s in strips {
        out.push(s);
    }

    // Reserve the title, the bottom rule and the footer for chrome.
    let body_rows = height.saturating_sub(2 + strip_rows + 2);

    if state.generated_at == 0 {
        out.push(String::new());
        out.push(format!("{C_META}  连接 rex-board…{RESET}"));
    } else {
        let mut by_lane: std::collections::HashMap<&str, Vec<&Card>> = Default::default();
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

        let gap = 1usize;
        let col_w = width.saturating_sub(gap * 4) / 5;
        // Five panes only pay off once a pane is wide enough to hold an app
        // name and a title; below that the stacked layout reads better.
        if col_w >= 24 && body_rows >= 6 {
            // Columnar board: five lane panes, mirrored from the web layout.
            let cw = col_w - 4; // inner width, minus borders and padding
            let mut columns: Vec<Vec<String>> = Vec::new();
            for (id, name, color) in LANES {
                let cards = by_lane.get(id).cloned().unwrap_or_default();
                columns.push(lane_column(id, name, color, &cards, cw, col_w, body_rows, now));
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
            for r in stacked_body(&by_lane, width, body_rows, now) {
                out.push(r);
            }
        }
    }

    // ── footer ────────────────────────────────────────────────────────────
    while out.len() < height.saturating_sub(1) {
        out.push(String::new());
    }
    out.push(footer_line(state, width, now));
    out.truncate(height);
    out.into_iter()
        // Padding keeps pane borders straight; outside panes it is just waste,
        // and `\x1b[K` clears the rest of the row anyway.
        .map(|l| format!("{}{RESET}\x1b[K", l.trim_end_matches(' ')))
        .collect::<Vec<_>>()
        .join("\n")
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

fn title_line(state: &BoardState, width: usize, now: u64) -> String {
    let brand = "Agent Board";
    let brand_styled = format!("  {C_FAINT}▍{RESET} {BOLD}{brand}{RESET}");
    let brand_w = 2 + 1 + 1 + text_w(brand);

    let mut host_bits: Vec<String> = Vec::new();
    for h in &state.hosts {
        if h.ok {
            host_bits.push(format!("{} {}", h.display, h.cards));
        } else {
            host_bits.push(format!("{} 采集失败", h.display));
        }
    }
    let hosts = clip(&host_bits.join(" · "), 40);
    let hosts_styled = format!("{C_META}{hosts}{RESET}");
    let hosts_w = text_w(&hosts);

    let live = if state.generated_at > 0 { "实时" } else { "连接中" };
    let right = clip(
        &format!(
            "{} 张卡片 · 每 {} 扫描 · {} · 更新于 {}",
            state.cards.len(),
            refresh_label(state.refresh_ms),
            live,
            age_label(state.generated_at, now)
        ),
        48,
    );

    if brand_w + 2 + hosts_w + 2 + text_w(&right) <= width {
        let left = format!("{brand_styled}  {hosts_styled}");
        let left_w = brand_w + 2 + hosts_w;
        justify(
            left,
            left_w,
            &format!("{C_META}{right}{RESET}"),
            text_w(&right),
            width,
        )
    } else if brand_w + 2 + hosts_w <= width {
        let left = format!("{brand_styled}  {hosts_styled}");
        pad_end(left, brand_w + 2 + hosts_w, width)
    } else {
        pad_end(brand_styled, brand_w, width)
    }
}

fn footer_line(state: &BoardState, width: usize, now: u64) -> String {
    let ok = state.hosts.iter().filter(|h| h.ok).count();
    let total = state.hosts.len();
    let age = age_label(state.generated_at, now);
    let text = format!(
        "  数据来自 OSC 7501 program_status + process.argv0 · rex events --all --json 推送 · {}/{} hosts · 每 {} 兜底扫描 · 更新于 {} · Ctrl-C 退出",
        ok,
        total,
        refresh_label(state.refresh_ms),
        age
    );
    format!("{C_FAINT}{}{RESET}", clip(&text, width))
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
        for (i, card) in cards.iter().enumerate() {
            let card_lines = card_rows(card, color, cw, now);
            let sep = if i + 1 < cards.len() { 1 } else { 0 };
            if content.len() + card_lines.len() + sep > content_rows {
                while content.len() + 1 < content_rows {
                    content.push(String::new());
                }
                if content_rows >= 1 {
                    content.push(format!("{C_FAINT}… 还有 {} 张{RESET}", cards.len() - i));
                }
                break;
            }
            content.extend(card_lines);
            if sep == 1 {
                content.push(String::new());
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
        std::env::var(k).ok()?.trim().parse::<usize>().ok().filter(|n| *n > 0)
    };
    (
        env("COLUMNS").unwrap_or(100),
        env("LINES").unwrap_or(30),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BoardState, Card, HostStatus};

    fn card(lane: &str, app: &str, title: Option<&str>, msg: Option<&str>, prog: Option<i64>) -> Card {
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
            kind: if lane == "needs" { Some("permission".into()) } else { None },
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
            cards: vec![
                card("working", "pi", Some("refactor the collector"), Some("reading collector.rs"), Some(42)),
                card("working", "claude-code", None, None, None),
                card("needs", "codex", Some("may I delete this branch?"), None, None),
                card("failed", "pi", Some("build"), Some("exit code 101"), None),
                card("done", "opencode", None, Some("all tests green"), None),
                card("unknown", "some-long-agent-name", None, None, None),
            ],
        }
    }

    fn plain(s: &str) -> Vec<String> {
        s.split('\n')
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
        for w in [40usize, 60, 76, 80, 100, 120, 140, 160, 180, 200, 260] {
            for h in [8usize, 12, 20, 26, 34, 44] {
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
        assert!(wide.contains("Working · 42% · reading collector.rs"), "{wide}");
    }

    #[test]
    fn parses_rex_timestamps() {
        let utc = parse_iso_ms("2026-12-18T04:00:40.228863727Z").unwrap();
        let off = parse_iso_ms("2026-12-18T11:36:09.290242+08:00").unwrap();
        assert_eq!(utc % 1000, 228);
        assert_eq!(off % 1000, 290);
        // 11:36 +08:00 is 03:36 UTC; 04:00:40Z is 24m31s later.
        assert_eq!((utc - off) / 1000, 24 * 60 + 30);
        assert_eq!(ago_at(Some("2026-12-18T04:00:40Z"), utc + 20 * 1000), "20s ago");
        assert_eq!(ago_at(Some("2026-12-18T04:00:40Z"), utc + 90 * 1000), "2m ago");
    }
}
