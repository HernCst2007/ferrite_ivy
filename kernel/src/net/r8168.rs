//! Realtek RTL8168/8111 Gigabit Ethernet (PCI `10ec:8168`): the core needed
//! for internet traffic on boards whose onboard NIC is Realtek (the common
//! H61-era RTL8111E and later 8168D/E/F/G/H parts). One TX/RX descriptor
//! ring pair, single MSI vector, checksum offload, 1500 MTU (no TSO yet).
//!
//! Hardware facts (register map, descriptor layout, per-chip EPHY tables)
//! cross-checked against the decompiled Windows driver
//! (`rt640x64.sys`, FileDescription "Realtek 8125/8136/8168/8169") and the
//! register programming sequences for the 8168B–8168F variants. Only the
//! 8168 family (non-8125 register layout) is matched here; the 2.5 GbE
//! 8125 uses a different interrupt/TX-poll layout and is not bound.
use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{fence, AtomicBool, AtomicU32, Ordering};
use crate::mm::{frame, p2v};
use crate::nic::Nic;
use crate::sync::{Once, SpinLock};

// ---- registers (first MMIO BAR) ----
const MAC0: u32 = 0x00;
const MAC4: u32 = 0x04;
const MAR0: u32 = 0x08;
const TXDESC_LO: u32 = 0x20;
const TXDESC_HI: u32 = 0x24;
const CHIPCMD: u32 = 0x37;
const TXPOLL: u32 = 0x38;
const INTRMASK: u32 = 0x3c;
const INTRSTATUS: u32 = 0x3e;
const TXCONFIG: u32 = 0x40;
const RXCONFIG: u32 = 0x44;
const CFG9346: u32 = 0x50;
const CONFIG1: u32 = 0x51;
const CONFIG2: u32 = 0x53;
const CONFIG3: u32 = 0x54;
const CONFIG5: u32 = 0x56;
const PHYAR: u32 = 0x60;
const PHYSTATUS: u32 = 0x6c;
const EPHYAR: u32 = 0x80;
const DBG_REG: u32 = 0xd1;
const RXMAXSIZE: u32 = 0xda;
const CPLUSCMD: u32 = 0xe0;
const INTRMOD: u32 = 0xe2;
const MTPS: u32 = 0xec; // max TX packet size, units of 128 bytes
const RXDESC_LO: u32 = 0xe4;
const RXDESC_HI: u32 = 0xe8;
const MISC: u32 = 0xf0;

// ChipCmd bits
const CMD_RESET: u8 = 0x10;
const CMD_RXENB: u8 = 0x08;
const CMD_TXENB: u8 = 0x04;
// Interrupt bits (IntrStatus/IntrMask, u16)
const IRQ_SYSERR: u16 = 0x8000;
const IRQ_RXFIFOOVER: u16 = 0x0040;
const IRQ_LINKCHG: u16 = 0x0020;
const IRQ_RXOVER: u16 = 0x0010;
const IRQ_TXERR: u16 = 0x0008;
const IRQ_TXOK: u16 = 0x0004;
const IRQ_RXERR: u16 = 0x0002;
const IRQ_RXOK: u16 = 0x0001;
const IRQ_MASK: u16 = IRQ_RXOK | IRQ_RXERR | IRQ_TXOK | IRQ_TXERR | IRQ_LINKCHG | IRQ_SYSERR | IRQ_RXFIFOOVER;
// RxConfig accept bits
const RX_ACCEPT_BCAST: u32 = 0x08;
const RX_ACCEPT_MCAST: u32 = 0x04;
const RX_ACCEPT_MYPHYS: u32 = 0x02;
const RX_ACCEPT_MASK: u32 = 0x0f;
// CPlusCmd bits
const CP_RXCHKSUM: u16 = 1 << 5;
const CP_PCIDAC: u16 = 1 << 4;
// PHYstatus (0x6c) bits
const PHY_LINK: u8 = 0x02;
const PHY_FULLDUP: u8 = 0x01;
// Descriptor bits (opts1)
const DESC_OWN: u32 = 1 << 31;
const DESC_RINGEND: u32 = 1 << 30;
const DESC_FIRST: u32 = 1 << 29;
const DESC_LAST: u32 = 1 << 28;
// RX error (opts1 bit21 = RxRES, received error summary).
// NOTE: opts2 bits 16..14 are *not* treated as fatal here: on newer
// 8168 variants they overlap protocol/RSS fields, and routers that
// forward DNS replies with a zero UDP checksum can flag them. The
// software l4_ok() check in recv() is the authoritative drop test.
const RX_ERR_RES: u32 = 1 << 21;
// TX checksum offload, v2 (8168C and later): bits live in opts2
const TD2_IPV6_CS: u32 = 1 << 28;
const TD2_IPV4_CS: u32 = 1 << 29;
const TD2_TCP_CS: u32 = 1 << 30;
const TD2_UDP_CS: u32 = 1 << 31;
// TX checksum offload, v1 (8168B): bits live in opts1
const TD1_IP_CS: u32 = 1 << 18;
const TD1_UDP_CS: u32 = 1 << 17;
const TD1_TCP_CS: u32 = 1 << 16;

#[derive(Clone, Copy)]
pub struct Regs(u64);
// SAFETY (all Regs accessors): `self.0` is the ioremapped MMIO base of this
// device's BAR, valid for the driver's lifetime; offsets are register
// constants inside the BAR. Volatile access is required (device registers
// may change asynchronously and must not be cached/elided by the compiler).
impl Regs {
    #[inline] fn r8(&self, off: u32) -> u8 { unsafe { core::ptr::read_volatile((self.0 + off as u64) as *const u8) } }
    #[inline] fn w8(&self, off: u32, v: u8) { unsafe { core::ptr::write_volatile((self.0 + off as u64) as *mut u8, v) } }
    #[inline] fn r16(&self, off: u32) -> u16 { unsafe { core::ptr::read_volatile((self.0 + off as u64) as *const u16) } }
    #[inline] fn w16(&self, off: u32, v: u16) { unsafe { core::ptr::write_volatile((self.0 + off as u64) as *mut u16, v) } }
    #[inline] fn r32(&self, off: u32) -> u32 { unsafe { core::ptr::read_volatile((self.0 + off as u64) as *const u32) } }
    #[inline] fn w32(&self, off: u32, v: u32) { unsafe { core::ptr::write_volatile((self.0 + off as u64) as *mut u32, v) } }
    fn set8(&self, off: u32, bits: u8) { self.w8(off, self.r8(off) | bits) }
    fn clear8(&self, off: u32, bits: u8) { self.w8(off, self.r8(off) & !bits) }
    fn unlock(&self) { self.w8(CFG9346, 0xc0) }
    fn lock(&self) { self.w8(CFG9346, 0x00) }
    fn commit(&self) { let _ = self.r8(CHIPCMD); }
}

fn udelay(us: u64) {
    let end = crate::time::now() + us * 1000;
    while crate::time::now() < end { core::hint::spin_loop() }
}
fn poll(tries: u32, step: u64, mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..tries { if cond() { return true } udelay(step) }
    cond()
}

// ---- MAC version identification (TxConfig version bits) ----
/// (xid mask, xid value, mac version number, name). Version numbers follow
/// Linux's RTL_GIGA_MAC_VER_* numbering for the ranges we special-case.
const CHIP_INFOS: &[(u32, u32, u32, &str)] = &[
    (0x7cf, 0x54b, 52, "RTL8168fp/RTL8117"),
    (0x7cf, 0x54a, 52, "RTL8168fp/RTL8117"),
    (0x7cf, 0x502, 51, "RTL8168ep/8111ep"),
    (0x7cf, 0x541, 46, "RTL8168h/8111h"),
    (0x7cf, 0x6c0, 46, "RTL8168M"),
    (0x7cf, 0x5c8, 44, "RTL8411b"),
    (0x7cf, 0x5c0, 44, "RTL8411b"),
    (0x7cf, 0x509, 42, "RTL8168gu/8111gu"),
    (0x7cf, 0x4c0, 40, "RTL8168g/8111g"),
    (0x7c8, 0x488, 38, "RTL8411"),
    (0x7cf, 0x481, 36, "RTL8168f/8111f"),
    (0x7cf, 0x480, 35, "RTL8168f/8111f"),
    (0x7c8, 0x2c8, 34, "RTL8168evl/8111evl"),
    (0x7cf, 0x2c1, 32, "RTL8168e/8111e"),
    (0x7c8, 0x2c0, 33, "RTL8168e/8111e"),
    (0x7cf, 0x281, 25, "RTL8168d/8111d"),
    (0x7c8, 0x280, 26, "RTL8168d/8111d"),
    (0x7cf, 0x28a, 28, "RTL8168dp/8111dp"),
    (0x7cf, 0x28b, 31, "RTL8168dp/8111dp"),
    (0x7cf, 0x3c9, 23, "RTL8168cp/8111cp"),
    (0x7cf, 0x3c8, 18, "RTL8168cp/8111cp"),
    (0x7c8, 0x3c8, 24, "RTL8168cp/8111cp"),
    (0x7cf, 0x3c0, 19, "RTL8168c/8111c"),
    (0x7cf, 0x3c2, 20, "RTL8168c/8111c"),
    (0x7cf, 0x3c3, 21, "RTL8168c/8111c"),
    (0x7c8, 0x3c0, 22, "RTL8168c/8111c"),
    (0x7c8, 0x380, 17, "RTL8168b/8111b"),
];

fn chip_version(xid: u32) -> Option<(u32, &'static str)> {
    CHIP_INFOS.iter().find(|(mask, val, _, _)| xid & mask == *val).map(|(_, _, ver, name)| (*ver, *name))
}

// ---- MDIO via PHYAR (Clause 22) and EPHY via EPHYAR ----
fn phy_write(r: Regs, reg: u32, val: u16) {
    r.w32(PHYAR, 0x8000_0000 | (reg & 0x1f) << 16 | val as u32);
    poll(25, 20, || r.r32(PHYAR) & 0x8000_0000 == 0);
    udelay(20);
}
fn phy_read(r: Regs, reg: u32) -> Option<u16> {
    r.w32(PHYAR, (reg & 0x1f) << 16);
    if !poll(25, 20, || r.r32(PHYAR) & 0x8000_0000 != 0) { return None }
    let v = (r.r32(PHYAR) & 0xffff) as u16;
    udelay(20);
    Some(v)
}
fn ephy_write(r: Regs, reg: u32, val: u16) {
    r.w32(EPHYAR, 0x8000_0000 | (reg & 0x1f) << 16 | val as u32);
    poll(25, 20, || r.r32(EPHYAR) & 0x8000_0000 == 0);
    udelay(10);
}
fn ephy_read(r: Regs, reg: u32) -> u16 {
    r.w32(EPHYAR, (reg & 0x1f) << 16);
    if poll(25, 20, || r.r32(EPHYAR) & 0x8000_0000 != 0) { (r.r32(EPHYAR) & 0xffff) as u16 } else { 0xffff }
}
/// Apply an (offset, mask, bits) table: reg = (reg & ~mask) | bits.
fn ephy_init(r: Regs, table: &[(u32, u16, u16)]) {
    for &(off, mask, bits) in table {
        let w = (ephy_read(r, off) & !mask) | bits;
        ephy_write(r, off, w);
    }
}

// ---- rings ----
const TXN: usize = 256;
const RXN: usize = 256;
const TXBUF: usize = 2048;
/// RX buffer handed to the HW (descriptor length field). Linux uses
/// 16 KiB-1 so any single frame fits one descriptor.
const RXBUF: usize = 16383;
const RXBUF_ALLOC: usize = 16384;

/// Physically contiguous zeroed memory: (physical address, kernel virtual address).
/// SAFETY: the returned physical pages are never freed (leaked for the
/// device's lifetime, owned conceptually by the R8168 rings), are exclusively
/// used by this driver, and `p2v` is Ferrite's direct map — physical page
/// `pfn` is addressable as `p2v(pa)` until unmapped, which never happens.
fn dma(bytes: usize) -> Option<(u64, u64)> {
    let order = bytes.div_ceil(4096).next_power_of_two().trailing_zeros() as usize;
    let pfn = frame::alloc_pages(order)?;
    frame::zero_pages(pfn, 1 << order);
    let pa = (pfn as u64) << 12;
    Some((pa, p2v(pa)))
}

/// Descriptor i, dword j (0=opts1, 1=opts2, 2=addr lo, 3=addr hi).
/// SAFETY: callers guarantee `i` indexes a live ring (indices advance modulo
/// TXN/RXN and are only ever taken from q.next/q.tail/q.clean, all kept in
/// range) and `j < 4` (literals at every call site).
fn desc_word(ring: *mut u32, i: usize, j: usize) -> *mut u32 {
    debug_assert!(j < 4);
    unsafe { ring.add(i * 4 + j) }
}
fn desc_opts1(ring: *mut u32, i: usize) -> u32 { unsafe { core::ptr::read_volatile(desc_word(ring, i, 0)) } }

struct RxQ {
    ring: *mut u32,
    buf: Vec<u64>, // physical address of buffer i (fixed)
    next: usize,
}
struct TxQ {
    ring: *mut u32,
    buf: Vec<u64>,
    tail: usize,  // next descriptor to fill
    clean: usize, // first descriptor not yet reclaimed
    dirty: usize, // descriptors handed to HW, not yet reclaimed
    unflushed: bool,
}
// SAFETY: RxQ/TxQ are only ever accessed behind R8168.rx/R8168.tx SpinLocks
// (all methods take &mut self via the lock guard; probe constructs them
// before publishing DEV). The raw ring pointers therefore never alias
// across threads without synchronization. (rust-skills: unsafe-checker +
// m07-concurrency — `impl Send` must be actually thread-safe, not asserted.)
unsafe impl Send for RxQ {}
unsafe impl Send for TxQ {}

pub struct R8168 {
    r: Regs,
    mac: [u8; 6],
    ver: u32,
    rx: SpinLock<RxQ>,
    tx: SpinLock<TxQ>,
    link_up: AtomicBool,
    link_event: AtomicBool,
    link_busy: AtomicBool,
    irqs: AtomicU32,
    // RX accounting for field diagnosis of intermittent drops (see
    // docs/research/r8168/dns-intermittent.md): the first few drops are
    // logged with the raw descriptor words so a bare-metal boot captures
    // exactly what the hardware flagged.
    rx_ok: AtomicU32,
    rx_drop: AtomicU32,
    /// Handler masked the device interrupt; re-enabled by recv() once the
    /// ring is drained (NAPI-style, avoids ack-vs-arrival lost wakeups).
    irq_masked: AtomicBool,
}

static DEV: Once<Arc<R8168>> = Once::new();

impl RxQ {
    fn post(&mut self, i: usize) {
        let eor = if i + 1 == RXN { DESC_RINGEND } else { 0 };
        // SAFETY: desc_word contract (above); ring/buffers are device-owned
        // DMA memory that outlives the driver. OWN is written last, after a
        // Release fence, so the HW never reads a half-programmed descriptor.
        unsafe {
            core::ptr::write_volatile(desc_word(self.ring, i, 2), self.buf[i] as u32);
            core::ptr::write_volatile(desc_word(self.ring, i, 3), (self.buf[i] >> 32) as u32);
            core::ptr::write_volatile(desc_word(self.ring, i, 1), 0);
        }
        fence(Ordering::Release);
        unsafe { core::ptr::write_volatile(desc_word(self.ring, i, 0), DESC_OWN | eor | RXBUF as u32) }
    }
}

impl TxQ {
    fn reclaim(&mut self) {
        while self.dirty > 0 {
            fence(Ordering::Acquire);
            if desc_opts1(self.ring, self.clean) & DESC_OWN != 0 { break }
            self.clean = (self.clean + 1) % TXN;
            self.dirty -= 1;
        }
    }
}

fn read_mac(r: Regs) -> [u8; 6] {
    r.unlock();
    let lo = r.r32(MAC0);
    let hi = r.r32(MAC4);
    r.lock();
    [lo as u8, (lo >> 8) as u8, (lo >> 16) as u8, (lo >> 24) as u8, hi as u8, (hi >> 8) as u8]
}
fn mac_valid(m: &[u8; 6]) -> bool { *m != [0; 6] && *m != [0xff; 6] && m[0] & 1 == 0 }

/// Per-variant hardware start (EPHY tables are register facts from the
/// vendor programming sequences for these chip versions).
fn variant_start(r: Regs, ver: u32) {
    match ver {
        17 => { // 8168B
            r.clear8(CONFIG3, 0x01); // Beacon_en off
        }
        18 => { // 8168cp v1
            ephy_init(r, &[(0x01, 0x0000, 0x0001), (0x02, 0x0800, 0x1000), (0x03, 0x0000, 0x0042), (0x06, 0x0080, 0x0000), (0x07, 0x0000, 0x2000)]);
            r.set8(CONFIG1, 0x10); // Speed_down
            r.clear8(CONFIG3, 0x01);
        }
        19 => { // 8168c v1
            r.w8(DBG_REG, 0x06 | 0x10 | 0x08); // FIX_NAK_1 | FIX_NAK_2
            ephy_init(r, &[(0x02, 0x0800, 0x1000), (0x03, 0x0000, 0x0002), (0x06, 0x0080, 0x0000)]);
            r.set8(CONFIG1, 0x10);
            r.clear8(CONFIG3, 0x01);
        }
        20..=21 => { // 8168c v2
            ephy_init(r, &[(0x01, 0x0000, 0x0001), (0x03, 0x0400, 0x0020)]);
            r.set8(CONFIG1, 0x10);
            r.clear8(CONFIG3, 0x01);
        }
        22 => { // 8168c v4
            r.set8(CONFIG1, 0x10);
            r.clear8(CONFIG3, 0x01);
        }
        23 => { // 8168cp v2
            r.clear8(CONFIG3, 0x01);
        }
        24 => { // 8168cp v3
            r.clear8(CONFIG3, 0x01);
            r.w8(DBG_REG, 0x20);
        }
        28 => { // 8168dp v4
            ephy_init(r, &[(0x0b, 0x0000, 0x0048), (0x19, 0x0020, 0x0050), (0x0c, 0x0100, 0x0020), (0x10, 0x0004, 0x0000)]);
        }
        32..=33 => { // 8168e v1/v2
            ephy_init(r, &[
                (0x00, 0x0200, 0x0100), (0x00, 0x0000, 0x0004), (0x06, 0x0002, 0x0001),
                (0x06, 0x0000, 0x0030), (0x07, 0x0000, 0x2000), (0x00, 0x0000, 0x0020),
                (0x03, 0x5800, 0x2000), (0x03, 0x0000, 0x0001), (0x01, 0x0800, 0x1000),
                (0x07, 0x0000, 0x4000), (0x1e, 0x0000, 0x2000), (0x19, 0xffff, 0xfe6c),
                (0x0a, 0x0000, 0x0040),
            ]);
            // Reset TX FIFO pointer
            r.w32(MISC, r.r32(MISC) | 1 << 29);
            r.w32(MISC, r.r32(MISC) & !(1 << 29));
            r.clear8(CONFIG5, 0x08); // Spi_en off
        }
        34 => { // 8168evl
            ephy_init(r, &[(0x09, 0x0000, 0x0080), (0x19, 0x0000, 0x0224), (0x00, 0x0000, 0x0004), (0x0c, 0x3df0, 0x0200)]);
            r.clear8(CONFIG5, 0x08);
        }
        35..=36 => { // 8168f
            ephy_init(r, &[(0x06, 0x00c0, 0x0020), (0x08, 0x0001, 0x0002), (0x09, 0x0000, 0x0080), (0x19, 0x0000, 0x0224), (0x00, 0x0000, 0x0008), (0x0c, 0x3df0, 0x0200)]);
            r.clear8(CONFIG5, 0x08);
        }
        _ => {}
    }
}

fn rxcfg_base(ver: u32) -> u32 {
    const RX_DMA_BURST: u32 = 7 << 8;
    const RX_FIFO_THRESH: u32 = 7 << 13;
    // NOTE: RX128_INT_EN deliberately left off (Linux sets it): it delays
    // interrupts for small frames until a byte threshold/timer, adding
    // latency to lone DNS replies. Our NAPI-style mask-until-drained
    // handler coalesces bulk interrupts without that delay.
    const RX_MULTI_EN: u32 = 1 << 14;
    const RX_EARLY_OFF: u32 = 1 << 11;
    match ver {
        17 => RX_FIFO_THRESH | RX_DMA_BURST,
        18..=24 | 34..=36 | 38 => RX_MULTI_EN | RX_DMA_BURST,
        40.. => RX_MULTI_EN | RX_DMA_BURST | RX_EARLY_OFF,
        _ => RX_DMA_BURST,
    }
}

impl R8168 {
    fn link_state(&self) -> (bool, u32, bool) {
        let s = self.r.r8(PHYSTATUS);
        let speed = if s & 0x10 != 0 { 1000 } else if s & 0x08 != 0 { 100 } else if s & 0x04 != 0 { 10 } else { 0 };
        (s & PHY_LINK != 0, speed, s & PHY_FULLDUP != 0)
    }

    /// Link-state change (poller context): log it and kick DHCP.
    fn link_change(&self) {
        let (up, speed, fd) = self.link_state();
        let was = self.link_up.swap(up, Ordering::Relaxed);
        if up == was { return }
        if up {
            crate::println!("r8168: link up {} Mb/s {} duplex", speed, if fd { "full" } else { "half" });
            crate::inet::on_link_up();
        } else {
            crate::println!("r8168: link down");
        }
    }

    fn schedule_link_poll(&self) {
        self.link_event.store(true, Ordering::Release);
        if !crate::task::kthread::ready() { return }
        if !self.link_busy.swap(true, Ordering::AcqRel) {
            crate::task::kthread::enqueue(|| {
                if let Some(d) = DEV.try_get() {
                    loop {
                        while d.link_event.swap(false, Ordering::AcqRel) { d.link_change(); }
                        d.link_busy.store(false, Ordering::Release);
                        if !d.link_event.load(Ordering::Acquire) || d.link_busy.swap(true, Ordering::AcqRel) { break }
                    }
                }
            });
        }
    }

    fn doorbell(&self, q: &mut TxQ) {
        fence(Ordering::Release);
        self.r.w8(TXPOLL, 0x40); // NPQ
        q.unflushed = false;
    }
}

fn irq_handler() {
    if let Some(d) = DEV.try_get() {
        let status = d.r.r16(INTRSTATUS);
        if status == 0xffff { return }
        // Mask first, then ack everything we read (including bits outside
        // IRQ_MASK, which would otherwise stay latched). Masking until the
        // ring is drained coalesces interrupts and closes the race where a
        // frame arrives between status-read and ack and its wakeup is lost.
        d.r.w16(INTRMASK, 0);
        d.r.w16(INTRSTATUS, status); // write-1-clear ack
        d.irq_masked.store(true, Ordering::Release);
        d.irqs.fetch_add(1, Ordering::Relaxed);
        if status & IRQ_LINKCHG != 0 { d.schedule_link_poll(); }
        crate::inet::wake();
    }
}

use crate::nic::l4_ok;

impl Nic for R8168 {
    fn name(&self) -> &'static str { "r8168" }
    fn mac(&self) -> [u8; 6] { self.mac }
    fn csum(&self) -> bool { true }
    fn tso_frame(&self) -> Option<usize> { None }

    /// Deliver the next good frame; error/fragment frames are recycled.
    fn recv(&self, f: &mut dyn FnMut(&[u8])) -> bool {
        loop {
            let (i, opts1, opts2, pa) = {
                let mut q = self.rx.lock();
                let i = q.next;
                let mut o1 = desc_opts1(q.ring, i);
                if o1 & DESC_OWN != 0 {
                    // Ring drained: re-enable interrupts, then re-check once
                    // (still holding the lock; the handler never takes it).
                    // A frame that landed while masked has its status bit
                    // latched and raises an interrupt on unmask; if the
                    // re-check sees it we deliver it in this same pass.
                    if !self.irq_masked.swap(false, Ordering::AcqRel) { return false }
                    self.r.w16(INTRMASK, IRQ_MASK);
                    o1 = desc_opts1(q.ring, i);
                    if o1 & DESC_OWN != 0 { return false }
                }
                fence(Ordering::Acquire);
                // SAFETY: desc_word contract; opts2 is written by HW before
                // OWN clears, and the Acquire fence above orders the reads.
                let o2 = unsafe { core::ptr::read_volatile(desc_word(q.ring, i, 1)) };
                q.next = (i + 1) % RXN;
                (i, o1, o2, q.buf[i])
            };
            let dlen = (opts1 & 0x3fff) as usize;
            let fragmented = opts1 & (DESC_FIRST | DESC_LAST) != (DESC_FIRST | DESC_LAST);
            let bad = opts1 & RX_ERR_RES != 0 || fragmented || dlen < 18;
            let mut delivered = false;
            if !bad {
                // descriptor length includes the 4-byte FCS the MAC strips
                // SAFETY: OWN=0 (HW finished, no longer writes this buffer)
                // and we repost descriptor i only after the callback returns,
                // so no &mut alias exists during the slice's lifetime; dlen
                // is the HW-reported length, bounded by RXBUF_ALLOC - 4 <
                // allocation size (HW cannot report more than the buffer the
                // descriptor handed it).
                let frame = unsafe { core::slice::from_raw_parts(p2v(pa) as *const u8, dlen - 4) };
                if crate::nic::ipv4_bad_header(frame) || !l4_ok(frame) {
                    // corrupted on the wire: recycle below without delivering
                } else {
                    f(frame);
                    delivered = true;
                }
            }
            if delivered {
                self.rx_ok.fetch_add(1, Ordering::Relaxed);
            } else {
                let n = self.rx_drop.fetch_add(1, Ordering::Relaxed);
                if n < 10 {
                    crate::println!("r8168: rx drop #{} opts1={:#010x} opts2={:#010x} len={} res={} frag={} ok={}",
                        n, opts1, opts2, dlen, opts1 & RX_ERR_RES != 0, fragmented,
                        self.rx_ok.load(Ordering::Relaxed));
                }
            }
            let mut q = self.rx.lock();
            q.post(i);
        }
    }

    fn send(&self, len: usize, gso: Option<u16>, f: &mut dyn FnMut(&mut [u8])) -> bool {
        if gso.is_some() || len > TXBUF { return false } // no TSO yet; stack sends MTU frames
        let mut q = self.tx.lock();
        q.reclaim();
        if q.dirty >= TXN - 1 { return false }
        let i = q.tail;
        let pa = q.buf[i];
        // SAFETY: called with the TX lock held; descriptor i is free
        // (reclaimed above, OWN=0) so HW cannot read the buffer until we
        // publish it below; len <= TXBUF checked at entry.
        let frame = unsafe { core::slice::from_raw_parts_mut(p2v(pa) as *mut u8, len) };
        f(frame);
        // Checksum offload (no TSO): v2 opts2 for 8168C+, v1 opts1 for 8168B
        let mut opts1 = DESC_OWN | DESC_FIRST | DESC_LAST | len as u32;
        let mut opts2 = 0u32;
        if len >= 34 && frame[12] == 0x08 && frame[13] == 0x00 {
            frame[24] = 0; frame[25] = 0; // HW writes the IPv4 header checksum
            if self.ver >= 18 { opts2 |= TD2_IPV4_CS } else { opts1 |= TD1_IP_CS }
        }
        if let Some(x) = crate::nic::l4(frame) {
            if self.ver >= 18 {
                opts2 |= ((x.l4 - x.l3) as u32) << 18; // TCP/UDP header offset from IP start
                opts2 |= if x.proto == 6 { TD2_TCP_CS } else { TD2_UDP_CS };
            } else if x.proto == 6 { opts1 |= TD1_TCP_CS } else if x.proto == 17 { opts1 |= TD1_UDP_CS }
        }
        // SAFETY: desc_word contract; OWN written last after Release fence.
        unsafe {
            core::ptr::write_volatile(desc_word(q.ring, i, 1), opts2);
            core::ptr::write_volatile(desc_word(q.ring, i, 2), pa as u32);
            core::ptr::write_volatile(desc_word(q.ring, i, 3), (pa >> 32) as u32);
        }
        fence(Ordering::Release);
        unsafe { core::ptr::write_volatile(desc_word(q.ring, i, 0), opts1) }
        q.tail = (i + 1) % TXN;
        q.dirty += 1;
        q.unflushed = true;
        true
    }

    fn flush(&self) {
        let mut q = self.tx.lock();
        // Doorbell if anything is queued, not only newly queued frames:
        // PCIe parts can ignore a TX poll made while a transmit is in
        // progress, stranding later frames (OpenBSD re(4) re-kick).
        if q.unflushed || q.dirty > 0 { self.doorbell(&mut q) }
    }

    fn has_rx(&self) -> bool {
        if self.link_event.load(Ordering::Acquire) { self.schedule_link_poll(); }
        let q = self.rx.lock();
        desc_opts1(q.ring, q.next) & DESC_OWN == 0
    }

    fn can_send(&self) -> bool {
        let mut q = self.tx.lock();
        q.reclaim();
        q.dirty < TXN - 1
    }

    fn tx_busy(&self) -> bool {
        let mut q = self.tx.lock();
        q.reclaim();
        q.dirty > 0
    }
}

/// Clause-22 indirect MMD access (registers 0x0d/0x0e) for the internal PHY.
fn mmd_write(r: Regs, devad: u16, reg: u16, val: u16) {
    phy_write(r, 0x0d, devad); // address phase
    phy_write(r, 0x0e, reg);
    phy_write(r, 0x0d, devad | (1 << 14)); // data phase
    phy_write(r, 0x0e, val);
}

fn phy_bringup(r: Regs, ver: u32) {
    // Page 0, clear power-down (reg 0x0e on page 0), soft-reset the PHY,
    // re-advertise 10/100 + 1000FD, restart autonegotiation — the BSD
    // clause-22 sequence. Failure is not fatal: a PHY that never answers
    // PHYAR keeps its firmware defaults.
    phy_write(r, 0x1f, 0);
    phy_write(r, 0x0e, 0);
    phy_write(r, 0, 0x8000); // BMCR_RESET
    poll(1000, 500, || phy_read(r, 0).map_or(true, |b| b & 0x8000 == 0));
    phy_write(r, 4, 0x01e1); // ANAR: 802.3 selector, 10/100 half+full
    if let Some(gbcr) = phy_read(r, 9) { phy_write(r, 9, gbcr | 0x0200) } // 1000BASE-T FD
    if ver >= 32 {
        // Do not advertise EEE (MDIO_AN_EEE_ADV=0): Linux disables it for
        // 8168E-v2 and later, and 8168H boards famously flap/drop with it
        // on (gigabit drops ~400 ms after coming up, repeatedly).
        mmd_write(r, 7, 60, 0);
    }
    phy_write(r, 0, 0x1200); // BMCR: autonegotiate + restart, power down off
}

pub fn probe(cmdline: &str) {
    if cmdline.split(' ').any(|a| a == "r8168=off") { return }
    let Some(pci) = crate::pci::devices().iter().find(|d| d.vendor == 0x10ec && d.device == 0x8168).cloned() else { return };
    // NOTE: bus mastering (pci.enable) is intentionally deferred until the
    // rings are programmed and TE/RE are about to be set, so firmware left
    // running by a PXE ROM cannot DMA into stale descriptors meanwhile.
    let Some(bar) = pci.bars.iter().position(|b| b.mmio && b.size >= 0x100) else {
        crate::println!("r8168: {}: no MMIO BAR", pci.name());
        return;
    };
    let r = Regs(pci.map_bar(bar, 0, 0x1000));
    let txconfig = r.r32(TXCONFIG);
    if txconfig == u32::MAX {
        crate::println!("r8168: {}: device not responding", pci.name());
        return;
    }
    let xid = (txconfig >> 20) & 0xfcf;
    let Some((ver, chip_name)) = chip_version(xid) else {
        crate::println!("r8168: {}: unknown chip xid {:#x} (TxConfig {:#010x}); not binding", pci.name(), xid, txconfig);
        return;
    };

    let mac_before = read_mac(r);
    // Mask interrupts and ack anything pending, then reset the MAC.
    r.w16(INTRMASK, 0);
    r.w16(INTRSTATUS, 0xffff);
    r.w8(CHIPCMD, CMD_RESET);
    if !poll(1000, 100, || r.r8(CHIPCMD) & CMD_RESET == 0) {
        crate::println!("r8168: {}: MAC reset timed out", pci.name());
        return;
    }
    let mut mac = read_mac(r);
    if !mac_valid(&mac) { mac = mac_before; }
    if !mac_valid(&mac) {
        crate::println!("r8168: {}: no valid MAC address", pci.name());
        return;
    }

    // Variant hardware start (EPHY tables, FIFO-pointer reset, ...), with
    // the configuration registers unlocked as the vendor sequence requires.
    r.unlock();
    variant_start(r, ver);
    if ver >= 40 { r.set8(CONFIG1, 0x20) } // CFG1 DrvLoad (8168G+)
    // CPlusCmd: keep the firmware-selected bits; enable RX checksum,
    // 64-bit DMA, and the BSD C+ enables (TXENB|RXENB|PCI_MRW = 0x000b).
    let cp = (r.r16(CPLUSCMD) & 0x2063) | CP_RXCHKSUM | CP_PCIDAC | 0x000b;
    r.w16(CPLUSCMD, cp);
    r.lock();
    // PCIe link policy (FreeBSD/Ranix): ASPM is implicated in TX stalls and
    // packet loss on many 8168 revisions (Linux likewise disables ASPM via
    // pci_disable_link_state when the platform does not declare it safe).
    // Also clear Relaxed Ordering + No Snoop in Device Control: our rings
    // live in cached RAM and must snoop, and descriptor OWN write-back must
    // not overtake frame data.
    if let Some(cap) = pci.cap(0x10) {
        let lc = pci.r16(cap + 0x10);
        pci.w16(cap + 0x10, lc & !0x000b); // ASPM control + ECPM off
        let dc = pci.r16(cap + 8);
        pci.w16(cap + 8, dc & !0x0030); // RO + NS off
    }
    r.commit();

    // Descriptor buffers
    let Some((txpa, txva)) = dma(TXN * 16) else { crate::println!("r8168: out of memory (tx ring)"); return };
    let Some((rxpa, rxva)) = dma(RXN * 16) else { crate::println!("r8168: out of memory (rx ring)"); return };
    let mut txbuf = Vec::with_capacity(TXN);
    while txbuf.len() < TXN {
        let Some((pa, _)) = dma(4096) else { crate::println!("r8168: out of memory (tx buf)"); return };
        txbuf.push(pa);
        txbuf.push(pa + TXBUF as u64);
    }
    let mut rxbuf = Vec::with_capacity(RXN);
    while rxbuf.len() < RXN {
        let Some((pa, _)) = dma(RXBUF_ALLOC) else { crate::println!("r8168: out of memory (rx buf)"); return };
        rxbuf.push(pa);
    }
    let mut rx = RxQ { ring: rxva as *mut u32, buf: rxbuf, next: 0 };
    for i in 0..RXN { rx.post(i); }
    let tx = TxQ { ring: txva as *mut u32, buf: txbuf, tail: 0, clean: 0, dirty: 0, unflushed: false };

    // Ring base addresses (high dword first), receive size, then enable.
    r.w32(TXDESC_HI, (txpa >> 32) as u32);
    r.w32(TXDESC_LO, txpa as u32);
    r.w32(RXDESC_HI, (rxpa >> 32) as u32);
    r.w32(RXDESC_LO, rxpa as u32);
    r.w16(RXMAXSIZE, RXBUF_ALLOC as u16);
    r.w8(MTPS, 16); // max TX packet size = 16*128 = 2048 B (BSD value)
    r.w16(INTRMOD, 0); // no added interrupt moderation delay
    pci.enable(); // bus mastering on, rings valid, TE/RE last (FreeBSD order)
    r.w8(CHIPCMD, CMD_TXENB | CMD_RXENB);
    // RX config: FIFO/DMA burst baseline, then accept filter + multicast hash all-ones
    r.w32(RXCONFIG, rxcfg_base(ver));
    r.w32(MAR0 + 4, u32::MAX);
    r.w32(MAR0, u32::MAX);
    let rxcfg = r.r32(RXCONFIG);
    r.w32(RXCONFIG, (rxcfg & !RX_ACCEPT_MASK) | RX_ACCEPT_BCAST | RX_ACCEPT_MYPHYS | RX_ACCEPT_MCAST);
    // TX config: unlimited DMA burst, shortest inter-frame gap
    r.w32(TXCONFIG, 7 << 8 | 3 << 24);
    r.commit();

    // PHY clause-22 bring-up (soft reset + advertise + autoneg restart),
    // after the MAC is configured, as Linux orders it (phy config in
    // rtl8169_init_phy takes effect through its soft reset).
    phy_bringup(r, ver);

    let dev = Arc::new(R8168 {
        r, mac, ver,
        rx: SpinLock::new(rx), tx: SpinLock::new(tx),
        link_up: AtomicBool::new(false), link_event: AtomicBool::new(false), link_busy: AtomicBool::new(false),
        irqs: AtomicU32::new(0), rx_ok: AtomicU32::new(0), rx_drop: AtomicU32::new(0),
        irq_masked: AtomicBool::new(false),
    });
    DEV.set(dev.clone());

    // Single-vector MSI if the device offers it; polling still works via
    // has_rx() when the stack next polls, but interrupts are the norm.
    let msi_ok = match crate::irq::alloc_msi(irq_handler) {
        Some(vec) => pci.enable_msi(vec),
        None => false,
    };
    if msi_ok {
        crate::println!("r8168: {} {} (ver {}) rev {:02x} xid {:#x} mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} msi on",
            pci.name(), chip_name, ver, pci.rev, xid, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    } else {
        crate::println!("r8168: {} {} (ver {}) rev {:02x} xid {:#x} mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} msi unavailable, polling",
            pci.name(), chip_name, ver, pci.rev, xid, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    }
    r.w16(INTRSTATUS, 0xffff);
    r.w16(INTRMASK, IRQ_MASK);
    let d = DEV.get();
    d.link_change();
    crate::nic::register(&**d);
    // Polling fallback (the Ranix/BSD pattern): a 5 ms kthread re-checks
    // the ring and wakes the stack if a frame is waiting. This bounds the
    // damage of any lost MSI wakeup to ~5 ms instead of a musl timeout,
    // at negligible cost (one descriptor read per tick).
    if crate::task::kthread::ready() {
        crate::task::kthread::spawn("r8168-poll", || loop {
            if let Some(d) = DEV.try_get() {
                if d.has_rx() { crate::inet::wake(); }
            }
            let deadline = crate::time::now() + 5_000_000;
            let _ = crate::task::wait::wait_until(&[], Some(deadline), || -> Option<()> { None });
        });
    }
}
