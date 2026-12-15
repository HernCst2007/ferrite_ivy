//! Host test: PS/2 (scan code set 1) and USB HID (Usage Page 0x07) must emit
//! the same byte for the same physical key, in US and in ABNT2.

#[path = "../src/kbd.rs"]
mod kbd;

use kbd::{layout_from_cmdline, printable, ps2_keycode, set, Layout, HID_TO_KEY};

/// Byte the USB HID path produces: usage -> keycode (HID_TO_KEY) -> layout table.
fn hid_byte(layout: Layout, usage: u8, shift: bool, caps: bool, altgr: bool) -> Option<u8> {
    let kc = HID_TO_KEY[usage as usize];
    printable(layout, kc, shift, caps, altgr)
}

/// Byte the PS/2 path produces: set-1 scancode -> keycode -> layout table.
fn ps2_byte(layout: Layout, scancode: u8, shift: bool, caps: bool, altgr: bool) -> Option<u8> {
    let kc = ps2_keycode(scancode)?;
    printable(layout, kc, shift, caps, altgr)
}

struct K {
    name: &'static str,
    usage: u8,
    sc: u8,
    us: (u8, u8),
    br: (u8, u8),
    br_altgr: Option<u8>,
}

const fn k(name: &'static str, usage: u8, sc: u8, us: (u8, u8), br: (u8, u8), br_altgr: Option<u8>) -> K {
    K { name, usage, sc, us, br, br_altgr }
}

// Expected bytes copied from br-abnt2.map (base, shift, altgr).
static KEYS: &[K] = &[
    k("1", 0x1e, 0x02, (b'1', b'!'), (b'1', b'!'), Some(0xb9)),
    k("2", 0x1f, 0x03, (b'2', b'@'), (b'2', b'@'), Some(0xb2)),
    k("3", 0x20, 0x04, (b'3', b'#'), (b'3', b'#'), Some(0xb3)),
    k("4", 0x21, 0x05, (b'4', b'$'), (b'4', b'$'), Some(0xa3)),
    k("5", 0x22, 0x06, (b'5', b'%'), (b'5', b'%'), Some(0xa2)),
    k("6", 0x23, 0x07, (b'6', b'^'), (b'6', 0xa8), Some(0xac)),
    k("7", 0x24, 0x08, (b'7', b'&'), (b'7', b'&'), Some(b'{')),
    k("8", 0x25, 0x09, (b'8', b'*'), (b'8', b'*'), Some(b'[')),
    k("9", 0x26, 0x0a, (b'9', b'('), (b'9', b'('), Some(b']')),
    k("0", 0x27, 0x0b, (b'0', b')'), (b'0', b')'), Some(b'}')),
    k("-", 0x2d, 0x0c, (b'-', b'_'), (b'-', b'_'), None),
    k("=", 0x2e, 0x0d, (b'=', b'+'), (b'=', b'+'), Some(0xa7)),
    k("q", 0x14, 0x10, (b'q', b'Q'), (b'q', b'Q'), Some(b'/')),
    k("w", 0x1a, 0x11, (b'w', b'W'), (b'w', b'W'), Some(b'?')),
    k("e", 0x08, 0x12, (b'e', b'E'), (b'e', b'E'), None),
    k("r", 0x15, 0x13, (b'r', b'R'), (b'r', b'R'), Some(0xae)),
    k("t", 0x17, 0x14, (b't', b'T'), (b't', b'T'), None),
    k("y", 0x1c, 0x15, (b'y', b'Y'), (b'y', b'Y'), None),
    k("u", 0x18, 0x16, (b'u', b'U'), (b'u', b'U'), None),
    k("i", 0x0c, 0x17, (b'i', b'I'), (b'i', b'I'), None),
    k("o", 0x12, 0x18, (b'o', b'O'), (b'o', b'O'), None),
    k("p", 0x13, 0x19, (b'p', b'P'), (b'p', b'P'), None),
    k("[", 0x2f, 0x1a, (b'[', b'{'), (0xb4, b'`'), None),
    k("]", 0x30, 0x1b, (b']', b'}'), (b'[', b'{'), Some(0xaa)),
    k("a", 0x04, 0x1e, (b'a', b'A'), (b'a', b'A'), None),
    k("s", 0x16, 0x1f, (b's', b'S'), (b's', b'S'), None),
    k("d", 0x07, 0x20, (b'd', b'D'), (b'd', b'D'), None),
    k("f", 0x09, 0x21, (b'f', b'F'), (b'f', b'F'), None),
    k("g", 0x0a, 0x22, (b'g', b'G'), (b'g', b'G'), None),
    k("h", 0x0b, 0x23, (b'h', b'H'), (b'h', b'H'), None),
    k("j", 0x0d, 0x24, (b'j', b'J'), (b'j', b'J'), None),
    k("k", 0x0e, 0x25, (b'k', b'K'), (b'k', b'K'), None),
    k("l", 0x0f, 0x26, (b'l', b'L'), (b'l', b'L'), None),
    k(";", 0x33, 0x27, (b';', b':'), (0xe7, 0xc7), None),
    k("'", 0x34, 0x28, (b'\'', b'"'), (b'~', b'^'), None),
    k("`", 0x35, 0x29, (b'`', b'~'), (b'\'', b'"'), None),
    k("\\", 0x31, 0x2b, (b'\\', b'|'), (b']', b'}'), Some(0xba)),
    k("z", 0x1d, 0x2c, (b'z', b'Z'), (b'z', b'Z'), None),
    k("x", 0x1b, 0x2d, (b'x', b'X'), (b'x', b'X'), None),
    k("c", 0x06, 0x2e, (b'c', b'C'), (b'c', b'C'), None),
    k("v", 0x19, 0x2f, (b'v', b'V'), (b'v', b'V'), None),
    k("b", 0x05, 0x30, (b'b', b'B'), (b'b', b'B'), None),
    k("n", 0x11, 0x31, (b'n', b'N'), (b'n', b'N'), None),
    k("m", 0x10, 0x32, (b'm', b'M'), (b'm', b'M'), Some(0xb5)),
    k(",", 0x36, 0x33, (b',', b'<'), (b',', b'<'), None),
    k(".", 0x37, 0x34, (b'.', b'>'), (b'.', b'>'), None),
    k("/", 0x38, 0x35, (b'/', b'?'), (b';', b':'), None),
    k("space", 0x2c, 0x39, (b' ', b' '), (b' ', b' '), None),
    k("102nd", 0x64, 0x56, (0, 0), (b'\\', b'|'), None),
    k("intl1", 0x87, 0x73, (0, 0), (b'/', b'?'), Some(0xb0)),
];

#[test]
fn ps2_and_hid_agree_in_us_and_abnt2() {
    for l in [Layout::Us, Layout::Abnt2] {
        for key in KEYS {
            for shift in [false, true] {
                for altgr in [false, true] {
                    let h = hid_byte(l, key.usage, shift, false, altgr);
                    let p = ps2_byte(l, key.sc, shift, false, altgr);
                    assert_eq!(h, p, "{} in {:?} shift={} altgr={}: HID {:?} != PS/2 {:?}",
                        key.name, l, shift, altgr, h, p);
                }
            }
        }
    }
}

#[test]
fn us_matches_legacy_byte_for_byte() {
    for key in KEYS {
        let (base, sh) = key.us;
        let exp_base = if base == 0 { None } else { Some(base) };
        let exp_shift = if sh == 0 { None } else { Some(sh) };
        assert_eq!(hid_byte(Layout::Us, key.usage, false, false, false), exp_base, "{}", key.name);
        assert_eq!(ps2_byte(Layout::Us, key.sc, false, false, false), exp_base, "{}", key.name);
        assert_eq!(hid_byte(Layout::Us, key.usage, true, false, false), exp_shift, "{}", key.name);
        assert_eq!(ps2_byte(Layout::Us, key.sc, true, false, false), exp_shift, "{}", key.name);
        // AltGr is not a US modifier: byte stays the unshifted one.
        assert_eq!(hid_byte(Layout::Us, key.usage, false, false, true), exp_base, "{}", key.name);
        assert_eq!(ps2_byte(Layout::Us, key.sc, false, false, true), exp_base, "{}", key.name);
    }
}

#[test]
fn abnt2_matches_br_abnt2_map() {
    for key in KEYS {
        let (base, sh) = key.br;
        let exp_base = if base == 0 { None } else { Some(base) };
        let exp_shift = if sh == 0 { None } else { Some(sh) };
        assert_eq!(hid_byte(Layout::Abnt2, key.usage, false, false, false), exp_base, "{}", key.name);
        assert_eq!(ps2_byte(Layout::Abnt2, key.sc, false, false, false), exp_base, "{}", key.name);
        assert_eq!(hid_byte(Layout::Abnt2, key.usage, true, false, false), exp_shift, "{}", key.name);
        assert_eq!(ps2_byte(Layout::Abnt2, key.sc, true, false, false), exp_shift, "{}", key.name);
        let exp_altgr = key.br_altgr.unwrap_or(base);
        assert_eq!(hid_byte(Layout::Abnt2, key.usage, false, false, true), Some(exp_altgr), "{}", key.name);
        assert_eq!(ps2_byte(Layout::Abnt2, key.sc, false, false, true), Some(exp_altgr), "{}", key.name);
    }
}

#[test]
fn caps_lock_toggles_letters_only() {
    let caps = |l: Layout, u: u8, sc: u8| {
        let h = hid_byte(l, u, false, true, false);
        let p = ps2_byte(l, sc, false, true, false);
        assert_eq!(h, p);
        h
    };
    assert_eq!(caps(Layout::Us, 0x04, 0x1e), Some(b'A'));      // a -> A
    assert_eq!(caps(Layout::Abnt2, 0x04, 0x1e), Some(b'A'));
    assert_eq!(caps(Layout::Abnt2, 0x33, 0x27), Some(0xc7));   // ç -> Ç
    assert_eq!(caps(Layout::Abnt2, 0x24, 0x08), Some(b'7'));   // digits unchanged
    // Caps + Shift cancels on letters.
    assert_eq!(hid_byte(Layout::Abnt2, 0x04, true, true, false), Some(b'a'));
}

#[test]
fn cmdline_selects_layout() {
    assert_eq!(layout_from_cmdline(""), Layout::Us);
    assert_eq!(layout_from_cmdline("root=/dev/nvme0n1p5 nvidia"), Layout::Us);
    assert_eq!(layout_from_cmdline("ferrite.kbd=abnt2"), Layout::Abnt2);
    assert_eq!(layout_from_cmdline("quiet ferrite.kbd=abnt2 root=/dev/sda1"), Layout::Abnt2);
    assert_eq!(layout_from_cmdline("ferrite.kbd=us"), Layout::Us);
    assert_eq!(layout_from_cmdline("ferrite.kbd=zzz"), Layout::Us);
    set(Layout::Abnt2);
    assert_eq!(kbd::layout(), Layout::Abnt2);
    set(Layout::Us);
    assert_eq!(kbd::layout(), Layout::Us);
}
