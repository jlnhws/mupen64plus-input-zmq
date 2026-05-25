//! Standalone fan-out proxy for mupen64plus-input-zmq.
//!
//! Bridges client `PUB` streams to the plugin's `SUB`s via XSUB/XPUB
//! pairs (one per slot). An optional capture port re-publishes every
//! forwarded message tagged with the slot topic `ctrl.<N>` for live
//! logging and downstream tools.
//!
//!     clients (PUB) ──→ front[N] (XSUB) ──→ back[N] (XPUB) ──→ plugin (SUB)
//!                                       └─────────────────────→ capture (PUB)

use std::env;
use std::process::ExitCode;
use std::sync::mpsc::{self, Sender};
use std::thread;

const NUM_SLOTS:        usize = 4;
const DEFAULT_FRONT_BASE: &str = "ipc:///tmp/mupen64-proxy-in";
const DEFAULT_BACK_BASE:  &str = "ipc:///tmp/mupen64-input";

struct CaptureMsg {
    topic:  String,
    frames: Vec<Vec<u8>>,
}

fn main() -> ExitCode {
    let mut front_base = DEFAULT_FRONT_BASE.to_string();
    let mut back_base  = DEFAULT_BACK_BASE.to_string();
    let mut capture_ep: Option<String> = None;

    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--front-base" => front_base = args.next().unwrap_or_default(),
            "--back-base"  => back_base  = args.next().unwrap_or_default(),
            "--capture"    => capture_ep = args.next(),
            "-h" | "--help" => { usage(); return ExitCode::SUCCESS; }
            other => {
                eprintln!("unknown arg: {other}");
                usage();
                return ExitCode::from(2);
            }
        }
    }

    let ctx = zmq::Context::new();

    let capture_tx: Option<Sender<CaptureMsg>> = capture_ep.map(|ep| {
        let (tx, rx) = mpsc::channel::<CaptureMsg>();
        let ctx2 = ctx.clone();
        thread::Builder::new().name("proxy-capture".into()).spawn(move || {
            let sock = ctx2.socket(zmq::PUB).expect("capture PUB");
            sock.set_sndhwm(10_000).ok();
            sock.bind(&ep).expect("capture bind");
            eprintln!("[proxy] capture PUB bound at {ep}");
            while let Ok(msg) = rx.recv() {
                let _ = sock.send(msg.topic.as_bytes(), zmq::SNDMORE);
                let last = msg.frames.len();
                for (i, f) in msg.frames.iter().enumerate() {
                    let flags = if i + 1 < last { zmq::SNDMORE } else { 0 };
                    let _ = sock.send(&f[..], flags);
                }
            }
        }).expect("spawn proxy-capture");
        tx
    });

    let mut handles = Vec::new();
    for slot in 0..NUM_SLOTS {
        let front_ep = endpoint(&front_base, slot);
        let back_ep  = endpoint(&back_base,  slot);
        let ctx2 = ctx.clone();
        let cap = capture_tx.clone();
        handles.push(thread::Builder::new()
            .name(format!("proxy-{slot}"))
            .spawn(move || run_slot(slot, ctx2, front_ep, back_ep, cap))
            .expect("spawn slot"));
    }

    for h in handles { let _ = h.join(); }
    ExitCode::SUCCESS
}

fn run_slot(
    slot: usize,
    ctx: zmq::Context,
    front_ep: String,
    back_ep: String,
    capture_tx: Option<Sender<CaptureMsg>>,
) {
    let xsub = ctx.socket(zmq::XSUB).expect("XSUB");
    xsub.bind(&front_ep).expect("front bind");
    let xpub = ctx.socket(zmq::XPUB).expect("XPUB");
    xpub.bind(&back_ep).expect("back bind");
    eprintln!("[proxy] slot {slot}: front {front_ep} → back {back_ep}");

    let topic = format!("ctrl.{slot}");
    loop {
        let mut items = [
            xsub.as_poll_item(zmq::POLLIN),
            xpub.as_poll_item(zmq::POLLIN),
        ];
        if zmq::poll(&mut items, -1).is_err() { break; }

        if items[0].is_readable() {
            match xsub.recv_multipart(0) {
                Ok(frames) => {
                    forward(&xpub, &frames);
                    if let Some(cap) = capture_tx.as_ref() {
                        let _ = cap.send(CaptureMsg { topic: topic.clone(), frames });
                    }
                }
                Err(zmq::Error::ETERM) => break,
                Err(_) => continue,
            }
        }
        if items[1].is_readable() {
            // Drain subscription/unsubscription messages so they don't
            // back up. We don't propagate them upstream since our PUB
            // clients aren't topic-aware.
            match xpub.recv_multipart(0) {
                Ok(_)  => {}
                Err(zmq::Error::ETERM) => break,
                Err(_) => continue,
            }
        }
    }
}

fn forward(out: &zmq::Socket, frames: &[Vec<u8>]) {
    let last = frames.len();
    for (i, f) in frames.iter().enumerate() {
        let flags = if i + 1 < last { zmq::SNDMORE } else { 0 };
        let _ = out.send(&f[..], flags);
    }
}

fn endpoint(base: &str, slot: usize) -> String {
    if base.starts_with("tcp://") {
        if let Some((host, port)) = base.rsplit_once(':') {
            if let Ok(p) = port.parse::<u16>() {
                return format!("{host}:{}", p as usize + slot);
            }
        }
        base.to_string()
    } else {
        format!("{base}-{slot}.sock")
    }
}

fn usage() {
    eprintln!("usage: mupen64-input-zmq-proxy [--front-base EP] [--back-base EP] [--capture EP]");
}
