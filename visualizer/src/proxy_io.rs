//! ZMQ I/O — subscribes to the proxy's capture PUB on a dedicated
//! thread (libzmq is sync C), decodes each frame, and broadcasts the
//! result to WebSocket clients via a tokio broadcast channel.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast;

pub const NUM_SLOTS: usize = 4;
const BUTTON_NAMES: [(&str, u32); 14] = [
    ("dright", 0),  ("dleft", 1),  ("ddown", 2),  ("dup", 3),
    ("start", 4),   ("z", 5),      ("b", 6),      ("a", 7),
    ("cright", 8),  ("cleft", 9),  ("cdown", 10), ("cup", 11),
    ("r", 12),      ("l", 13),
];

/// One decoded capture-port message, ready to JSON-serialize to a
/// `/ws/` subscriber.
#[derive(Clone, Debug)]
pub struct CaptureMsg {
    pub slot:    usize,
    pub seq:     u64,
    pub payload: Value,
    pub raw_hex: String,
}

pub struct ProxyIo {
    pub capture_rx_factory: Arc<dyn Fn() -> broadcast::Receiver<CaptureMsg> + Send + Sync>,
}

pub fn spawn(capture_ep: String) -> ProxyIo {
    let (tx, _) = broadcast::channel::<CaptureMsg>(2048);
    let ctx = zmq::Context::new();

    let tx2 = tx.clone();
    thread::Builder::new().name("zmq-capture".into()).spawn(move || {
        let sub = ctx.socket(zmq::SUB).expect("capture SUB");
        // Bound the OS recv queue so a flooding publisher can't wedge
        // the broadcast channel.
        sub.set_rcvhwm(1000).ok();
        sub.set_subscribe(b"").ok();
        if let Err(e) = sub.connect(&capture_ep) {
            eprintln!("[visualizer] capture connect {capture_ep}: {e}");
            return;
        }
        eprintln!("[visualizer] subscribed to {capture_ep}");
        loop {
            match sub.recv_multipart(0) {
                Ok(frames) if frames.len() == 3 => {
                    if let Some(msg) = decode_capture(&frames) {
                        let _ = tx2.send(msg);
                    }
                }
                Ok(_) => {}
                Err(zmq::Error::ETERM) => break,
                Err(e) => {
                    eprintln!("[visualizer] capture recv: {e}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }).expect("spawn zmq-capture");

    let tx_for_factory = tx;
    ProxyIo {
        capture_rx_factory: Arc::new(move || tx_for_factory.subscribe()),
    }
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
        let mut parsed: Value = serde_json::from_slice(raw_bytes).unwrap_or(json!({}));
        parsed["seq"] = json!(seq);
        (parsed, String::new())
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

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}
