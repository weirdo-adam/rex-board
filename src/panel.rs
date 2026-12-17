//! The terminal twin of the web board: a full-screen, live-updating panel
//! drawn with ANSI color. It reads the same `/api/state` snapshot the browser
//! does, so both views always agree.

use crate::model::{BoardState, Card};

const RESET: &str = "\x1b[0m";
const DIM: &str = "\x1b[38;5;245m";
const BOLD: &str = "\x1b[1m";

// Semantic colors, the same hues as the web tokens.
const C_WORKING: &str = "\x1b[38;5;111m";
const C_NEEDS: &str = "\x1b[38;5;185m";
const C_FAILED: &str = "\x1b[38;5;203m";
const C_DONE: &str = "\x1b[38;5;114m";
const C_UNKNOWN: &str = "\x1b[38;5;245m";

const LANES: [(&str, &str, &str); 5] = [
    ("working", "Working", C_WORKING),
    ("needs", "Needs you", C_NEEDS),
    ("failed", "Failed", C_FAILED),
    ("done", "Done", C_DONE),
    ("unknown", "Unknown", C_UNKNOWN),
];

fn lane_color(lane: &str) -> &'static str {
    match lane {
        "working" => C_WORKING,
        "needs" => C_NEEDS,
        "failed" => C_FAILED,
        "done" => C_DONE,
        _ => C_UNKNOWN,
    }
}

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

/// The one-line status wording for a card, matching the web board.
fn status_text(card: &Card) -> String {
    let detail = |msg: &Option<String>, progress: Option<i64>| {
        match (msg, progress) {
            (Some(m), Some(p)) => format!(" · {m} · {p}%"),
            (Some(m), None) => format!(" · {m}"),
            (None, Some(p)) => format!(" · {p}%"),
            (None, None) => String::new(),
        }
    };
    match card.lane.as_str() {
        "working" => format!("Working{}", detail(&card.msg, card.progress)),
        "needs" => format!(
            "{}{}",
            blocked_word(card.kind.as_deref()),
            detail(&card.msg, None)
        ),
        "failed" => format!("Failed{}", detail(&card.msg, None)),
        "done" => format!("Done{}", detail(&card.msg, None)),
        _ => "No status · 无 OSC 7501 报告".to_string(),
    }
}

fn ago(ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = now.saturating_sub(ms) / 1000;
    if secs < 5 {
        "刚刚".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else {
        format!("{}h ago", secs / 3600)
    }
}

/// Draw the whole board for a terminal of `width` × `height` cells. The result
/// is plain lines joined with `\n`; each line fits within `width`.
pub fn render(state: &BoardState, width: usize, height: usize) -> String {
    let width = width.max(40);
    let height = height.max(6);
    let mut lines: Vec<String> = Vec::new();

    // ── header ────────────────────────────────────────────────────────────
    let mut host_bits: Vec<String> = Vec::new();
    let mut bad_hosts: Vec<&str> = Vec::new();
    for h in &state.hosts {
        if h.ok {
            host_bits.push(format!("{} {}", h.display, h.cards));
        } else {
            bad_hosts.push(&h.display);
        }
    }
    if !bad_hosts.is_empty() {
        host_bits.push(format!("{} 采集失败", bad_hosts.join("、")));
    }
    let host_text = host_bits.join(" · ");
    let right = if state.generated_at > 0 {
        format!("{} · {} 张卡片", ago(state.generated_at), state.cards.len())
    } else {
        "等待数据".to_string()
    };

    let brand = "Agent Board";
    let head = {
        let left = format!("  {BOLD}{brand}{RESET}  {DIM}{}{RESET}", clip(&host_text, width.saturating_sub(16)));
        let left_w = 2 + text_w(brand) + 2 + text_w(&clip(&host_text, width.saturating_sub(16)));
        let right_w = text_w(&right);
        if left_w + right_w + 2 <= width {
            format!("{left}{}{DIM}{right}{RESET}", " ".repeat(width - left_w - right_w))
        } else {
            left
        }
    };
    lines.push(head);
    lines.push(format!("{DIM}{}{RESET}", "─".repeat(width)));

    // ── lanes ─────────────────────────────────────────────────────────────
    let mut by_lane: std::collections::HashMap<&str, Vec<&Card>> = Default::default();
    for c in &state.cards {
        by_lane.entry(c.lane.as_str()).or_default().push(c);
    }

    // Reserve the last row for the key hint.
    let body_rows = height.saturating_sub(3);
    let mut omitted = 0usize;

    for (id, name, color) in LANES {
        let list = by_lane.get(id).cloned().unwrap_or_default();
        if lines.len() >= body_rows {
            omitted += list.len();
            continue;
        }
        lines.push(format!(
            "  {BOLD}{color}{name}{RESET} {DIM}{}{RESET}",
            list.len()
        ));
        if list.is_empty() {
            if lines.len() < body_rows {
                lines.push(format!("    {DIM}空{RESET}"));
            }
            continue;
        }
        for card in list {
            if lines.len() >= body_rows {
                omitted += 1;
                continue;
            }
            lines.push(card_line(card, width));
        }
        if lines.len() < body_rows {
            lines.push(String::new());
        }
    }

    if omitted > 0 && lines.len() < body_rows {
        lines.push(format!("  {DIM}… 还有 {omitted} 张卡片{RESET}"));
    }

    while lines.len() < height.saturating_sub(1) {
        lines.push(String::new());
    }

    // ── footer ────────────────────────────────────────────────────────────
    let every = if state.refresh_ms % 60_000 == 0 {
        format!("{}m", state.refresh_ms / 60_000)
    } else if state.refresh_ms % 1000 == 0 {
        format!("{}s", state.refresh_ms / 1000)
    } else {
        format!("{}ms", state.refresh_ms)
    };
    let hint = format!(
        "  {} · {} host 正常 · 每 {} 扫描 · Ctrl-C 退出",
        if state.generated_at > 0 { "实时" } else { "连接中" },
        state.hosts.iter().filter(|h| h.ok).count(),
        every
    );
    lines.push(format!("{DIM}{hint}{RESET}"));

    lines.truncate(height);
    lines
        .into_iter()
        .map(|l| format!("{l}{RESET}\x1b[K"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn card_line(card: &Card, width: usize) -> String {
    let color = lane_color(&card.lane);
    let app = card.app.as_str();
    const APP_W: usize = 10;
    let cwd = card
        .cwd
        .as_deref()
        .map(short_path)
        .unwrap_or_else(|| "（无工作目录）".into());
    let place = format!("{} · {}", card.host_display, card.session);
    let status = status_text(card);

    // "  ● app       Status · detail" on the left; the right side degrades in
    // three steps: cwd + place, then cwd alone, then nothing.
    let app_c = clip(app, APP_W);
    let app_pad = " ".repeat(APP_W.saturating_sub(text_w(&app_c)));
    let prefix = format!("  {color}●{RESET} {BOLD}{app_c}{RESET}{app_pad} ");
    let prefix_w = 2 + 2 + APP_W + 1; // indent, dot, app column, gap
    let room = width.saturating_sub(prefix_w);
    let status_w = text_w(&status);

    // 1. Everything fits.
    let tail_full = format!("{cwd}  {place}");
    if status_w + 2 + text_w(&tail_full) <= room {
        let gap = room - status_w - text_w(&tail_full);
        return format!(
            "{prefix}{color}{status}{RESET}{}{DIM}{cwd}{RESET}  {DIM}{place}{RESET}",
            " ".repeat(gap)
        );
    }

    // 2. Status and cwd, dropping the host/session tail.
    if status_w + 2 + text_w(&cwd) <= room {
        let gap = room - status_w - text_w(&cwd);
        return format!(
            "{prefix}{color}{status}{RESET}{}{DIM}{cwd}{RESET}",
            " ".repeat(gap)
        );
    }

    // 3. Status only, clipped to the space left.
    format!("{prefix}{color}{}{RESET}", clip(&status, room))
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