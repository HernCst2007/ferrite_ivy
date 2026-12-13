//! PS/2 (i8042) controller: keyboard scancodes into the console TTY line
//! discipline, mouse packets into evdev (see `mouse_irq`).
//!
//! The controller is translated to scan code set 1 (config bit 6), so the
//! tables below are US layout set 1.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use crate::arch::cpu::{inb, outb};

const DATA: u16 = 0x60;
const STATUS: u16 = 0x64;

const MOD_SHIFT: u8 = 1;
const MOD_CTRL: u8 = 2;
const MOD_ALT: u8 = 4;
const MOD_CAPS: u8 = 8;

static MODS: AtomicU8 = AtomicU8::new(0);
static EXT: AtomicBool = AtomicBool::new(false);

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

fn read_data() -> Option<u8> {
    if wait_read() { Some(unsafe { inb(DATA) }) } else { None }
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

/// Keyboard / controller data IRQ (GSI 1). Bytes are routed by the controller
/// status bit 5 so a mouse packet delivered on this IRQ is not typed as text.
pub fn keyboard_irq() {
    for _ in 0..16 {
        let st = unsafe { inb(STATUS) };
        if st & 0x01 == 0 { return }
        let b = unsafe { inb(DATA) };
        if st & 0x20 != 0 { mouse_irq() } else { key_byte(b) }
    }
}

/// Mouse IRQ (GSI 12): packet decoding lives in the mouse task.
pub fn mouse_irq() {}

pub fn init() {
    unsafe { outb(STATUS, 0xAD); outb(STATUS, 0xA7); }
    drain();
    if !cmd(0xAA) || read_data() != Some(0x55) {
        crate::println!("ps2: controller sem resposta; seguindo sem teclado");
        return;
    }
    if !cmd(0xAB) || read_data() != Some(0x00) || !cmd(0xA9) || read_data() != Some(0x00) {
        crate::println!("ps2: portas sem resposta; seguindo sem teclado");
        return;
    }
    if !cmd(0x20) {
        crate::println!("ps2: controller sem resposta; seguindo sem teclado");
        return;
    }
    let Some(cfg) = read_data() else {
        crate::println!("ps2: controller sem resposta; seguindo sem teclado");
        return;
    };
    // IRQ1 (keyboard) + IRQ12 (mouse) unmasked, keep translation on (set 1).
    if !cmd_data(0x60, cfg | 0x01 | 0x02) {
        crate::println!("ps2: controller sem resposta; seguindo sem teclado");
        return;
    }
    cmd(0xAE);
    cmd(0xA8);
    // Keyboard command goes straight to 0x60 (only 0x60 written to 0x64 means
    // "next byte is the controller config byte").
    if wait_write() { unsafe { outb(DATA, 0xF4) }; } // enable scanning, ACK 0xFA
    drain();
    crate::irq::route(1);
    crate::irq::route(12);
}