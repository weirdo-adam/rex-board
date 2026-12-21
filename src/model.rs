//! Data shapes shared by the collector, the HTTP API and the browser.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};

/// Lua's empty table encodes as `{}` rather than `[]`, so every array from the
/// snapshot script tolerates an empty object (and null) as an empty list.
fn lenient_vec<'de, D, T>(de: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let v = serde_json::Value::deserialize(de)?;
    match v {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Array(items) => items
            .into_iter()
            .map(|item| serde_json::from_value(item).map_err(serde::de::Error::custom))
            .collect(),
        serde_json::Value::Object(map) if map.is_empty() => Ok(Vec::new()),
        other => Err(serde::de::Error::custom(format!(
            "expected an array, got {other}"
        ))),
    }
}

/// One process-reported status record from OSC 7501
/// (`com.superlogical.terminal.program_status`).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Record {
    pub state: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub effective_app: Option<String>,
    #[serde(default)]
    pub msg: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub progress: Option<i64>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub owner: Option<Owner>,
    /// `build/test` for child records; the root record has no id.
    #[serde(default)]
    pub id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Owner {
    pub pid: i64,
    pub name: String,
}

/// What the embedded Lua snapshot returns for every terminal block.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawBlock {
    pub session_id: String,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub window: Option<String>,
    pub block_id: String,
    #[serde(default)]
    pub block: Option<String>,
    #[serde(default)]
    pub argv0: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub records: Vec<Record>,
}

/// A card on the board: one agent sitting in one terminal block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Card {
    pub host: String,
    pub host_display: String,
    pub session_id: String,
    pub session: String,
    pub window: Option<String>,
    pub block_id: String,
    pub block: Option<String>,
    pub app: String,
    pub cwd: Option<String>,
    pub argv0: Option<String>,
    pub proc_name: Option<String>,
    /// `None` when an agent process is detected but reported no status.
    pub state: Option<String>,
    pub lane: String,
    pub kind: Option<String>,
    pub msg: Option<String>,
    pub title: Option<String>,
    pub progress: Option<i64>,
    pub owner: Option<Owner>,
    pub updated_at: Option<String>,
    /// `program_status` or `process`.
    pub detected: String,
    pub record_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostStatus {
    pub host: String,
    pub display: String,
    pub ok: bool,
    pub error: Option<String>,
    pub cards: usize,
    pub latency_ms: u64,
    pub scanned_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardState {
    /// `/api/*` shape version; see `SCHEMA` in `main.rs`.
    #[serde(default)]
    pub schema: u32,
    pub generated_at: u64,
    /// How often the collector rescans each host, in milliseconds. The board
    /// shows it and both UIs pace their own polls by it.
    #[serde(default)]
    pub refresh_ms: u64,
    pub hosts: Vec<HostStatus>,
    pub cards: Vec<Card>,
    /// Panel-only: refreshes are paused, so the spinner holds still. Never
    /// set by the server, and not part of `/api/state`.
    #[serde(skip)]
    pub paused: bool,
    /// Panel-only: `card_key` of the card the keyboard cursor is on, so the
    /// panel can focus it without a mouse. Never set by the server.
    #[serde(skip)]
    pub selected: Option<String>,
    /// Panel-only: a one-line message shown next to the hints (e.g. the
    /// outcome of a focus attempt). Decays on its own in the panel loop.
    #[serde(skip)]
    pub notice: Option<String>,
    /// Panel-only: the last notice was a failure, so the panel paints it in the
    /// failed colour instead of the quiet meta grey. Same distinction the web
    /// toast makes with `.bad`.
    #[serde(skip)]
    pub notice_bad: bool,
}

impl Default for BoardState {
    fn default() -> Self {
        Self {
            schema: 0,
            generated_at: 0,
            refresh_ms: DEFAULT_REFRESH_MS,
            hosts: Vec::new(),
            cards: Vec::new(),
            paused: false,
            selected: None,
            notice: None,
            notice_bad: false,
        }
    }
}

/// Bounds and default for the refresh interval. Event pushes still reach the
/// board immediately; this only paces the safety-net rescan.
pub const MIN_REFRESH_MS: u64 = 500;
pub const MAX_REFRESH_MS: u64 = 3_600_000;
pub const DEFAULT_REFRESH_MS: u64 = 15_000;

pub fn clamp_refresh_ms(ms: u64) -> u64 {
    ms.clamp(MIN_REFRESH_MS, MAX_REFRESH_MS)
}

/// Parse a human refresh value: `15`, `2.5`, `500ms`, `30s`, `2.5m`, `1h`.
/// A bare number is seconds. The result is always inside
/// [`MIN_REFRESH_MS`, `MAX_REFRESH_MS`].
pub fn parse_refresh_ms(raw: &str) -> Option<u64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = if let Some(v) = s.strip_suffix("ms") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix('s') {
        (v, 1000.0)
    } else if let Some(v) = s.strip_suffix('m') {
        (v, 60_000.0)
    } else if let Some(v) = s.strip_suffix('h') {
        (v, 3_600_000.0)
    } else {
        (s.as_str(), 1000.0)
    };
    let n: f64 = num.trim().parse().ok()?;
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    // Clamp before casting: a huge value would saturate `u64` anyway, but an
    // explicit clamp keeps it obvious and avoids the lossy cast path.
    let ms = (n * mult).round();
    Some(clamp_refresh_ms(ms.min(MAX_REFRESH_MS as f64) as u64))
}

/// Agents we recognise by process `argv0` when they report no OSC 7501 status.
const DEFAULT_AGENTS: &[&str] = &[
    "pi", "claude", "codex", "opencode", "gemini", "agy", "copilot", "crush", "cursor", "amp",
    "aider", "droid", "qwen", "goose",
];

pub struct AgentMatcher {
    names: Vec<String>,
}

impl AgentMatcher {
    pub fn new(extra: &[String]) -> Self {
        let mut names: Vec<String> = DEFAULT_AGENTS.iter().map(|s| s.to_string()).collect();
        for e in extra {
            let e = e.trim().to_lowercase();
            if !e.is_empty() && !names.contains(&e) {
                names.push(e);
            }
        }
        Self { names }
    }

    /// True when `app` or `argv0` looks like a coding agent. Splits on any
    /// non-alphanumeric run, so `claude-code` and `/opt/bin/pi-0.3` both match.
    pub fn is_agent(&self, name: &str) -> bool {
        let lower = name.trim().to_lowercase();
        if lower.is_empty() {
            return false;
        }
        if self.names.contains(&lower) {
            return true;
        }
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|tok| !tok.is_empty() && self.names.iter().any(|n| n == tok))
    }
}

/// Lanes on the board, in display order. Mirrors the reference design's
/// Kanban model (derived status decides placement) plus an `unknown` lane for
/// agents that never reported a status.
pub const LANES: [&str; 5] = ["working", "needs", "failed", "done", "unknown"];

fn lane_for(state: Option<&str>) -> &'static str {
    match state {
        Some("working") => "working",
        Some("blocked") => "needs",
        Some("error") => "failed",
        Some("done") | Some("idle") => "done",
        _ => "unknown",
    }
}

/// How much a record deserves the user's attention; higher wins.
fn attention(record: &Record) -> (u8, Option<&str>) {
    let rank = match record.state.as_str() {
        "blocked" => 4,
        "error" => 3,
        "working" => 2,
        "done" => 1,
        "idle" => 0,
        _ => 0,
    };
    (rank, record.updated_at.as_deref())
}

/// Pick the record that represents the whole block: the one that most needs a
/// human, breaking ties by the newest report.
fn representative(records: &[Record]) -> Option<&Record> {
    records
        .iter()
        .filter(|r| r.state != "clear")
        .max_by(|a, b| attention(a).cmp(&attention(b)))
}

/// Turn one terminal block into a card, or `None` when nothing in it is an
/// agent we care about.
pub fn card_from_block(
    host: &str,
    host_display: &str,
    raw: RawBlock,
    matcher: &AgentMatcher,
) -> Option<Card> {
    let records: Vec<Record> = raw
        .records
        .into_iter()
        .filter(|r| r.state != "clear")
        .collect();
    let rep = representative(&records);

    // Two-level detection: the reported program name first, then argv0.
    let reported_app = rep
        .and_then(|r| r.effective_app.clone().or_else(|| r.app.clone()))
        .or_else(|| {
            records
                .iter()
                .find_map(|r| r.effective_app.clone().or_else(|| r.app.clone()))
        });
    let argv0 = raw.argv0.clone();
    let proc_name = raw.name.clone();

    let app = match (&reported_app, &argv0) {
        (Some(a), _) if matcher.is_agent(a) => a.clone(),
        (_, Some(a)) if matcher.is_agent(a) => a.clone(),
        (Some(a), _) => a.clone(),
        (None, Some(a)) => a.clone(),
        (None, None) => return None,
    };
    let detected = match (&reported_app, &argv0) {
        (Some(a), _) if matcher.is_agent(a) => "program_status",
        (_, Some(a)) if matcher.is_agent(a) => "process",
        _ => return None,
    };

    let state = rep.map(|r| r.state.clone());
    let lane = lane_for(state.as_deref()).to_string();

    Some(Card {
        host: host.to_string(),
        host_display: host_display.to_string(),
        session_id: raw.session_id,
        session: raw.session.unwrap_or_else(|| "session".into()),
        window: raw.window,
        block_id: raw.block_id,
        block: raw.block,
        app,
        cwd: raw.cwd,
        argv0,
        proc_name,
        state,
        lane,
        kind: rep.and_then(|r| r.kind.clone()),
        msg: rep.and_then(|r| r.msg.clone()),
        title: rep.and_then(|r| r.title.clone()),
        progress: rep.and_then(|r| r.progress),
        owner: rep.and_then(|r| r.owner.clone()),
        updated_at: rep.and_then(|r| r.updated_at.clone()),
        detected: detected.to_string(),
        record_count: records.len(),
    })
}

/// Order cards for display: lane order, then newest report first.
pub fn sort_cards(cards: &mut [Card]) {
    cards.sort_by(|a, b| {
        let la = LANES.iter().position(|l| *l == a.lane).unwrap_or(99);
        let lb = LANES.iter().position(|l| *l == b.lane).unwrap_or(99);
        la.cmp(&lb)
            .then_with(|| {
                b.updated_at
                    .as_deref()
                    .unwrap_or("")
                    .cmp(a.updated_at.as_deref().unwrap_or(""))
            })
            .then_with(|| a.session.cmp(&b.session))
    });
}

/// Hosts whose status is merged into one board. The home server has an empty
/// label in `rex hosts --json`; `local` is the internal key for it.
pub fn display_host(host: &str) -> String {
    if host.is_empty() || host == "local" {
        "本机".into()
    } else {
        host.to_string()
    }
}

pub fn host_key(label: &str) -> String {
    if label.is_empty() {
        "local".into()
    } else {
        label.to_string()
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_values_parse_and_clamp() {
        assert_eq!(parse_refresh_ms("500ms"), Some(500));
        assert_eq!(parse_refresh_ms("5s"), Some(5_000));
        assert_eq!(
            parse_refresh_ms("5"),
            Some(5_000),
            "a bare number is seconds"
        );
        assert_eq!(parse_refresh_ms("2.5m"), Some(150_000));
        assert_eq!(parse_refresh_ms("1h"), Some(3_600_000));
        assert_eq!(
            parse_refresh_ms("10ms"),
            Some(500),
            "clamped up to the floor"
        );
        assert_eq!(
            parse_refresh_ms("9h"),
            Some(3_600_000),
            "clamped down to the cap"
        );
        assert_eq!(parse_refresh_ms("0"), None);
        assert_eq!(parse_refresh_ms("-5s"), None);
        assert_eq!(parse_refresh_ms("abc"), None);
        assert_eq!(parse_refresh_ms(""), None);
        assert_eq!(parse_refresh_ms("inf"), None);
    }

    #[test]
    fn lanes_map_every_reported_state() {
        assert_eq!(lane_for(Some("working")), "working");
        assert_eq!(lane_for(Some("blocked")), "needs");
        assert_eq!(lane_for(Some("error")), "failed");
        assert_eq!(lane_for(Some("done")), "done");
        assert_eq!(lane_for(Some("idle")), "done");
        assert_eq!(lane_for(Some("clear")), "unknown");
        assert_eq!(lane_for(None), "unknown");
    }

    fn rec(state: &str, at: &str) -> Record {
        Record {
            state: state.to_string(),
            updated_at: Some(at.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn representative_prefers_what_needs_a_human_then_the_newest() {
        let r = vec![
            rec("working", "2026-01-01T00:00:01Z"),
            rec("blocked", "2026-01-01T00:00:02Z"),
            rec("error", "2026-01-01T00:00:09Z"),
        ];
        assert_eq!(representative(&r).unwrap().state, "blocked");
        let r = vec![
            rec("working", "2026-01-01T00:00:01Z"),
            rec("working", "2026-01-01T00:00:05Z"),
        ];
        assert_eq!(
            representative(&r).unwrap().updated_at.as_deref(),
            Some("2026-01-01T00:00:05Z")
        );
        // `clear` never represents a card.
        let r = vec![rec("clear", "2026-01-01T00:00:09Z")];
        assert!(representative(&r).is_none());
    }

    fn card_at(block: &str, at: &str) -> Card {
        Card {
            host: "local".into(),
            host_display: "本机".into(),
            session_id: "s".into(),
            session: "s".into(),
            window: None,
            block_id: block.into(),
            block: None,
            app: "claude".into(),
            cwd: None,
            argv0: None,
            proc_name: None,
            state: Some("working".into()),
            lane: "working".into(),
            kind: None,
            msg: None,
            title: None,
            progress: None,
            owner: None,
            updated_at: Some(at.into()),
            detected: "program_status".into(),
            record_count: 1,
        }
    }

    #[test]
    fn sort_cards_orders_by_lane_then_newest() {
        let mut cards = vec![
            card_at("done-old", "2026-01-01T00:00:01Z"),
            card_at("work-a", "2026-01-01T00:00:09Z"),
            card_at("work-b", "2026-01-02T00:00:01Z"),
        ];
        cards[0].lane = "done".into();
        cards[0].state = Some("done".into());
        sort_cards(&mut cards);
        // working comes before done, and inside a lane the newest is first.
        assert_eq!(cards[0].block_id, "work-b");
        assert_eq!(cards[1].block_id, "work-a");
        assert_eq!(cards[2].block_id, "done-old");
    }

    #[test]
    fn lua_empty_tables_decode_as_empty_lists() {
        // Lua has no empty array: `{}` arrives as a JSON object, not a list.
        #[derive(Deserialize)]
        struct Blk {
            #[serde(default, deserialize_with = "lenient_vec")]
            records: Vec<Record>,
        }
        let blk: Blk = serde_json::from_str(r#"{"records": {}}"#).unwrap();
        assert!(blk.records.is_empty());
        let blk: Blk = serde_json::from_str(r#"{"records": null}"#).unwrap();
        assert!(blk.records.is_empty());
        let blk: Blk = serde_json::from_str(r#"{"records": [{"state":"working"}]}"#).unwrap();
        assert_eq!(blk.records.len(), 1);
        let blk: Blk = serde_json::from_str(r#"{}"#).unwrap();
        assert!(blk.records.is_empty());
        // Anything else is still an error, not silently empty.
        assert!(serde_json::from_str::<Blk>(r#"{"records": 5}"#).is_err());
    }

    #[test]
    fn matcher_finds_agents_by_app_then_process() {
        let m = AgentMatcher::new(&[]);
        assert!(m.is_agent("claude"));
        assert!(m.is_agent("codex"));
        assert!(m.is_agent("/opt/homebrew/bin/pi"));
        assert!(!m.is_agent("vim"));
        assert!(!m.is_agent(""));
    }
}
