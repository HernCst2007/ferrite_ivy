//! PS/2 (i8042) controller: keyboard scancodes into the console TTY line
//! discipline, mouse packets into evdev (see `mouse_irq`).
//!
//! The controller is translated to scan code set 1 (config bit 6), so the
//! tables below are US layout set 1.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use crate::arch::cpu::{inb, outb};
use crate::input;

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;

const MOD_SHIFT: u8 = 1;
const MOD_CTRL: u8 = 2;
const MOD_ALT: u8 = 4;
const MOD_CAPS: u8 = 8;

static MODS: AtomicU8 = AtomicU8::new(0);
static EXT: AtomicBool = AtomicBool::new(false);
static MOUSE: crate::sync::Once<Arc<input::InputDevice>> = crate::sync::Once::new();
static PKT: [AtomicU8; 4] = [AtomicU8::new(0), AtomicU8::new(0), AtomicU8::new(0), AtomicU8::new(0)];
static PKT_IDX: AtomicUsize = AtomicUsize::new(0);
/// Packet size: 3 bytes for a plain PS/2 mouse, 4 for an Explorer mouse.
static PKT_SIZE: AtomicUsize = AtomicUsize::new(3);
static BTN: AtomicU8 = AtomicU8::new(0);

/// Waits for the controller's input buffer to drain (status bit 1 clear).
fn wait_write() -> bool {
    for _ in 0..10_000 {
        if unsafe { inb(STATUS) } & 0x02 == 0 { return true }
    }
    false
}

/// Waits for a byte in the output buffer (status bit 0 set).
fn wait_read() -> bool {
    for _ in 0..10_000 {
        if unsafe { inb(STATUS) } & 0x01 != 0 { return true }
    }
    false
}

fn cmd(c: u8) -> bool {
    if !wait_write() { return false }
    unsafe { outb(STATUS, c) };
    true
}

fn cmd_data(c: u8, d: u8) -> bool {
    if !cmd(c) || !wait_write() { return false }
    unsafe { outb(DATA, d) };
    true
}

/// Sends a byte to the AUX (mouse) port.
fn mouse_cmd(c: u8) -> bool {
    if !cmd(0xD4) || !wait_write() { return false }
    unsafe { outb(DATA, c) };
    true
}

fn read_data() -> Option<u8> {
    if wait_read() { Some(unsafe { inb(DATA) }) } else { None }
}

/// Sends a command to the AUX port and waits for its 0xFA acknowledgement.
fn mouse_expect_ack(c: u8) -> bool {
    if !mouse_cmd(c) { return false }
    read_data() == Some(0xFA)
}

/// Sends a controller command and reads its answer (None on timeout).
fn probe(c: u8) -> Option<u8> {
    if !cmd(c) { return None }
    read_data()
}

/// Resets the keyboard (0xFF). It answers 0xAA when the self test passes.
fn keyboard_reset() -> bool {
    if !wait_write() { return false }
    unsafe { outb(DATA, 0xFF) };
    let ok = read_data() == Some(0xAA);
    drain();
    ok
}

/// Reads the mouse device ID (0xF2). 0x04 means a 4-byte packet.
fn mouse_id() -> Option<u8> {
    if !mouse_cmd(0xF2) { return None }
    if read_data() != Some(0xFA) { return None }
    read_data()
}

/// Formats a probe answer for the console.
fn opt_hex(b: Option<u8>) -> alloc::string::String {
    match b {
        Some(v) => alloc::format!("{:02x}", v),
        None => alloc::string::String::from("--"),
    }
}

fn drain() {
    for _ in 0..16 {
        if unsafe { inb(STATUS) } & 0x01 == 0 { return }
        unsafe { inb(DATA); }
    }
}

/// Unshifted US set-1 characters, indexed by make code (0x00..=0x39).
static ASCII: [u8; 0x3A] = {
    let mut t = [0u8; 0x3A];
    t[0x02] = b'1'; t[0x03] = b'2'; t[0x04] = b'3'; t[0x05] = b'4'; t[0x06] = b'5';
    t[0x07] = b'6'; t[0x08] = b'7'; t[0x09] = b'8'; t[0x0A] = b'9'; t[0x0B] = b'0';
    t[0x0C] = b'-'; t[0x0D] = b'='; t[0x0E] = 0x08; t[0x0F] = b'\t';
    t[0x10] = b'q'; t[0x11] = b'w'; t[0x12] = b'e'; t[0x13] = b'r'; t[0x14] = b't';
    t[0x15] = b'y'; t[0x16] = b'u'; t[0x17] = b'i'; t[0x18] = b'o'; t[0x19] = b'p';
    t[0x1A] = b'['; t[0x1B] = b']'; t[0x1C] = b'\n';
    t[0x1E] = b'a'; t[0x1F] = b's'; t[0x20] = b'd'; t[0x21] = b'f'; t[0x22] = b'g';
    t[0x23] = b'h'; t[0x24] = b'j'; t[0x25] = b'k'; t[0x26] = b'l'; t[0x27] = b';';
    t[0x28] = b'\''; t[0x29] = b'`'; t[0x2B] = b'\\';
    t[0x2C] = b'z'; t[0x2D] = b'x'; t[0x2E] = b'c'; t[0x2F] = b'v'; t[0x30] = b'b';
    t[0x31] = b'n'; t[0x32] = b'm'; t[0x33] = b','; t[0x34] = b'.'; t[0x35] = b'/';
    t[0x39] = b' ';
    t
};

/// Shifted variants for the keys where they differ from `ASCII`.
static SHIFTED: [u8; 0x3A] = {
    let mut t = [0u8; 0x3A];
    t[0x02] = b'!'; t[0x03] = b'@'; t[0x04] = b'#'; t[0x05] = b'$'; t[0x06] = b'%';
    t[0x07] = b'^'; t[0x08] = b'&'; t[0x09] = b'*'; t[0x0A] = b'('; t[0x0B] = b')';
    t[0x0C] = b'_'; t[0x0D] = b'+';
    t[0x1A] = b'{'; t[0x1B] = b'}'; t[0x27] = b':'; t[0x28] = b'"'; t[0x29] = b'~';
    t[0x2B] = b'|'; t[0x33] = b'<'; t[0x34] = b'>'; t[0x35] = b'?';
    t
};

fn key_byte(b: u8) {
    if b == 0xE0 {
        EXT.store(true, Ordering::Relaxed);
        return;
    }
    let ext = EXT.swap(false, Ordering::Relaxed);
    let make = b & 0x80 == 0;
    let code = b & 0x7F;
    if !make {
        match code {
            0x2A | 0x36 => { MODS.fetch_and(!MOD_SHIFT, Ordering::Relaxed); }
            0x1D => { MODS.fetch_and(!MOD_CTRL, Ordering::Relaxed); }
            0x38 => { MODS.fetch_and(!MOD_ALT, Ordering::Relaxed); }
            _ => {}
        }
        return;
    }
    if code == 0x3A {
        MODS.fetch_xor(MOD_CAPS, Ordering::Relaxed);
        return;
    }
    if ext {
        // Keypad Enter arrives as E0 1C; arrows/Delete are ignored so they cannot
        // turn into stray characters in the line discipline.
        if code == 0x1C { crate::tty::console_feed_bytes(b"\n"); }
        return;
    }
    match code {
        0x2A | 0x36 => { MODS.fetch_or(MOD_SHIFT, Ordering::Relaxed); return; }
        0x1D => { MODS.fetch_or(MOD_CTRL, Ordering::Relaxed); return; }
        0x38 => { MODS.fetch_or(MOD_ALT, Ordering::Relaxed); return; }
        _ => {}
    }
    let mods = MODS.load(Ordering::Relaxed);
    let idx = code as usize;
    if idx >= ASCII.len() { return }
    let mut c = if mods & MOD_SHIFT != 0 { SHIFTED[idx] } else { 0 };
    if c == 0 { c = ASCII[idx]; }
    if c == 0 { return }
    if c.is_ascii_lowercase() && (mods & MOD_CAPS != 0) == (mods & MOD_SHIFT == 0) {
        c = c.to_ascii_uppercase();
    }
    if mods & MOD_CTRL != 0 && c.is_ascii_lowercase() {
        c &= 0x1f;
    }
    crate::tty::console_feed_bytes(&[c]);
}

/// Drains the output buffer, routing every byte by status bit 5 (AUX = mouse).
/// Both IRQs call this: a keyboard byte delivered on IRQ 12 (or the reverse)
/// would otherwise be dropped or typed as garbage.
fn drain_irq() {
    for _ in 0..16 {
        let st = unsafe { inb(STATUS) };
        if st & 0x01 == 0 { return }
        let b = unsafe { inb(DATA) };
        if st & 0x20 != 0 { mouse_byte(b) } else { key_byte(b) }
    }
}

/// Keyboard / controller data IRQ (GSI 1).
pub fn keyboard_irq() { drain_irq() }

/// Mouse IRQ (GSI 12).
pub fn mouse_irq() { drain_irq() }

/// Decodes one PS/2 mouse byte. The first byte of a packet has bit 3 set, which
/// is how a desynchronized stream gets dropped until the next real packet.
fn mouse_byte(b: u8) {
    if b == 0xFA { return } // stray acknowledgement, not a packet byte
    let i = PKT_IDX.load(Ordering::Relaxed);
    if i == 0 && b & 0x08 == 0 { return }
    PKT[i].store(b, Ordering::Relaxed);
    let size = PKT_SIZE.load(Ordering::Relaxed);
    if i + 1 < size {
        PKT_IDX.store(i + 1, Ordering::Relaxed);
        return;
    }
    PKT_IDX.store(0, Ordering::Relaxed);
    let p0 = PKT[0].load(Ordering::Relaxed);
    let p1 = PKT[1].load(Ordering::Relaxed);
    let p2 = PKT[2].load(Ordering::Relaxed);
    if p0 & 0xC0 != 0 { return } // X/Y overflow: drop the packet
    if size == 4 && PKT[3].load(Ordering::Relaxed) & 0xC0 != 0 { return } // Z overflow
    // Same decode as Linux (drivers/input/mouse/psmouse-base.c): the sign bits
    // of byte 0 extend the displacement to 9 bits (X sign << 4, Y sign << 3,
    // both landing on bit 8), and a zero displacement means zero - that is how
    // the mouse signals a wrap.
    let dx = if p1 != 0 { p1 as i32 - (((p0 & 0x10) as i32) << 4) } else { 0 };
    let dy = if p2 != 0 { p2 as i32 - (((p0 & 0x20) as i32) << 3) } else { 0 };
    let dy = -dy; // PS/2 Y grows upwards, Linux REL_Y grows downwards.
    let cur = p0 & 0x07;
    let prev = BTN.swap(cur, Ordering::Relaxed);
    let Some(dev) = MOUSE.try_get() else { return };
    let mut any = false;
    if dx != 0 { dev.push(input::EV_REL, input::REL_X, dx); any = true; }
    if dy != 0 { dev.push(input::EV_REL, input::REL_Y, dy); any = true; }
    for (bit, code) in [(1u8, input::BTN_LEFT), (2, input::BTN_RIGHT), (4, input::BTN_MIDDLE)] {
        if (prev ^ cur) & bit != 0 {
            dev.push(input::EV_KEY, code, if cur & bit != 0 { 1 } else { 0 });
            any = true;
        }
    }
    if any { dev.push(input::EV_SYN, input::SYN_REPORT, 0); }
}

pub fn init() {
    // Disable both ports before probing them (Linux i8042: 0xAD/0xA7 + flush).
    cmd(0xAD);
    cmd(0xA7);
    drain();

    // Every probe is independent: a mouse that does not answer must not keep
    // the keyboard from working (Linux i8042 keeps probing after a failure).
    let ctrl = probe(0xAA);
    let mut kbd = probe(0xAB);
    if kbd != Some(0x00) {
        // The interface test can leave the keyboard confused (Linux atkbd:
        // "the bit-twiddling when testing the io-lines of the controller may
        // confuse the keyboard"); a full reset brings it back.
        keyboard_reset();
        kbd = probe(0xAB);
    }
    let aux = probe(0xA9);

    // Command byte: IRQ1 (keyboard) and IRQ12 (mouse) enabled, port clocks
    // enabled (bits 4 and 5 cleared) and scan code translation set 2 -> set 1
    // (bit 6), so the controller converts into the set-1 tables below.
    let cfg = probe(0x20).unwrap_or(0);
    let cfg = (cfg | 0x01 | 0x02 | 0x40) & !0x10 & !0x20;
    cmd_data(0x60, cfg);
    cmd(0xAE); // enable the keyboard interface
    cmd(0xA8); // enable the AUX interface
    drain();

    // Keyboard command goes straight to 0x60 (only 0x60 written to 0x64 means
    // "next byte is the controller config byte"). The keyboard answers 0xFA
    // (ACK), read here so it cannot be mistaken for a scancode.
    if wait_write() {
        unsafe { outb(DATA, 0xF4) }; // enable scanning
        let _ = read_data();
    }

    let mut dev = input::new_device(
        "PS/2 Generic Mouse".into(),
        "isa0060/serio1".into(),
        input::InputId { bustype: input::BUS_I8042, vendor: 0x0002, product: 0x0001, version: 0 },
    );
    dev.ev_bits |= (1u64 << input::EV_KEY) | (1u64 << input::EV_REL);
    dev.set_key_bit(input::BTN_LEFT);
    dev.set_key_bit(input::BTN_RIGHT);
    dev.set_key_bit(input::BTN_MIDDLE);
    dev.rel_bits |= (1u64 << input::REL_X) | (1u64 << input::REL_Y);
    MOUSE.set(input::register(dev));

    // The device ID tells the packet size: 0x04 is an Explorer mouse, whose
    // packets carry a fourth byte (Z movement and buttons 4/5).
    let id = mouse_id();
    PKT_SIZE.store(if id == Some(0x04) { 4 } else { 3 }, Ordering::Relaxed);

    // The mouse acknowledges each command with 0xFA. That byte has bit 3 set,
    // so an unconsumed ACK would be decoded as the first byte of a movement
    // packet and shift every following packet by one byte.
    if !mouse_expect_ack(0xF6) || !mouse_expect_ack(0xF4) {
        crate::println!("ps2: mouse nao respondeu; sem mouse");
    }
    drain();

    // The status byte tells a dead i8042 (0xff = floating bus) from a live one.
    let status = unsafe { inb(STATUS) };
    crate::println!("ps2: i8042 ctrl={} kbd={} aux={} cfg={:02x} mouse={} status={:02x}",
        opt_hex(ctrl), opt_hex(kbd), opt_hex(aux), cfg, opt_hex(id), status);

    crate::irq::route(1);
    crate::irq::route(12);
}