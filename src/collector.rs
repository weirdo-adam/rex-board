//! Collects live agent status from Rex, one `rex` CLI process per host.
//!
//! Two things run per host:
//!
//! * A **watcher** streaming `rex events --all --json`, so a status report
//!   reaches the board within a couple of hundred milliseconds.
//! * A **scanner** that takes a whole snapshot with one `rex do` Lua script.
//!   It runs when the watcher sees something relevant, and on a slow timer so
//!   a missed event or a wedged stream heals itself.
//!
//! Nothing is persisted: the state lives in memory and the board always
//! answers from the newest snapshot.

use std::collections::HashSet;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// The `rex` CLI to shell out to.
///
/// The board is often started from a Rex action, and on macOS the Rex app runs
/// with launchd's minimal `PATH` (`/usr/bin:/bin:/usr/sbin:/sbin`) — the CLI
/// only exists inside the app bundle there. So `rex` cannot simply be looked up
/// on `PATH`: check the explicit override, then `PATH`, then the known bundle
/// locations. The result is passed down to children via `REX_BOARD_REX`.
pub fn rex_bin() -> String {
    static CACHE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHE.get_or_init(resolve_rex).clone()
}

fn resolve_rex() -> String {
    if let Some(v) = std::env::var_os("REX_BOARD_REX") {
        let v = v.to_string_lossy().trim().to_string();
        if !v.is_empty() {
            return v;
        }
    }

    let which = if cfg!(windows) { "rex.exe" } else { "rex" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(which);
            if cand.is_file() {
                return cand.display().to_string();
            }
        }
    }

    for cand in bundle_candidates() {
        if cand.is_file() {
            return cand.display().to_string();
        }
    }
    "rex".to_string()
}

/// Places the Rex CLI lives on macOS, newest bundle layout first.
fn bundle_candidates() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        out.push(
            home.join(
                "Library/Application Support/com.superlogical.rex/RexServer/Versions/Current",
            )
            .join("Rex Server.app/Contents/MacOS/rex"),
        );
        out.push(
            home.join("Library/Application Support/com.superlogical.rex/RexServer")
                .join("Rex Server.app/Contents/MacOS/rex"),
        );
    }
    out.push(
        std::path::PathBuf::from("/Applications/Rex.app/Contents/Helpers/Rex Server.rex")
            .join("Contents/MacOS/rex"),
    );
    out
}

use tokio::sync::broadcast;
use tokio::sync::mpsc;

use crate::model::{
    card_from_block, clamp_refresh_ms, display_host, host_key, now_ms, sort_cards, AgentMatcher,
    BoardState, Card, HostStatus, RawBlock,
};

/// The snapshot script. It walks every session, attaches (the server refuses
/// `session.view` / `list_blocks` on an unattached stream), and reports the
/// program status plus the foreground process for every terminal block.
const SNAPSHOT_LUA: &str = r#"
local sl = rex.call("session.list", {})
local out = {}
for _, s in ipairs((sl and sl.sessions) or {}) do
  local sid = s.session_id
  rex.session.attach{ session_id = sid }
  local wins = {}
  local view = rex.session.view{ session_id = sid }
  for _, w in ipairs((view and view.windows) or {}) do
    for _, layer in ipairs(w.layers or {}) do
      for _, b in ipairs(layer.blocks or {}) do
        wins[b.block_id] = w.label
      end
    end
  end
  local bl = rex.session.list_blocks{ session_id = sid }
  for _, b in ipairs((bl and bl.blocks) or {}) do
    local bid = b.block_id
    local ok, ps = pcall(function()
      return rex.block.call("com.superlogical.terminal", "program_status", { session_id = sid, block_id = bid })
    end)
    local ok2, proc = pcall(function()
      return rex.block.call("com.superlogical.terminal", "process", { session_id = sid, block_id = bid })
    end)
    local fg = ok2 and proc and proc.foreground or nil
    out[#out + 1] = {
      session_id = sid,
      session = s.label,
      window = wins[bid],
      block_id = bid,
      block = b.label,
      argv0 = fg and fg.argv0 or nil,
      name = fg and fg.name or nil,
      cwd = fg and fg.cwd or nil,
      records = (ok and ps and ps.records) or {},
    }
  end
end
return out
"#;

/// Event names that mean some card may have appeared, changed or vanished.
const WATCH_EVENTS: &[&str] = &[
    "program_status_changed",
    "program_status_removed",
    "program_resume_changed",
    "process_changed",
    "pwd_changed",
    "child_exited",
    "session_created",
    "session_destroyed",
    "session_label_changed",
    "window_label_changed",
    "block_created",
    "block_closed",
];

struct HostRuntime {
    key: String,
    cards: Vec<Card>,
    ok: bool,
    error: Option<String>,
    latency_ms: u64,
    scanned_at: u64,
}

pub struct Collector {
    hosts: Vec<String>,
    matcher: Arc<AgentMatcher>,
    /// How often each host is rescanned to heal a missed event. Read on every
    /// loop iteration so `set_refresh_ms` takes effect without a restart.
    poll_ms: Arc<std::sync::atomic::AtomicU64>,
    state: Arc<RwLock<BoardState>>,
    tx: broadcast::Sender<String>,
    rtx: Vec<Arc<RwLock<HostRuntime>>>,
}

impl Collector {
    pub fn new(
        hosts: Vec<String>,
        extra_agents: &[String],
        refresh_ms: u64,
        tx: broadcast::Sender<String>,
    ) -> Arc<Self> {
        let rtx = hosts
            .iter()
            .map(|h| {
                Arc::new(RwLock::new(HostRuntime {
                    key: host_key(h),
                    cards: Vec::new(),
                    ok: false,
                    error: None,
                    latency_ms: 0,
                    scanned_at: 0,
                }))
            })
            .collect();
        let refresh_ms = clamp_refresh_ms(refresh_ms);
        let initial = BoardState {
            refresh_ms,
            ..Default::default()
        };
        Arc::new(Self {
            hosts,
            matcher: Arc::new(AgentMatcher::new(extra_agents)),
            poll_ms: Arc::new(std::sync::atomic::AtomicU64::new(refresh_ms)),
            state: Arc::new(RwLock::new(initial)),
            tx,
            rtx,
        })
    }

    pub fn state(&self) -> BoardState {
        self.state.read().unwrap().clone()
    }

    pub fn refresh_ms(&self) -> u64 {
        self.poll_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Change the rescan interval for every host, now and on later ticks, and
    /// push the new value to connected clients.
    pub fn set_refresh_ms(&self, ms: u64) -> u64 {
        let ms = clamp_refresh_ms(ms);
        self.poll_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        self.state.write().unwrap().refresh_ms = ms;
        self.republish();
        ms
    }

    /// Start one scanner + one event watcher per host and return immediately.
    pub fn spawn(self: &Arc<Self>) {
        for (idx, host) in self.hosts.clone().into_iter().enumerate() {
            let me = Arc::clone(self);
            let rt = Arc::clone(&self.rtx[idx]);
            tokio::spawn(async move { me.scan_loop(host, rt).await });
        }
    }

    async fn scan_loop(self: Arc<Self>, host: String, rt: Arc<RwLock<HostRuntime>>) {
        let (trig_tx, mut trig_rx) = mpsc::channel::<()>(8);

        // Watcher: turns a Rex event stream into "rescan soon" triggers.
        {
            let host = host.clone();
            let trig_tx = trig_tx.clone();
            tokio::spawn(async move {
                loop {
                    let res = watch_events(&host, trig_tx.clone()).await;
                    eprintln!("[watch {}] stream ended: {:?}", display_host(&host), res);
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            });
        }

        // The first scan runs immediately; after that, sleep until the next
        // timer tick or event burst. The sleep is recomputed each round, so a
        // changed refresh interval takes effect without restarting the loop.
        let mut first = true;

        loop {
            if first {
                first = false;
            } else {
                let wait = Duration::from_millis(self.refresh_ms());
                // Wait for a reason to scan: the timer, or an event burst.
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = trig_rx.recv() => {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        while trig_rx.try_recv().is_ok() {}
                    }
                }
            }

            let started = Instant::now();
            let result = snapshot(&host, Arc::clone(&self.matcher)).await;
            let latency = started.elapsed().as_millis() as u64;

            match result {
                Ok(cards) => {
                    eprintln!(
                        "[scan {}] {} agent(s) in {}ms",
                        display_host(&host),
                        cards.len(),
                        latency
                    );
                    {
                        let mut w = rt.write().unwrap();
                        w.cards = cards;
                        w.ok = true;
                        w.error = None;
                        w.latency_ms = latency;
                        w.scanned_at = now_ms();
                    }
                }
                Err(err) => {
                    eprintln!(
                        "[scan {}] failed in {}ms: {}",
                        display_host(&host),
                        latency,
                        err
                    );
                    let mut w = rt.write().unwrap();
                    w.ok = false;
                    w.error = Some(err);
                }
            }
            self.republish();
        }
    }

    fn republish(&self) {
        let mut hosts = Vec::new();
        let mut cards = Vec::new();
        for rt in &self.rtx {
            let w = rt.read().unwrap();
            hosts.push(HostStatus {
                host: w.key.clone(),
                display: display_host(&w.key),
                ok: w.ok,
                error: w.error.clone(),
                cards: w.cards.len(),
                latency_ms: w.latency_ms,
                scanned_at: w.scanned_at,
            });
            cards.extend(w.cards.iter().cloned());
        }
        sort_cards(&mut cards);
        let state = BoardState {
            generated_at: now_ms(),
            refresh_ms: self.refresh_ms(),
            hosts,
            cards,
        };
        let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".into());
        *self.state.write().unwrap() = state;
        let _ = self.tx.send(json);
    }
}

fn rex_args(host: &str, rest: &[&str]) -> Vec<String> {
    let mut args = Vec::new();
    if !host.is_empty() && host != "local" {
        args.push("-S".to_string());
        args.push(host.to_string());
    }
    args.extend(rest.iter().map(|s| s.to_string()));
    args
}

async fn snapshot(host: &str, matcher: Arc<AgentMatcher>) -> Result<Vec<Card>, String> {
    let args = rex_args(host, &["do", "-", "--json"]);
    let mut child = Command::new(rex_bin())
        .args(&args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot run rex: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        stdin
            .write_all(SNAPSHOT_LUA.as_bytes())
            .await
            .map_err(|e| format!("cannot write script: {e}"))?;
        drop(stdin);
    }

    let timeout = if host.is_empty() || host == "local" {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(40)
    };

    let out = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(format!("rex failed: {e}")),
        Err(_) => return Err(format!("rex timed out after {}s", timeout.as_secs())),
    };

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "rex do exited with {}: {}",
            out.status.code().unwrap_or(-1),
            first_line(&err)
        ));
    }

    let blocks: Vec<RawBlock> = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("unexpected snapshot output: {e}"))?;

    let key = host_key(host);
    let disp = display_host(&key);
    let mut cards: Vec<Card> = blocks
        .into_iter()
        .filter_map(|b| card_from_block(&key, &disp, b, &matcher))
        .collect();
    sort_cards(&mut cards);
    Ok(cards)
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
        .trim()
        .to_string()
}

/// Stream server events and ping the scanner whenever something about a
/// program's status changed. Runs until the stream dies; the caller restarts it.
async fn watch_events(host: &str, trig: mpsc::Sender<()>) -> Result<(), String> {
    let args = rex_args(host, &["events", "--all", "--json"]);
    let mut child = Command::new(rex_bin())
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot run rex: {e}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "rex events has no stdout".to_string())?;

    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    loop {
        let n = stdout
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            let status = child.wait().await.ok();
            return Err(match status {
                Some(s) => format!("eof (exit {:?})", s.code()),
                None => "eof".into(),
            });
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            if event_is_relevant(&line) {
                let _ = trig.try_send(());
            }
        }
        // Bound memory if the stream never gives us a newline.
        if buf.len() > 4 * 1024 * 1024 {
            buf.clear();
        }
    }
}

/// A line of `rex events --all --json` is relevant when it reports a program
/// status change or a structural change that could add or remove a card.
fn event_is_relevant(line: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(line) else {
        return false;
    };
    let Some(kind) = v.get("type").and_then(|t| t.as_str()) else {
        return false;
    };
    if kind == "session_created" || kind == "session_destroyed" {
        return true;
    }
    // session_event -> {session_id, event: {type, payload}}
    if kind != "session_event" {
        return false;
    }
    let inner = v
        .get("payload")
        .and_then(|p| p.get("event"))
        .and_then(|e| e.get("type"))
        .and_then(|t| t.as_str())
        .unwrap_or("");
    if WATCH_EVENTS.contains(&inner) {
        return true;
    }
    if inner == "block_event" {
        let name = v
            .get("payload")
            .and_then(|p| p.get("event"))
            .and_then(|e| e.get("payload"))
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("");
        return WATCH_EVENTS.contains(&name);
    }
    false
}

/// Discover the hosts to aggregate. `rex hosts --json` lists the stored hosts;
/// the home server is always included as `local`.
pub async fn discover_hosts(extra: &[String]) -> Vec<String> {
    let mut hosts: Vec<String> = vec!["local".into()];
    let mut seen: HashSet<String> = HashSet::from(["local".to_string()]);

    for e in extra {
        let key = host_key(e);
        if seen.insert(key.clone()) {
            hosts.push(key);
        }
    }

    let out = Command::new(rex_bin())
        .args(["hosts", "--json"])
        .output()
        .await;
    if let Ok(o) = out {
        if o.status.success() {
            if let Ok(v) = serde_json::from_slice::<Value>(&o.stdout) {
                if let Some(list) = v.get("hosts").and_then(|h| h.as_array()) {
                    for item in list {
                        let label = item
                            .get("host")
                            .and_then(|h| h.get("label"))
                            .and_then(|l| l.as_str())
                            .unwrap_or("");
                        let label = label.trim();
                        if label.is_empty() {
                            continue;
                        }
                        let key = host_key(label);
                        if seen.insert(key.clone()) {
                            hosts.push(key);
                        }
                    }
                }
            }
        }
    }
    hosts
}
