//! UHCI 1.1 USB host controller driver (polling, no IRQ).
//!
//! The ICH10 (H61) board exposes 2x UHCI 1.1 companion controllers plus one
//! EHCI 2.0 and no xHCI, so this driver is the only USB host path there.
//! Transfers run off the controller's 1 ms frame schedule; there is no generic
//! PCI INTx routing in the kernel, so the schedule is polled.

use alloc::sync::Arc;
use alloc::vec::Vec;
use crate::arch::cpu::{inw, outb, outl, outw};
use crate::mm::{frame, p2v};
use crate::pci::Dev;
use crate::sync::SpinLock;

// Operational registers (UHCI 1.1) in the controller's I/O window.
const USBCMD: u16 = 0x00;
const USBSTS: u16 = 0x02;
const USBINTR: u16 = 0x04;
const USBFRNUM: u16 = 0x06;
const USBFLBASEADD: u16 = 0x08;
const USBSOF: u16 = 0x0c;
const USBPORTSC1: u16 = 0x10;

// USBCMD bits.
const USBCMD_RS: u16 = 0x0001;
const USBCMD_HCRESET: u16 = 0x0002;
const USBCMD_CF: u16 = 0x0040;
const USBCMD_MAXP: u16 = 0x0080;

// PORTSC bits.
const PORTSC_CCS: u16 = 0x0001;
const PORTSC_PE: u16 = 0x0004;
const PORTSC_RES1: u16 = 0x0080; // reserved, always 1
const PORTSC_LSDA: u16 = 0x0100;
const PORTSC_PR: u16 = 0x0200;

/// USBSTS bit: host controller halted.
const USBSTS_HCH: u16 = 0x0020;

/// Frame list entries (one 1 ms frame each).
const FRAMES: usize = 1024;

/// Schedule pointer bits.
const PTR_TERM: u32 = 1;
const PTR_QH: u32 = 2;

/// UHCI descriptors and DMA buffers are addressed with 32-bit pointers, so
/// they must live below the 4 GiB line.
const DMA_MAX_PFN: usize = 1024 * 1024;

/// A UHCI 1.0/1.1 controller.
pub struct Uhci {
    /// Operational register base (I/O ports).
    pub io: u16,
    /// Physical address of the 1024-entry frame list.
    pub fl_pa: u64,
    /// Root hub port count.
    pub ports: usize,
}

static CONTROLLERS: SpinLock<Vec<Arc<Uhci>>> = SpinLock::new(Vec::new());

/// Controllers found by [`init`].
pub fn controllers() -> Vec<Arc<Uhci>> { CONTROLLERS.lock().clone() }

/// True for PCI class code 0x0c0300 (UHCI 1.0/1.1 USB controller).
fn is_uhci(dev: &Dev) -> bool {
    // dev.class is the standard 24-bit PCI class code:
    // (class << 16) | (subclass << 8) | programming interface.
    dev.class & 0xffff00 == 0x0c0300
}

/// Finds the controller's I/O base. UHCI's PORTSC1 always reads back with the
/// reserved bit 7 set; a port window that is not decoded reads 0xffff.
fn find_io_base(dev: &Dev) -> Option<(usize, u16)> {
    for (i, bar) in dev.bars.iter().enumerate() {
        if bar.mmio || bar.addr == 0 { continue }
        let io = bar.addr as u16;
        let v = unsafe { inw(io + USBPORTSC1) };
        if v == 0xffff || v & PORTSC_RES1 == 0 { continue }
        return Some((i, io));
    }
    None
}

/// Counts the root hub ports. PORTSC1..PORTSC4 hold one port each; the
/// reserved bit 7 reads 1 on a real port and 0 on an unimplemented one.
fn count_ports(io: u16) -> usize {
    let mut n = 0;
    while n < 4 {
        let v = unsafe { inw(io + USBPORTSC1 + (n as u16) * 2) };
        if v == 0xffff || v & PORTSC_RES1 == 0 { break }
        n += 1;
    }
    n
}

/// Allocates a zeroed page usable by the controller's DMA engine.
fn alloc_dma() -> Option<usize> {
    let pfn = frame::alloc_pages_in_range(0, 0, DMA_MAX_PFN)?;
    crate::mm::with_page_bytes_mut(pfn, |p| p.fill(0));
    Some(pfn)
}

fn delay_ms(ms: u64) {
    let end = crate::time::now() + ms * 1_000_000;
    while crate::time::now() < end { core::hint::spin_loop(); }
}

/// Resets and starts one controller.
fn init_controller(dev: &Dev, io: u16) -> Option<Uhci> {
    // USBLEGSUP lives in PCI config space: clear the R/WC bits so the BIOS
    // legacy emulation and SMI generation stay off (SeaBIOS writes the same
    // value). PIRQ stays disabled, this driver polls.
    dev.w16(0xc0, 0x8f00);

    // Controller reset, then a stopped controller with interrupts masked.
    unsafe { outw(io + USBCMD, USBCMD_HCRESET) };
    delay_ms(10);
    unsafe { outw(io + USBINTR, 0) };
    unsafe { outw(io + USBCMD, 0) };

    // Frame list: 1024 entries in one 4 KiB page.
    let fl_pfn = alloc_dma()?;
    let fl_pa = (fl_pfn as u64) << 12;
    let fl_va = p2v(fl_pa);
    for i in 0..FRAMES {
        unsafe { core::ptr::write_volatile((fl_va as *mut u32).add(i), PTR_TERM) };
    }

    unsafe { outb(io + USBSOF, 0x40) }; // 1 ms frames
    unsafe { outl(io + USBFLBASEADD, fl_pa as u32) };
    unsafe { outw(io + USBFRNUM, 0) };
    unsafe { outw(io + USBCMD, USBCMD_RS | USBCMD_CF | USBCMD_MAXP) };

    let ports = count_ports(io);
    if ports == 0 {
        unsafe { outw(io + USBCMD, 0) };
        frame::put(fl_pfn);
        crate::println!("usb-uhci: no root hub ports at io={:#x}", io);
        return None;
    }
    if unsafe { inw(io + USBSTS) } & USBSTS_HCH != 0 {
        crate::println!("usb-uhci: controller halted after start (io={:#x})", io);
    }
    Some(Uhci { io, fl_pa, ports })
}

/// Detects, initializes and starts every UHCI controller on the bus.
pub fn init() {
    for dev in crate::pci::devices() {
        if !is_uhci(dev) { continue }
        // I/O space (bit 0) + bus master (bit 2): pci::Dev::enable() only turns
        // on memory decoding, which a UHCI I/O window does not use.
        let cmd = dev.r16(0x04);
        dev.w16(0x04, cmd | 0x5);
        let Some((bar, io)) = find_io_base(dev) else {
            crate::println!("usb-uhci: ctl {}: no UHCI I/O window", dev.name());
            continue;
        };
        crate::println!("usb-uhci: ctl {} bar{} io={:#x}", dev.name(), bar, io);
        match init_controller(dev, io) {
            Some(ctrl) => {
                crate::println!("usb-uhci: ctl {} io={:#x} ports={}", dev.name(), io, ctrl.ports);
                CONTROLLERS.lock().push(Arc::new(ctrl));
            }
            None => crate::println!("usb-uhci: ctl {}: init failed", dev.name()),
        }
    }
}
