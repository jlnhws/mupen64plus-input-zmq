//! Per-controller state, packed for the Mupen64Plus `BUTTONS` layout.
//!
//! Each slot holds an `AtomicU32` whose bits match the layout of the
//! `BUTTONS` union from `m64p_plugin.h`:
//!
//! ```text
//!   bit  0  R_DPAD       bit  8  R_CBUTTON
//!   bit  1  L_DPAD       bit  9  L_CBUTTON
//!   bit  2  D_DPAD       bit 10  D_CBUTTON
//!   bit  3  U_DPAD       bit 11  U_CBUTTON
//!   bit  4  START_BUTTON bit 12  R_TRIG
//!   bit  5  Z_TRIG       bit 13  L_TRIG
//!   bit  6  B_BUTTON     bits 14-15 reserved (always 0)
//!   bit  7  A_BUTTON     bits 16-23 X_AXIS (signed i8)
//!                        bits 24-31 Y_AXIS (signed i8)
//! ```
//!
//! Writing the packed `u32` directly through the `BUTTONS *` pointer
//! the emulator hands us is sound because `BUTTONS` is
//! `union { unsigned int Value; struct { /* bitfields */ }; }` —
//! the union member explicitly specifies a 32-bit Value at this layout.

use std::sync::atomic::{AtomicU32, Ordering};

pub const NUM_CONTROLLERS: usize = 4;

static STATE: [AtomicU32; NUM_CONTROLLERS] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];

/// Logical N64 button state. Field names mirror the JSON wire format
/// (`a`, `b`, `z`, `start`, `l`, `r`, `cup`/`cdown`/`cleft`/`cright`,
/// `dup`/`ddown`/`dleft`/`dright`).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buttons {
    pub a:      bool,
    pub b:      bool,
    pub z:      bool,
    pub start:  bool,
    pub l:      bool,
    pub r:      bool,
    pub cup:    bool,
    pub cdown:  bool,
    pub cleft:  bool,
    pub cright: bool,
    pub dup:    bool,
    pub ddown:  bool,
    pub dleft:  bool,
    pub dright: bool,
}

/// Pack a logical state into the 32-bit BUTTONS layout.
pub fn pack(b: &Buttons, x: i8, y: i8) -> u32 {
    let mut v: u32 = 0;
    if b.dright { v |= 1 << 0;  }   // R_DPAD
    if b.dleft  { v |= 1 << 1;  }   // L_DPAD
    if b.ddown  { v |= 1 << 2;  }   // D_DPAD
    if b.dup    { v |= 1 << 3;  }   // U_DPAD
    if b.start  { v |= 1 << 4;  }   // START_BUTTON
    if b.z      { v |= 1 << 5;  }   // Z_TRIG
    if b.b      { v |= 1 << 6;  }   // B_BUTTON
    if b.a      { v |= 1 << 7;  }   // A_BUTTON
    if b.cright { v |= 1 << 8;  }   // R_CBUTTON
    if b.cleft  { v |= 1 << 9;  }   // L_CBUTTON
    if b.cdown  { v |= 1 << 10; }   // D_CBUTTON
    if b.cup    { v |= 1 << 11; }   // U_CBUTTON
    if b.r      { v |= 1 << 12; }   // R_TRIG
    if b.l      { v |= 1 << 13; }   // L_TRIG
    v |= (x as u8 as u32) << 16;
    v |= (y as u8 as u32) << 24;
    v
}

/// Store a packed state for a controller slot. Out-of-range indices
/// are silently ignored to keep callers branch-free.
pub fn store(idx: usize, value: u32) {
    if let Some(slot) = STATE.get(idx) {
        slot.store(value, Ordering::Relaxed);
    }
}

/// Load the packed state for a controller slot. Out-of-range indices
/// return `0` (neutral state).
pub fn load(idx: usize) -> u32 {
    STATE.get(idx).map_or(0, |s| s.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn just(b: Buttons) -> u32 {
        pack(&b, 0, 0)
    }

    #[test]
    fn empty_packs_to_zero() {
        assert_eq!(pack(&Buttons::default(), 0, 0), 0);
    }

    #[test]
    fn each_button_lands_at_its_documented_bit() {
        // D-pad
        assert_eq!(just(Buttons { dright: true, ..Default::default() }), 1 << 0);
        assert_eq!(just(Buttons { dleft:  true, ..Default::default() }), 1 << 1);
        assert_eq!(just(Buttons { ddown:  true, ..Default::default() }), 1 << 2);
        assert_eq!(just(Buttons { dup:    true, ..Default::default() }), 1 << 3);
        // Center cluster
        assert_eq!(just(Buttons { start:  true, ..Default::default() }), 1 << 4);
        assert_eq!(just(Buttons { z:      true, ..Default::default() }), 1 << 5);
        assert_eq!(just(Buttons { b:      true, ..Default::default() }), 1 << 6);
        assert_eq!(just(Buttons { a:      true, ..Default::default() }), 1 << 7);
        // C-buttons
        assert_eq!(just(Buttons { cright: true, ..Default::default() }), 1 << 8);
        assert_eq!(just(Buttons { cleft:  true, ..Default::default() }), 1 << 9);
        assert_eq!(just(Buttons { cdown:  true, ..Default::default() }), 1 << 10);
        assert_eq!(just(Buttons { cup:    true, ..Default::default() }), 1 << 11);
        // Shoulders
        assert_eq!(just(Buttons { r:      true, ..Default::default() }), 1 << 12);
        assert_eq!(just(Buttons { l:      true, ..Default::default() }), 1 << 13);
    }

    #[test]
    fn axes_occupy_documented_bytes() {
        assert_eq!(pack(&Buttons::default(),  42,    0), 0x002A_0000);
        assert_eq!(pack(&Buttons::default(),   0,   42), 0x2A00_0000);
        // Negative values land as two's-complement i8 in the byte
        assert_eq!(pack(&Buttons::default(),  -1,    0), 0x00FF_0000);
        assert_eq!(pack(&Buttons::default(),   0,   -1), 0xFF00_0000);
        assert_eq!(pack(&Buttons::default(), -128,  127), 0x7F80_0000);
    }

    #[test]
    fn full_combination() {
        let b = Buttons {
            a: true, start: true, dright: true, ..Default::default()
        };
        let v = pack(&b, -80, 80);
        let buttons = (1u32 << 7) | (1 << 4) | (1 << 0);
        let x       = (((-80i8) as u8) as u32) << 16; // 0xB0_0000
        let y       = (80u32) << 24;                  // 0x5000_0000
        assert_eq!(v, buttons | x | y);
    }

    #[test]
    fn reserved_bits_never_set() {
        // Set every documented field, axes max range — bits 14, 15 must remain 0.
        let all = Buttons {
            a: true, b: true, z: true, start: true, l: true, r: true,
            cup: true, cdown: true, cleft: true, cright: true,
            dup: true, ddown: true, dleft: true, dright: true,
        };
        let v = pack(&all, 127, -128);
        assert_eq!(v & (1 << 14), 0, "Reserved1 must stay zero");
        assert_eq!(v & (1 << 15), 0, "Reserved2 must stay zero");
        // And every documented button bit IS set.
        for bit in 0..14 {
            assert_ne!(v & (1 << bit), 0, "bit {bit} should be set");
        }
    }

    #[test]
    fn store_and_load_roundtrip() {
        // Use a high index unique to this test to avoid touching slots
        // other tests may rely on (no per-test isolation on a static).
        store(3, 0xDEAD_BEEF);
        assert_eq!(load(3), 0xDEAD_BEEF);
        store(3, 0);
        assert_eq!(load(3), 0);
    }

    #[test]
    fn out_of_range_index_is_safe() {
        // Should not panic, should return 0.
        store(99, 0xFF);
        assert_eq!(load(99), 0);
        store(usize::MAX, 0xFF);
        assert_eq!(load(usize::MAX), 0);
    }
}
