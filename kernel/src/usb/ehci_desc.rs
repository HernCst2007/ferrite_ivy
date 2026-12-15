//! Pure EHCI 2.0 descriptor bit-layout helpers.
//!
//! Kept free of kernel/hardware dependencies so the exact bit positions of
//! the queue heads and transfer descriptors can be unit-tested on the host
//! (scripts/verify-parsers.sh).
#![deny(unsafe_code)]

/// USB speed of an enumerated device: 0 full, 1 low, 2 high.
pub type Speed = u8;
pub const SPEED_FULL: Speed = 0;
pub const SPEED_LOW: Speed = 1;
pub const SPEED_HIGH: Speed = 2;

/// PID codes placed in the qTD token (EHCI Table 3-16).
pub const PID_OUT: u32 = 0;
pub const PID_IN: u32 = 1;
pub const PID_SETUP: u32 = 2;

/// qTD token: status in the low byte, then PID, C_ERR, length and toggle.
pub const QTD_ACTIVE: u32 = 1 << 7;
pub const QTD_HALT: u32 = 1 << 6;
pub const QTD_DBE: u32 = 1 << 5;
pub const QTD_BABBLE: u32 = 1 << 4;
pub const QTD_XACT: u32 = 1 << 3;
pub const QTD_ERROR: u32 = QTD_HALT | QTD_DBE | QTD_BABBLE | QTD_XACT;
pub const QTD_CERR: u32 = 3 << 10;
pub const QTD_TOGGLE: u32 = 1 << 31;

/// End of list marker for qTD/QH pointers.
pub const LIST_END: u32 = 1;
/// Queue head link type tag (bits 2:1).
pub const QH_TYPE: u32 = 1 << 1;

/// Queue head info1 fields (EHCI 3.6.2).
pub const QH_CONTROL_EP: u32 = 1 << 27;
pub const QH_HEAD: u32 = 1 << 15;
pub const QH_TOGGLE_CTL: u32 = 1 << 14;
pub const QH_HIGH_SPEED: u32 = 2 << 12;
pub const QH_LOW_SPEED: u32 = 1 << 12;
/// Transaction translator multiplier (info2 bits 31:30).
pub const QH_MULT_1: u32 = 1 << 30;
/// NAK counter reload used for high-speed queues.
pub const QH_RL_HS: u32 = 4 << 28;

/// Split masks of a full/low-speed interrupt endpoint (EHCI 4.12.2.1): the
/// start split goes out in microframe 0 and the complete split in microframes
/// 2, 3 or 4.
pub const QH_SMASK_SPLIT: u32 = 0x01;
pub const QH_CMASK_SPLIT: u32 = 0x1c;

/// Split masks of a full/low-speed interrupt endpoint that starts its split
/// in microframe m: the complete splits follow in the three microframes
/// after it (microframes m+2..m+4), as Linux schedules them.
pub fn split_masks(microframe: u8) -> (u32, u32) {
    let m = microframe & 3;
    (1 << m, QH_CMASK_SPLIT << m)
}

/// Frame list entries (one 1 ms frame each).
pub const FRAMES: usize = 1024;

/// Encodes a qTD token: transfer length, PID, DATA toggle and active status.
pub fn td_token(len: usize, pid: u32, toggle: bool) -> u32 {
    ((len as u32) & 0x7fff) << 16
        | (if toggle { QTD_TOGGLE } else { 0 })
        | QTD_CERR
        | (pid << 8)
        | QTD_ACTIVE
}

/// Endpoint characteristics of an interrupt queue head (EHCI 3.6.2 word 1):
/// device address, endpoint number, speed, max packet size and the data
/// toggle kept in the qTD.
pub fn qh_info1_intr(addr: u8, ep: u8, speed: Speed, maxpkt: usize) -> u32 {
    let speed_bits = match speed {
        SPEED_HIGH => QH_HIGH_SPEED,
        SPEED_LOW => QH_LOW_SPEED,
        _ => 0,
    };
    speed_bits
        | QH_TOGGLE_CTL
        | ((maxpkt as u32) << 16)
        | ((ep as u32) << 8)
        | addr as u32
}

/// Endpoint capabilities of a periodic queue head (EHCI 3.6.2 word 2): the
/// split masks and the transaction translator's hub address and port.
pub fn qh_info2(hub: u8, port: u8, smask: u32, cmask: u32) -> u32 {
    QH_MULT_1 | ((port as u32) << 23) | ((hub as u32) << 16) | (cmask << 8) | smask
}

/// Poll period of an endpoint in frames (the frame list holds one entry per
/// millisecond).
pub fn interval_frames(speed: Speed, interval: u8) -> usize {
    match speed {
        // High-speed bInterval counts 2^(n-1) microframes; a frame is 8 of them.
        SPEED_HIGH => {
            let us = 1u32 << interval.saturating_sub(1).min(15);
            (((us + 7) / 8) as usize).clamp(1, FRAMES)
        }
        // Full/low-speed bInterval is already in milliseconds.
        _ => (interval.max(1) as usize).min(FRAMES),
    }
}

/// True when the endpoint is polled in this frame of the periodic list.
pub fn scheduled_in(period: usize, phase: usize, frame: usize) -> bool {
    let p = period.max(1);
    (frame + FRAMES - phase % p) % p == 0
}
