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

use std::collections::{HashMap, HashSet};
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
    /// When the last successful scan finished; 0 before the first one.
    scanned_at: u64,
    /// A host that stops answering keeps its last cards for this long so a
    /// reconnect blip does not empty a lane, then they are dropped: a board
    /// that shows live state must not keep showing agents that may be gone.
    last_ok_at: u64,
}

/// How long a failed host keeps showing its last snapshot.
const STALE_GRACE_MS: u64 = 120_000;

/// Floor on the time between two scan *starts* for the same host. An event
/// starts a scan immediately, so without this a host whose agents report in a
/// steady stream would spawn `rex do` back to back for ever. Well under the
/// default 15s refresh, so a normal state change is unaffected.
const MIN_SCAN_GAP: u64 = 1_000;

fn new_runtime(key: String) -> HostRuntime {
    HostRuntime {
        key,
        cards: Vec::new(),
        ok: false,
        error: None,
        latency_ms: 0,
        scanned_at: 0,
        last_ok_at: 0,
    }
}

pub struct Collector {
    matcher: Arc<AgentMatcher>,
    /// How often each host is rescanned to heal a missed event. Read on every
    /// loop iteration so `set_refresh_ms` takes effect without a restart.
    poll_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Wakes every sleeping scanner so a new interval (or a removed host) is
    /// noticed at once instead of after the old interval elapses.
    wake: Arc<tokio::sync::Notify>,
    state: Arc<RwLock<BoardState>>,
    tx: broadcast::Sender<String>,
    /// One entry per aggregated host. Grows and shrinks when the host set
    /// changes live; each scanner holds its own entry and exits when it is
    /// removed from this list.
    rtx: Arc<RwLock<Vec<Arc<RwLock<HostRuntime>>>>>,
}

impl Collector {
    pub fn new(
        hosts: Vec<String>,
        extra_agents: &[String],
        refresh_ms: u64,
        tx: broadcast::Sender<String>,
    ) -> Arc<Self> {
        let rtx: Vec<Arc<RwLock<HostRuntime>>> = hosts
            .iter()
            .map(|h| Arc::new(RwLock::new(new_runtime(host_key(h)))))
            .collect();
        let refresh_ms = clamp_refresh_ms(refresh_ms);
        let me = Arc::new(Self {
            matcher: Arc::new(AgentMatcher::new(extra_agents)),
            poll_ms: Arc::new(std::sync::atomic::AtomicU64::new(refresh_ms)),
            wake: Arc::new(tokio::sync::Notify::new()),
            state: Arc::new(RwLock::new(BoardState::default())),
            tx,
            rtx: Arc::new(RwLock::new(rtx)),
        });
        me.set_refresh_ms(refresh_ms);
        me
    }

    pub fn state(&self) -> BoardState {
        self.state.read().unwrap().clone()
    }

    pub fn refresh_ms(&self) -> u64 {
        self.poll_ms.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Change the rescan interval for every host, now and on later ticks, and
    /// push the new value to connected clients. Sleeping scanners are woken so
    /// the new interval applies immediately rather than after the old one.
    pub fn set_refresh_ms(&self, ms: u64) -> u64 {
        let ms = clamp_refresh_ms(ms);
        self.poll_ms.store(ms, std::sync::atomic::Ordering::Relaxed);
        self.state.write().unwrap().refresh_ms = ms;
        self.wake.notify_waiters();
        self.republish();
        ms
    }

    /// Replace the aggregated host set live. New hosts start scanning at once,
    /// removed hosts stop and leave the board, and a host that stays keeps its
    /// cards so its lanes do not blink.
    pub fn set_hosts(self: &Arc<Self>, hosts: Vec<String>) {
        let mut seen = HashSet::new();
        let wanted: Vec<String> = hosts
            .iter()
            .map(|h| host_key(h))
            .filter(|h| seen.insert(h.clone()))
            .collect();

        {
            let mut list = self.rtx.write().unwrap();
            list.retain(|rt| wanted.contains(&rt.read().unwrap().key));
        }
        for key in wanted {
            let mut list = self.rtx.write().unwrap();
            if list.iter().any(|rt| rt.read().unwrap().key == key) {
                continue;
            }
            let rt = Arc::new(RwLock::new(new_runtime(key.clone())));
            list.push(Arc::clone(&rt));
            drop(list);
            self.start_host(key, rt);
        }
        self.wake.notify_waiters();
        self.republish();
    }

    fn start_host(self: &Arc<Self>, key: String, rt: Arc<RwLock<HostRuntime>>) {
        let me = Arc::clone(self);
        tokio::spawn(async move { me.scan_loop(key, rt).await });
    }

    /// Start one scanner + one event watcher per host and return immediately.
    pub fn spawn(self: &Arc<Self>) {
        let entries: Vec<(String, Arc<RwLock<HostRuntime>>)> = {
            let list = self.rtx.read().unwrap();
            list.iter()
                .map(|rt| (rt.read().unwrap().key.clone(), Arc::clone(rt)))
                .collect()
        };
        for (key, rt) in entries {
            self.start_host(key, rt);
        }
    }

    async fn scan_loop(self: Arc<Self>, key: String, rt: Arc<RwLock<HostRuntime>>) {
        // The CLI host argument: `local` means "no -S flag".
        let host_arg = if key == "local" {
            "local".to_string()
        } else {
            key.clone()
        };
        let (trig_tx, mut trig_rx) = mpsc::channel::<()>(8);

        // Watcher: turns a Rex event stream into "rescan soon" triggers. It is
        // tied to this scanner's lifetime by the same `alive` check, so a host
        // removed from the board stops its stream too.
        {
            let host = host_arg.clone();
            let trig_tx = trig_tx.clone();
            let me = Arc::clone(&self);
            let rt = Arc::clone(&rt);
            let key = key.clone();
            tokio::spawn(async move {
                loop {
                    if !me.host_alive(&rt) {
                        return;
                    }
                    let res = watch_events(&host, trig_tx.clone()).await;
                    me.log(
                        &host,
                        false,
                        &format!("watch {key} ended"),
                        format!("[watch {key}] stream ended: {res:?}"),
                    );
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            });
        }

        let mut first = true;
        let mut followup = false;
        let mut last_scan: Option<Instant> = None;
        loop {
            if !self.host_alive(&rt) {
                return;
            }
            if first {
                first = false;
            } else if followup {
                // Events that arrived while the last snapshot was in flight.
                // They are already stale by the time the snapshot returns, so
                // collapse the whole burst into one more scan instead of one
                // scan per event. A host that reports continuously must not
                // become a tight loop of `rex do`, so two scan starts are never
                // closer than MIN_SCAN_GAP.
                followup = false;
                while trig_rx.try_recv().is_ok() {}
                if let Some(at) = last_scan {
                    let gap = Duration::from_millis(MIN_SCAN_GAP);
                    if let Some(rest) = gap.checked_sub(at.elapsed()) {
                        tokio::time::sleep(rest).await;
                        while trig_rx.try_recv().is_ok() {}
                    }
                }
            } else {
                let wait = Duration::from_millis(self.refresh_ms());
                // Wait for a reason to scan: the timer, an event burst, or a
                // refresh/host change that should take effect right now. An
                // event starts the scan at once — the old build slept 120ms
                // first to batch events, which simply added that much latency
                // to every real state change; the batching now happens after
                // the scan (see `followup`), where it costs nothing.
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {}
                    _ = self.wake.notified() => {}
                    _ = trig_rx.recv() => {}
                }
            }

            let started = Instant::now();
            last_scan = Some(started);
            let result = snapshot(&host_arg, Arc::clone(&self.matcher)).await;
            let latency = started.elapsed().as_millis() as u64;
            if !self.host_alive(&rt) {
                return; // removed while the scan was in flight
            }

            match result {
                Ok(cards) => {
                    self.log(
                        &host_arg,
                        true,
                        &format!("scan {key} ok"),
                        format!("[scan {key}] {} agent(s) in {latency}ms", cards.len()),
                    );
                    let mut w = rt.write().unwrap();
                    w.cards = cards;
                    w.ok = true;
                    w.error = None;
                    w.latency_ms = latency;
                    w.scanned_at = now_ms();
                    w.last_ok_at = w.scanned_at;
                }
                Err(err) => {
                    self.log(
                        &host_arg,
                        false,
                        &format!("scan {key} failed: {err}"),
                        format!("[scan {key}] failed in {latency}ms: {err}"),
                    );
                    let now = now_ms();
                    let mut w = rt.write().unwrap();
                    w.ok = false;
                    w.error = Some(err);
                    w.scanned_at = now;
                    // Keep the last snapshot for a grace period, then let it
                    // go: stale agents must not linger on a live board forever.
                    if now.saturating_sub(w.last_ok_at) > STALE_GRACE_MS {
                        w.cards.clear();
                    }
                }
            }
            self.republish();

            // Anything that queued up during the snapshot gets one fresh scan.
            if coalesce_triggers(&mut trig_rx) {
                followup = true;
            }
        }
    }

    /// False once this host has been removed from the aggregated set.
    fn host_alive(&self, rt: &Arc<RwLock<HostRuntime>>) -> bool {
        let key = rt.read().unwrap().key.clone();
        self.rtx
            .read()
            .unwrap()
            .iter()
            .any(|other| other.read().unwrap().key == key)
    }

    /// Rate-limited scanner log: a host that fails every scan must not fill
    /// the log file with the same line. `sig` says what happened in a form
    /// that does not include timings, so repeated identical results are
    /// thinned to one line a minute (successes) or one every five minutes
    /// (failures), while a change is always logged at once.
    fn log(&self, host: &str, ok: bool, sig: &str, msg: String) {
        static LAST: std::sync::OnceLock<std::sync::Mutex<HashMap<String, (String, u64)>>> =
            std::sync::OnceLock::new();
        let table = LAST.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
        let min_gap = if ok { 60_000 } else { 300_000 };
        let key = if host.is_empty() { "local" } else { host };
        let now = now_ms();
        let mut t = table.lock().unwrap();
        let entry = t
            .entry(key.to_string())
            .or_insert_with(|| (String::new(), 0));
        if entry.0 == sig && now.saturating_sub(entry.1) < min_gap {
            return;
        }
        *entry = (sig.to_string(), now);
        drop(t);
        eprintln!("{msg}");
    }

    fn republish(&self) {
        let mut hosts = Vec::new();
        let mut cards = Vec::new();
        let now = now_ms();
        for rt in self.rtx.read().unwrap().iter() {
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
            schema: crate::SCHEMA,
            generated_at: now,
            refresh_ms: self.refresh_ms(),
            hosts,
            cards,
            paused: false,
            selected: None,
            notice: None,
            notice_bad: false,
        };
        let json = serde_json::to_string(&state).unwrap_or_else(|_| "{}".into());
        *self.state.write().unwrap() = state;
        let _ = self.tx.send(json);
    }
}

/// A `rex` child with the terminal-pane environment stripped.
///
/// Rex injects `REX_BLOCK` (and `REX_SESSION`) into every terminal pane it
/// spawns. When the board is started from such a pane it inherits them, and
/// `rex do -` then treats the inherited block as the default target — which
/// fails with "block target default is ambiguous" as soon as the local server
/// has more than one session. The board always names its target explicitly, so
/// these variables must not leak into any child.
pub(crate) fn rex_command(host: &str, rest: &[&str]) -> Command {
    let mut cmd = Command::new(rex_bin());
    cmd.args(rex_args(host, rest));
    rex_env_clean(&mut cmd);
    cmd
}

/// Strip inherited block/session pinning from a `rex` child.
pub(crate) fn rex_env_clean<T: RexCommandEnv>(cmd: &mut T) {
    cmd.remove_env("REX_BLOCK");
    cmd.remove_env("REX_SESSION");
    cmd.remove_env("REX_WINDOW");
}

/// Thin shim so `rex_env_clean` works for both `std` and `tokio` Commands.
pub(crate) trait RexCommandEnv {
    fn remove_env(&mut self, key: &str) -> &mut Self;
}

impl RexCommandEnv for Command {
    fn remove_env(&mut self, key: &str) -> &mut Self {
        Command::env_remove(self, key)
    }
}

impl RexCommandEnv for std::process::Command {
    fn remove_env(&mut self, key: &str) -> &mut Self {
        std::process::Command::env_remove(self, key)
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
    let mut child = rex_command(host, &["do", "-", "--json"])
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

/// Drain every queued event trigger. Returns true when at least one event
/// arrived while a snapshot was in flight, which is the signal to run exactly
/// one follow-up scan — a burst of twenty events is still one scan.
fn coalesce_triggers(rx: &mut mpsc::Receiver<()>) -> bool {
    let mut any = false;
    while rx.try_recv().is_ok() {
        any = true;
    }
    any
}

/// Stream server events and ping the scanner whenever something about a
/// program's status changed. Runs until the stream dies; the caller restarts it.
async fn watch_events(host: &str, trig: mpsc::Sender<()>) -> Result<(), String> {
    let mut child = rex_command(host, &["events", "--all", "--json"])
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

    let out = rex_command("local", &["hosts", "--json"])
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_args_adds_a_server_only_for_remote_hosts() {
        assert_eq!(rex_args("local", &["do", "-"]), vec!["do", "-"]);
        assert_eq!(rex_args("", &["do", "-"]), vec!["do", "-"]);
        assert_eq!(
            rex_args("remote-vm", &["do", "-"]),
            vec!["-S", "remote-vm", "do", "-"]
        );
    }

    /// The follow-up scan is a rate-limited rescan, not an unbounded loop: two
    /// scan starts are never closer than MIN_SCAN_GAP.
    #[test]
    fn the_scan_floor_is_well_under_the_default_refresh() {
        // The floor must not delay a real change, and must be a real floor:
        // one remote `rex do` costs ~370ms.
        const { assert!(MIN_SCAN_GAP < 15_000) };
        const { assert!(MIN_SCAN_GAP >= 500) };
    }

    /// A burst of events is one scan, not one scan per event: everything that
    /// queued up while a snapshot was in flight is drained by a single
    /// follow-up scan.
    #[tokio::test]
    async fn a_burst_of_triggers_collapses_into_one_followup_scan() {
        let (tx, mut rx) = mpsc::channel::<()>(8);
        assert!(
            !coalesce_triggers(&mut rx),
            "a quiet channel means no rescan"
        );

        for _ in 0..5 {
            tx.try_send(()).unwrap();
        }
        assert!(coalesce_triggers(&mut rx), "a burst means one rescan");
        // The drain is complete: the next check must see nothing left, or the
        // scanner would run a second follow-up for the same batch.
        assert!(!coalesce_triggers(&mut rx));
    }

    /// A board started from a Rex terminal pane inherits REX_BLOCK/REX_SESSION,
    /// which makes `rex do -` target that pane's block and fail with "block
    /// target default is ambiguous" when several sessions exist. Every rex
    /// child must have those stripped.
    #[test]
    fn rex_children_do_not_inherit_a_pane_block_target() {
        unsafe {
            std::env::set_var("REX_BLOCK", "block:deadbeef");
            std::env::set_var("REX_SESSION", "session:deadbeef");
        }
        let local = rex_command("local", &["do", "-", "--json"]);
        let remote = rex_command("remote-vm", &["do", "-", "--json"]);
        unsafe {
            std::env::remove_var("REX_BLOCK");
            std::env::remove_var("REX_SESSION");
        }
        for cmd in [local, remote] {
            let removed: Vec<String> = cmd
                .as_std()
                .get_envs()
                .filter(|(_, v)| v.is_none())
                .map(|(k, _)| k.to_string_lossy().to_string())
                .collect();
            for key in ["REX_BLOCK", "REX_SESSION", "REX_WINDOW"] {
                assert!(removed.iter().any(|k| k == key), "{key} not removed");
            }
        }
    }

    #[test]
    fn event_filter_keeps_only_status_and_structure_events() {
        let keep = [
            r#"{"type":"session_created"}"#,
            r#"{"type":"session_destroyed"}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"program_status_changed"}}}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"program_status_removed"}}}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"process_changed"}}}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"block_event","payload":{"name":"block_created"}}}}"#,
        ];
        for line in keep {
            assert!(event_is_relevant(line.as_bytes()), "kept {line}");
        }
        let drop = [
            r#"{"type":"heartbeat"}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"window_title_changed"}}}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"block_event","payload":{"name":"block_output"}}}}"#,
            r#"{"type":"session_event","payload":{"event":{"type":"unknown_event"}}}"#,
            r#"not json"#,
            r#"{}"#,
        ];
        for line in drop {
            assert!(!event_is_relevant(line.as_bytes()), "dropped {line}");
        }
    }

    #[test]
    fn a_new_host_starts_empty_and_unreachable() {
        let rt = new_runtime("local".into());
        assert_eq!(rt.key, "local");
        assert!(!rt.ok);
        assert_eq!(rt.last_ok_at, 0);
        assert_eq!(rt.scanned_at, 0);
        assert!(rt.cards.is_empty());
    }
}
