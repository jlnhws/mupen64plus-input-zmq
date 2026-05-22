//! ZMQ recv thread.
//!
//! One thread polls all four per-slot SUB sockets together. Each
//! socket is bound or connected to its configured `endpoint_n`
//! depending on `mode`. A per-slot watchdog resets the slot to
//! neutral after `disconnect_timeout_ms` of silence.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::config::{self, Mode};
use crate::{log_error, log_info, log_warn, state};

const NUM: usize = state::NUM_CONTROLLERS;
const POLL_TIMEOUT_MS: i64 = 50;

static SHOULD_STOP: AtomicBool = AtomicBool::new(false);
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static MSG_COUNT: [AtomicU64; NUM] = [
    AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0),
];
// 0 means "never seen a message". Otherwise milliseconds since the
// recv thread's monotonic baseline.
static LAST_SEEN_MS: [AtomicU64; NUM] = [
    AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0),
];

pub fn start() {
    let mut slot = THREAD.lock().unwrap();
    if slot.is_some() {
        // Already running. InitiateControllers can be called more than
        // once (e.g. on ROM reload); only the first call brings the
        // recv thread up.
        return;
    }
    SHOULD_STOP.store(false, Ordering::Relaxed);
    match thread::Builder::new()
        .name("zmq-input-recv".into())
        .spawn(run_loop)
    {
        Ok(h) => {
            *slot = Some(h);
            log_info("ZMQ recv thread started");
        }
        Err(e) => log_error(&format!("failed to spawn ZMQ recv thread: {e}")),
    }
}

pub fn stop() {
    SHOULD_STOP.store(true, Ordering::Relaxed);
    if let Some(handle) = THREAD.lock().unwrap().take() {
        let _ = handle.join();
    }
    // In bind mode, the IPC socket files are owned by us — clean them up.
    // In connect mode the proxy owns them; leave them alone.
    let cfg = config::get();
    if cfg.mode == Mode::Bind {
        for ep in &cfg.endpoints {
            if let Some(path) = ep.strip_prefix("ipc://") {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    log_info("ZMQ recv thread stopped");
}

fn run_loop() {
    let cfg = config::get();
    let ctx = zmq::Context::new();

    let mut sockets: Vec<zmq::Socket> = Vec::with_capacity(NUM);
    for slot in 0..NUM {
        match build_socket(&ctx, &cfg.endpoints[slot], cfg.mode) {
            Ok(s) => {
                log_info(&format!(
                    "slot {slot} {}ed on {}",
                    cfg.mode.as_str(), cfg.endpoints[slot]
                ));
                sockets.push(s);
            }
            Err(e) => {
                log_error(&format!(
                    "slot {slot} ({}) setup failed: {e}",
                    cfg.endpoints[slot]
                ));
                // Push a dummy socket so indexing into `sockets` stays
                // slot-aligned. A SUB without bind/connect just sits idle.
                if let Ok(s) = ctx.socket(zmq::SUB) {
                    sockets.push(s);
                } else {
                    return;
                }
            }
        }
    }

    let baseline = Instant::now();
    let timeout_ms = cfg.disconnect_timeout_ms as u64;

    while !SHOULD_STOP.load(Ordering::Relaxed) {
        let mut items: Vec<zmq::PollItem> =
            sockets.iter().map(|s| s.as_poll_item(zmq::POLLIN)).collect();

        match zmq::poll(&mut items, POLL_TIMEOUT_MS) {
            Ok(_) => {}
            Err(zmq::Error::ETERM) => break,
            Err(e) => {
                log_warn(&format!("zmq poll: {e}"));
                continue;
            }
        }

        for slot in 0..NUM {
            if items[slot].is_readable() {
                drain_slot(slot, &sockets[slot], &baseline);
            }
        }

        if timeout_ms > 0 {
            watchdog_tick(&baseline, timeout_ms);
        }
    }
}

fn build_socket(ctx: &zmq::Context, endpoint: &str, mode: Mode) -> Result<zmq::Socket, String> {
    let socket = ctx
        .socket(zmq::SUB)
        .map_err(|e| format!("SUB socket: {e}"))?;
    // CONFLATE is incompatible with multipart messages — libzmq's docs
    // describe the combination as "undefined" and in practice it keeps
    // only the first frame, so our seq+payload pair arrives as just the
    // seq. drain_slot already empties the queue on each poll and the
    // latest message overwrites STATE, so "newest wins" still holds.
    socket
        .set_subscribe(b"")
        .map_err(|e| format!("set_subscribe: {e}"))?;
    match mode {
        Mode::Bind => {
            // Best-effort cleanup of a stale IPC socket file.
            if let Some(path) = endpoint.strip_prefix("ipc://") {
                let _ = std::fs::remove_file(path);
            }
            socket
                .bind(endpoint)
                .map_err(|e| format!("bind {endpoint}: {e}"))?;
        }
        Mode::Connect => {
            socket
                .connect(endpoint)
                .map_err(|e| format!("connect {endpoint}: {e}"))?;
        }
    }
    Ok(socket)
}

fn drain_slot(slot: usize, socket: &zmq::Socket, baseline: &Instant) {
    loop {
        match socket.recv_bytes(zmq::DONTWAIT) {
            Ok(payload) => process_payload(slot, &payload, baseline),
            Err(zmq::Error::EAGAIN) => break,
            Err(zmq::Error::ETERM) => break,
            Err(e) => {
                log_warn(&format!("slot {slot} recv: {e}"));
                break;
            }
        }
    }
}

/// Wire format from the proxy: exactly one ZMQ frame of exactly 4
/// bytes (packed BUTTONS u32 LE). The proxy normalizes any client-side
/// JSON to this shape before forwarding, and the seq tag never reaches
/// the plugin — slot identity is implicit in which socket fired.
fn process_payload(slot: usize, payload: &[u8], baseline: &Instant) {
    if payload.len() != 4 {
        log_warn(&format!(
            "slot {slot}: expected 4-byte payload, got {}",
            payload.len()
        ));
        return;
    }
    let packed = u32::from_le_bytes(payload.try_into().unwrap());
    state::store(slot, packed);
    LAST_SEEN_MS[slot].store(elapsed_ms(baseline).max(1), Ordering::Relaxed);
    let n = MSG_COUNT[slot].fetch_add(1, Ordering::Relaxed);
    if n == 0 {
        log_info(&format!(
            "slot {slot} first input: packed=0x{packed:08x}"
        ));
    }
}

fn watchdog_tick(baseline: &Instant, timeout_ms: u64) {
    let now = elapsed_ms(baseline);
    for slot in 0..NUM {
        let last = LAST_SEEN_MS[slot].load(Ordering::Relaxed);
        if last == 0 {
            continue; // never seen a message — leave at default neutral
        }
        if now.saturating_sub(last) > timeout_ms && state::load(slot) != 0 {
            state::store(slot, 0);
            log_info(&format!(
                "slot {slot} idle > {timeout_ms} ms, resetting to neutral"
            ));
        }
    }
}

fn elapsed_ms(baseline: &Instant) -> u64 {
    baseline.elapsed().as_millis() as u64
}
