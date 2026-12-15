//! Console keyboard layouts shared by the PS/2 and USB HID drivers.
//!
//! One table is indexed by Linux evdev keycode (KEY_*), so both drivers ask the
//! same question — "keycode K with these modifiers -> which byte?" — and emit
//! the same byte for the same physical key. Layout is selected from the kernel
//! cmdline: `ferrite.kbd=abnt2` (default `us`).
//!
//! The ABNT2 data is copied from the `br-abnt2.map` keymap of the `kbd` package
//! (plain, shift, altgr columns; Ctrl combos are handled by the callers as in
//! the legacy US paths). Dead keys (dead_acute, dead_grave, dead_tilde,
//! dead_circumflex, dead_diaeresis) have no compose engine on the VT console,
//! so they emit their spacing Latin-1 character (`´ ` ~ ^ ¨).

use core::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Us = 0,
    Abnt2 = 1,
}

impl Layout {
    pub fn name(self) -> &'static str {
        match self {
            Layout::Us => "us",
            Layout::Abnt2 => "abnt2",
        }
    }
}

static LAYOUT: AtomicU8 = AtomicU8::new(Layout::Us as u8);

/// Parses `ferrite.kbd=<layout>` from the kernel command line. Unknown or
/// missing values select `us`.
pub fn layout_from_cmdline(cmdline: &str) -> Layout {
    for arg in cmdline.split_ascii_whitespace() {
        if let Some(v) = arg.strip_prefix("ferrite.kbd=") {
            if v.eq_ignore_ascii_case("abnt2") || v.eq_ignore_ascii_case("br-abnt2") {
                return Layout::Abnt2;
            }
            return Layout::Us;
        }
    }
    Layout::Us
}

/// Selects the layout from the cmdline (called once from `kmain`).
pub fn init(cmdline: &str) -> Layout {
    let l = layout_from_cmdline(cmdline);
    set(l);
    l
}

pub fn set(l: Layout) {
    LAYOUT.store(l as u8, Ordering::Relaxed);
}

pub fn layout() -> Layout {
    if LAYOUT.load(Ordering::Relaxed) == Layout::Abnt2 as u8 { Layout::Abnt2 } else { Layout::Us }
}

/// USB HID Usage Page 0x07 (Keyboard/Keypad) -> Linux evdev keycode.
/// Same data as the previous `HID_TO_KEY` in `usb/hid.rs`, plus 0x87
/// (Keyboard International1, the ABNT2 "/ ?" key) -> KEY_RO (89).
pub(crate) static HID_TO_KEY: [u16; 0x88] = [
    0,   0,   0,   0,   30,  48,  46,  32,  // 0x00..0x07: -, -, -, -, A, B, C, D
    18,  33,  34,  35,  23,  36,  37,  38,  // 0x08..0x0F: E, F, G, H, I, J, K, L
    50,  49,  24,  25,  16,  19,  31,  20,  // 0x10..0x17: M, N, O, P, Q, R, S, T
    22,  47,  17,  45,  21,  44,  2,   3,   // 0x18..0x1F: U, V, W, X, Y, Z, 1, 2
    4,   5,   6,   7,   8,   9,   10,  11,  // 0x20..0x27: 3, 4, 5, 6, 7, 8, 9, 0
    28,  1,   14,  15,  57,  12,  13,  26,  // 0x28..0x2F: ENTER, ESC, BKSP, TAB, SPACE, -, =, [
    27,  43,  43,  39,  40,  41,  51,  52,  // 0x30..0x37: ], \, #, ;, ', `, ,, .
    53,  58,  59,  60,  61,  62,  63,  64,  // 0x38..0x3F: /, CAPS, F1..F6
    65,  66,  67,  68,  87,  88,  99,  70,  // 0x40..0x47: F7..F12, SYSRQ, SCROLLLOCK
    119, 110, 102, 104, 111, 107, 109, 106, // 0x48..0x4F: PAUSE, INS, HOME, PGUP, DEL, END, PGDN, RIGHT
    105, 108, 103, 69,  98,  55,  74,  78,  // 0x50..0x57: LEFT, DOWN, UP, NUMLOCK, KP/, KP*, KP-, KP+
    96,  79,  80,  81,  75,  76,  77,  71,  // 0x58..0x5F: KPENTER, KP1..KP7
    72,  73,  82,  83,  86,  127, 116, 117, // 0x60..0x67: KP8, KP9, KP0, KP., 102ND, COMPOSE, POWER, KP=
    183, 184, 185, 186, 187, 188, 189, 190, // 0x68..0x6F: F13..F20
    191, 192, 193, 194, 0,   0,   0,   0,   // 0x70..0x77
    0,   0,   0,   0,   0,   0,   0,   0,   // 0x78..0x7F
    0,   0,   0,   0,   0,   0,   0,   89,  // 0x80..0x87: -, -, -, -, -, -, -, INTL1 (/ ?)
];

/// PS/2 scan code set 1 (as delivered by the i8042 with translation on) ->
/// Linux evdev keycode. Control keys (0x0E Backspace, 0x0F Tab, 0x1C Enter)
/// return None: the PS/2 driver keeps its legacy bytes for them.
pub fn ps2_keycode(set1: u8) -> Option<u16> {
    match set1 {
        0x02..=0x0D => Some(set1 as u16),       // 1..0, -, =
        0x10..=0x1B => Some(set1 as u16),       // q..p, [ ] (evdev 16..27)
        0x1E..=0x29 => Some(set1 as u16),       // a..l, ; ' ` (evdev 30..41)
        0x2B => Some(43),                       // backslash
        0x2C..=0x35 => Some(set1 as u16),       // z..m, , . / (evdev 44..53)
        0x39 => Some(57),                       // space
        0x56 => Some(86),                       // 102nd key (ISO)
        0x73 => Some(89),                       // ABNT2 extra "/ ?" key (KEY_RO)
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Key {
    base: u8,
    shift: u8,
    altgr: u8,
}

const NONE: Key = Key { base: 0, shift: 0, altgr: 0 };

const fn k(base: u8, shift: u8) -> Key {
    Key { base, shift, altgr: 0 }
}

const fn k3(base: u8, shift: u8, altgr: u8) -> Key {
    Key { base, shift, altgr }
}

/// US QWERTY (the legacy tables, now keyed by evdev keycode).
const fn us_table() -> [Key; 128] {
    let mut t = [NONE; 128];
    t[2] = k(b'1', b'!'); t[3] = k(b'2', b'@'); t[4] = k(b'3', b'#');
    t[5] = k(b'4', b'$'); t[6] = k(b'5', b'%'); t[7] = k(b'6', b'^');
    t[8] = k(b'7', b'&'); t[9] = k(b'8', b'*'); t[10] = k(b'9', b'(');
    t[11] = k(b'0', b')'); t[12] = k(b'-', b'_'); t[13] = k(b'=', b'+');
    t[16] = k(b'q', b'Q'); t[17] = k(b'w', b'W'); t[18] = k(b'e', b'E');
    t[19] = k(b'r', b'R'); t[20] = k(b't', b'T'); t[21] = k(b'y', b'Y');
    t[22] = k(b'u', b'U'); t[23] = k(b'i', b'I'); t[24] = k(b'o', b'O');
    t[25] = k(b'p', b'P');
    t[26] = k(b'[', b'{'); t[27] = k(b']', b'}');
    t[30] = k(b'a', b'A'); t[31] = k(b's', b'S'); t[32] = k(b'd', b'D');
    t[33] = k(b'f', b'F'); t[34] = k(b'g', b'G'); t[35] = k(b'h', b'H');
    t[36] = k(b'j', b'J'); t[37] = k(b'k', b'K'); t[38] = k(b'l', b'L');
    t[39] = k(b';', b':'); t[40] = k(b'\'', b'"'); t[41] = k(b'`', b'~');
    t[43] = k(b'\\', b'|');
    t[44] = k(b'z', b'Z'); t[45] = k(b'x', b'X'); t[46] = k(b'c', b'C');
    t[47] = k(b'v', b'V'); t[48] = k(b'b', b'B'); t[49] = k(b'n', b'N');
    t[50] = k(b'm', b'M');
    t[51] = k(b',', b'<'); t[52] = k(b'.', b'>'); t[53] = k(b'/', b'?');
    t[57] = k(b' ', b' ');
    // Tecla extra do ABNT2 (HID 0x87 -> KEY_RO): e' a '/' nos teclados BR.
    t[89] = k(b'/', b'?');
    t
}

/// ABNT2 (pt-BR), copied from `br-abnt2.map` of the `kbd` package.
const fn abnt2_table() -> [Key; 128] {
    let mut t = [NONE; 128];
    // Number row: plain, shift, altgr.
    t[2] = k3(b'1', b'!', 0xB9);  // ¹
    t[3] = k3(b'2', b'@', 0xB2);  // ²
    t[4] = k3(b'3', b'#', 0xB3);  // ³
    t[5] = k3(b'4', b'$', 0xA3);  // £
    t[6] = k3(b'5', b'%', 0xA2);  // ¢
    t[7] = k3(b'6', 0xA8, 0xAC);  // shift: dead_diaeresis -> ¨, altgr: notsign ¬
    t[8] = k3(b'7', b'&', b'{');
    t[9] = k3(b'8', b'*', b'[');
    t[10] = k3(b'9', b'(', b']');
    t[11] = k3(b'0', b')', b'}');
    t[12] = k(b'-', b'_');
    t[13] = k3(b'=', b'+', 0xA7); // §
    // QWERTY row.
    t[16] = k3(b'q', b'Q', b'/');   // altgr+Q = /
    t[17] = k3(b'w', b'W', b'?');   // altgr+W = ?
    t[18] = k(b'e', b'E');
    t[19] = k3(b'r', b'R', 0xAE);   // altgr+R = ®
    t[20] = k(b't', b'T'); t[21] = k(b'y', b'Y'); t[22] = k(b'u', b'U');
    t[23] = k(b'i', b'I'); t[24] = k(b'o', b'O'); t[25] = k(b'p', b'P');
    t[26] = k(0xB4, b'`');          // dead_acute / dead_grave -> ´ `
    t[27] = k3(b'[', b'{', 0xAA);   // ª
    // Home row.
    t[30] = k(b'a', b'A'); t[31] = k(b's', b'S'); t[32] = k(b'd', b'D');
    t[33] = k(b'f', b'F'); t[34] = k(b'g', b'G'); t[35] = k(b'h', b'H');
    t[36] = k(b'j', b'J'); t[37] = k(b'k', b'K'); t[38] = k(b'l', b'L');
    t[39] = k(0xE7, 0xC7);          // ç / Ç
    t[40] = k(b'^', 0xA8);          // ^ / diaeresis (a "'" do US e' aqui no BR)
    t[41] = k(b'\'', b'"');
    t[43] = k3(b']', b'}', 0xBA);   // º
    // Bottom letter row.
    t[44] = k(b'z', b'Z'); t[45] = k(b'x', b'X'); t[46] = k(b'c', b'C');
    t[47] = k(b'v', b'V'); t[48] = k(b'b', b'B'); t[49] = k(b'n', b'N');
    t[50] = k3(b'm', b'M', 0xB5);   // altgr+M = µ
    t[51] = k(b',', b'<'); t[52] = k(b'.', b'>');
    t[53] = k(b';', b':');          // the / key position is ; :
    t[57] = k(b' ', b' ');
    t[86] = k(b'\\', b'|');         // 102nd key: \ |
    t[89] = k3(b'/', b'?', 0xB0);   // ABNT2 extra key: / ? °
    t
}

static US: [Key; 128] = us_table();
static ABNT2: [Key; 128] = abnt2_table();

fn entry(layout: Layout, key: u16) -> Option<Key> {
    let idx = key as usize;
    if idx >= 128 { return None }
    let e = match layout { Layout::Us => US[idx], Layout::Abnt2 => ABNT2[idx] };
    if e.base == 0 { None } else { Some(e) }
}

/// True for keys that switch case with Caps Lock.
pub fn is_letter_key(layout: Layout, key: u16) -> bool {
    matches!(key, 16..=25 | 30..=38 | 44..=50) || (layout == Layout::Abnt2 && key == 39)
}

/// Printable byte for `key` (evdev keycode) under `layout`.
///
/// `shift`/`caps` behave as in the legacy drivers (Caps toggles letters only);
/// `altgr` selects the third level (ABNT2 only). Returns None for keys that
/// are not printable (navigation keys, control keys, unmapped keys).
pub fn printable(layout: Layout, key: u16, shift: bool, caps: bool, altgr: bool) -> Option<u8> {
    let e = entry(layout, key)?;
    let letter = is_letter_key(layout, key);
    let third = altgr && !shift && e.altgr != 0;
    let mut c = if third {
        e.altgr
    } else if shift ^ (caps && letter) {
        if e.shift != 0 { e.shift } else { e.base }
    } else {
        e.base
    };
    if c == 0 { c = e.base }
    if c == 0 { None } else { Some(c) }
}
