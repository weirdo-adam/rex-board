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
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

use collector::Collector;
use model::{clamp_refresh_ms, parse_refresh_ms, BoardState, DEFAULT_REFRESH_MS};

const DEFAULT_PORT: u16 = 4737;
/// Version of the `/api/*` shapes. Bumped when a field changes meaning, so a
/// stale open tab or an installed action can tell it is out of date.
const SCHEMA: u32 = 1;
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

/// Restore the default SIGPIPE behaviour so `rex-board ... | head` ends the
/// process quietly instead of panicking on a closed stdout.
#[cfg(unix)]
fn default_sigpipe() {
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    unsafe {
        signal(SIGPIPE, SIG_DFL);
    }
}

#[cfg(not(unix))]
fn default_sigpipe() {}

#[tokio::main]
async fn main() {
    default_sigpipe();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("serve");

    let rest = &args[args.len().min(1)..];
    let code = match cmd {
        "serve" => cmd_serve(rest).await,
        "ensure" | "open" => cmd_ensure(rest).await,
        "panel" => cmd_panel(rest).await,
        "refresh" => cmd_refresh(rest).await,
        "cards" => cmd_cards(rest).await,
        "hosts" => cmd_hosts(rest).await,
        "focus" => cmd_focus(rest).await,
        "install" => cmd_install(rest).await,
        "uninstall" => cmd_uninstall(rest).await,
        "status" => cmd_status(rest).await,
        "stop" => cmd_stop(rest).await,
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
  rex-board stop       [--port N]
      Stop the background board server (idempotent: fine when none is running).
  rex-board refresh    [VALUE]
      Show the running server's rescan interval, or change it (e.g. 5s, 500ms, 2m, 1h).
  rex-board cards      [--port N] [--json]
      Print the cards the board currently shows (JSON by default).
  rex-board hosts      [--port N] [a,b]
      Print the aggregated hosts, or replace them on the running server.
  rex-board focus      --session SID --block BID [--host H]
      Focus a live agent's pane, routing through `rex -S H` when the card came
      from another host.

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

/// `--port N` or REX_BOARD_PORT. A value that is not a usable port is an
/// error rather than a silent fall back to the default: quietly binding 4737
/// when someone asked for 8080 is worse than refusing to start.
fn port_flag(args: &[String]) -> Result<u16, String> {
    let raw = flag(args, "--port").or_else(|| std::env::var("REX_BOARD_PORT").ok());
    let Some(raw) = raw else {
        return Ok(DEFAULT_PORT);
    };
    let raw = raw.trim().to_string();
    match raw.parse::<u16>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!(
            "bad port {raw:?}: give a number between 1 and 65535"
        )),
    }
}

/// Resolve the port or print why not, for the commands that take `--port`.
macro_rules! port_or_exit {
    ($args:expr) => {
        match port_flag($args) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("rex-board: {e}");
                return 2;
            }
        }
    };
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
    let port = port_or_exit!(args);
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
        .route("/api/hosts", get(api_hosts_get).post(api_hosts_post))
        .route("/api/focus", post(api_focus_post))
        .route("/api/shutdown", post(api_shutdown_post))
        .route("/favicon.ico", get(favicon))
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
    is_loopback_name(host)
}

/// True when `authority` (with or without a port, IPv6 in brackets) names the
/// loopback interface.
fn is_loopback_name(authority: &str) -> bool {
    let authority = authority.trim();
    let host = if let Some(rest) = authority.strip_prefix('[') {
        // `[::1]:4737` → `::1`; an unterminated bracket is not loopback.
        match rest.split_once(']') {
            Some((inside, _)) => inside,
            None => return false,
        }
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let host = host.to_ascii_lowercase();
    host == "127.0.0.1" || host == "localhost" || host == "::1"
}

/// A state-changing request must come from the board itself. A page on another
/// origin can still POST to 127.0.0.1 (the port is guessable), so the write
/// routes reject any `Origin` that is not loopback. Requests without an Origin
/// header are CLI/curl calls, not browsers.
fn origin_is_local(headers: &HeaderMap) -> bool {
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    let Some(origin) = origin else {
        return true;
    };
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .unwrap_or(origin);
    let host = rest.split('/').next().unwrap_or("");
    is_loopback_name(host)
}

async fn favicon() -> impl IntoResponse {
    // A blank icon: without one every page load logs a 404 in the console.
    (
        [(axum::http::header::CONTENT_TYPE, "image/svg+xml")],
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><rect x=\"2\" y=\"3\" width=\"3\" height=\"10\" rx=\"1\" fill=\"%23888\"/><rect x=\"6.5\" y=\"3\" width=\"3\" height=\"6\" rx=\"1\" fill=\"%23888\"/><rect x=\"11\" y=\"3\" width=\"3\" height=\"8\" rx=\"1\" fill=\"%23888\"/></svg>",
    )
}

async fn health(AxumState(st): AxumState<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let state = st.collector.state();
    Json(json!({
        "ok": true,
        "app": "rex-board",
        "version": VERSION,
        "schema": SCHEMA,
        "port": st.port,
        "refresh_ms": state.refresh_ms,
        "hosts": state.hosts.iter().map(|h| json!({
            "host": h.host,
            "display": h.display,
            "ok": h.ok,
            "cards": h.cards,
            "latency_ms": h.latency_ms,
            "scanned_at": h.scanned_at,
            "error": h.error,
        })).collect::<Vec<_>>(),
    }))
    .into_response()
}

async fn api_state(AxumState(st): AxumState<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let state: BoardState = st.collector.state();
    Json(state).into_response()
}

/// GET /api/hosts → the aggregated host list.
async fn api_hosts_get(
    AxumState(st): AxumState<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let state = st.collector.state();
    Json(json!({
        "ok": true,
        "hosts": state.hosts.iter().map(|h| h.host.clone()).collect::<Vec<_>>(),
    }))
    .into_response()
}

/// POST /api/hosts?hosts=a,b — replace the host set live, without a restart.
/// An empty list falls back to whatever `rex hosts` reports right now.
async fn api_hosts_post(
    AxumState(st): AxumState<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !origin_is_local(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "cross-origin request refused"})),
        )
            .into_response();
    }
    let json_body = serde_json::from_str::<Value>(&body).ok();
    let raw = q
        .get("hosts")
        .cloned()
        .or_else(|| {
            json_body
                .as_ref()
                .and_then(|b| b.get("hosts"))
                .and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Array(a) => Some(
                        a.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(","),
                    ),
                    _ => None,
                })
        })
        .unwrap_or_default();
    let mut hosts: Vec<String> = split_list(&raw);
    if hosts.is_empty() {
        hosts = collector::discover_hosts(&[]).await;
    }
    if !hosts.iter().any(|h| h == "local") {
        hosts.insert(0, "local".to_string());
    }
    st.collector.set_hosts(hosts.clone());
    Json(json!({ "ok": true, "hosts": hosts })).into_response()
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
    if !origin_is_local(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "cross-origin request refused"})),
        )
            .into_response();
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

/// `POST /api/focus` — jump to the Rex session/pane behind a card. The web
/// board and the terminal panel both call this instead of shelling out to
/// `rex-board focus`, so there is one implementation.
async fn api_focus_post(
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    body: String,
) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !origin_is_local(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "cross-origin request refused"})),
        )
            .into_response();
    }
    let json_body = serde_json::from_str::<Value>(&body).ok();
    let pick = |key: &str| -> Option<String> {
        q.get(key).cloned().or_else(|| {
            json_body
                .as_ref()
                .and_then(|b| b.get(key))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
    };
    let sid = pick("session_id").unwrap_or_default();
    let bid = pick("block_id").unwrap_or_default();
    let host = pick("host").unwrap_or_else(|| "local".to_string());
    let host = if host.trim().is_empty() {
        "local".to_string()
    } else {
        host.trim().to_string()
    };
    if sid.is_empty() || bid.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "give session_id and block_id"})),
        )
            .into_response();
    }
    match focus_card(&host, &sid, &bid).await {
        Ok(v) => {
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("ok".into(), json!(true));
            }
            Json(out).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"ok": false, "focused": false, "error": e})),
        )
            .into_response(),
    }
}

/// `POST /api/shutdown` — stop the server. The response goes out first, then the
/// process exits: graceful shutdown would wait for the long-lived `/api/events`
/// streams, which would hang until every browser and panel disconnects.
async fn api_shutdown_post(headers: HeaderMap) -> impl IntoResponse {
    if !host_is_local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !origin_is_local(&headers) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"ok": false, "error": "cross-origin request refused"})),
        )
            .into_response();
    }
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        eprintln!("rex-board: stopped by POST /api/shutdown");
        std::process::exit(0);
    });
    Json(json!({"ok": true, "stopping": true})).into_response()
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
    let port = port_or_exit!(args);

    // Already running and healthy? Then the only thing left that can be
    // changed without a restart is the rescan interval — and a caller that
    // passed `--refresh` (a Rex action with `value=5s`, say) expects it to
    // apply, not to be silently dropped because the server happened to be up.
    if probe(port).await.is_some() {
        if let Some(raw) = flag(args, "--refresh") {
            if !raw.trim().is_empty() {
                match parse_refresh_ms(&raw) {
                    Some(ms) => {
                        let applied = match http_post(port, &format!("/api/refresh?ms={ms}")) {
                            Some(body) => serde_json::from_str::<Value>(&body)
                                .ok()
                                .and_then(|v| v.get("refresh_ms").and_then(|x| x.as_u64()))
                                .unwrap_or(ms),
                            None => {
                                eprintln!(
                                    "rex-board: server is up on {port} but refused the refresh change"
                                );
                                return 1;
                            }
                        };
                        eprintln!("rex-board: refresh is now {}", human_ms(applied));
                    }
                    None => {
                        eprintln!("rex-board: bad refresh value {raw:?} (try 5s, 500ms, 2m, 1h)");
                        return 2;
                    }
                }
            }
        }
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
    // A Rex terminal pane exports REX_BLOCK/REX_SESSION; left in place, every
    // `rex do` the server runs would try to target that pane's block and fail
    // with "block target default is ambiguous" when several sessions exist.
    collector::rex_env_clean(&mut cmd);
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
    // Keep the log from growing forever: one rotation at 1 MiB, so the disk
    // holds at most ~2 MiB. Cheap enough to check on every start.
    rotate_log(&path, 1_048_576);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map(std::process::Stdio::from)
        .unwrap_or_else(|_| std::process::Stdio::null())
}

/// Rename `path` to `path.1` once it passes `limit` bytes, dropping the older
/// `.1`. A missing file is fine; a failure here must never stop the server.
fn rotate_log(path: &std::path::Path, limit: u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() < limit {
        return;
    }
    let backup = path.with_extension("log.1");
    let _ = std::fs::remove_file(&backup);
    let _ = std::fs::rename(path, &backup);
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
    let port = port_or_exit!(args);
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

// ─── stop (shut down a running server) ───────────────────────────────────

async fn cmd_stop(args: &[String]) -> i32 {
    let port = port_or_exit!(args);
    if probe(port).await.is_none() {
        println!("not running on port {port}");
        return 0;
    }
    // The reply may be cut short by the exit, so the probe afterwards is the
    // only signal that counts: wait for the port to stop answering.
    let _ = http_post_body(port, "/api/shutdown", None);
    for _ in 0..40 {
        if probe(port).await.is_none() {
            println!("stopped the board server on port {port}");
            return 0;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    eprintln!("rex-board: server on port {port} did not stop");
    1
}

// ─── refresh (change the rescan interval on a running server) ─────────────

fn http_post(port: u16, path: &str) -> Option<String> {
    http_post_body(port, path, None)
}

/// POST with an optional JSON body (used by `/api/hosts`).
fn http_post_body(port: u16, path: &str, body: Option<&str>) -> Option<String> {
    use std::io::{Read, Write as _};
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(400)).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let body = body.unwrap_or("");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nUser-Agent: rex-board/{VERSION}\r\n\r\n{body}",
        body.len()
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
    let port = port_or_exit!(args);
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

/// Render a millisecond interval the way it was probably typed: `500ms`,
/// `5s`, `1.5s`, `2m`, `1m30s`, `1h`. Used by `rex-board refresh` and by the
/// one-line note `ensure --refresh` prints when it changes a running server.
fn human_ms(ms: u64) -> String {
    if ms == 0 {
        return "0s".to_string();
    }
    if ms.is_multiple_of(3_600_000) {
        return format!("{}h", ms / 3_600_000);
    }
    let (minutes, rest) = (ms / 60_000, ms % 60_000);
    let mut out = String::new();
    if minutes > 0 {
        out.push_str(&format!("{minutes}m"));
    }
    if rest > 0 {
        if rest.is_multiple_of(1000) {
            out.push_str(&format!("{}s", rest / 1000));
        } else if minutes > 0 || rest >= 1000 {
            out.push_str(&format!("{:.1}s", rest as f64 / 1000.0));
        } else {
            out.push_str(&format!("{rest}ms"));
        }
    }
    out
}

// ─── cards / hosts (the small CLI handles the Rex actions use) ────────────

/// `rex-board cards` — the live cards, one JSON array, so a Rex action can
/// offer them in a picker without knowing the state file format.
async fn cmd_cards(args: &[String]) -> i32 {
    let port = port_or_exit!(args);
    let Some(body) = reqwest_lite()
        .get(&format!("http://127.0.0.1:{port}/api/state"))
        .await
    else {
        eprintln!("rex-board: no board server on port {port}");
        return 1;
    };
    let Ok(v) = serde_json::from_str::<Value>(&body) else {
        eprintln!("rex-board: unexpected reply from the server");
        return 1;
    };
    let cards = v.get("cards").cloned().unwrap_or_else(|| json!([]));
    println!("{}", cards);
    0
}

/// `rex-board hosts` — read the aggregated hosts, or replace them live:
/// `rex-board hosts local,remote-vm` takes effect without a restart.
async fn cmd_hosts(args: &[String]) -> i32 {
    let port = port_or_exit!(args);
    let positional = positionals(args);
    if positional.is_empty() {
        let Some(body) = reqwest_lite()
            .get(&format!("http://127.0.0.1:{port}/api/hosts"))
            .await
        else {
            eprintln!("rex-board: no board server on port {port}");
            return 1;
        };
        println!("{body}");
        return 0;
    }
    let wanted = positional.join(",");
    let payload = json!({ "hosts": wanted }).to_string();
    match http_post_body(port, "/api/hosts", Some(&payload)) {
        Some(body) => {
            println!("{body}");
            0
        }
        None => {
            eprintln!("rex-board: no board server on port {port}");
            1
        }
    }
}

/// The Lua run by `rex do` to focus a block. `session.attach` first is
/// required: a control stream that has not attached to the session gets
/// `409 stream is not attached to session`.
const FOCUS_LUA: &str = r#"
local s, b = rex.args.s, rex.args.b
local _, aerr = rex.session.attach{ session_id = s }
-- Find the window first: session.select wants the window, not the block.
local wid = nil
local view = rex.session.view{ session_id = s }
for _, w in ipairs((view or {}).windows or {}) do
  for _, l in ipairs(w.layers or {}) do
    for _, blk in ipairs(l.blocks or {}) do
      if blk.block_id == b then wid = w.window_id end
    end
  end
end
local r, e = rex.session.focus_block{ session_id = s, block_id = b }
if r == nil then
  return { focused = false, err = tostring(e or aerr) }
end
-- focus_block is server-side only: a connected desktop app switches to the
-- session/window when its own `session.select` action runs, so ask every app
-- client on this server to run it. No app client (CLI-only use) is fine.
local shown, errs = 0, {}
local list = rex.call("client.list", { kinds = { "app" } })
for _, c in ipairs((list or {}).clients or {}) do
  if c.connection_state == "connected" then
    local res, err = rex.call("client.perform", {
      client_id = c.client_id,
      action = "session.select",
      args = { session_id = s, window_id = wid },
      timeout_ms = 5000,
    })
    if res then
      shown = shown + 1
    else
      errs[#errs + 1] = tostring(err)
    end
  end
end
return { focused = true, revision = r.revision, window_id = wid, shown = shown, errs = errs }
"#;

/// `rex-board focus --session SID --block BID [--host H]` — focus a card's pane
/// and bring it up in the desktop app.
///
/// A card collected from another host lives in that host's Rex server, and a
/// config-loaded action has no `rex.server(label)` handle for it (its request
/// carries no server list), so this goes through the CLI with `-S <host>`.
/// `session.focus_block` alone only changes server-side state; the app has to
/// run its `session.select` action to actually switch tab/window.
/// Focus a card: attach the session on the server that owns it, move the
/// server-side focus to the block, then ask the desktop app there to select
/// the session/window. Shared by `rex-board focus` and `POST /api/focus`, so
/// the web board and the terminal panel go through the same path.
async fn focus_card(host: &str, sid: &str, bid: &str) -> Result<Value, String> {
    let mut cmd = tokio::process::Command::new(collector::rex_bin());
    if !host.is_empty() && host != "local" {
        cmd.arg("-S").arg(host);
    }
    collector::rex_env_clean(&mut cmd);
    let out = cmd
        .args(["do", "-e", FOCUS_LUA, "--json"])
        .arg(format!("s={sid}"))
        .arg(format!("b={bid}"))
        .output()
        .await
        .map_err(|e| format!("could not run rex: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let msg = if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        };
        return Err(format!("could not focus on {host}: {msg}"));
    }
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
    if !v.get("focused").and_then(|f| f.as_bool()).unwrap_or(false) {
        let msg = v
            .get("err")
            .and_then(|e| e.as_str())
            .unwrap_or("no such block")
            .to_string();
        return Err(format!("could not focus on {host}: {msg}"));
    }
    let shown = v.get("shown").and_then(|n| n.as_u64()).unwrap_or(0);
    Ok(json!({
        "focused": true,
        "host": host,
        "session_id": sid,
        "block_id": bid,
        "window_id": v.get("window_id").cloned().unwrap_or(Value::Null),
        "shown_in": shown,
    }))
}

async fn cmd_focus(args: &[String]) -> i32 {
    let sid = flag(args, "--session").unwrap_or_default();
    let bid = flag(args, "--block").unwrap_or_default();
    let host = flag(args, "--host").unwrap_or_else(|| "local".to_string());
    if sid.is_empty() || bid.is_empty() {
        eprintln!("rex-board: focus needs --session and --block");
        return 2;
    }
    match focus_card(&host, &sid, &bid).await {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("rex-board: {e}");
            1
        }
    }
}

// ─── panel (terminal view) ────────────────────────────────────────────────

async fn fetch_state(port: u16) -> Option<BoardState> {
    let url = format!("http://127.0.0.1:{port}/api/state");
    let body = reqwest_lite().get(&url).await?;
    serde_json::from_str(&body).ok()
}

/// Subscribe to `/api/events` and hand every snapshot to the panel, so a state
/// change lands on screen without waiting for the poll beat. Reconnects for
/// ever; on any failure the caller's 1s poll is still there, so a broken stream
/// degrades to the previous behaviour instead of a blank board.
async fn feed_state(port: u16, tx: tokio::sync::mpsc::UnboundedSender<BoardState>) {
    while !tx.is_closed() {
        let _ = read_events(port, &tx).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
}

/// Read one SSE connection until it ends. Returns `None` on any error so the
/// caller just reconnects.
async fn read_events(port: u16, tx: &tokio::sync::mpsc::UnboundedSender<BoardState>) -> Option<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let authority = format!("127.0.0.1:{port}");
    let stream = tokio::time::timeout(
        Duration::from_millis(400),
        tokio::net::TcpStream::connect(&authority),
    )
    .await
    .ok()?
    .ok()?;
    let mut stream = stream;
    let req = format!(
        "GET /api/events HTTP/1.1\r\nHost: {authority}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\nUser-Agent: rex-board/{VERSION}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.ok()?;

    let mut lines = tokio::io::BufReader::new(stream).lines();
    // Skip the response head (status line + headers) up to the blank line.
    let mut status_ok = false;
    loop {
        let line = lines.next_line().await.ok()??;
        if line.starts_with("HTTP/1.") {
            status_ok = line.contains(" 200");
        }
        if line.is_empty() {
            break;
        }
    }
    if !status_ok {
        return None;
    }

    // One `data: <json>` line per snapshot; the SSE framing is otherwise empty.
    while let Some(line) = lines.next_line().await.ok()? {
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        if let Ok(st) = serde_json::from_str::<BoardState>(rest.trim()) {
            if tx.send(st).is_err() {
                return None;
            }
        }
    }
    None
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
    let port = port_or_exit!(args);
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

/// One keypress from the panel's stdin. Escape sequences are decoded into
/// arrows so the caller never has to think about terminal encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Up,
    Down,
    Char(char),
}

/// Decode a burst of bytes into the keys it contains. Arrow keys arrive as
/// `ESC [ A/B` (or `ESC O A/B` on some terminals) and may be followed by more
/// keys in the same read, so the burst is walked left to right. An
/// unrecognised escape sequence is dropped rather than leaking its letters
/// into the board as shortcuts.
fn parse_keys(bytes: &[u8]) -> Vec<Key> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            // CSI / SS3 arrow: ESC [ X or ESC O X.
            if i + 2 < bytes.len() && (bytes[i + 1] == b'[' || bytes[i + 1] == b'O') {
                match bytes[i + 2] {
                    b'A' => keys.push(Key::Up),
                    b'B' => keys.push(Key::Down),
                    _ => {}
                }
                i += 3;
                continue;
            }
            // A lone ESC: ignore it, don't read the next byte as a key.
            i += 1;
            continue;
        }
        keys.push(Key::Char(bytes[i] as char));
        i += 1;
    }
    keys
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

    // Keys: ↑↓ pick a card, Enter focuses it, q/Ctrl-C quits, r rescans now,
    // f cycles the host filter, space pauses the refreshes. Only when stdin is
    // a terminal; piped input is ignored so `panel --once | head` keeps
    // working.
    //
    // A dedicated thread owns stdin: `tokio::io::stdin()` hands the read to a
    // blocking pool and is not cancellation safe, so a read cancelled by the
    // animation tick silently swallowed the keys that arrived with it. The
    // thread pushes whole bursts down a channel, which is.
    let (key_tx, mut key_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let _keys = if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let guard = panel::EnterKeys::enable();
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if key_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Some(guard)
    } else {
        None
    };
    // Host filter: None = all hosts, Some(host) = only that host.
    let mut host_only: Option<String> = None;
    let mut paused = false;
    // The card the Enter key would focus, keyed the same way the renderer keys
    // its flashes, and a one-shot notice shown above the hints.
    let mut selected: Option<String> = None;
    // `(text, bad, at)` — the panel paints a failed notice in the failed
    // colour, matching the web toast's `.bad`.
    let mut notice: Option<(String, bool, tokio::time::Instant)> = None;
    // Focus results come back from a task, so the panel keeps drawing while
    // rex answers; the reply lands here and is shown above the hints.
    let (notice_tx, mut notice_rx) = tokio::sync::mpsc::unbounded_channel::<(String, bool)>();

    let guard = ScreenGuard::enter();
    let mut size = panel::term_size();
    // How often the panel re-reads `/api/state`. A short beat keeps the
    // relative times fresh; the state itself only changes when the collector
    // publishes, so the extra reads are cheap loopback GETs.
    let mut beat_ms: u64 = 1000;
    let mut next_poll = tokio::time::Instant::now();
    // Pushed states: the SSE subscription is the primary path, the poll below
    // is the fallback (and what keeps the relative times moving).
    let (state_tx, mut state_rx) = tokio::sync::mpsc::unbounded_channel::<BoardState>();
    tokio::spawn(feed_state(port, state_tx));
    // Animation frames: the spinner and the one-shot flashes advance on their
    // own fast tick, without re-reading `/api/state` (a loopback GET is cheap
    // but pointless — the state only changes when the collector publishes).
    const TICK_MS: u64 = 110;
    let mut next_tick = tokio::time::Instant::now() + Duration::from_millis(TICK_MS);
    let mut last: Option<BoardState> = None;
    // The state as drawn: host filter, pause flag, cursor and notice applied.
    // Enter focuses whatever the frame the user is looking at highlights.
    let mut shown: Option<BoardState> = None;
    let mut last_frame = String::new();
    let mut anim = panel::Animated::default();
    // Set by `q`/Ctrl-C so a burst that carries more keys stops right there.
    let mut quit = false;

    // A paused panel keeps drawing the frame it has, so the spinner stops but
    // the layout stays readable.
    loop {
        tokio::select! {
            key = async {
                match key_rx.recv().await {
                    Some(b) => b,
                    // stdin ended: keep drawing, just stop listening for keys.
                    None => std::future::pending::<Vec<u8>>().await,
                }
            } => {
                // A burst can hold more than one key: stdin is read ahead on
                // a blocking thread, so keys pressed while a frame is being
                // drawn arrive together. Parse the whole burst instead of
                // looking at the last byte, or `↑↑` would be read as one key
                // and `↑` followed by Enter as a bare Enter.
                for k in parse_keys(&key) {
                match k {
                    Key::Up => {
                        let cur = selected.clone();
                        selected = last
                            .as_ref()
                            .and_then(|st| panel::move_selection(st, cur.as_deref(), -1));
                        next_tick = tokio::time::Instant::now();
                    }
                    Key::Down => {
                        let cur = selected.clone();
                        selected = last
                            .as_ref()
                            .and_then(|st| panel::move_selection(st, cur.as_deref(), 1));
                        next_tick = tokio::time::Instant::now();
                    }
                    Key::Char(ch) => match ch {
                    'q' | 'Q' | '\u{3}' => quit = true,
                    'r' | 'R' => {
                        // Drop the cached state so the next frame repaints as
                        // soon as the fetch returns, and poll right away.
                        next_poll = tokio::time::Instant::now();
                        paused = false;
                    }
                    ' ' => paused = !paused,
                    '\r' | '\n' => {
                        // Focus the selected card through the same endpoint the
                        // web board uses. Done in a task so the panel keeps
                        // drawing while rex answers.
                        let target = shown
                            .as_ref()
                            .and_then(|st| panel::selected_card(st).cloned());
                        match target {
                            None => {
                                notice = Some((
                                    "先按 ↑↓ 选一张卡片，再按 Enter 聚焦".to_string(),
                                    false,
                                    tokio::time::Instant::now(),
                                ));
                            }
                            Some(card) => {
                                let host = if card.host.is_empty() {
                                    "local".to_string()
                                } else {
                                    card.host.clone()
                                };
                                let sid = card.session_id.clone();
                                let bid = card.block_id.clone();
                                let label = card.app.clone();
                                let tx = notice_tx.clone();
                                notice = Some((
                                    format!("正在聚焦 {label}…"),
                                    false,
                                    tokio::time::Instant::now(),
                                ));
                                tokio::spawn(async move {
                                    let body = json!({
                                        "host": host,
                                        "session_id": sid,
                                        "block_id": bid,
                                    })
                                    .to_string();
                                    let reply = tokio::task::spawn_blocking(move || {
                                        http_post_body(port, "/api/focus", Some(&body))
                                    })
                                    .await
                                    .ok()
                                    .flatten();
                                    let (msg, ok) = match reply {
                                        Some(body) => {
                                            let v: Value = serde_json::from_str(&body)
                                                .unwrap_or(Value::Null);
                                            if v.get("focused")
                                                .and_then(|f| f.as_bool())
                                                .unwrap_or(false)
                                            {
                                                (format!("已聚焦 {label}"), true)
                                            } else {
                                                let err = v
                                                    .get("error")
                                                    .and_then(|e| e.as_str())
                                                    .unwrap_or("聚焦失败");
                                                (format!("聚焦失败：{err}"), false)
                                            }
                                        }
                                        None => {
                                            (format!("聚焦失败：服务没有响应（端口 {port}）"), false)
                                        }
                                    };
                                    let _ = tx.send((msg, ok));
                                });
                            }
                        }
                        next_tick = tokio::time::Instant::now();
                    }
                    'f' | 'F' => {
                        let hosts: Vec<String> = last
                            .as_ref()
                            .map(|st| st.hosts.iter().map(|h| h.host.clone()).collect())
                            .unwrap_or_default();
                        host_only = match (&host_only, hosts.len()) {
                            (None, 0) => None,
                            (None, _) => Some(hosts[0].clone()),
                            (Some(cur), _) => match hosts.iter().position(|h| h == cur) {
                                Some(i) if i + 1 < hosts.len() => Some(hosts[i + 1].clone()),
                                _ => None,
                            },
                        };
                        next_tick = tokio::time::Instant::now();
                    }
                    _ => {}
                    },
                }
                }
                if quit {
                    break;
                }
            }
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
            got = notice_rx.recv() => {
                if let Some((msg, ok)) = got {
                    notice = Some((msg, !ok, tokio::time::Instant::now()));
                    next_tick = tokio::time::Instant::now();
                }
            }
            got = state_rx.recv() => {
                // A pushed snapshot arrives the moment the collector
                // publishes, so the panel no longer waits up to a second for
                // the next poll beat. Paused means paused: keep the frame the
                // user froze.
                if let Some(st) = got {
                    if !paused {
                        beat_ms = (st.refresh_ms / 4).clamp(500, 1000);
                        last = Some(st);
                        next_tick = tokio::time::Instant::now();
                    }
                }
            }
            _ = tokio::time::sleep_until(next_poll) => {
                if paused {
                    next_poll = tokio::time::Instant::now() + Duration::from_millis(beat_ms);
                    continue;
                }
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
        // The host filter applies to the state handed to the renderer, so the
        // panel shows exactly the lanes of the chosen host.
        // A notice is a one-shot: it clears itself after a few seconds so the
        // panel goes back to being a board and not a log.
        if let Some((_, _, at)) = &notice {
            if at.elapsed() > Duration::from_secs(6) {
                notice = None;
            }
        }
        let filtered: Option<BoardState> = last.as_ref().map(|st| {
            let mut st = st.clone();
            if let Some(host) = &host_only {
                st.cards.retain(|c| &c.host == host);
                st.hosts.retain(|h| &h.host == host);
            }
            st.paused = paused;
            st.selected = selected.clone();
            st.notice = notice.as_ref().map(|(n, _, _)| n.clone());
            st.notice_bad = notice.as_ref().map(|(_, bad, _)| *bad).unwrap_or(false);
            st
        });
        let frame = match &filtered {
            Some(st) => panel::render_frame(st, w, h, &mut anim),
            None => format!("  Connecting to rex-board on port {port}…"),
        };
        shown = filtered;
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
    "-- rex-board: agent board actions (managed block)";
const INIT_MARKER_END: &str = "-- /rex-board";

/// Both the current and an older marker wording count as ours, so a config
/// installed by an earlier build still uninstalls cleanly.
fn is_marker_start(line: &str) -> bool {
    line.starts_with("-- rex-board: agent board action")
}

/// Rewrite a stale opening marker in place, so an older install picks up the
/// current wording without gaining a second `require`. Returns true if it
/// changed something.
fn refresh_marker_start(text: &str) -> (String, bool) {
    let mut changed = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            if is_marker_start(line) && line != INIT_MARKER_START {
                changed = true;
                INIT_MARKER_START.to_string()
            } else {
                line.to_string()
            }
        })
        .collect();
    if !changed {
        return (text.to_string(), false);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    (out, true)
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
    let port = port_or_exit!(args);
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
        let (refreshed, changed) = refresh_marker_start(&existing);
        if changed {
            if let Err(e) = std::fs::write(&init_path, refreshed) {
                eprintln!("rex-board: cannot write {}: {e}", init_path.display());
                return 1;
            }
            println!(
                "updated the rex-board marker in {}",
                init_path.display()
            );
        }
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
    let mut cmd = std::process::Command::new(collector::rex_bin());
    cmd.args(["config", "reload"]);
    collector::rex_env_clean(&mut cmd);
    match cmd.output() {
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
    let port = port_or_exit!(args);
    if probe(port).await.is_some() {
        println!(
            "note: the board server is still running on port {port} (stop it with: rex-board stop --port {port})"
        );
    }
    let _ = std::io::stdout().flush();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_accept_both_spellings() {
        assert_eq!(
            flag(&v(&["--port", "5000"]), "--port").as_deref(),
            Some("5000")
        );
        assert_eq!(
            flag(&v(&["--port=5000"]), "--port").as_deref(),
            Some("5000")
        );
        assert_eq!(flag(&v(&["--port"]), "--port"), None);
        assert_eq!(flag(&v(&[]), "--port"), None);
    }

    #[test]
    fn positionals_skip_flags_and_their_values() {
        assert_eq!(positionals(&v(&["5s", "--port", "4737"])), vec!["5s"]);
        assert_eq!(positionals(&v(&["--port=4737", "10s"])), vec!["10s"]);
        assert_eq!(positionals(&v(&["--once"])), Vec::<&str>::new());
        assert_eq!(
            positionals(&v(&["local", "remote-vm"])),
            vec!["local", "remote-vm"]
        );
    }

    #[test]
    fn human_ms_reads_like_the_input() {
        assert_eq!(human_ms(500), "500ms");
        assert_eq!(human_ms(5_000), "5s");
        assert_eq!(human_ms(150_000), "2m30s");
        assert_eq!(human_ms(90_000), "1m30s");
        assert_eq!(human_ms(3_600_000), "1h");
        assert_eq!(human_ms(60_000), "1m");
        assert_eq!(human_ms(1_500), "1.5s");
    }

    #[test]
    fn refresh_marker_start_rewrites_only_the_marker() {
        let old = "local keep = 1\n-- rex-board: agent board actions (managed by `rex-board install`)\nrequire(\"rex_board\")\n-- /rex-board\n";
        let (new, changed) = refresh_marker_start(old);
        assert!(changed);
        assert_eq!(
            new,
            "local keep = 1\n-- rex-board: agent board actions (managed block)\nrequire(\"rex_board\")\n-- /rex-board\n"
        );
        // A second pass is a no-op, so install stays idempotent.
        assert_eq!(refresh_marker_start(&new), (new.clone(), false));
        // Unrelated files come back untouched, newline included or not.
        assert_eq!(refresh_marker_start("local a = 2"), ("local a = 2".into(), false));
    }

    #[test]
    fn split_list_trims_and_drops_empties() {
        assert_eq!(split_list(" a , b ,, "), vec!["a", "b"]);
        assert!(split_list("").is_empty());
        assert!(split_list("  ,  ").is_empty());
    }

    #[test]
    fn bad_ports_are_an_error_not_a_silent_default() {
        assert_eq!(port_flag(&v(&[])).unwrap(), DEFAULT_PORT);
        assert_eq!(port_flag(&v(&["--port", "8080"])).unwrap(), 8080);
        assert!(port_flag(&v(&["--port", "0"])).is_err());
        assert!(
            port_flag(&v(&["--port", "70000"])).is_err(),
            "overflows u16"
        );
        assert!(port_flag(&v(&["--port", "abc"])).is_err());
        assert!(port_flag(&v(&["--port", "-1"])).is_err());
    }

    #[test]
    fn host_and_origin_checks_only_let_loopback_through() {
        use axum::http::{HeaderMap, HeaderValue};
        let mut h = HeaderMap::new();
        assert!(host_is_local(&h), "no Host header is not a browser");
        assert!(origin_is_local(&h), "no Origin header is not a browser");
        for good in ["127.0.0.1:4737", "localhost:4737", "[::1]:4737"] {
            h.insert("host", HeaderValue::from_str(good).unwrap());
            assert!(host_is_local(&h), "host {good}");
        }
        for bad in ["evil.example", "127.0.0.1.evil.example", "0.0.0.0:4737"] {
            h.insert("host", HeaderValue::from_str(bad).unwrap());
            assert!(!host_is_local(&h), "host {bad}");
        }
        for good in [
            "http://127.0.0.1:4737",
            "http://localhost:4737",
            "https://[::1]",
        ] {
            h.insert("origin", HeaderValue::from_str(good).unwrap());
            assert!(origin_is_local(&h), "origin {good}");
        }
        for bad in ["http://evil.example", "null", "https://evil.example:4737"] {
            h.insert("origin", HeaderValue::from_str(bad).unwrap());
            assert!(!origin_is_local(&h), "origin {bad}");
        }
    }
}
