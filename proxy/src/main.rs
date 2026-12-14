//! Standalone fan-out proxy for mupen64plus-input-zmq.
//!
//! Bridges client `PUB` streams to the plugin's `SUB`s via XSUB/XPUB
//! pairs (one per slot). Optional capture port re-publishes every
//! forwarded message tagged with the slot topic `ctrl.<N>`, useful
//! for live logging and feeding the web visualizer.
//!
//! Naming: "slot" in this file means a *player* (the front socket a
//! team publishes to) unless it says *port* (the emulator controller
//! port a back socket feeds). They're the same index until an admin
//! re-plugs teams — see Port routing below.
//!
//! Admin override (phase 2): when `use_admin[N]` is set, the proxy
//! ignores everything coming in on the regular front[N] and instead
//! forwards messages from the per-slot `admin-in-N` IPC socket.
//!
//! Glitch system (phase 3): every slot has a small pool of glitches
//! (default 1) it can trigger. The proxy parses each forwarded
//! payload, detects a per-glitch trigger combo on the source slot's
//! input stream, and on the rising edge spends one of that slot's
//! glitches to inflict a 15-second effect on some set of *other*
//! slots:
//!
//! - `invert_x`        — all four D-pad pressed; flips stick X-axis on
//!                       every other slot.
//! - `swap_ab`         — C-up + C-left + C-right pressed; swaps A and
//!                       B on every other slot.
//! - `packet_loss`     — L + R together; drops ~98% of input frames
//!                       forwarded to every other slot, making their
//!                       controls intermittent/laggy.
//! - `mirror_neighbor` — D-pad up + C-down; afflicts exactly one
//!                       other slot — the triggerer's paired
//!                       neighbor by emulator port (see
//!                       `neighbor_in`) — turning them into a puppet
//!                       that mirrors the triggerer's input.
//!
//! "Every other slot" means every other plugged-in player.
//!
//! Port routing: a *player* (team) is the front socket a client
//! publishes to; a *port* is the emulator controller port (back
//! socket). `ROUTE[player]` picks the port, or none — the team is
//! *unplugged*. Everything about a team (glitch pool, glitches,
//! override, capture topic `ctrl.<player>`) stays keyed by player; only
//! the final hop to the plugin goes through the route. An unplugged
//! team's input reaches no port, can't trigger glitches and can't be
//! hit by them, but is still captured so the visualizer shows it.
//!
//! Live state is pushed to an `admin-state` PUB socket so the
//! visualizer can render glitch counts and active-glitch countdowns.
//!
//!     clients (PUB) ─┐
//!                    ├─→ front[P] (XSUB)─┐
//!     visualizer ──→ admin-in-P (SUB)────┤  (one branch fwd'd, based on use_admin[P])
//!                                         ↓
//!                              back[ROUTE[P]] (XPUB) ──→ plugin (SUB)
//!                                         └─────────────→ capture (PUB, optional)
//!
//!     visualizer ⇄ admin-ctrl   (REP, text commands)
//!     visualizer ←  admin-state (PUB, JSON snapshots on transitions)
//!
//! Authentication on the admin path is at the visualizer (HTTP basic
//! auth); the proxy sockets are local-only IPC and trust whoever can
//! open them on the host.

use std::env;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use serde_json::{json, Value};

const NUM_SLOTS:                usize = 4;
const DEFAULT_FRONT_BASE:    &str = "ipc:///tmp/mupen64-proxy-in";
const DEFAULT_BACK_BASE:     &str = "ipc:///tmp/mupen64-input";
const DEFAULT_ADMIN_IN_BASE: &str = "ipc:///tmp/mupen64-admin-in";
const DEFAULT_ADMIN_CTRL:    &str = "ipc:///tmp/mupen64-admin-ctrl";
const DEFAULT_ADMIN_STATE:   &str = "ipc:///tmp/mupen64-admin-state";

const INITIAL_GLITCHES:    u32 = 1;
const GLITCH_DURATION_MS: u64 = 15_000;

/// Per-slot minimum interval between capture-port emissions, in ms.
/// Caps visualizer-facing rate at ~300 events/sec/slot so a flooding
/// publisher can't starve downstream consumers. The plugin-bound
/// `backs[port]` path is unaffected — it just overwrites an atomic.
const CAPTURE_MIN_INTERVAL_MS: u64 = 3;

// BUTTONS bit layout (see src/state.rs):
//   0:dright 1:dleft 2:ddown 3:dup  4:start 5:z  6:b  7:a
//   8:cright 9:cleft 10:cdown 11:cup 12:r  13:l
const MASK_INVERT_X:        u32 = 0x000F; // all 4 D-pad
const MASK_SWAP_AB:         u32 = 0x0B00; // cup + cleft + cright (no cdown,
                                          // so common keyboards don't ghost
                                          // when chorded with the keymap)
const MASK_PACKET_LOSS:     u32 = 0x3000; // L + R
const MASK_MIRROR_NEIGHBOR: u32 = 0x0408; // dup + cdown

// Monotonic clock anchor — every now_ms() call returns ms relative to this.
// Set once on startup; never moves.
static BASELINE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
fn now_ms() -> u64 {
    BASELINE.get_or_init(Instant::now).elapsed().as_millis() as u64
}


// ----------------------------------------------------------------------------
// State.
// ----------------------------------------------------------------------------

static USE_ADMIN: [AtomicBool; NUM_SLOTS] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];

/// Per-slot switch. When false, an admin-overridden slot bypasses
/// glitches (the override is meant to be authoritative). When true,
/// glitches still land on that slot's override input — useful for
/// testing glitch effects without a real client connected. Survives
/// RESET; only `SET_ADMIN_GLITCHED` changes it.
static ADMIN_GLITCHED: [AtomicBool; NUM_SLOTS] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];

/// Per-slot glitch pool. Any rising-edge trigger from slot K spends one
/// of K's glitches; once at zero no further triggers succeed until `RESET`
/// refills them.
static GLITCHES: [AtomicU32; NUM_SLOTS] =
    [const { AtomicU32::new(INITIAL_GLITCHES) }; NUM_SLOTS];

/// Most-recent inbound payload per source slot (as a packed BUTTONS
/// u32), buffered so `mirror_neighbor` can replay it for the afflicted
/// slot. Stored pre-glitch so a puppet mirrors what the source
/// commanded, not what their game received. We use u32::MAX as a
/// sentinel for "no payload buffered yet" since 0 is a legitimate
/// neutral state.
static LAST_PAYLOAD: [AtomicU32; NUM_SLOTS] =
    [const { AtomicU32::new(u32::MAX) }; NUM_SLOTS];

/// MIRROR_TARGET[D] = the slot whose input is currently puppeting D
/// (i.e. the slot that triggered mirror_neighbor on D). Only meaningful
/// while `MIRROR_NEIGHBOR.active_until[D] > now_ms()`.
static MIRROR_TARGET: [AtomicU32; NUM_SLOTS] =
    [const { AtomicU32::new(0) }; NUM_SLOTS];

/// Last `now_ms()` we emitted a capture frame for each slot. The
/// throttle compares against this and skips emits within
/// `CAPTURE_MIN_INTERVAL_MS`.
static LAST_CAPTURE_MS: [AtomicU64; NUM_SLOTS] =
    [const { AtomicU64::new(0) }; NUM_SLOTS];

/// Returns true iff enough time has passed since the last capture
/// emit for `slot` to send another. Updates the timestamp as a side
/// effect so back-to-back callers don't both win.
fn capture_throttle_ok(slot: usize) -> bool {
    let now = now_ms();
    let last = LAST_CAPTURE_MS[slot].load(Ordering::Relaxed);
    if now.saturating_sub(last) < CAPTURE_MIN_INTERVAL_MS {
        return false;
    }
    LAST_CAPTURE_MS[slot].store(now, Ordering::Relaxed);
    true
}

/// xorshift64 PRNG state, used by packet_loss. Seeded to a non-zero
/// constant; not cryptographic — we just want a coin flip per
/// forwarded message.
static RNG_STATE: AtomicU64 = AtomicU64::new(0xDEADBEEF_CAFEBABE);

/// State shared by every glitch. `active_until[N]` is the monotonic-ms
/// deadline of the active glitch on slot N (set by another slot's trigger).
/// `prev_trigger[N]` is the last-iteration value of the trigger combo
/// for slot N's *input* stream, used to detect the rising edge so a
/// held combo only burns one glitch.
struct GlitchState {
    active_until: [AtomicU64;  NUM_SLOTS],
    prev_trigger: [AtomicBool; NUM_SLOTS],
}

macro_rules! glitch_state {
    () => {
        GlitchState {
            active_until: [const { AtomicU64::new(0)       }; NUM_SLOTS],
            prev_trigger: [const { AtomicBool::new(false) }; NUM_SLOTS],
        }
    };
}

static INVERT_X:        GlitchState = glitch_state!();
static SWAP_AB:         GlitchState = glitch_state!();
static PACKET_LOSS:     GlitchState = glitch_state!();
static MIRROR_NEIGHBOR: GlitchState = glitch_state!();

/// Registry of every glitch, in trigger-evaluation order. The index
/// here lines up with the trigger mask order used in `check_triggers`.
fn all_glitches() -> [(&'static str, &'static GlitchState); 4] {
    [
        ("invert_x",        &INVERT_X),
        ("swap_ab",         &SWAP_AB),
        ("packet_loss",     &PACKET_LOSS),
        ("mirror_neighbor", &MIRROR_NEIGHBOR),
    ]
}

const TRIGGER_MASKS: [u32; 4] = [
    MASK_INVERT_X,
    MASK_SWAP_AB,
    MASK_PACKET_LOSS,
    MASK_MIRROR_NEIGHBOR,
];

/// Index of `mirror_neighbor` in the `all_abilities()` registry, used
/// to special-case its narrower affliction set.
const MIRROR_NEIGHBOR_IDX: usize = 3;

/// Sentinel stored in `ROUTE` for an unplugged team.
const UNPLUGGED: u32 = u32::MAX;

/// ROUTE[player] = emulator port that player's input is delivered to,
/// or `UNPLUGGED`. No two players share a port (enforced by
/// `parse_route`). Identity by default. Only written from the poll
/// loop thread (SET_ROUTE), so a route change is atomic with respect
/// to forwarding.
static ROUTE: [AtomicU32; NUM_SLOTS] = [
    AtomicU32::new(0),
    AtomicU32::new(1),
    AtomicU32::new(2),
    AtomicU32::new(3),
];

type Route = [Option<usize>; NUM_SLOTS];

fn current_route() -> Route {
    let mut r: Route = [None; NUM_SLOTS];
    for (p, slot) in r.iter_mut().enumerate() {
        let v = ROUTE[p].load(Ordering::Relaxed);
        *slot = if v == UNPLUGGED { None } else { Some(v as usize) };
    }
    r
}

fn store_route(r: &Route) {
    for (p, port) in r.iter().enumerate() {
        ROUTE[p].store(port.map_or(UNPLUGGED, |x| x as u32), Ordering::Relaxed);
    }
}

fn port_of(player: usize) -> Option<usize> {
    let v = ROUTE[player].load(Ordering::Relaxed);
    if v == UNPLUGGED { None } else { Some(v as usize) }
}

fn is_plugged(player: usize) -> bool { port_of(player).is_some() }

/// Parse a route given as one token per player: a port number 0..3 or
/// `-` for unplugged. Rejects two players on the same port.
fn parse_route(tokens: &[&str]) -> Result<Route, String> {
    if tokens.len() != NUM_SLOTS {
        return Err(format!("expected {NUM_SLOTS} entries, got {}", tokens.len()));
    }
    let mut r: Route = [None; NUM_SLOTS];
    let mut taken = [false; NUM_SLOTS];
    for (p, tok) in tokens.iter().enumerate() {
        if *tok == "-" { continue; }
        let port: usize = tok.parse()
            .map_err(|_| format!("entry {p}: expected 0..{} or '-', got '{tok}'", NUM_SLOTS - 1))?;
        if port >= NUM_SLOTS {
            return Err(format!("entry {p}: port {port} out of range"));
        }
        if taken[port] {
            return Err(format!("port {port} assigned twice"));
        }
        taken[port] = true;
        r[p] = Some(port);
    }
    Ok(r)
}

/// The `mirror_neighbor` target of `player` under `route`, as a player.
/// Pairing follows the emulator ports in play, so it matches who
/// actually faces whom in the game. Sort the occupied ports, then:
///
/// - even count (2 or 4): consecutive pairs — 1st↔2nd, 3rd↔4th
/// - odd count (3): a ring — each port's neighbor is the next one
/// - fewer than 2, or `player` unplugged: no neighbor
fn neighbor_in(route: &Route, player: usize) -> Option<usize> {
    let my_port = route[player]?;
    let mut in_play: Vec<(usize, usize)> = route.iter().enumerate()
        .filter_map(|(p, port)| port.map(|port| (port, p)))
        .collect();
    in_play.sort_unstable();
    let n = in_play.len();
    if n < 2 { return None; }
    let idx = in_play.iter().position(|&(port, _)| port == my_port)?;
    let other = if n.is_multiple_of(2) { idx ^ 1 } else { (idx + 1) % n };
    Some(in_play[other].1)
}

fn neighbor_of(player: usize) -> Option<usize> {
    neighbor_in(&current_route(), player)
}


// ----------------------------------------------------------------------------
// Payload handling. Inbound clients may publish either a raw 4-byte
// packed BUTTONS u32 (preferred) or one of two JSON shapes. We
// normalize once at ingress and represent the payload internally — and
// on the wire to the plugin — as a single packed u32.
// ----------------------------------------------------------------------------

/// Map an N64 button name to its BUTTONS-layout bit, or 0 if unknown.
fn name_to_bit(name: &str) -> u32 {
    match name {
        "dright" => 1 << 0,  "dleft" => 1 << 1,  "ddown" => 1 << 2,  "dup" => 1 << 3,
        "start"  => 1 << 4,  "z"     => 1 << 5,  "b"     => 1 << 6,  "a"   => 1 << 7,
        "cright" => 1 << 8,  "cleft" => 1 << 9,  "cdown" => 1 << 10, "cup" => 1 << 11,
        "r"      => 1 << 12, "l"     => 1 << 13,
        _ => 0,
    }
}

/// Parse an inbound payload (raw u32 LE or one of the JSON shapes) into
/// a single packed BUTTONS u32. Returns None when the payload is
/// undecodable — caller drops the message.
fn normalize_to_raw(payload: &[u8]) -> Option<u32> {
    if payload.len() == 4 {
        return Some(u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]));
    }
    let v: Value = serde_json::from_slice(payload).ok()?;
    let mut buttons = 0u32;
    let mut sx: i32 = 0;
    let mut sy: i32 = 0;
    match v {
        // Compact form: [[pressed names], [x, y]]
        Value::Array(a) => {
            if let Some(Value::Array(btns)) = a.first() {
                for b in btns {
                    if let Some(s) = b.as_str() { buttons |= name_to_bit(s); }
                }
            }
            if let Some(Value::Array(stk)) = a.get(1) {
                sx = stk.first().and_then(Value::as_i64).unwrap_or(0) as i32;
                sy = stk.get(1).and_then(Value::as_i64).unwrap_or(0) as i32;
            }
        }
        // Verbose form: {"buttons": {...}, "stick": {...}}
        Value::Object(o) => {
            if let Some(b) = o.get("buttons").and_then(Value::as_object) {
                for (k, v) in b {
                    if v.as_bool() == Some(true) { buttons |= name_to_bit(k); }
                }
            }
            if let Some(stk) = o.get("stick").and_then(Value::as_object) {
                sx = stk.get("x").and_then(Value::as_i64).unwrap_or(0) as i32;
                sy = stk.get("y").and_then(Value::as_i64).unwrap_or(0) as i32;
            }
        }
        _ => {}
    }
    let x = sx.clamp(i8::MIN as i32, i8::MAX as i32) as i8;
    let y = sy.clamp(i8::MIN as i32, i8::MAX as i32) as i8;
    Some(buttons | ((x as u8 as u32) << 16) | ((y as u8 as u32) << 24))
}

/// Negate the X axis bits 16..=23 of a packed BUTTONS u32.
fn flip_x(packed: u32) -> u32 {
    let x = ((packed >> 16) & 0xFF) as i8;
    let nx = x.wrapping_neg() as u8 as u32;
    (packed & 0xFF00_FFFFu32) | (nx << 16)
}

/// Swap the A (bit 7) and B (bit 6) button bits.
fn swap_ab(packed: u32) -> u32 {
    let a = (packed >> 7) & 1;
    let b = (packed >> 6) & 1;
    if a == b { return packed; }
    (packed & !((1 << 7) | (1 << 6))) | (a << 6) | (b << 7)
}

/// Decide whether to drop this frame under packet_loss. Returns true
/// ~98% of the time (1-in-50 frames pass through).
fn should_drop_frame() -> bool {
    next_rand_u64() % 50 != 0
}

/// xorshift64: cheap, fine for coin-flip decisions.
fn next_rand_u64() -> u64 {
    let mut s = RNG_STATE.load(Ordering::Relaxed);
    if s == 0 { s = 0xDEADBEEF_CAFEBABE; }
    s ^= s << 13;
    s ^= s >> 7;
    s ^= s << 17;
    RNG_STATE.store(s, Ordering::Relaxed);
    s
}


// ----------------------------------------------------------------------------
// Ability mechanics: trigger detection + expiry sweep + dynamic poll
// timeout + state snapshot serialization.
// ----------------------------------------------------------------------------

/// Try to atomically decrement `GLITCHES[slot]`. Returns true if a glitch
/// was successfully spent; false if the pool was empty.
fn try_spend_glitch(slot: usize) -> bool {
    loop {
        let cur = GLITCHES[slot].load(Ordering::Relaxed);
        if cur == 0 { return false; }
        if GLITCHES[slot]
            .compare_exchange_weak(cur, cur - 1, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return true;
        }
    }
}

/// The players a glitch triggered by `source_slot` would land on:
/// its port-paired neighbor for mirror_neighbor, every other plugged
/// team for the rest. Empty when the source is unplugged.
fn glitch_victims(glitch_idx: usize, source_slot: usize) -> Vec<usize> {
    if !is_plugged(source_slot) { return Vec::new(); }
    if glitch_idx == MIRROR_NEIGHBOR_IDX {
        neighbor_of(source_slot).into_iter().collect()
    } else {
        (0..NUM_SLOTS).filter(|&k| k != source_slot && is_plugged(k)).collect()
    }
}

/// Write the deadlines for a single glitch triggered by `source_slot`
/// onto `victims`. Doesn't touch GLITCHES — caller decides whether to
/// spend.
fn apply_glitch_from(glitch_idx: usize, source_slot: usize, victims: &[usize]) {
    let glitches = [&INVERT_X, &SWAP_AB, &PACKET_LOSS, &MIRROR_NEIGHBOR];
    let c = glitches[glitch_idx];
    let deadline = now_ms() + GLITCH_DURATION_MS;
    for &k in victims {
        c.active_until[k].store(deadline, Ordering::Relaxed);
        if glitch_idx == MIRROR_NEIGHBOR_IDX {
            // Record who's puppeting them.
            MIRROR_TARGET[k].store(source_slot as u32, Ordering::Relaxed);
        }
    }
}

/// Afflict a single slot with a glitch directly — bypasses the source/
/// affliction-pattern relationship. Used by the admin "cast on this
/// player" UI where the operator just wants the named glitch to land
/// on the named victim for the standard duration. For mirror_neighbor,
/// the victim mirrors *their own* paired neighbor. Unplugged victims
/// (or a mirror with no neighbor in play) are refused.
fn afflict_glitch_on(glitch_idx: usize, victim_slot: usize) -> Result<(), &'static str> {
    if !is_plugged(victim_slot) { return Err("ERR unplugged"); }
    let mirror_src = if glitch_idx == MIRROR_NEIGHBOR_IDX {
        Some(neighbor_of(victim_slot).ok_or("ERR no_neighbor")?)
    } else {
        None
    };
    let glitches = [&INVERT_X, &SWAP_AB, &PACKET_LOSS, &MIRROR_NEIGHBOR];
    let c = glitches[glitch_idx];
    let deadline = now_ms() + GLITCH_DURATION_MS;
    c.active_until[victim_slot].store(deadline, Ordering::Relaxed);
    if let Some(src) = mirror_src {
        MIRROR_TARGET[victim_slot].store(src as u32, Ordering::Relaxed);
    }
    Ok(())
}

/// Process the trigger combos on a message originating from
/// `source_slot`. Each glitch's prev_trigger is latched against the
/// current bitmap so a held combo only fires once. On a rising edge we
/// try to spend one glitch from the source slot; if there's nobody to
/// hit (source unplugged, no neighbor in play, no other plugged team)
/// or the pool is empty, nothing activates but the latch still
/// updates. Returns true if any state changed.
fn maybe_trigger_glitches(source_slot: usize, packed: u32) -> bool {
    let bits = packed & 0x3FFF;
    let mut changed = false;
    for (i, mask) in TRIGGER_MASKS.iter().enumerate() {
        let pressed = (bits & mask) == *mask;
        let glitches = [&INVERT_X, &SWAP_AB, &PACKET_LOSS, &MIRROR_NEIGHBOR];
        let was = glitches[i].prev_trigger[source_slot].swap(pressed, Ordering::Relaxed);
        if !(pressed && !was) { continue; }
        let victims = glitch_victims(i, source_slot);
        if victims.is_empty() { continue; }
        if !try_spend_glitch(source_slot) { continue; }
        apply_glitch_from(i, source_slot, &victims);
        changed = true;
    }
    changed
}

/// Apply a new route. Ports whose occupant changed get one neutral
/// frame so nothing stays held from the team that left. Glitches on
/// teams that just got unplugged are cleared, and so is any mirror
/// puppeting from a now-unplugged source.
fn set_route(new: &Route, backs: &[zmq::Socket]) {
    let old = current_route();
    store_route(new);
    let occupant = |r: &Route, port: usize| r.iter().position(|p| *p == Some(port));
    for (port, back) in backs.iter().enumerate() {
        if occupant(&old, port) != occupant(new, port) {
            let _ = back.send(&0u32.to_le_bytes()[..], 0);
        }
    }
    for k in 0..NUM_SLOTS {
        if new[k].is_none() {
            for (_, c) in all_glitches() {
                c.active_until[k].store(0, Ordering::Relaxed);
            }
        }
        let src = MIRROR_TARGET[k].load(Ordering::Relaxed) as usize;
        if src < NUM_SLOTS && new[src].is_none() {
            MIRROR_NEIGHBOR.active_until[k].store(0, Ordering::Relaxed);
        }
    }
}

/// Index of a glitch by its registry name, for admin-issued TRIGGER_GLITCH. None
/// if the name doesn't match a known glitch.
fn glitch_index_by_name(name: &str) -> Option<usize> {
    all_glitches().iter().position(|(n, _)| *n == name)
}

/// Apply any active glitches to an outbound packed payload destined for
/// `dest_slot`. Admin-overridden slots bypass glitches unless that
/// slot's `ADMIN_GLITCHED` flag is set (testing aid — see
/// SET_ADMIN_GLITCHED). Returns `None` when the frame should be dropped
/// entirely (packet_loss glitch rolled to drop).
///
/// Mirror runs first because it *replaces* the payload; the rest then
/// mutate whatever's there. invert_x → swap_ab order is arbitrary and
/// they're commutative on disjoint fields. packet_loss is evaluated
/// last and short-circuits to `None`.
fn apply_glitches(dest_slot: usize, packed: u32) -> Option<u32> {
    if USE_ADMIN[dest_slot].load(Ordering::Relaxed)
        && !ADMIN_GLITCHED[dest_slot].load(Ordering::Relaxed)
    {
        return Some(packed);
    }
    let now = now_ms();
    let mut p = packed;

    if MIRROR_NEIGHBOR.active_until[dest_slot].load(Ordering::Relaxed) > now {
        let src = MIRROR_TARGET[dest_slot].load(Ordering::Relaxed) as usize;
        if src < NUM_SLOTS {
            let buf = LAST_PAYLOAD[src].load(Ordering::Relaxed);
            if buf != u32::MAX {
                p = buf;
            }
        }
    }
    if INVERT_X.active_until[dest_slot].load(Ordering::Relaxed) > now {
        p = flip_x(p);
    }
    if SWAP_AB.active_until[dest_slot].load(Ordering::Relaxed) > now {
        p = swap_ab(p);
    }
    if PACKET_LOSS.active_until[dest_slot].load(Ordering::Relaxed) > now
        && should_drop_frame()
    {
        return None;
    }
    Some(p)
}

/// Sweep all active glitch deadlines; clear any that have expired.
/// Returns true if anything just expired so the caller can push a
/// state event.
fn sweep_expirations() -> bool {
    let now = now_ms();
    let mut changed = false;
    for (_, c) in all_glitches() {
        for k in 0..NUM_SLOTS {
            let until = c.active_until[k].load(Ordering::Relaxed);
            if until > 0 && until <= now {
                // CAS so we only emit one expiry event for this deadline.
                if c.active_until[k]
                    .compare_exchange(until, 0, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Compute the next poll timeout (ms). Returns -1 when no glitches are
/// active so the loop sleeps indefinitely.
fn compute_poll_timeout() -> i64 {
    let now = now_ms();
    let mut min_deadline: Option<u64> = None;
    for (_, c) in all_glitches() {
        for k in 0..NUM_SLOTS {
            let d = c.active_until[k].load(Ordering::Relaxed);
            if d > now {
                min_deadline = Some(match min_deadline {
                    None    => d,
                    Some(m) => m.min(d),
                });
            }
        }
    }
    match min_deadline {
        Some(d) => (d.saturating_sub(now)).max(1) as i64,
        None    => -1,
    }
}

/// Build the state snapshot pushed on admin-state and returned by
/// GET_STATE. Same shape both ways so the visualizer has one parser.
/// Schema:
///   {
///     "now_ms":       u64,
///     "use_admin":    [bool; 4],
///     "admin_glitched": [bool; 4],
///     "glitches":       [u32;  4],
///     "route":          [u32 | null; 4],   (port per player, null = unplugged)
///     "active_glitches": {
///        "<name>": { "active_until_ms": [u64; 4] }, ...
///     }
///   }
fn build_state_snapshot() -> String {
    let use_admin: Vec<bool> = USE_ADMIN.iter()
        .map(|a| a.load(Ordering::Relaxed))
        .collect();
    let admin_glitched: Vec<bool> = ADMIN_GLITCHED.iter()
        .map(|a| a.load(Ordering::Relaxed))
        .collect();
    let glitches: Vec<u32> = GLITCHES.iter()
        .map(|a| a.load(Ordering::Relaxed))
        .collect();
    let mut active_glitches = serde_json::Map::new();
    for (name, c) in all_glitches() {
        let active_until: Vec<u64> = c.active_until.iter()
            .map(|a| a.load(Ordering::Relaxed))
            .collect();
        active_glitches.insert(name.to_string(), json!({
            "active_until_ms": active_until,
        }));
    }
    json!({
        "now_ms":          now_ms(),
        "use_admin":       use_admin,
        "admin_glitched":  admin_glitched,
        "glitches":        glitches,
        "route":           current_route(),
        "active_glitches": Value::Object(active_glitches),
    }).to_string()
}

/// Refill every slot's glitch pool to `count` and clear any active glitches.
fn reset_all(count: u32) {
    for k in 0..NUM_SLOTS {
        GLITCHES[k].store(count, Ordering::Relaxed);
    }
    for (_, c) in all_glitches() {
        for k in 0..NUM_SLOTS {
            c.active_until[k].store(0, Ordering::Relaxed);
            c.prev_trigger[k].store(false, Ordering::Relaxed);
        }
    }
}


// ----------------------------------------------------------------------------
// CLI args + socket-name helpers.
// ----------------------------------------------------------------------------

struct Args {
    fronts:         Fronts,
    back_base:      String,
    admin_in_base:  String,
    admin_ctrl:     String,
    admin_state:    String,
    capture:        Option<String>,
    route:          Route,
}

/// Client-facing endpoints. Either a common base with per-slot suffix
/// derivation, or an explicit endpoint per slot (`--front N=EP`, one
/// for each of the four slots — makes the port layout unguessable).
enum Fronts {
    Base(String),
    Explicit([String; NUM_SLOTS]),
}

impl Fronts {
    fn endpoint(&self, slot: usize) -> String {
        match self {
            Fronts::Base(base)         => endpoint_from_base(base, slot),
            Fronts::Explicit(per_slot) => per_slot[slot].clone(),
        }
    }
}

fn print_help() {
    eprintln!("Usage: mupen64-input-zmq-proxy [options]");
    eprintln!();
    eprintln!("Bridges client PUB streams to the plugin's SUBs via 4 XSUB/XPUB pairs,");
    eprintln!("with optional admin override + ability state (per slot, IPC-only).");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --front-base BASE     client-facing endpoint base (default {DEFAULT_FRONT_BASE})");
    eprintln!("                         suffixed -0..-3.sock for ipc:// or :PORT+slot for tcp://");
    eprintln!("  --front N=EP          explicit endpoint for slot N (0..3), repeatable.");
    eprintln!("                         All 4 slots must be given. Mutually exclusive with");
    eprintln!("                         --front-base. Makes per-player ports unguessable.");
    eprintln!("  --back-base  BASE     plugin-facing endpoint base (default {DEFAULT_BACK_BASE})");
    eprintln!("  --admin-in-base BASE  per-slot admin input endpoint base, IPC ONLY");
    eprintln!("                         (default {DEFAULT_ADMIN_IN_BASE})");
    eprintln!("  --admin-ctrl EP       REP control socket, IPC ONLY");
    eprintln!("                         (default {DEFAULT_ADMIN_CTRL})");
    eprintln!("  --admin-state EP      PUB state-snapshot socket, IPC ONLY");
    eprintln!("                         (default {DEFAULT_ADMIN_STATE})");
    eprintln!("  --capture    EP       capture endpoint (PUB) re-publishing 'ctrl.N' + payload");
    eprintln!("  --route R             initial player->port routing, one entry per player:");
    eprintln!("                         a port 0..3 or '-' for unplugged, e.g. 2,0,-,1");
    eprintln!("                         (default 0,1,2,3). Admins can change it live.");
    eprintln!("  -h, --help            show this help");
}

fn parse_args() -> Result<Args, String> {
    let mut front_base: Option<String>                    = None;
    let mut front_slot: [Option<String>; NUM_SLOTS]       = [const { None }; NUM_SLOTS];
    let mut back_base       = DEFAULT_BACK_BASE.to_string();
    let mut admin_in_base   = DEFAULT_ADMIN_IN_BASE.to_string();
    let mut admin_ctrl      = DEFAULT_ADMIN_CTRL.to_string();
    let mut admin_state     = DEFAULT_ADMIN_STATE.to_string();
    let mut capture: Option<String> = None;
    let mut route: Route = [Some(0), Some(1), Some(2), Some(3)];

    let mut it = env::args().skip(1);
    while let Some(opt) = it.next() {
        match opt.as_str() {
            "--front-base" => {
                front_base = Some(it.next().ok_or("missing --front-base value")?);
            }
            "--front" => {
                let raw = it.next().ok_or("missing --front value (expected N=EP)")?;
                let (n, ep) = raw.split_once('=')
                    .ok_or_else(|| format!("--front expects N=EP, got '{raw}'"))?;
                let slot: usize = n.parse()
                    .map_err(|_| format!("--front slot must be 0..{}, got '{n}'", NUM_SLOTS - 1))?;
                if slot >= NUM_SLOTS {
                    return Err(format!("--front slot must be 0..{}, got {slot}", NUM_SLOTS - 1));
                }
                if front_slot[slot].is_some() {
                    return Err(format!("--front slot {slot} specified more than once"));
                }
                front_slot[slot] = Some(ep.to_string());
            }
            "--back-base"     => back_base     = it.next().ok_or("missing --back-base value")?,
            "--admin-in-base" => admin_in_base = it.next().ok_or("missing --admin-in-base value")?,
            "--admin-ctrl"    => admin_ctrl    = it.next().ok_or("missing --admin-ctrl value")?,
            "--admin-state"   => admin_state   = it.next().ok_or("missing --admin-state value")?,
            "--capture"       => capture       = Some(it.next().ok_or("missing --capture value")?),
            "--route" => {
                let raw = it.next().ok_or("missing --route value")?;
                let tokens: Vec<&str> = raw.split(',').map(str::trim).collect();
                route = parse_route(&tokens).map_err(|e| format!("--route: {e}"))?;
            }
            "-h" | "--help"   => { print_help(); std::process::exit(0); }
            other => return Err(format!("unknown arg: {other}")),
        }
    }

    let any_slot = front_slot.iter().any(Option::is_some);
    let fronts = match (front_base, any_slot) {
        (Some(_), true) => return Err(
            "--front-base and --front are mutually exclusive".into()),
        (None, true) => {
            let mut out: [String; NUM_SLOTS] = Default::default();
            for slot in 0..NUM_SLOTS {
                out[slot] = front_slot[slot].clone()
                    .ok_or_else(|| format!("--front slot {slot} not specified \
                        (all {NUM_SLOTS} slots must be given when using --front)"))?;
            }
            Fronts::Explicit(out)
        }
        (Some(base), false) => Fronts::Base(base),
        (None, false)       => Fronts::Base(DEFAULT_FRONT_BASE.to_string()),
    };

    if !admin_in_base.starts_with("ipc://") {
        return Err("--admin-in-base must be ipc:// (admin override is local-only)".into());
    }
    if !admin_ctrl.starts_with("ipc://") {
        return Err("--admin-ctrl must be ipc:// (admin control is local-only)".into());
    }
    if !admin_state.starts_with("ipc://") {
        return Err("--admin-state must be ipc:// (admin state is local-only)".into());
    }
    Ok(Args { fronts, back_base, admin_in_base, admin_ctrl, admin_state, capture, route })
}

fn endpoint_from_base(base: &str, slot: usize) -> String {
    if base.starts_with("ipc://") {
        format!("{base}-{slot}.sock")
    } else if base.starts_with("tcp://") {
        if let Some(colon) = base.rfind(':') {
            let port_part = &base[colon + 1..];
            if let Ok(port) = port_part.parse::<u16>() {
                let host = &base[..colon];
                return format!("{host}:{}", port + slot as u16);
            }
        }
        format!("{base}{slot}")
    } else {
        format!("{base}-{slot}")
    }
}

fn cleanup_ipc(endpoint: &str) {
    if let Some(path) = endpoint.strip_prefix("ipc://") {
        let _ = std::fs::remove_file(path);
    }
}


// ----------------------------------------------------------------------------
// main + the polling loop.
// ----------------------------------------------------------------------------

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => { eprintln!("error: {e}\n"); print_help(); return ExitCode::from(2); }
    };
    let _ = now_ms(); // anchor the monotonic clock before anything else.

    let ctx = zmq::Context::new();

    let mut fronts: Vec<zmq::Socket> = Vec::with_capacity(NUM_SLOTS);
    let mut backs:  Vec<zmq::Socket> = Vec::with_capacity(NUM_SLOTS);
    for slot in 0..NUM_SLOTS {
        let f_ep = args.fronts.endpoint(slot);
        let b_ep = endpoint_from_base(&args.back_base, slot);
        cleanup_ipc(&f_ep);
        cleanup_ipc(&b_ep);

        let f = ctx.socket(zmq::XSUB).expect("XSUB socket");
        if let Err(e) = f.bind(&f_ep) {
            eprintln!("bind front {f_ep}: {e}");
            return ExitCode::from(1);
        }
        if let Err(e) = f.send(&[0x01u8][..], 0) {
            eprintln!("subscribe-all front {f_ep}: {e}");
            return ExitCode::from(1);
        }
        let b = ctx.socket(zmq::XPUB).expect("XPUB socket");
        if let Err(e) = b.bind(&b_ep) {
            eprintln!("bind back {b_ep}: {e}");
            return ExitCode::from(1);
        }
        eprintln!("slot {slot}:  clients {f_ep}  ->  plugin {b_ep}");
        fronts.push(f);
        backs.push(b);
    }

    let mut admin_ins: Vec<zmq::Socket> = Vec::with_capacity(NUM_SLOTS);
    for slot in 0..NUM_SLOTS {
        let ep = endpoint_from_base(&args.admin_in_base, slot);
        cleanup_ipc(&ep);
        let s = ctx.socket(zmq::SUB).expect("admin-in SUB");
        s.set_subscribe(b"").expect("admin-in subscribe");
        if let Err(e) = s.bind(&ep) {
            eprintln!("bind admin-in {ep}: {e}");
            return ExitCode::from(1);
        }
        eprintln!("admin-in slot {slot}: {ep}");
        admin_ins.push(s);
    }

    cleanup_ipc(&args.admin_ctrl);
    let admin_ctrl = ctx.socket(zmq::REP).expect("admin-ctrl REP");
    if let Err(e) = admin_ctrl.bind(&args.admin_ctrl) {
        eprintln!("bind admin-ctrl {}: {e}", args.admin_ctrl);
        return ExitCode::from(1);
    }
    eprintln!("admin-ctrl: {}", args.admin_ctrl);

    cleanup_ipc(&args.admin_state);
    let admin_state = ctx.socket(zmq::PUB).expect("admin-state PUB");
    if let Err(e) = admin_state.bind(&args.admin_state) {
        eprintln!("bind admin-state {}: {e}", args.admin_state);
        return ExitCode::from(1);
    }
    eprintln!("admin-state: {}", args.admin_state);

    let capture: Option<zmq::Socket> = match args.capture.as_ref() {
        Some(ep) => {
            cleanup_ipc(ep);
            let s = ctx.socket(zmq::PUB).expect("capture PUB");
            if let Err(e) = s.bind(ep) {
                eprintln!("bind capture {ep}: {e}");
                return ExitCode::from(1);
            }
            eprintln!("capture: {ep}  (subscribe to receive 'ctrl.<slot>' frames)");
            Some(s)
        }
        None => None,
    };

    store_route(&args.route);
    eprintln!("route (player -> port): {}", fmt_route(&args.route));

    eprintln!("proxy running. Ctrl+C to stop.");

    let admin_ctrl_idx = 3 * NUM_SLOTS;
    loop {
        let mut items: Vec<zmq::PollItem> = fronts.iter().chain(backs.iter())
            .chain(admin_ins.iter())
            .chain(std::iter::once(&admin_ctrl))
            .map(|s| s.as_poll_item(zmq::POLLIN))
            .collect();

        // Sleep at most until the nearest ability deadline; -1 means
        // "no deadlines active, wait forever for a socket event."
        let timeout = compute_poll_timeout();
        if let Err(e) = zmq::poll(&mut items, timeout) {
            eprintln!("poll: {e}");
            break;
        }

        let mut state_changed = false;

        for slot in 0..NUM_SLOTS {
            let use_admin = USE_ADMIN[slot].load(Ordering::Relaxed);
            // Front XSUB: forward unless an admin override is active.
            if items[slot].is_readable() {
                drain(&fronts[slot], &backs, capture.as_ref(),
                      slot, /*forward=*/!use_admin, &mut state_changed);
            }
            // Back XPUB carries subscription messages upstream. Fronts
            // already subscribe to everything, so it doesn't matter
            // that this is indexed by port rather than routed.
            if items[NUM_SLOTS + slot].is_readable() {
                if let Ok(frames) = backs[slot].recv_multipart(zmq::DONTWAIT) {
                    send_frames(&fronts[slot], &frames);
                }
            }
            // Admin-in SUB: forward only while override is on.
            if items[2 * NUM_SLOTS + slot].is_readable() {
                drain(&admin_ins[slot], &backs, capture.as_ref(),
                      slot, /*forward=*/use_admin, &mut state_changed);
            }
        }
        if items[admin_ctrl_idx].is_readable() {
            if handle_admin_ctrl(&admin_ctrl, &backs) {
                state_changed = true;
            }
        }

        // Any deadlines that crossed `now` while we were sleeping or
        // processing events get cleared and trigger one state event.
        if sweep_expirations() {
            state_changed = true;
        }

        if state_changed {
            let snap = build_state_snapshot();
            let _ = admin_state.send(snap.as_bytes(), 0);
        }
    }

    ExitCode::SUCCESS
}


/// Drain whatever the source socket has and either forward (when
/// `forward` is true) or throw it away. Inbound messages are
/// 2-frame `[seq, payload]` (clients still send a seq); we normalize
/// the payload to a packed u32 once and operate on that for the rest
/// of the pipeline. The plugin receives a single 4-byte frame on
/// `backs[port_of(slot)]` (no seq — the port identity is implicit in
/// which socket it arrives on). Capture port still gets the full
/// `[topic, seq, payload]` so visualizers can show sequence numbers.
///
/// While forwarding, trigger detection runs against the source slot,
/// any active glitch is applied to the outbound payload, and any slot
/// currently mirroring `slot` gets a fresh payload fanned out to *its*
/// port — so a puppeted player keeps receiving frames even when their
/// own input pipeline is silent. An unplugged slot's input only goes
/// to capture.
fn drain(
    src:           &zmq::Socket,
    backs:         &[zmq::Socket],
    capture:       Option<&zmq::Socket>,
    slot:          usize,
    forward:       bool,
    state_changed: &mut bool,
) {
    loop {
        match src.recv_multipart(zmq::DONTWAIT) {
            Ok(frames) if !frames.is_empty() => {
                if !forward { continue; }
                if frames.len() < 2 { continue; }
                let Some(packed) = normalize_to_raw(&frames[1]) else { continue };
                // Always update rising-edge latches + maybe spend a
                // glitch. The trigger machinery should see every frame
                // even when we drop the input below. (An unplugged
                // source only updates its latches; nothing fires.)
                if maybe_trigger_glitches(slot, packed) {
                    *state_changed = true;
                }
                // Unplugged: the input reaches no port, but still goes
                // out on capture (raw) so the team can see it's live.
                let Some(port) = port_of(slot) else {
                    emit_capture(capture, slot, &frames[0], packed);
                    continue;
                };
                // Drop any input whose buttons satisfy a glitch trigger
                // combo: the player meant to cast, not to steer with
                // all the chord buttons pressed. The plugin keeps the
                // last non-trigger state until the player releases.
                let bits = packed & 0x3FFF;
                if TRIGGER_MASKS.iter().any(|m| (bits & m) == *m) {
                    continue;
                }
                // Buffer pre-glitch payload so mirroring slots see what
                // the source actually commanded (also dropped on a
                // trigger frame, so the mirror keeps the prior state).
                LAST_PAYLOAD[slot].store(packed, Ordering::Relaxed);
                if let Some(out) = apply_glitches(slot, packed) {
                    let _ = backs[port].send(&out.to_le_bytes()[..], 0);
                    emit_capture(capture, slot, &frames[0], out);
                }
                fan_out_to_mirrors(slot, &frames[0], packed, backs, capture);
            }
            Ok(_) => {}
            Err(zmq::Error::EAGAIN) => break,
            Err(_) => break,
        }
    }
}

/// For every slot currently mirroring `source_slot`, apply *that*
/// slot's glitches on top of the source's buffered (pre-glitch) payload
/// and forward to its port + capture. Skip unplugged destinations, and
/// those whose admin override is authoritative — those only receive
/// glitches when the per-slot `admin_glitched` flag is set.
fn fan_out_to_mirrors(
    source_slot:    usize,
    seq_frame:      &[u8],
    source_payload: u32,
    backs:          &[zmq::Socket],
    capture:        Option<&zmq::Socket>,
) {
    let now = now_ms();
    for k in 0..NUM_SLOTS {
        if k == source_slot { continue; }
        if MIRROR_NEIGHBOR.active_until[k].load(Ordering::Relaxed) <= now { continue; }
        if MIRROR_TARGET[k].load(Ordering::Relaxed) as usize != source_slot { continue; }
        if USE_ADMIN[k].load(Ordering::Relaxed)
            && !ADMIN_GLITCHED[k].load(Ordering::Relaxed)
        {
            continue;
        }
        let Some(port) = port_of(k) else { continue };
        let Some(out) = apply_glitches(k, source_payload) else { continue };
        let _ = backs[port].send(&out.to_le_bytes()[..], 0);
        emit_capture(capture, k, seq_frame, out);
    }
}

/// Re-publish one frame on the capture port as `[ctrl.<player>, seq,
/// payload]`, subject to the per-player throttle.
fn emit_capture(capture: Option<&zmq::Socket>, player: usize, seq_frame: &[u8], payload: u32) {
    let Some(c) = capture else { return };
    if !capture_throttle_ok(player) { return; }
    let topic = format!("ctrl.{player}");
    let _ = c.send(topic.as_bytes(), zmq::SNDMORE);
    let _ = c.send(seq_frame, zmq::SNDMORE);
    let _ = c.send(&payload.to_le_bytes()[..], 0);
}

fn fmt_route(r: &Route) -> String {
    r.iter()
        .map(|p| p.map_or_else(|| "-".to_string(), |x| x.to_string()))
        .collect::<Vec<_>>()
        .join(",")
}

fn send_frames(sock: &zmq::Socket, frames: &[Vec<u8>]) {
    if frames.is_empty() { return; }
    let last = frames.len() - 1;
    for (i, frame) in frames.iter().enumerate() {
        let flag = if i < last { zmq::SNDMORE } else { 0 };
        let _ = sock.send(frame.as_slice(), flag);
    }
}

/// Handle one admin-ctrl request. The protocol is line-delimited text:
///
///     USE_ADMIN <slot> <0|1>      -> "OK" or "ERR ..."
///     SET_ADMIN_GLITCHED <slot> <0|1>
///                                 -> "OK"  (per slot; when 1, glitches
///                                    still affect that slot's admin-
///                                    override input)
///     RESET [<count>]             -> "OK"  (refills all slots to
///                                    `count`, default INITIAL_GLITCHES;
///                                    clears active glitches)
///     SET_GLITCHES <slot> <count>   -> "OK"  (set one slot's glitch pool)
///     TRIGGER_GLITCH <slot> <glitch_name>   -> "OK"  (directly afflict `slot`
///                                    with the named glitch for the
///                                    standard duration; does NOT
///                                    spend a glitch)
///     CLEAR_GLITCH <slot> <glitch_name>
///                                 -> "OK"  (clear the named glitch on
///                                    `slot` immediately)
///     SET_ROUTE <p0> <p1> <p2> <p3>
///                                 -> "OK"  (player N -> emulator port
///                                    pN, 0..3, or '-' for unplugged;
///                                    two players can't share a port.
///                                    Survives RESET.)
///     GET_STATE                   -> JSON snapshot (same shape as
///                                    admin-state push)
///
/// TRIGGER_GLITCH replies "ERR unplugged" for an unplugged victim and
/// "ERR no_neighbor" for a mirror with no neighbor in play.
///
/// Always sends exactly one reply (REQ/REP demands it). Returns true
/// if a state-affecting command ran (so the caller can also push the
/// new state over admin-state).
fn handle_admin_ctrl(sock: &zmq::Socket, backs: &[zmq::Socket]) -> bool {
    let req = match sock.recv_string(0) {
        Ok(Ok(s)) => s,
        _ => {
            let _ = sock.send("ERR invalid", 0);
            return false;
        }
    };
    let parts: Vec<&str> = req.split_whitespace().collect();
    let (reply, changed) = match parts.as_slice() {
        ["USE_ADMIN", slot, on] => match (slot.parse::<usize>(), on.parse::<u8>()) {
            (Ok(s), Ok(v)) if s < NUM_SLOTS => {
                USE_ADMIN[s].store(v != 0, Ordering::Relaxed);
                ("OK".to_string(), true)
            }
            _ => ("ERR bad_args".to_string(), false),
        },
        ["SET_ADMIN_GLITCHED", slot, on] => match (slot.parse::<usize>(), on.parse::<u8>()) {
            (Ok(s), Ok(v)) if s < NUM_SLOTS => {
                ADMIN_GLITCHED[s].store(v != 0, Ordering::Relaxed);
                ("OK".to_string(), true)
            }
            _ => ("ERR bad_args".to_string(), false),
        },
        ["RESET"] => {
            reset_all(INITIAL_GLITCHES);
            ("OK".to_string(), true)
        }
        ["RESET", count] => match count.parse::<u32>() {
            Ok(n) => { reset_all(n); ("OK".to_string(), true) }
            Err(_) => ("ERR bad_args".to_string(), false),
        },
        ["SET_GLITCHES", slot, count] => match (slot.parse::<usize>(), count.parse::<u32>()) {
            (Ok(s), Ok(n)) if s < NUM_SLOTS => {
                GLITCHES[s].store(n, Ordering::Relaxed);
                ("OK".to_string(), true)
            }
            _ => ("ERR bad_args".to_string(), false),
        },
        ["TRIGGER_GLITCH", slot, name] => match slot.parse::<usize>() {
            Ok(s) if s < NUM_SLOTS => match glitch_index_by_name(name) {
                Some(i) => match afflict_glitch_on(i, s) {
                    Ok(())   => ("OK".to_string(), true),
                    Err(e)   => (e.to_string(), false),
                },
                None => ("ERR unknown_glitch".to_string(), false),
            },
            _ => ("ERR bad_args".to_string(), false),
        },
        ["CLEAR_GLITCH", slot, name] => match slot.parse::<usize>() {
            Ok(s) if s < NUM_SLOTS => match glitch_index_by_name(name) {
                Some(i) => {
                    let glitches = [&INVERT_X, &SWAP_AB, &PACKET_LOSS, &MIRROR_NEIGHBOR];
                    glitches[i].active_until[s].store(0, Ordering::Relaxed);
                    ("OK".to_string(), true)
                }
                None => ("ERR unknown_glitch".to_string(), false),
            },
            _ => ("ERR bad_args".to_string(), false),
        },
        ["SET_ROUTE", rest @ ..] => match parse_route(rest) {
            Ok(r) => {
                set_route(&r, backs);
                eprintln!("route (player -> port): {}", fmt_route(&r));
                ("OK".to_string(), true)
            }
            Err(e) => (format!("ERR bad_route {e}"), false),
        },
        ["GET_STATE"] => (build_state_snapshot(), false),
        _ => ("ERR unknown_cmd".to_string(), false),
    };
    let _ = sock.send(&reply, 0);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_route_accepts_ports_and_unplugged() {
        assert_eq!(parse_route(&["0", "1", "2", "3"]), Ok([Some(0), Some(1), Some(2), Some(3)]));
        assert_eq!(parse_route(&["2", "-", "0", "-"]), Ok([Some(2), None, Some(0), None]));
        assert_eq!(parse_route(&["-", "-", "-", "-"]), Ok([None; 4]));
    }

    #[test]
    fn parse_route_rejects_bad_input() {
        assert!(parse_route(&["0", "0", "1", "2"]).is_err()); // shared port
        assert!(parse_route(&["0", "1", "2"]).is_err());      // too short
        assert!(parse_route(&["0", "1", "2", "4"]).is_err()); // out of range
        assert!(parse_route(&["0", "1", "x", "3"]).is_err()); // junk
    }

    #[test]
    fn four_in_play_pairs_consecutive_ports() {
        // Identity: P1<->P2, P3<->P4, same as before routing existed.
        let r = [Some(0), Some(1), Some(2), Some(3)];
        assert_eq!(neighbor_in(&r, 0), Some(1));
        assert_eq!(neighbor_in(&r, 1), Some(0));
        assert_eq!(neighbor_in(&r, 2), Some(3));
        assert_eq!(neighbor_in(&r, 3), Some(2));
        // Pairing follows ports: team 0 on port 3 pairs with whoever is on port 2.
        let r = [Some(3), Some(0), Some(2), Some(1)];
        assert_eq!(neighbor_in(&r, 0), Some(2));
        assert_eq!(neighbor_in(&r, 1), Some(3));
    }

    #[test]
    fn two_in_play_pair_with_each_other() {
        // Teams 2 and 4 (players 1 and 3) on ports 1 and 2.
        let r = [None, Some(0), None, Some(1)];
        assert_eq!(neighbor_in(&r, 1), Some(3));
        assert_eq!(neighbor_in(&r, 3), Some(1));
        assert_eq!(neighbor_in(&r, 0), None);
        // Non-adjacent ports still pair.
        let r = [Some(0), None, Some(3), None];
        assert_eq!(neighbor_in(&r, 0), Some(2));
        assert_eq!(neighbor_in(&r, 2), Some(0));
    }

    #[test]
    fn three_in_play_form_a_ring() {
        let r = [Some(0), Some(1), Some(2), None];
        assert_eq!(neighbor_in(&r, 0), Some(1));
        assert_eq!(neighbor_in(&r, 1), Some(2));
        assert_eq!(neighbor_in(&r, 2), Some(0));
        assert_eq!(neighbor_in(&r, 3), None);
    }

    #[test]
    fn one_in_play_has_no_neighbor() {
        let r = [None, None, Some(2), None];
        assert_eq!(neighbor_in(&r, 2), None);
    }
}
