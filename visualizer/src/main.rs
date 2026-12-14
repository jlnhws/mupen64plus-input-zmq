//! mupen64-input-zmq-visualizer — HTTP + WebSocket server that
//! subscribes to the proxy's capture and admin-state ports and renders
//! four live controllers in a browser plus an admin UI for keyboard
//! override, glitch control and plugging players into emulator ports.
//!
//! This file holds HTTP routing, WebSocket fan-out, the admin override
//! socket and auth; `proxy_io` runs the ZMQ pipelines and `templates`
//! assembles the pages.

mod proxy_io;
mod templates;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};

use proxy_io::{ProxyIo, NUM_SLOTS};

struct AppCfg {
    admin_user: String,
    admin_pass: String,
}

struct AppState {
    io: Arc<ProxyIo>,
    cfg: AppCfg,
    /// Which admin WebSocket connection holds each player's override
    /// (0 = nobody). The newest claim wins; the previous holder notices
    /// on its next tick and tells its tab.
    owners: Mutex<[u64; NUM_SLOTS]>,
    next_conn: AtomicU64,
}

#[tokio::main]
async fn main() {
    let capture       = env_or("MUPEN64_INPUT_ZMQ_CAPTURE",       "ipc:///tmp/mupen64-input-capture.sock");
    let admin_ctrl    = env_or("MUPEN64_INPUT_ZMQ_ADMIN_CTRL",    "ipc:///tmp/mupen64-admin-ctrl");
    let admin_state   = env_or("MUPEN64_INPUT_ZMQ_ADMIN_STATE",   "ipc:///tmp/mupen64-admin-state");
    let admin_in_base = env_or("MUPEN64_INPUT_ZMQ_ADMIN_IN_BASE", "ipc:///tmp/mupen64-admin-in");
    let host          = env_or("MUPEN64_INPUT_ZMQ_HOST",          "0.0.0.0");
    let port: u16     = env_or("MUPEN64_INPUT_ZMQ_PORT",          "8080")
        .parse().expect("MUPEN64_INPUT_ZMQ_PORT");

    let io = Arc::new(proxy_io::spawn(
        capture, admin_ctrl, admin_state, admin_in_base,
    ));

    let state = Arc::new(AppState {
        io: io.clone(),
        cfg: AppCfg {
            admin_user: env_or("MUPEN64_INPUT_ZMQ_ADMIN_USER", "admin"),
            admin_pass: env_or("MUPEN64_INPUT_ZMQ_ADMIN_PASS", "admin"),
        },
        owners: Mutex::new([0; NUM_SLOTS]),
        next_conn: AtomicU64::new(1),
    });

    let app = Router::new()
        .route("/healthz",                get(|| async { "ok\n" }))
        .route("/",                       get(serve_index_or_ws))
        .route("/p/:n",                  get(serve_player))
        .route("/ws/p/:n",               get(ws_player))
        .route("/ws/state",               get(ws_state))
        .route("/ws/admin",               get(ws_admin))
        .route("/admin",                  get(serve_admin_index))
        .route("/admin/",                 get(serve_admin_index))
        .route("/admin/p/:n",            get(serve_admin_player))
        .route("/admin/ports",            get(serve_admin_ports))
        .route("/admin/set_route",        get(ctrl_set_route))
        .route("/admin/reset",            get(ctrl_reset))
        .route("/admin/trigger_glitch",   get(ctrl_glitch_action))
        .route("/admin/clear_glitch",     get(ctrl_glitch_action))
        .route("/admin/set_glitches",     get(ctrl_set_glitches))
        .route("/admin/admin_glitched",   get(ctrl_admin_glitched))
        .with_state(state.clone());

    let addr: SocketAddr = format!("{host}:{port}").parse().expect("addr");
    eprintln!("[visualizer] http://{addr}");
    eprintln!("[visualizer] admin auth: user={} \
               (override via MUPEN64_INPUT_ZMQ_ADMIN_USER / _ADMIN_PASS)",
              state.cfg.admin_user);
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    axum::serve(listener, app).await.expect("serve");
}

// ---------------------------------------------------------------------
// HTML routes
// ---------------------------------------------------------------------

fn html(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

async fn serve_index_or_ws(
    ws: Option<WebSocketUpgrade>,
    State(s): State<Arc<AppState>>,
) -> Response {
    if let Some(ws) = ws {
        let io = s.io.clone();
        ws.on_upgrade(move |socket| capture_fanout(socket, io, None))
    } else {
        html(templates::index_html())
    }
}

async fn serve_player(Path(_): Path<u8>) -> Response          { html(templates::player_html()) }

async fn ws_player(
    Path(n): Path<u8>,
    State(s): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let io = s.io.clone();
    let slot = match n { 1..=4 => Some((n - 1) as usize), _ => None };
    ws.on_upgrade(move |socket| capture_fanout(socket, io, slot))
}

async fn ws_state(
    State(s): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let io = s.io.clone();
    ws.on_upgrade(move |socket| state_fanout(socket, io))
}

async fn ws_admin(
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    ws.on_upgrade(move |socket| admin_ws(socket, s))
}

// ---------------------------------------------------------------------
// WebSocket: capture fan-out (overview + per-player public pages)
// ---------------------------------------------------------------------

async fn capture_fanout(socket: WebSocket, io: Arc<ProxyIo>, slot_filter: Option<usize>) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = (io.capture_rx_factory)();

    // Drain any incoming client messages (we don't process them, but
    // need to read so the stream doesn't fill up and so we notice
    // close).
    let close_watch = tokio::spawn(async move {
        while let Some(Ok(_)) = stream.next().await {}
    });

    loop {
        match rx.recv().await {
            Ok(msg) => {
                if let Some(s) = slot_filter { if msg.slot != s { continue; } }
                // Match the Python wire format: { topic, payload, raw, kind, seq }.
                let envelope = json!({
                    "topic":   format!("ctrl.{}", msg.slot),
                    "payload": msg.payload,
                    "raw":     msg.raw_hex,
                    "kind":    "raw",
                    "seq":     msg.seq,
                });
                if sink.send(Message::Text(envelope.to_string().into())).await.is_err() {
                    break;
                }
            }
            // Lag means we couldn't keep up — drop and resume; matches
            // the RCVHWM-induced loss the Python side already accepts.
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
    close_watch.abort();
}

// ---------------------------------------------------------------------
// WebSocket: admin-state mirror snapshot + live updates
// ---------------------------------------------------------------------

async fn state_fanout(socket: WebSocket, io: Arc<ProxyIo>) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = (io.state_rx_factory)();

    // First frame: current mirror so the UI populates instantly.
    let snap = io.mirror.read().map(|m| m.clone()).unwrap_or(Value::Null);
    if sink.send(Message::Text(snap.to_string().into())).await.is_err() {
        return;
    }

    let close_watch = tokio::spawn(async move {
        while let Some(Ok(_)) = stream.next().await {}
    });

    loop {
        match rx.recv().await {
            Ok(v) => {
                if sink.send(Message::Text(v.to_string().into())).await.is_err() {
                    break;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
    close_watch.abort();
}

// ---------------------------------------------------------------------
// WebSocket: admin override, one per tab, covering every player.
//
// Client -> server:
//   {"type":"override","player":P,"on":bool}   claim / release player P
//   {"type":"focus","player":P|null}           which player gets the keyboard
//   {"type":"input","buttons":[..],"stick":[x,y]}
// Server -> client:
//   {"type":"lost","player":P}                 another tab took P over
//
// A 120 Hz ticker sends the latest input to the focused player and a
// neutral frame to every other player this tab holds, so they stay
// still. Disconnect releases everything this tab still holds, so a
// closed tab never leaves a player stuck.
// ---------------------------------------------------------------------

const BUTTON_BITS: &[(&str, u32)] = &[
    ("dright", 0),  ("dleft", 1),  ("ddown", 2),  ("dup", 3),
    ("start", 4),   ("z", 5),      ("b", 6),      ("a", 7),
    ("cright", 8),  ("cleft", 9),  ("cdown", 10), ("cup", 11),
    ("r", 12),      ("l", 13),
];

/// Pack an `{"type":"input"}` message into a BUTTONS u32.
fn pack_input(v: &Value) -> u32 {
    let mut bits = 0u32;
    for name in v.get("buttons").and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = name.as_str() else { continue };
        if let Some((_, bit)) = BUTTON_BITS.iter().find(|(n, _)| *n == name) {
            bits |= 1 << bit;
        }
    }
    let stk = v.get("stick").and_then(Value::as_array);
    let axis = |i: usize| {
        let raw = stk.and_then(|s| s.get(i)).and_then(Value::as_i64).unwrap_or(0);
        (raw.clamp(-128, 127) as i8 as u8) as u32
    };
    bits | (axis(0) << 16) | (axis(1) << 24)
}

#[derive(Default)]
struct AdminConn {
    overridden: [bool; NUM_SLOTS],
    focus: Option<usize>,
    latest: u32,
}

fn player_arg(v: &Value) -> Option<usize> {
    v.get("player").and_then(Value::as_u64)
        .map(|p| p as usize)
        .filter(|&p| p < NUM_SLOTS)
}

fn send_neutral(io: &ProxyIo, player: usize) {
    let _ = io.admin_in_tx[player].try_send(0u32.to_le_bytes().to_vec());
}

/// Release `player` if this connection still owns it.
async fn release_if_owner(s: &AppState, me: u64, player: usize) {
    let owned = {
        let mut owners = s.owners.lock().unwrap();
        let owned = owners[player] == me;
        if owned { owners[player] = 0; }
        owned
    };
    if owned {
        queue(&s.io, format!("USE_ADMIN {player} 0")).await;
        send_neutral(&s.io, player);
    }
}

async fn admin_ws(socket: WebSocket, s: Arc<AppState>) {
    let me = s.next_conn.fetch_add(1, Ordering::Relaxed);
    let (mut sink, mut stream) = socket.split();
    let conn = Arc::new(Mutex::new(AdminConn::default()));

    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<String>(16);
    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if sink.send(Message::Text(m)).await.is_err() { break; }
        }
        let _ = sink.close().await;
    });

    let ticker = {
        let (s, conn, out_tx) = (s.clone(), conn.clone(), out_tx.clone());
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(8));
            loop {
                interval.tick().await;
                let mut sends = Vec::new();
                let mut lost = Vec::new();
                {
                    let mut c = conn.lock().unwrap();
                    let owners = s.owners.lock().unwrap();
                    for p in 0..NUM_SLOTS {
                        if !c.overridden[p] { continue; }
                        if owners[p] != me {
                            c.overridden[p] = false;
                            if c.focus == Some(p) { c.focus = None; }
                            lost.push(p);
                            continue;
                        }
                        sends.push((p, if c.focus == Some(p) { c.latest } else { 0 }));
                    }
                }
                for (p, packed) in sends {
                    let _ = s.io.admin_in_tx[p].try_send(packed.to_le_bytes().to_vec());
                }
                for p in lost {
                    let _ = out_tx.send(json!({"type": "lost", "player": p}).to_string()).await;
                }
            }
        })
    };
    drop(out_tx);

    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(t) = msg else { continue; };
        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue; };
        match v.get("type").and_then(Value::as_str) {
            Some("override") => {
                let Some(p) = player_arg(&v) else { continue };
                let on = v.get("on").and_then(Value::as_bool).unwrap_or(false);
                if on {
                    s.owners.lock().unwrap()[p] = me;
                    conn.lock().unwrap().overridden[p] = true;
                    queue(&s.io, format!("USE_ADMIN {p} 1")).await;
                } else {
                    {
                        let mut c = conn.lock().unwrap();
                        c.overridden[p] = false;
                        if c.focus == Some(p) { c.focus = None; }
                    }
                    release_if_owner(&s, me, p).await;
                }
            }
            Some("focus") => {
                conn.lock().unwrap().focus = player_arg(&v);
            }
            Some("input") => {
                conn.lock().unwrap().latest = pack_input(&v);
            }
            _ => {}
        }
    }

    // Disconnect cleanup: stop ticking, then release whatever we still hold.
    ticker.abort();
    let held = conn.lock().unwrap().overridden;
    for (p, on) in held.into_iter().enumerate() {
        if on { release_if_owner(&s, me, p).await; }
    }
    writer.abort();
}

async fn serve_admin_index(headers: HeaderMap, State(s): State<Arc<AppState>>) -> Response {
    match require_auth(&headers, &s.cfg) {
        Ok(()) => html(templates::admin_index_html()),
        Err(r) => r,
    }
}

async fn serve_admin_player(
    Path(_): Path<u8>,
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
) -> Response {
    match require_auth(&headers, &s.cfg) {
        Ok(()) => html(templates::admin_player_html()),
        Err(r) => r,
    }
}

async fn serve_admin_ports(headers: HeaderMap, State(s): State<Arc<AppState>>) -> Response {
    match require_auth(&headers, &s.cfg) {
        Ok(()) => html(templates::admin_ports_html()),
        Err(r) => r,
    }
}

// ---------------------------------------------------------------------
// Admin control endpoints — each is a thin shim that sends a text
// command on admin-ctrl and returns a 200 ack. We don't wait for the
// reply on the HTTP side; the inner _send_proxy logs on stderr if it
// errored. Mirrors the Python visualizer's fire-and-forget semantics.
// ---------------------------------------------------------------------

#[derive(Deserialize)]
struct ResetQ { count: Option<i64> }

async fn ctrl_reset(
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    Query(q): Query<ResetQ>,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    let count = q.count.unwrap_or(1).clamp(0, 99);
    queue(&s.io, format!("RESET {count}")).await;
    text(StatusCode::OK, "queued\n")
}

#[derive(Deserialize)]
struct GlitchQ { slot: Option<i64>, glitch: Option<String> }

async fn ctrl_glitch_action(
    uri: axum::http::Uri,
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    Query(q): Query<GlitchQ>,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    let slot = match q.slot { Some(n) if (0..4).contains(&n) => n as usize, _ => return bad_args() };
    let name = match q.glitch {
        Some(n) if n.chars().all(|c| c.is_ascii_lowercase() || c == '_') && !n.is_empty() => n,
        _ => return bad_args(),
    };
    let cmd = if uri.path().ends_with("/clear_glitch") { "CLEAR_GLITCH" } else { "TRIGGER_GLITCH" };
    queue(&s.io, format!("{cmd} {slot} {name}")).await;
    text(StatusCode::OK, "queued\n")
}

#[derive(Deserialize)]
struct SetGlitchesQ { slot: Option<i64>, count: Option<i64> }

async fn ctrl_set_glitches(
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    Query(q): Query<SetGlitchesQ>,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    let slot = match q.slot { Some(n) if (0..4).contains(&n) => n as usize, _ => return bad_args() };
    let count = match q.count { Some(n) if (0..=99).contains(&n) => n as u32, _ => return bad_args() };
    queue(&s.io, format!("SET_GLITCHES {slot} {count}")).await;
    text(StatusCode::OK, "queued\n")
}

#[derive(Deserialize)]
struct AdminGlitchedQ { slot: Option<i64>, on: Option<i64> }

async fn ctrl_admin_glitched(
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    Query(q): Query<AdminGlitchedQ>,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    let slot = match q.slot { Some(n) if (0..4).contains(&n) => n as usize, _ => return bad_args() };
    let on   = match q.on   { Some(n) if (0..=1).contains(&n) => n as u8,    _ => return bad_args() };
    queue(&s.io, format!("SET_ADMIN_GLITCHED {slot} {on}")).await;
    text(StatusCode::OK, "queued\n")
}

#[derive(Deserialize)]
struct SetRouteQ { route: Option<String> }

/// `?route=2,0,-,1`: player N -> emulator port (0-based), `-` =
/// unplugged. The proxy re-validates; this just keeps junk off the
/// control socket.
async fn ctrl_set_route(
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    Query(q): Query<SetRouteQ>,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    let Some(raw) = q.route else { return bad_args() };
    let tokens: Vec<&str> = raw.split(',').map(str::trim).collect();
    if tokens.len() != NUM_SLOTS { return bad_args(); }
    let mut taken = [false; NUM_SLOTS];
    for t in &tokens {
        if *t == "-" { continue; }
        match t.parse::<usize>() {
            Ok(port) if port < NUM_SLOTS && !taken[port] => taken[port] = true,
            _ => return bad_args(),
        }
    }
    queue(&s.io, format!("SET_ROUTE {}", tokens.join(" "))).await;
    text(StatusCode::OK, "queued\n")
}

async fn queue(io: &Arc<ProxyIo>, cmd: String) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    if io.ctrl_tx.send(proxy_io::CtrlCmd { cmd: cmd.clone(), reply_tx: tx }).await.is_err() {
        eprintln!("[visualizer] admin-ctrl channel closed for cmd: {cmd}");
        return;
    }
    // Log non-OK replies, but don't make the HTTP client wait.
    tokio::spawn(async move {
        match rx.await {
            Ok(reply) if reply.trim() == "OK" => {}
            Ok(reply) => eprintln!("[visualizer] cmd '{cmd}' replied: {}", reply.trim()),
            Err(_)    => eprintln!("[visualizer] cmd '{cmd}' reply channel dropped"),
        }
    });
}

fn text(code: StatusCode, body: &'static str) -> Response {
    (code, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

fn bad_args() -> Response { text(StatusCode::BAD_REQUEST, "bad args\n") }

// ---------------------------------------------------------------------
// HTTP basic auth — constant-time compare against the configured
// admin_user / admin_pass (from MUPEN64_INPUT_ZMQ_ADMIN_USER / _PASS,
// default admin:admin); prompts via WWW-Authenticate on miss.
// ---------------------------------------------------------------------

fn require_auth(headers: &HeaderMap, cfg: &AppCfg) -> Result<(), Response> {
    if check_auth(headers, cfg) { Ok(()) } else { Err(unauthorized()) }
}

fn check_auth(headers: &HeaderMap, cfg: &AppCfg) -> bool {
    let Some(h) = headers.get(header::AUTHORIZATION) else { return false; };
    let Ok(s)   = h.to_str() else { return false; };
    let Some(b64) = s.strip_prefix("Basic ").map(|x| x.trim()) else { return false; };
    let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64) else { return false; };
    let Ok(decoded) = std::str::from_utf8(&decoded) else { return false; };
    let mut parts = decoded.splitn(2, ':');
    let user = parts.next().unwrap_or("");
    let pass = parts.next().unwrap_or("");
    ct_eq(user, &cfg.admin_user) && ct_eq(pass, &cfg.admin_pass)
}

fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() { return false; }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) { diff |= x ^ y; }
    diff == 0
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [
            (header::WWW_AUTHENTICATE, "Basic realm=\"mupen64-input-zmq admin\""),
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
        ],
        "auth required\n",
    ).into_response()
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
