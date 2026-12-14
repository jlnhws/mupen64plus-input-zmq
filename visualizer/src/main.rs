//! mupen64-input-zmq-visualizer — HTTP + WebSocket server that
//! subscribes to the proxy's capture and admin-state ports and renders
//! four live controllers in a browser plus an admin UI for keyboard
//! override and glitch control.
//!
//! This file is the entry point; sibling modules cover the four ZMQ
//! pipelines, HTTP routing, WebSocket fan-out, and auth.

mod proxy_io;
mod templates;

use std::net::SocketAddr;
use std::sync::Arc;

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

use proxy_io::ProxyIo;

struct AppCfg {
    admin_user: String,
    admin_pass: String,
}

struct AppState {
    io: Arc<ProxyIo>,
    cfg: AppCfg,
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
    });

    let app = Router::new()
        .route("/healthz",                get(|| async { "ok\n" }))
        .route("/",                       get(serve_index_or_ws))
        .route("/p/:n",                  get(serve_player))
        .route("/ws/p/:n",               get(ws_player))
        .route("/ws/state",               get(ws_state))
        .route("/ws/admin/p/:n",         get(ws_admin))
        .route("/admin",                  get(serve_admin_index))
        .route("/admin/",                 get(serve_admin_index))
        .route("/admin/p/:n",            get(serve_admin_player))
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
    Path(n): Path<u8>,
    headers: HeaderMap,
    State(s): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(r) = require_auth(&headers, &s.cfg) { return r; }
    let slot = match n { 1..=4 => (n - 1) as usize, _ => return bad_args() };
    let io = s.io.clone();
    ws.on_upgrade(move |socket| admin_override_ws(socket, io, slot))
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
// WebSocket: admin override — bidirectional. Client sends {type:
// "override"|"input"}; when override is on we 120 Hz-tick the latest
// input out via admin-in-N PUB. Disconnect always restores
// USE_ADMIN=0 so a closed tab doesn't leave a slot stuck.
// ---------------------------------------------------------------------

const BUTTON_BITS: &[(&str, u32)] = &[
    ("dright", 0),  ("dleft", 1),  ("ddown", 2),  ("dup", 3),
    ("start", 4),   ("z", 5),      ("b", 6),      ("a", 7),
    ("cright", 8),  ("cleft", 9),  ("cdown", 10), ("cup", 11),
    ("r", 12),      ("l", 13),
];

#[derive(Clone)]
struct LatestInput {
    buttons: Vec<String>,
    stick_x: i32,
    stick_y: i32,
}
impl Default for LatestInput {
    fn default() -> Self { Self { buttons: Vec::new(), stick_x: 0, stick_y: 0 } }
}

fn pack_buttons(input: &LatestInput) -> u32 {
    let mut bits = 0u32;
    for n in &input.buttons {
        for (name, bit) in BUTTON_BITS {
            if n == name { bits |= 1 << bit; }
        }
    }
    let x = (input.stick_x.clamp(-128, 127) as i8 as u8) as u32;
    let y = (input.stick_y.clamp(-128, 127) as i8 as u8) as u32;
    bits | (x << 16) | (y << 24)
}

async fn admin_override_ws(socket: WebSocket, io: Arc<ProxyIo>, slot: usize) {
    let (mut sink, mut stream) = socket.split();
    let latest = std::sync::Arc::new(tokio::sync::RwLock::new(LatestInput::default()));
    let mut ticker: Option<tokio::task::JoinHandle<()>> = None;
    let mut override_on = false;

    let set_override = |io: Arc<ProxyIo>,
                       on: bool,
                       latest_ref: std::sync::Arc<tokio::sync::RwLock<LatestInput>>,
                       ticker: &mut Option<tokio::task::JoinHandle<()>>,
                       override_state: &mut bool| {
        if on == *override_state { return; }
        let cmd = format!("USE_ADMIN {slot} {}", if on { 1 } else { 0 });
        let io_cmd = io.clone();
        tokio::spawn(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let _ = io_cmd.ctrl_tx.send(proxy_io::CtrlCmd { cmd, reply_tx: tx }).await;
            let _ = rx.await;
        });
        *override_state = on;
        if on {
            let io2 = io.clone();
            let latest_ref2 = latest_ref;
            *ticker = Some(tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_millis(8));
                interval.tick().await;
                loop {
                    let packed = {
                        let l = latest_ref2.read().await;
                        pack_buttons(&l)
                    };
                    let bytes = packed.to_le_bytes().to_vec();
                    if io2.admin_in_tx[slot].send(bytes).await.is_err() { break; }
                    interval.tick().await;
                }
            }));
        } else {
            if let Some(t) = ticker.take() { t.abort(); }
            // Neutral one-shot so the proxy's watchdog doesn't latch
            // onto whatever was last pressed.
            let io2 = io.clone();
            tokio::spawn(async move {
                let _ = io2.admin_in_tx[slot].send(0u32.to_le_bytes().to_vec()).await;
            });
        }
    };

    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(t) = msg else { continue; };
        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue; };
        match v.get("type").and_then(Value::as_str) {
            Some("override") => {
                let on = v.get("on").and_then(Value::as_bool).unwrap_or(false);
                set_override(io.clone(), on, latest.clone(), &mut ticker, &mut override_on);
            }
            Some("input") => {
                let mut l = latest.write().await;
                l.buttons = v.get("buttons").and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let stk = v.get("stick").and_then(Value::as_array);
                l.stick_x = stk.and_then(|s| s.first().and_then(Value::as_i64)).unwrap_or(0) as i32;
                l.stick_y = stk.and_then(|s| s.get(1).and_then(Value::as_i64)).unwrap_or(0) as i32;
            }
            _ => {}
        }
    }

    // Disconnect cleanup.
    if override_on {
        set_override(io.clone(), false, latest.clone(), &mut ticker, &mut override_on);
    }
    let _ = sink.close().await;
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
