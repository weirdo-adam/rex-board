//! rex-board: a live agent status board for Rex.
//!
//! `rex-board serve` collects program status over the rex CLI, keeps it in
//! memory, and serves a small board UI on 127.0.0.1. `rex-board install`
//! registers a Rex action so the command palette can start and open it.

mod collector;
mod model;
mod panel;

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State as AxumState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

use collector::Collector;
use model::{clamp_refresh_ms, parse_refresh_ms, BoardState, DEFAULT_REFRESH_MS};

const DEFAULT_PORT: u16 = 4737;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const INDEX_HTML: &str = include_str!("web/index.html");
const ACTION_LUA: &str = include_str!("rex_board.lua");

/// Label of the Lua file installed into the Rex config directory, without
/// the extension: `require("rex_board")` loads it.
const LUA_MODULE: &str = "rex_board";

#[derive(Clone)]
struct AppState {
    collector: Arc<Collector>,
    tx: broadcast::Sender<String>,
    port: u16,
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("serve");

    let rest = &args[args.len().min(1)..];
    let code = match cmd {
        "serve" => cmd_serve(rest).await,
        "ensure" | "open" => cmd_ensure(rest).await,
        "panel" => cmd_panel(rest).await,
        "refresh" => cmd_refresh(rest).await,
        "install" => cmd_install(rest).await,
        "uninstall" => cmd_uninstall(rest).await,
        "status" => cmd_status(rest).await,
        "version" | "--version" | "-V" => {
            println!("rex-board {VERSION}");
            0
        }
        "help" | "--help" | "-h" => {
            print_help();
            0
        }
        other => {
            eprintln!("rex-board: unknown command {other:?}\n");
            print_help();
            2
        }
    };
    std::process::exit(code);
}

fn print_help() {
    println!(
        "rex-board {VERSION} — live agent status board for Rex

Usage:
  rex-board serve      [--port N] [--hosts a,b] [--extra-agents name,...] [--refresh VALUE]
      Run the board server in the foreground on 127.0.0.1.
      --refresh sets how often each host is rescanned (default 15s; e.g. 5s, 500ms, 2m).
  rex-board ensure     [--port N] [--refresh VALUE]
      Start the server in the background if it is not running, then print its URL.
  rex-board panel      [--port N] [--once]
      Draw the live board in this terminal, redrawing as the state changes.
      --once prints one frame and exits (useful for scripts and screenshots).
  rex-board install    [--port N]
      Install the Rex actions (command palette, `rex do board`, `rex do board_tab`,
      `rex do board_refresh`).
  rex-board uninstall
      Remove the installed actions from the Rex config.
  rex-board status     [--port N]
      Print whether a board server is running.
  rex-board refresh    [VALUE]
      Show the running server's rescan interval, or change it (e.g. 5s, 500ms, 2m).

Environment:
  REX_BOARD_PORT     port to listen on (default {DEFAULT_PORT})
  REX_BOARD_HOSTS    comma-separated Rex host labels to aggregate (default: all listed by `rex hosts`)
  REX_BOARD_AGENTS   comma-separated extra process names to treat as agents
  REX_BOARD_REFRESH  default rescan interval (e.g. 5s, 500ms, 2m; default 15s)"
    );
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
        if a == name {
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

fn port_flag(args: &[String]) -> u16 {
    flag(args, "--port")
        .and_then(|s| s.parse().ok())
        .or_else(|| {
            std::env::var("REX_BOARD_PORT")
                .ok()
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(DEFAULT_PORT)
}

/// `--refresh VALUE` or REX_BOARD_REFRESH, in milliseconds. An unparseable
/// value falls back to the default, so a bad env var never stops startup.
fn refresh_ms_flag(args: &[String]) -> u64 {
    let raw = flag(args, "--refresh")
        .or_else(|| flag(args, "--poll").map(|s| format!("{s}s")))
        .or_else(|| std::env::var("REX_BOARD_REFRESH").ok());
    raw.and_then(|s| parse_refresh_ms(&s))
        .unwrap_or(DEFAULT_REFRESH_MS)
}

fn split_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

// ─── serve ────────────────────────────────────────────────────────────────

async fn cmd_serve(args: &[String]) -> i32 {
    let port = port_flag(args);
    let hosts_arg = flag(args, "--hosts")
        .or_else(|| std::env::var("REX_BOARD_HOSTS").ok())
        .unwrap_or_default();
    let extra_agents = flag(args, "--extra-agents")
        .or_else(|| std::env::var("REX_BOARD_AGENTS").ok())
        .map(|s| split_list(&s))
        .unwrap_or_default();
    let refresh_ms = refresh_ms_flag(args);

    let explicit: Vec<String> = split_list(&hosts_arg);
    let hosts = if explicit.is_empty() {
        collector::discover_hosts(&[]).await
    } else {
        // Always aggregate the home server, plus whatever was named.
        let mut list = vec!["local".to_string()];
        for h in explicit {
            if h != "local" {
                list.push(h);
            }
        }
        list
    };

    let (tx, _) = broadcast::channel::<String>(64);
    let collector = Collector::new(hosts.clone(), &extra_agents, refresh_ms, tx.clone());
    collector.spawn();

    let state = AppState {
        collector: Arc::clone(&collector),
        tx: tx.clone(),
        port,
    };

    let app = Router::new()
        .route("/", get(index))
        .route("/api/health", get(health))
        .route("/api/state", get(api_state))
        .route("/api/refresh", get(api_refresh_get).post(api_refresh_post))
        .route("/api/events", get(api_events))
        .fallback(not_found)
        .with_state(state);

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("rex-board: cannot listen on {addr}: {e}");
            return 1;
        }
    };

    eprintln!(
        "rex-board {VERSION} listening on http://127.0.0.1:{port} (hosts: {}; refresh {}ms)",
        hosts.join(", "),
        refresh_ms
    );

    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("rex-board: server stopped: {e}");
        return 1;
    }
    0
}

async fn index() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        INDEX_HTML,
    )
}

/// Only the loopback address is served, so a bound socket already implies a
/// local request; the Host check still turns away a browser that resolved a
/// public name to 127.0.0.1 (DNS rebinding).
fn host_is_local(headers: &HeaderMap) -> bool {
    let Some(host) = headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
    else {
        return true; // no Host header: not a browser
    };
    let name = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    name == "127.0.0.1" || name == "localhost" || name == "[::1]"
}

async fn health(AxumState(st): AxumState<AppState>) -> impl IntoResponse {
    let state = st.collector.state();
    Json(json!({
        "ok": true,
        "app": "rex-board",
        "version": VERSION,
        "port": st.port,
        "refresh_ms": state.refresh_ms,
        "hosts": state.hosts.iter().map(|h| json!({"host": h.host, "ok": h.ok})).collect::<Vec<_>>(),
    }))
}

async fn api_state(AxumState(st): AxumState<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let state: BoardState = st.collector.state();
    Json(state).into_response()
}

/// GET /api/refresh → the current interval. POST /api/refresh?ms=5000 (or a
/// JSON body `{"ms":5000}`) → change it for every host, live.
async fn api_refresh_get(
    AxumState(st): AxumState<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let ms = st.collector.refresh_ms();
    Json(json!({ "ok": true, "refresh_ms": ms })).into_response()
}

async fn api_refresh_post(
    AxumState(st): AxumState<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }

    // `ms=2000` is taken literally (milliseconds); `refresh=5s` is parsed as a
    // human value. A JSON body accepts either key the same way.
    let json_body = serde_json::from_str::<Value>(&body).ok();
    let json_num = |key: &str| -> Option<u64> { json_body.as_ref()?.get(key)?.as_u64() };

    let parsed: Option<u64> = if let Some(v) = q.get("ms").and_then(|v| v.parse::<u64>().ok()) {
        Some(clamp_refresh_ms(v))
    } else if let Some(v) = q.get("refresh").and_then(|v| parse_refresh_ms(v)) {
        Some(v)
    } else if let Some(v) = json_num("ms") {
        Some(clamp_refresh_ms(v))
    } else {
        json_body
            .as_ref()
            .and_then(|b| b.get("refresh"))
            .and_then(|v| match v {
                Value::String(s) => parse_refresh_ms(s),
                Value::Number(n) => n.as_u64().map(clamp_refresh_ms),
                _ => None,
            })
    };

    match parsed {
        Some(ms) => {
            let applied = st.collector.set_refresh_ms(ms);
            Json(json!({ "ok": true, "refresh_ms": applied })).into_response()
        }
        None => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "give ?ms=<milliseconds> or ?refresh=<5s|500ms|2m>"
            })),
        )
            .into_response(),
    }
}

async fn api_events(AxumState(st): AxumState<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let collector = Arc::clone(&st.collector);
    let mut rx = st.tx.subscribe();
    let initial = serde_json::to_string(&collector.state()).unwrap_or_else(|_| "{}".into());

    // Re-framing through a channel lets a slow client drop missed events and
    // fall back to the newest snapshot, which is all the board ever needs.
    let (tx, out) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(8);
    tokio::spawn(async move {
        loop {
            let json = match rx.recv().await {
                Ok(json) => json,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    serde_json::to_string(&collector.state()).unwrap_or_else(|_| "{}".into())
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if tx.send(Ok(Event::default().data(json))).await.is_err() {
                break; // the browser went away
            }
        }
    });

    let stream = tokio_stream::once(Ok::<Event, std::convert::Infallible>(
        Event::default().data(initial),
    ))
    .chain(ReceiverStream::new(out));

    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response()
}

async fn not_found() -> impl IntoResponse {
    (StatusCode::NOT_FOUND, "not found")
}

// ─── ensure (start in background, print URL) ──────────────────────────────

fn local_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}

/// Probe `/api/health` and confirm it is a rex-board server.
async fn probe(port: u16) -> Option<Value> {
    let client = reqwest_lite();
    let url = format!("http://127.0.0.1:{port}/api/health");
    let body = client.get(&url).await?;
    let v: Value = serde_json::from_str(&body).ok()?;
    if v.get("app").and_then(|a| a.as_str()) == Some("rex-board") {
        Some(v)
    } else {
        None
    }
}

/// A minimal HTTP GET over a raw TCP connection. The board only talks to
/// 127.0.0.1, so pulling in an HTTP client crate is not worth it.
struct TinyClient;

fn reqwest_lite() -> TinyClient {
    TinyClient
}

impl TinyClient {
    async fn get(&self, url: &str) -> Option<String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rest = url.strip_prefix("http://")?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let stream = tokio::time::timeout(
            Duration::from_millis(400),
            tokio::net::TcpStream::connect(authority),
        )
        .await
        .ok()?
        .ok()?;
        let mut stream = stream;
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nUser-Agent: rex-board/{VERSION}\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.ok()?;
        let mut buf = Vec::new();
        tokio::time::timeout(Duration::from_millis(800), stream.read_to_end(&mut buf))
            .await
            .ok()?
            .ok()?;
        let text = String::from_utf8_lossy(&buf);
        let (head, body) = text.split_once("\r\n\r\n")?;
        if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
            return None;
        }
        Some(body.to_string())
    }
}

async fn cmd_ensure(args: &[String]) -> i32 {
    let port = port_flag(args);

    // Already running and healthy? Nothing to do.
    if probe(port).await.is_some() {
        println!("{}", local_url(port));
        return 0;
    }

    // Spawn ourselves in the background. `serve` is detached from this
    // process so it keeps running after `rex do board` returns.
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rex-board: cannot find own executable: {e}");
            return 1;
        }
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("serve").arg("--port").arg(port.to_string());
    if let Ok(h) = std::env::var("REX_BOARD_HOSTS") {
        if !h.trim().is_empty() {
            cmd.arg("--hosts").arg(h);
        }
    }
    if let Ok(a) = std::env::var("REX_BOARD_AGENTS") {
        if !a.trim().is_empty() {
            cmd.arg("--extra-agents").arg(a);
        }
    }
    if let Some(r) = flag(args, "--refresh").or_else(|| std::env::var("REX_BOARD_REFRESH").ok()) {
        if !r.trim().is_empty() {
            cmd.arg("--refresh").arg(r);
        }
    }
    // The server inherits our environment, not the caller's shell, so hand it
    // the resolved rex path: a Rex action starts us with launchd's tiny PATH.
    cmd.env("REX_BOARD_REX", collector::rex_bin());
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log_file());

    let _ = detach(&mut cmd);

    match cmd.spawn() {
        Ok(child) => {
            let _ = child.id();
        }
        Err(e) => {
            eprintln!("rex-board: cannot start server: {e}");
            return 1;
        }
    }

    // Wait for the port to answer, up to a few seconds.
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if probe(port).await.is_some() {
            println!("{}", local_url(port));
            return 0;
        }
    }
    eprintln!("rex-board: server did not come up on port {port}");
    1
}

/// Where the detached server writes its stderr, since the action cannot show it.
fn log_file() -> std::process::Stdio {
    let dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|h| h.join("Library/Logs"))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let dir = if dir.exists() {
        dir
    } else {
        std::env::temp_dir()
    };
    let path = dir.join("rex-board.log");
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map(std::process::Stdio::from)
        .unwrap_or_else(|_| std::process::Stdio::null())
}

#[cfg(unix)]
fn detach(cmd: &mut std::process::Command) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    // New process group so a Ctrl-C in the calling terminal doesn't reach the
    // server, and the server outlives the rex CLI / server that started it.
    unsafe {
        cmd.pre_exec(|| {
            libc_setsid();
            Ok(())
        });
    }
    Ok(())
}

#[cfg(unix)]
fn libc_setsid() {
    // Avoid a libc dependency for one call: declaring it directly is fine on
    // the unix targets this tool runs on.
    extern "C" {
        fn setsid() -> i32;
    }
    unsafe {
        setsid();
    }
}

#[cfg(not(unix))]
fn detach(_cmd: &mut std::process::Command) -> std::io::Result<()> {
    Ok(())
}

async fn cmd_status(args: &[String]) -> i32 {
    let port = port_flag(args);
    match probe(port).await {
        Some(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            0
        }
        None => {
            println!("not running on port {port}");
            1
        }
    }
}

// ─── refresh (change the rescan interval on a running server) ─────────────

fn http_post(port: u16, path: &str) -> Option<String> {
    use std::io::{Read, Write as _};
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(400)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\nUser-Agent: rex-board/{VERSION}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    let (_head, body) = buf.split_once("\r\n\r\n")?;
    Some(body.to_string())
}

/// Positional arguments, skipping `--flag value` pairs and `--flag=value`.
fn positionals(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with("--") {
            // A bare `--flag` consumes the next token as its value.
            if !a.contains('=') {
                i += 1;
            }
        } else if !a.starts_with('-') {
            out.push(a);
        }
        i += 1;
    }
    out
}

async fn cmd_refresh(args: &[String]) -> i32 {
    let port = port_flag(args);
    let positional = positionals(args);

    if positional.is_empty() {
        let Some(body) = reqwest_lite()
            .get(&format!("http://127.0.0.1:{port}/api/refresh"))
            .await
        else {
            eprintln!("rex-board: no board server on port {port}");
            return 1;
        };
        match serde_json::from_str::<Value>(&body) {
            Ok(v) => {
                let ms = v.get("refresh_ms").and_then(|x| x.as_u64()).unwrap_or(0);
                println!("{}", human_ms(ms));
                0
            }
            Err(e) => {
                eprintln!("rex-board: unexpected reply: {e}");
                1
            }
        }
    } else {
        let raw = positional[0].to_string();
        let Some(ms) = parse_refresh_ms(&raw) else {
            eprintln!("rex-board: bad refresh value {raw:?} (try 5s, 500ms, 2m)");
            return 2;
        };
        match http_post(port, &format!("/api/refresh?ms={ms}")) {
            Some(body) => {
                let ok = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v.get("ok").and_then(|x| x.as_bool()))
                    .unwrap_or(false);
                if ok {
                    println!("{}", human_ms(ms));
                    0
                } else {
                    eprintln!("rex-board: server refused the change: {body}");
                    1
                }
            }
            None => {
                eprintln!("rex-board: no board server on port {port}");
                1
            }
        }
    }
}

fn human_ms(ms: u64) -> String {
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

// ─── panel (terminal view) ────────────────────────────────────────────────

async fn fetch_state(port: u16) -> Option<BoardState> {
    let url = format!("http://127.0.0.1:{port}/api/state");
    let body = reqwest_lite().get(&url).await?;
    serde_json::from_str(&body).ok()
}

/// Restores the terminal even if the panel ends through an error path.
struct ScreenGuard;

impl ScreenGuard {
    fn enter() -> Self {
        print!("\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H");
        let _ = std::io::stdout().flush();
        ScreenGuard
    }
}

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        print!("\x1b[?25h\x1b[?1049l");
        let _ = std::io::stdout().flush();
    }
}

async fn cmd_panel(args: &[String]) -> i32 {
    let port = port_flag(args);
    let once = args.iter().any(|a| a == "--once");

    // Make sure there is something to draw from.
    if probe(port).await.is_none() {
        let code = cmd_ensure(&["--port".into(), port.to_string()]).await;
        if code != 0 {
            eprintln!("rex-board: no board server on port {port}");
            return code;
        }
    }

    if once {
        let (w, h) = panel::term_size();
        match fetch_state(port).await {
            Some(state) => {
                println!("{}", panel::render(&state, w, h));
                0
            }
            None => {
                eprintln!("rex-board: cannot read state from port {port}");
                1
            }
        }
    } else {
        run_panel_loop(port).await
    }
}

/// Re-measure the terminal; when the shape changed, wipe the screen and force
/// the next frame to repaint so no stale columns or rows survive a resize.
fn resize(size: &mut (usize, usize), last_frame: &mut String) {
    let now = panel::term_size();
    if now != *size {
        *size = now;
        print!("\x1b[2J");
        last_frame.clear();
    }
}

async fn run_panel_loop(port: u16) -> i32 {
    use tokio::signal::unix::{signal, SignalKind};

    let mut sigint = match signal(SignalKind::interrupt()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("rex-board: cannot listen for Ctrl-C: {e}");
            return 1;
        }
    };
    let mut sigterm = signal(SignalKind::terminate()).ok();
    let mut sigwinch = signal(SignalKind::window_change()).ok();

    let guard = ScreenGuard::enter();
    let mut size = panel::term_size();
    // How often the panel re-reads `/api/state`. A short beat keeps the
    // relative times fresh; the state itself only changes when the collector
    // publishes, so the extra reads are cheap loopback GETs.
    let mut beat_ms: u64 = 1000;
    let mut next_poll = tokio::time::Instant::now();
    // Animation frames: the spinner and the one-shot flashes advance on their
    // own fast tick, without re-reading `/api/state` (a loopback GET is cheap
    // but pointless — the state only changes when the collector publishes).
    const TICK_MS: u64 = 110;
    let mut next_tick = tokio::time::Instant::now() + Duration::from_millis(TICK_MS);
    let mut last: Option<BoardState> = None;
    let mut last_frame = String::new();
    let mut anim = panel::Animated::default();

    loop {
        tokio::select! {
            _ = sigint.recv() => break,
            _ = async {
                match sigterm.as_mut() {
                    Some(s) => {
                        s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => break,
            _ = async {
                match sigwinch.as_mut() {
                    Some(s) => {
                        s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                resize(&mut size, &mut last_frame);
            }
            _ = tokio::time::sleep_until(next_poll) => {
                if let Some(st) = fetch_state(port).await {
                    // Follow the server's refresh interval: never poll faster
                    // than it scans, and keep the displayed ages moving.
                    let target = (st.refresh_ms / 4).clamp(500, 1000);
                    beat_ms = target;
                    last = Some(st);
                }
                next_poll = tokio::time::Instant::now() + Duration::from_millis(beat_ms);
            }
            _ = tokio::time::sleep_until(next_tick) => {
                next_tick = tokio::time::Instant::now() + Duration::from_millis(TICK_MS);
                // Rex resizes a new pane's pty without always raising SIGWINCH
                // (the size is set by the client after the program starts), so
                // re-measure on the tick as well. `resize` only clears when the
                // numbers actually changed.
                resize(&mut size, &mut last_frame);
            }
        }

        // A resize or a new state both land here, so the next frame is fresh.
        // `render_frame` carries the card set across frames: new cards and
        // cards that changed lane flash once, and the working spinner ticks.
        let (w, h) = size;
        let frame = match &last {
            Some(st) => panel::render_frame(st, w, h, &mut anim),
            None => format!("  Connecting to rex-board on port {port}…"),
        };
        if frame != last_frame {
            print!("\x1b[H{frame}\x1b[0m");
            let _ = std::io::stdout().flush();
            last_frame = frame;
        }
    }

    drop(guard);
    0
}

// ─── install / uninstall ──────────────────────────────────────────────────

/// Markers around the `require("rex_board")` line in init.lua. Uninstall
/// removes exactly the lines between them, leaving everything else alone.
const INIT_MARKER_START: &str =
    "-- rex-board: agent board actions (managed by `rex-board install`)";
const INIT_MARKER_END: &str = "-- /rex-board";

/// Both the current and an older marker wording count as ours, so a config
/// installed by an earlier build still uninstalls cleanly.
fn is_marker_start(line: &str) -> bool {
    line.starts_with("-- rex-board: agent board action")
}

fn rex_config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("REX_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME")?;
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let base = xdg
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(home).join(".config"));
    Some(base.join("rex"))
}

fn bin_path() -> String {
    std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "rex-board".into())
}

async fn cmd_install(args: &[String]) -> i32 {
    let port = port_flag(args);
    let Some(dir) = rex_config_dir() else {
        eprintln!("rex-board: cannot find HOME to locate the Rex config directory");
        return 1;
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("rex-board: cannot create {}: {e}", dir.display());
        return 1;
    }

    // 1. The module the Rex actions live in. It records where the binary is so
    //    the actions can start/keep the server without relying on PATH.
    let bin = bin_path();
    let module_path = dir.join(format!("{LUA_MODULE}.lua"));
    let lua = ACTION_LUA
        .replace("__BIN__", &lua_escape(&bin))
        .replace("__PORT__", &port.to_string());
    if let Err(e) = std::fs::write(&module_path, lua) {
        eprintln!("rex-board: cannot write {}: {e}", module_path.display());
        return 1;
    }
    println!(
        "installed {} (binary {bin}, port {port})",
        module_path.display()
    );

    // 2. `require("rex_board")` in init.lua, once, inside a marked block so an
    //    uninstall can take it back out without touching hand-written lines.
    let init_path = dir.join("init.lua");
    let existing = std::fs::read_to_string(&init_path).unwrap_or_default();
    if existing.lines().any(is_marker_start) {
        println!("init.lua already requires {LUA_MODULE}");
    } else if existing.contains(&format!("require(\"{LUA_MODULE}\")"))
        || existing.contains(&format!("require('{LUA_MODULE}')"))
    {
        println!("init.lua already requires {LUA_MODULE} outside the managed block");
    } else {
        let mut text = existing;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!(
            "{INIT_MARKER_START}\nrequire(\"{LUA_MODULE}\")\n{INIT_MARKER_END}\n"
        ));
        if let Err(e) = std::fs::write(&init_path, text) {
            eprintln!("rex-board: cannot write {}: {e}", init_path.display());
            return 1;
        }
        println!("added require(\"{LUA_MODULE}\") to {}", init_path.display());
    }

    // 3. Ask Rex to load it now.
    if !rex_reload() {
        eprintln!("rex-board: the files are in place, but the Rex config did not reload");
        return 1;
    }

    println!(
        "\nDone. In Rex:\n  \
         - command palette: \"Agent Board\" (open in browser) or \"Agent Board: Open Panel Tab\" (new terminal tab)\n  \
         - CLI: rex do board, rex do board_tab, rex do board_url, rex do board_refresh"
    );
    0
}

fn lua_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// `rex config reload`, with its complaint shown instead of swallowed.
fn rex_reload() -> bool {
    match std::process::Command::new(collector::rex_bin())
        .args(["config", "reload"])
        .output()
    {
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            if o.status.success() {
                println!("rex config reloaded");
                true
            } else {
                eprintln!("rex config reload failed (exit {:?})", o.status.code());
                let msg = stderr.trim();
                if !msg.is_empty() {
                    eprintln!("{msg}");
                }
                false
            }
        }
        Err(e) => {
            eprintln!("could not run `rex config reload`: {e}");
            false
        }
    }
}

async fn cmd_uninstall(args: &[String]) -> i32 {
    let Some(dir) = rex_config_dir() else {
        eprintln!("rex-board: cannot find HOME to locate the Rex config directory");
        return 1;
    };

    let mut removed_any = false;

    let module_path = dir.join(format!("{LUA_MODULE}.lua"));
    if module_path.exists() {
        match std::fs::remove_file(&module_path) {
            Ok(_) => {
                println!("removed {}", module_path.display());
                removed_any = true;
            }
            Err(e) => {
                eprintln!("rex-board: cannot remove {}: {e}", module_path.display());
                return 1;
            }
        }
    }

    // Drop the managed block, from the opening marker through the closing one.
    // A file where the closing marker went missing loses the block to the end.
    let init_path = dir.join("init.lua");
    let mut init_changed = false;
    if let Ok(text) = std::fs::read_to_string(&init_path) {
        let mut kept: Vec<&str> = Vec::new();
        let mut skipping = false;
        for line in text.lines() {
            if is_marker_start(line) {
                skipping = true;
                init_changed = true;
                continue;
            }
            if skipping {
                if line.trim() == INIT_MARKER_END {
                    skipping = false;
                }
                continue;
            }
            kept.push(line);
        }
        if init_changed {
            let mut new_text = kept.join("\n");
            if !new_text.is_empty() {
                new_text.push('\n');
            }
            if let Err(e) = std::fs::write(&init_path, new_text) {
                eprintln!("rex-board: cannot write {}: {e}", init_path.display());
                return 1;
            }
            println!(
                "removed require(\"{LUA_MODULE}\") from {}",
                init_path.display()
            );
            removed_any = true;
        }
    }

    if !removed_any {
        println!(
            "nothing to uninstall: no rex-board files in {}",
            dir.display()
        );
        return 0;
    }

    if !rex_reload() {
        eprintln!("rex-board: the files are gone, but the Rex config did not reload");
        return 1;
    }
    let port = port_flag(args);
    if probe(port).await.is_some() {
        println!(
            "note: the board server is still running on port {port} (quit it with: pkill -f 'rex-board serve')"
        );
    }
    let _ = std::io::stdout().flush();
    0
}
