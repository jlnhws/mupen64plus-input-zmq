//! mupen64-input-zmq-visualizer — HTTP + WebSocket server that
//! subscribes to the proxy's capture port and renders four live
//! controllers in a browser.

mod proxy_io;
mod templates;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;

use proxy_io::ProxyIo;

struct AppState {
    io: Arc<ProxyIo>,
}

#[tokio::main]
async fn main() {
    let capture = env_or("VIS_CAPTURE", "ipc:///tmp/mupen64-input-capture.sock");
    let host    = env_or("VIS_HOST",    "0.0.0.0");
    let port: u16 = env_or("VIS_PORT", "8080").parse().expect("VIS_PORT");

    let io = Arc::new(proxy_io::spawn(capture));
    let state = Arc::new(AppState { io });

    let app = Router::new()
        .route("/healthz",   get(|| async { "ok\n" }))
        .route("/",          get(serve_index_or_ws))
        .route("/p/:n",      get(serve_player))
        .route("/ws/p/:n",   get(ws_player))
        .with_state(state);

    let addr: SocketAddr = format!("{host}:{port}").parse().expect("addr");
    eprintln!("[visualizer] http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    axum::serve(listener, app).await.expect("serve");
}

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

async fn serve_player(Path(_): Path<u8>) -> Response { html(templates::player_html()) }

async fn ws_player(
    Path(n): Path<u8>,
    State(s): State<Arc<AppState>>,
    ws: WebSocketUpgrade,
) -> Response {
    let io = s.io.clone();
    let slot = match n { 1..=4 => Some((n - 1) as usize), _ => None };
    ws.on_upgrade(move |socket| capture_fanout(socket, io, slot))
}

async fn capture_fanout(socket: WebSocket, io: Arc<ProxyIo>, slot_filter: Option<usize>) {
    let (mut sink, mut stream) = socket.split();
    let mut rx = (io.capture_rx_factory)();

    let close_watch = tokio::spawn(async move {
        while let Some(Ok(_)) = stream.next().await {}
    });

    loop {
        match rx.recv().await {
            Ok(msg) => {
                if let Some(s) = slot_filter { if msg.slot != s { continue; } }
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
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed)    => break,
        }
    }
    close_watch.abort();
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}
