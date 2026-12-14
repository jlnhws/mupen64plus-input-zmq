//! ZMQ I/O — talks to the proxy on behalf of the visualizer.
//!
//! Four sockets, each on its own dedicated thread (libzmq is sync C):
//!
//! - capture SUB    — subscribes to the proxy's capture PUB; each frame
//!                    is decoded once into a slot + JSON payload and
//!                    broadcast to WebSocket clients via
//!                    `capture_tx` (tokio::sync::broadcast).
//! - admin-state SUB — subscribes to the proxy's admin-state PUB;
//!                    every snapshot replaces `mirror` and is also
//!                    broadcast on `state_tx` for `/ws/state` clients.
//! - admin-ctrl REQ — sequential command queue; HTTP handlers send a
//!                    `CtrlCmd` through `ctrl_tx`, the worker handles
//!                    REQ/REP and returns the reply over `oneshot`.
//! - admin-in PUB  — one per slot; per-slot `mpsc<Vec<u8>>` (the raw
//!                    payload bytes that get sent as the 2nd frame of
//!                    a `[seq, payload]` multipart).

use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};

pub const NUM_SLOTS: usize = 4;
const BUTTON_NAMES: [(&str, u32); 14] = [
    ("dright", 0),  ("dleft", 1),  ("ddown", 2),  ("dup", 3),
    ("start", 4),   ("z", 5),      ("b", 6),      ("a", 7),
    ("cright", 8),  ("cleft", 9),  ("cdown", 10), ("cup", 11),
    ("r", 12),      ("l", 13),
];

/// One decoded capture-port message, ready to JSON-serialize to a
/// `/ws/` subscriber. Cloning is cheap-ish (string + small payload).
#[derive(Clone, Debug)]
pub struct CaptureMsg {
    pub slot:    usize,
    pub seq:     u64,
    pub payload: Value,  // {buttons: {...}, stick: {x, y}, seq}
    pub raw_hex: String, // e.g. "00b000a0"
}

/// An admin-ctrl command queued by HTTP handlers. The worker thread
/// REQs the proxy and replies on `reply_tx`.
pub struct CtrlCmd {
    pub cmd:      String,
    pub reply_tx: oneshot::Sender<String>,
}

/// All the channels + shared mirror that the rest of the visualizer
/// pulls from. Held in `Arc` and cloned into each axum handler that
/// needs a piece.
pub struct ProxyIo {
    pub capture_rx_factory: Arc<dyn Fn() -> broadcast::Receiver<CaptureMsg> + Send + Sync>,
    pub state_rx_factory:   Arc<dyn Fn() -> broadcast::Receiver<Value> + Send + Sync>,
    pub ctrl_tx:            mpsc::Sender<CtrlCmd>,
    pub admin_in_tx:        [mpsc::Sender<Vec<u8>>; NUM_SLOTS],
    /// Current admin-state mirror. Seeded by `seed_mirror`, updated by
    /// the admin-state thread, served as the first frame of /ws/state.
    pub mirror: Arc<RwLock<Value>>,
}

/// Bring up all four ZMQ pipelines and seed the mirror with one
/// GET_STATE round-trip. Returns the assembled handles.
pub fn spawn(
    capture_ep:     String,
    admin_ctrl_ep:  String,
    admin_state_ep: String,
    admin_in_base:  String,
) -> ProxyIo {
    let (capture_tx, _) = broadcast::channel::<CaptureMsg>(2048);
    let (state_tx,   _) = broadcast::channel::<Value>(64);
    let (ctrl_tx,  ctrl_rx) = mpsc::channel::<CtrlCmd>(32);

    let mirror = Arc::new(RwLock::new(default_mirror()));

    // The non-blocking REQ socket needs the ctx alive across calls; we
    // share one ctx for everything so socket teardown is coordinated.
    let ctx = zmq::Context::new();

    spawn_capture(ctx.clone(), capture_ep, capture_tx.clone());
    spawn_admin_state(ctx.clone(), admin_state_ep, state_tx.clone(), mirror.clone());

    let admin_in_tx = spawn_admin_in_pubs(ctx.clone(), admin_in_base);
    spawn_admin_ctrl(ctx.clone(), admin_ctrl_ep, ctrl_rx, mirror.clone(), state_tx.clone());

    let cap_for_factory = capture_tx;
    let st_for_factory  = state_tx;
    ProxyIo {
        capture_rx_factory: Arc::new(move || cap_for_factory.subscribe()),
        state_rx_factory:   Arc::new(move || st_for_factory.subscribe()),
        ctrl_tx,
        admin_in_tx,
        mirror,
    }
}

fn default_mirror() -> Value {
    json!({
        "now_ms":          0,
        "use_admin":       [false, false, false, false],
        "admin_glitched":  [false, false, false, false],
        "glitches":        [0, 0, 0, 0],
        "route":           [0, 1, 2, 3],
        "active_glitches": {},
    })
}

// ---------------------------------------------------------------------
// capture subscriber
// ---------------------------------------------------------------------

fn spawn_capture(
    ctx: zmq::Context,
    endpoint: String,
    tx: broadcast::Sender<CaptureMsg>,
) {
    thread::Builder::new().name("zmq-capture".into()).spawn(move || {
        let sub = ctx.socket(zmq::SUB).expect("capture SUB");
        // Same backpressure cap as the Python visualizer: bound the
        // OS recv queue so a 40k msg/s flood from the proxy can't
        // wedge the broadcast channel.
        sub.set_rcvhwm(1000).ok();
        sub.set_subscribe(b"").ok();
        if let Err(e) = sub.connect(&endpoint) {
            eprintln!("[visualizer] capture connect {endpoint}: {e}");
            return;
        }
        eprintln!("[visualizer] subscribed to {endpoint}");
        loop {
            match sub.recv_multipart(0) {
                Ok(frames) if frames.len() == 3 => {
                    if let Some(msg) = decode_capture(&frames) {
                        // send() fails only when there are no
                        // subscribers; that's fine, the message just
                        // gets dropped.
                        let _ = tx.send(msg);
                    }
                }
                Ok(_) => {} // malformed frame count — skip silently
                Err(zmq::Error::ETERM) => break,
                Err(e) => {
                    eprintln!("[visualizer] capture recv: {e}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }).expect("spawn zmq-capture");
}

fn decode_capture(frames: &[Vec<u8>]) -> Option<CaptureMsg> {
    let topic = std::str::from_utf8(&frames[0]).ok()?;
    let slot = topic.strip_prefix("ctrl.")?.parse::<usize>().ok()?;
    if slot >= NUM_SLOTS { return None; }
    let seq = if frames[1].len() == 4 {
        u32::from_le_bytes(frames[1].as_slice().try_into().unwrap()) as u64
    } else { 0 };
    let raw_bytes = &frames[2];
    let (payload, raw_hex) = if raw_bytes.len() == 4 {
        let packed = u32::from_le_bytes(raw_bytes.as_slice().try_into().unwrap());
        (unpack_buttons(packed, seq), hex(raw_bytes))
    } else {
        // JSON or other — pass through but note the proxy normalizes,
        // so practically we never hit this branch today.
        let parsed: Value = serde_json::from_slice(raw_bytes).unwrap_or(json!({}));
        let mut normalized = normalize_wire_json(parsed);
        normalized["seq"] = json!(seq);
        (normalized, String::new())
    };
    Some(CaptureMsg { slot, seq, payload, raw_hex })
}

fn unpack_buttons(packed: u32, seq: u64) -> Value {
    let mut buttons = serde_json::Map::new();
    for (name, bit) in BUTTON_NAMES.iter() {
        buttons.insert(name.to_string(), Value::Bool(packed & (1 << bit) != 0));
    }
    let x = ((packed >> 16) & 0xFF) as i8;
    let y = ((packed >> 24) & 0xFF) as i8;
    json!({
        "buttons": Value::Object(buttons),
        "stick":   { "x": x as i64, "y": y as i64 },
        "seq":     seq,
    })
}

fn normalize_wire_json(v: Value) -> Value {
    // Accept the legacy compact-array form or the verbose object form.
    let (buttons, stick) = match v {
        Value::Array(a) => {
            let pressed: Vec<&str> = a.first()
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let mut btns = serde_json::Map::new();
            for (name, _) in BUTTON_NAMES.iter() {
                btns.insert(name.to_string(), Value::Bool(pressed.contains(name)));
            }
            let stk = a.get(1).cloned().unwrap_or(json!([0,0]));
            let (x, y) = stk.as_array()
                .map(|s| {
                    let x = s.first().and_then(Value::as_i64).unwrap_or(0);
                    let y = s.get(1).and_then(Value::as_i64).unwrap_or(0);
                    (x, y)
                })
                .unwrap_or((0, 0));
            (Value::Object(btns), json!({"x": x, "y": y}))
        }
        Value::Object(o) => {
            let btns_in = o.get("buttons").and_then(Value::as_object);
            let mut btns = serde_json::Map::new();
            for (name, _) in BUTTON_NAMES.iter() {
                let pressed = btns_in
                    .and_then(|m| m.get(*name))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                btns.insert(name.to_string(), Value::Bool(pressed));
            }
            let stk = o.get("stick").cloned().unwrap_or(json!({"x": 0, "y": 0}));
            (Value::Object(btns), stk)
        }
        _ => {
            let mut btns = serde_json::Map::new();
            for (name, _) in BUTTON_NAMES.iter() {
                btns.insert(name.to_string(), Value::Bool(false));
            }
            (Value::Object(btns), json!({"x": 0, "y": 0}))
        }
    };
    json!({ "buttons": buttons, "stick": stick })
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

// ---------------------------------------------------------------------
// admin-state subscriber
// ---------------------------------------------------------------------

fn spawn_admin_state(
    ctx: zmq::Context,
    endpoint: String,
    tx: broadcast::Sender<Value>,
    mirror: Arc<RwLock<Value>>,
) {
    thread::Builder::new().name("zmq-admin-state".into()).spawn(move || {
        let sub = ctx.socket(zmq::SUB).expect("admin-state SUB");
        sub.set_subscribe(b"").ok();
        if let Err(e) = sub.connect(&endpoint) {
            eprintln!("[visualizer] admin-state connect {endpoint}: {e}");
            return;
        }
        eprintln!("[visualizer] subscribed to admin-state: {endpoint}");
        loop {
            match sub.recv_bytes(0) {
                Ok(bytes) => {
                    if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                        if let Ok(mut m) = mirror.write() {
                            *m = v.clone();
                        }
                        let _ = tx.send(v);
                    }
                }
                Err(zmq::Error::ETERM) => break,
                Err(e) => {
                    eprintln!("[visualizer] admin-state recv: {e}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }).expect("spawn zmq-admin-state");
}

// ---------------------------------------------------------------------
// admin-ctrl REQ
// ---------------------------------------------------------------------

fn spawn_admin_ctrl(
    ctx: zmq::Context,
    endpoint: String,
    mut rx: mpsc::Receiver<CtrlCmd>,
    mirror: Arc<RwLock<Value>>,
    state_tx: broadcast::Sender<Value>,
) {
    thread::Builder::new().name("zmq-admin-ctrl".into()).spawn(move || {
        let req = ctx.socket(zmq::REQ).expect("admin-ctrl REQ");
        req.set_sndtimeo(1500).ok();
        req.set_rcvtimeo(1500).ok();
        req.set_linger(0).ok();
        if let Err(e) = req.connect(&endpoint) {
            eprintln!("[visualizer] admin-ctrl connect {endpoint}: {e}");
            return;
        }
        eprintln!("[visualizer] admin-ctrl REQ ready: {endpoint}");

        // One-shot seed: GET_STATE, populate the mirror, emit on state_tx.
        if let Ok(()) = req.send("GET_STATE", 0) {
            if let Ok(reply) = req.recv_string(0).map(|r| r.unwrap_or_default()) {
                if let Ok(v) = serde_json::from_str::<Value>(&reply) {
                    if let Ok(mut m) = mirror.write() { *m = v.clone(); }
                    let _ = state_tx.send(v);
                    eprintln!("[visualizer] seeded admin-state mirror");
                }
            }
        }

        // Overrides live and die with the admin tabs connected to *this*
        // process. Any USE_ADMIN still set in the proxy belongs to a
        // previous visualizer run whose tabs are gone, and would leave
        // that player frozen, so release them all.
        for slot in 0..NUM_SLOTS {
            if req.send(format!("USE_ADMIN {slot} 0").as_str(), 0).is_ok() {
                let _ = req.recv_string(0);
            }
        }

        // Subsequent commands from HTTP handlers. REQ/REP is strict
        // alternation; the channel naturally serializes them.
        while let Some(cmd) = blocking_recv(&mut rx) {
            let reply = match req.send(&cmd.cmd, 0) {
                Ok(()) => req.recv_string(0)
                    .map(|r| r.unwrap_or_else(|_| "ERR_invalid_utf8".into()))
                    .unwrap_or_else(|e| format!("ERR_recv: {e}")),
                Err(e) => format!("ERR_send: {e}"),
            };
            let _ = cmd.reply_tx.send(reply);
        }
    }).expect("spawn zmq-admin-ctrl");
}

/// `mpsc::Receiver::blocking_recv` exists on tokio with the right
/// feature flag, but we have a thread without a runtime — so spin a
/// small thread-local fallback that uses `try_recv` + sleep. For our
/// rate (a few cmds/sec) this is fine.
fn blocking_recv(rx: &mut mpsc::Receiver<CtrlCmd>) -> Option<CtrlCmd> {
    loop {
        match rx.try_recv() {
            Ok(c) => return Some(c),
            Err(mpsc::error::TryRecvError::Disconnected) => return None,
            Err(mpsc::error::TryRecvError::Empty) => thread::sleep(Duration::from_millis(5)),
        }
    }
}

// ---------------------------------------------------------------------
// admin-in PUBs (one per slot)
// ---------------------------------------------------------------------

fn spawn_admin_in_pubs(
    ctx: zmq::Context,
    base: String,
) -> [mpsc::Sender<Vec<u8>>; NUM_SLOTS] {
    let mut senders: Vec<mpsc::Sender<Vec<u8>>> = Vec::with_capacity(NUM_SLOTS);
    for slot in 0..NUM_SLOTS {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(256);
        let ep = format!("{base}-{slot}.sock");
        let ctx2 = ctx.clone();
        thread::Builder::new()
            .name(format!("zmq-admin-in-{slot}"))
            .spawn(move || {
                let pub_ = ctx2.socket(zmq::PUB).expect("admin-in PUB");
                pub_.set_linger(0).ok();
                if let Err(e) = pub_.connect(&ep) {
                    eprintln!("[visualizer] admin-in-{slot} connect {ep}: {e}");
                    return;
                }
                let mut seq: u32 = 0;
                loop {
                    match rx.try_recv() {
                        Ok(payload) => {
                            seq = seq.wrapping_add(1);
                            let _ = pub_.send(&seq.to_le_bytes()[..], zmq::SNDMORE);
                            let _ = pub_.send(&payload[..], 0);
                        }
                        Err(mpsc::error::TryRecvError::Disconnected) => break,
                        Err(mpsc::error::TryRecvError::Empty) => {
                            thread::sleep(Duration::from_millis(2));
                        }
                    }
                }
            })
            .expect("spawn zmq-admin-in");
        senders.push(tx);
    }
    senders.try_into()
        .map_err(|_| "wrong slot count")
        .expect("4 senders")
}
