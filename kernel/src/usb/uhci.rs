//! UHCI 1.1 USB host controller driver (polling, no IRQ).
//!
//! The ICH10 (H61) board exposes 2x UHCI 1.1 companion controllers plus one
//! EHCI 2.0 and no xHCI, so this driver is the only USB host path there.
//! Transfers run off the controller's 1 ms frame schedule; there is no generic
//! PCI INTx routing in the kernel, so the schedule is polled.

use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use super::hid;
use super::hid_parse::{parse_mouse_report_desc, MouseLayout};
use crate::arch::cpu::{inw, outb, outl, outw};
use crate::mm::{frame, p2v, PAGE_SIZE};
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
const USBSTS_HCH: u16 = 0x0004;

/// Frame list entries (one 1 ms frame each).
const FRAMES: usize = 1024;

/// Schedule pointer bits.
const PTR_TERM: u32 = 1;
const PTR_QH: u32 = 2;
const PTR_DEPTH: u32 = 4;

// TD status bits.
const TD_ACTIVE: u32 = 1 << 23;
const TD_NAK: u32 = 1 << 19;
const TD_LS: u32 = 1 << 26;
/// Any transfer error (NAK is not an error, it only means "retry later").
const TD_ERROR: u32 = (1 << 22) | (1 << 21) | (1 << 20) | (1 << 18) | (1 << 17);
/// Error counter limit (retries) of a transfer descriptor.
const TD_C_ERR: u32 = 3 << 27;
/// Actual length field: transferred bytes minus one (0x7ff means zero bytes).
const TD_ACTLEN: u32 = 0x7ff;

// Token bits.
const TOK_TOGGLE: u32 = 1 << 19;

// USB packet IDs.
const PID_SETUP: u8 = 0x2d;
const PID_IN: u8 = 0x69;
const PID_OUT: u8 = 0xe1;

/// UHCI descriptors and DMA buffers are addressed with 32-bit pointers, so
/// they must live below the 4 GiB line.
const DMA_MAX_PFN: usize = 1024 * 1024;

/// Maximum number of data TDs in one control transfer (8 byte low-speed packets).
const MAX_CTRL_DATA_TDS: usize = 64;

/// Control transfer timeout in nanoseconds.
const CTRL_TIMEOUT_NS: u64 = 500_000_000;

/// Interval of the interrupt endpoint scanner (ns).
const POLL_NS: u64 = 2_000_000;

/// A UHCI transfer descriptor (16 bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Td {
    link: u32,
    status: u32,
    token: u32,
    buffer: u32,
}

/// A UHCI queue head (8 bytes).
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct Qh {
    link: u32,
    element: u32,
}

/// A bump allocator over one DMA page.
struct Pool {
    /// Page frame number of the backing page.
    pfn: usize,
    /// Physical address of the backing page.
    pa: u64,
    /// Bytes already handed out.
    used: usize,
}

impl Pool {
    fn new() -> Option<Pool> {
        let pfn = frame::alloc_pages_in_range(0, 0, DMA_MAX_PFN)?;
        crate::mm::with_page_bytes_mut(pfn, |p| p.fill(0));
        Some(Pool { pfn, pa: (pfn as u64) << 12, used: 0 })
    }

    /// Reserves `size` bytes at `align`-byte alignment; returns (physical, virtual).
    fn alloc(&mut self, size: usize, align: usize) -> Option<(u32, u64)> {
        let off = (self.used + align - 1) & !(align - 1);
        if off + size > PAGE_SIZE { return None; }
        self.used = off + size;
        let pa = self.pa + off as u64;
        Some((pa as u32, p2v(pa)))
    }

    /// Rewinds the bump pointer. Only safe while nothing from the pool is live.
    fn reset(&mut self) { self.used = 0; }
}

/// A HID interface found in a configuration descriptor.
struct HidInterface {
    /// Interface number.
    number: u8,
    /// Interface subclass (1 = boot device).
    subclass: u8,
    /// Interface protocol (1 = keyboard, 2 = mouse).
    protocol: u8,
    /// Interrupt IN endpoint number (0 = none).
    ep: u8,
    /// Endpoint max packet size.
    max_pkt: u16,
    /// HID report descriptor length (0 = unknown).
    rdesc_len: u16,
}

/// A scheduled interrupt IN endpoint.
struct IntrPipe {
    /// HID instance key.
    key: u32,
    /// Queue head physical address.
    qh: u32,
    /// Transfer descriptor physical address.
    td: u32,
    /// Data buffer physical address.
    buf_pa: u32,
    /// Data buffer virtual address.
    buf_va: u64,
    /// Endpoint max packet size.
    max_pkt: usize,
    /// USB device address.
    addr: u8,
    /// Endpoint number.
    ep: u8,
    /// Low-speed device.
    low_speed: bool,
    /// DATA0/DATA1 toggle state.
    toggle: bool,
}

/// A USB device enumerated on a UHCI root hub port.
pub struct Device {
    /// USB address assigned to the device.
    pub addr: u8,
    /// True for low-speed devices (1.5 Mbit/s, 8 byte packets).
    pub low_speed: bool,
    /// Endpoint 0 max packet size.
    pub mps: u8,
    pub vendor: u16,
    pub product: u16,
    /// Raw configuration descriptor.
    pub config: Vec<u8>,
}

/// A UHCI 1.0/1.1 controller.
pub struct Uhci {
    /// Operational register base (I/O ports).
    pub io: u16,
    /// Physical address of the 1024-entry frame list.
    pub fl_pa: u64,
    /// Root hub port count.
    pub ports: usize,
    /// Root queue head: every frame list entry points to it.
    root_qh: u32,
    /// Control queue head (element = control TD chain while a transfer runs).
    ctrl_qh: u32,
    /// Pool of control transfer TDs and data buffers.
    ctrl_pool: SpinLock<Pool>,
    /// Pool of queue heads.
    qh_pool: SpinLock<Pool>,
    /// Pool of interrupt pipe transfer descriptors and data buffers.
    int_pool: SpinLock<Pool>,
    /// Scheduled interrupt IN endpoints.
    pipes: SpinLock<Vec<IntrPipe>>,
    /// HID transport discriminator of this controller (unique per controller).
    transport: u32,
    /// Next USB address to hand out.
    next_addr: core::sync::atomic::AtomicU8,
    /// Devices found on the root hub.
    devices: SpinLock<Vec<Device>>,
}

static CONTROLLERS: SpinLock<Vec<Arc<Uhci>>> = SpinLock::new(Vec::new());

/// Controllers found by [`init`].
pub fn controllers() -> Vec<Arc<Uhci>> { CONTROLLERS.lock().clone() }

// ===== Descriptor accessors =====

fn td_write(pa: u32, link: u32, status: u32, token: u32, buffer: u32) {
    let td = p2v(pa as u64) as *mut Td;
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).link), link);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).token), token);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).buffer), buffer);
        // The active bit goes last: the controller may fetch the TD as soon as
        // it is linked.
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).status), status);
    }
}

fn td_status(pa: u32) -> u32 {
    let td = p2v(pa as u64) as *const Td;
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*td).status)) }
}

fn qh_link(pa: u32) -> u32 {
    let qh = p2v(pa as u64) as *const Qh;
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*qh).link)) }
}

fn qh_element(pa: u32) -> u32 {
    let qh = p2v(pa as u64) as *const Qh;
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*qh).element)) }
}

fn qh_set_link(pa: u32, v: u32) {
    let qh = p2v(pa as u64) as *mut Qh;
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!((*qh).link), v) }
}

fn qh_set_element(pa: u32, v: u32) {
    let qh = p2v(pa as u64) as *mut Qh;
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!((*qh).element), v) }
}

/// Encodes a token: packet size, toggle, endpoint, device address and PID.
fn token(len: usize, toggle: bool, ep: u8, addr: u8, pid: u8) -> u32 {
    // The length field holds the packet size minus one (0x7ff = zero length).
    let size = if len == 0 { 0x7ff } else { (len - 1) & 0x7ff };
    ((size as u32) << 21)
        | (if toggle { TOK_TOGGLE } else { 0 })
        | (((ep as u32) & 0xf) << 15)
        | (((addr as u32) & 0x7f) << 8)
        | (pid as u32)
}

/// Bytes actually transferred by a completed TD.
fn actlen(status: u32) -> usize {
    let v = status & TD_ACTLEN;
    if v == TD_ACTLEN { 0 } else { v as usize + 1 }
}

fn delay_ms(ms: u64) {
    let end = crate::time::now() + ms * 1_000_000;
    while crate::time::now() < end { core::hint::spin_loop(); }
}

/// Parses the HID interfaces (and their interrupt IN endpoints) of a
/// configuration descriptor.
fn parse_hid_interfaces(config: &[u8]) -> Vec<HidInterface> {
    let mut out = Vec::new();
    let mut cur: Option<HidInterface> = None;
    let mut i = 0usize;
    while i + 1 < config.len() {
        let len = config[i] as usize;
        if len < 2 || i + len > config.len() { break; }
        match config[i + 1] {
            // Interface descriptor
            0x04 => {
                if let Some(iface) = cur.take() { out.push(iface); }
                if len >= 9 && config[i + 5] == 0x03 {
                    cur = Some(HidInterface {
                        number: config[i + 2],
                        subclass: config[i + 6],
                        protocol: config[i + 7],
                        ep: 0,
                        max_pkt: 0,
                        rdesc_len: 0,
                    });
                }
            }
            // HID descriptor: report descriptor length
            0x21 => {
                if let Some(iface) = cur.as_mut() {
                    if len >= 9 && config[i + 6] == 0x22 {
                        iface.rdesc_len = u16::from_le_bytes([config[i + 7], config[i + 8]]);
                    }
                }
            }
            // Endpoint descriptor
            0x05 => {
                if let Some(iface) = cur.as_mut() {
                    if len >= 7 && config[i + 2] & 0x80 != 0 && config[i + 3] & 3 == 3 {
                        iface.ep = config[i + 2] & 0x0f;
                        iface.max_pkt = u16::from_le_bytes([config[i + 4], config[i + 5]]);
                    }
                }
            }
            _ => {}
        }
        i += len;
    }
    if let Some(iface) = cur.take() { out.push(iface); }
    out
}

/// Re-arms an interrupt pipe transfer descriptor.
fn rearm(p: &mut IntrPipe) {
    let ls = if p.low_speed { TD_LS } else { 0 };
    td_write(
        p.td,
        PTR_TERM,
        TD_C_ERR | TD_ACTIVE | ls,
        token(p.max_pkt, p.toggle, p.ep, p.addr, PID_IN),
        p.buf_pa,
    );
    // The controller moved the queue head element to TERM when the transfer
    // completed; point it back at the descriptor.
    qh_set_element(p.qh, p.td);
}

impl Uhci {
    /// Sets up the HID interfaces of an enumerated device.
    fn attach_hid(&self, dev: &Device) {
        for iface in parse_hid_interfaces(&dev.config) {
            if iface.ep == 0 { continue; }
            match iface.protocol {
                // Boot keyboard (protocol 1) and boot mouse (protocol 2).
                1 => self.attach_keyboard(dev, &iface),
                2 => self.attach_mouse(dev, &iface),
                // Other protocols use a report descriptor the HID layer does
                // not parse; do not register them as the wrong device.
                other => crate::println!(
                    "usb-uhci: dev {}: HID protocol {} not supported", dev.addr, other
                ),
            }
        }
    }

    /// Boot keyboard: SET_PROTOCOL(0) + SET_IDLE(0) and a polled interrupt IN.
    fn attach_keyboard(&self, dev: &Device, iface: &HidInterface) {
        // Boot protocol (uniform 8 byte reports).
        let setup_proto = [0x21, 0x0b, 0x00, 0x00, iface.number, 0x00, 0x00, 0x00];
        if self.control_xfer(dev.addr, dev.low_speed, dev.mps, &setup_proto, false, &mut []).is_none() {
            crate::println!("usb-uhci: dev {}: SET_PROTOCOL failed", dev.addr);
            return;
        }
        // Report only on state change.
        let setup_idle = [0x21, 0x0a, 0x00, 0x00, iface.number, 0x00, 0x00, 0x00];
        let _ = self.control_xfer(dev.addr, dev.low_speed, dev.mps, &setup_idle, false, &mut []);

        let key = hid::hid_key(self.transport, dev.addr, iface.ep);
        let name = format!("UHCI HID Keyboard");
        let phys = format!("usb-uhci-{}/input{}", dev.addr, iface.number);
        if hid::keyboard_device(key, name, phys, dev.vendor, dev.product).is_none() { return; }
        if self.schedule_interrupt(dev, iface, key).is_none() {
            crate::println!("usb-uhci: dev {}: cannot schedule interrupt endpoint", dev.addr);
            return;
        }
        crate::println!(
            "usb-uhci: hid keyboard dev={} ep={} maxpkt={} ls={}",
            dev.addr, iface.ep, iface.max_pkt, dev.low_speed as u8
        );
    }

    /// Mouse: report descriptor (or boot fallback) + polled interrupt IN.
    fn attach_mouse(&self, dev: &Device, iface: &HidInterface) {
        // The real report descriptor gives the button/axis layout; without it
        // only the boot layout (buttons, dx, dy) is known.
        let mut parsed: Option<MouseLayout> = None;
        if iface.rdesc_len > 0 {
            let req_len = (iface.rdesc_len as usize).min(256);
            let mut rdesc = alloc::vec![0u8; req_len];
            let setup = [
                0x81, 0x06, 0x00, 0x22, iface.number, 0x00,
                req_len as u8, (req_len >> 8) as u8,
            ];
            if let Some(got) = self.control_xfer(dev.addr, dev.low_speed, dev.mps, &setup, true, &mut rdesc)
            {
                parsed = parse_mouse_report_desc(&rdesc[..got]);
            }
        }
        let layout = match parsed {
            Some(l) => {
                // Report protocol: the reports follow the report descriptor.
                if iface.subclass == 1 {
                    let setup_proto = [0x21, 0x0b, 0x01, 0x00, iface.number, 0x00, 0x00, 0x00];
                    let _ = self.control_xfer(dev.addr, dev.low_speed, dev.mps, &setup_proto, false, &mut []);
                }
                l
            }
            None => {
                if iface.protocol != 2 { return; }
                // Boot protocol: uniform 3/4 byte reports.
                if iface.subclass == 1 {
                    let setup_proto = [0x21, 0x0b, 0x00, 0x00, iface.number, 0x00, 0x00, 0x00];
                    let _ = self.control_xfer(dev.addr, dev.low_speed, dev.mps, &setup_proto, false, &mut []);
                }
                MouseLayout::boot()
            }
        };
        // Report only on state change.
        let setup_idle = [0x21, 0x0a, 0x00, 0x00, iface.number, 0x00, 0x00, 0x00];
        let _ = self.control_xfer(dev.addr, dev.low_speed, dev.mps, &setup_idle, false, &mut []);

        let key = hid::hid_key(self.transport, dev.addr, iface.ep);
        let name = format!("UHCI HID Mouse");
        let phys = format!("usb-uhci-{}/input{}", dev.addr, iface.number);
        if hid::mouse_device(key, name, phys, dev.vendor, dev.product, layout).is_none() { return; }
        if self.schedule_interrupt(dev, iface, key).is_none() {
            crate::println!("usb-uhci: dev {}: cannot schedule interrupt endpoint", dev.addr);
            return;
        }
        crate::println!(
            "usb-uhci: hid mouse dev={} ep={} maxpkt={} ls={}",
            dev.addr, iface.ep, iface.max_pkt, dev.low_speed as u8
        );
    }

    /// Schedules the interrupt IN endpoint of a device in the frame schedule.
    fn schedule_interrupt(&self, dev: &Device, iface: &HidInterface, key: u32) -> Option<()> {
        let mut qhs = self.qh_pool.lock();
        let mut pool = self.int_pool.lock();
        let (qh, _) = qhs.alloc(8, 16)?;
        let (td, _) = pool.alloc(16, 16)?;
        let max_pkt = (iface.max_pkt as usize).clamp(1, 64);
        let (buf_pa, buf_va) = pool.alloc(max_pkt, 8)?;

        let ls = if dev.low_speed { TD_LS } else { 0 };
        td_write(
            td,
            PTR_TERM,
            TD_C_ERR | TD_ACTIVE | ls,
            token(max_pkt, false, iface.ep, dev.addr, PID_IN),
            buf_pa,
        );
        qh_set_element(qh, td);
        // Insert the pipe into the schedule chain right after the root QH.
        let next = qh_link(self.root_qh);
        qh_set_link(qh, next);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        qh_set_link(self.root_qh, qh | PTR_QH);

        self.pipes.lock().push(IntrPipe {
            key,
            qh,
            td,
            buf_pa,
            buf_va,
            max_pkt,
            addr: dev.addr,
            ep: iface.ep,
            low_speed: dev.low_speed,
            toggle: false,
        });
        Some(())
    }

    /// Collects the reports of the scheduled interrupt endpoints.
    fn poll_pipes(&self) {
        let mut pipes = self.pipes.lock();
        for p in pipes.iter_mut() {
            let st = td_status(p.td);
            if st & TD_ACTIVE != 0 {
                // Still in flight (or NAK): keep the queue head on the TD.
                if qh_element(p.qh) != p.td {
                    qh_set_element(p.qh, p.td);
                }
                continue;
            }
            if st & TD_ERROR != 0 {
                // Stall or timeout: drop the data and try again.
                rearm(p);
                continue;
            }
            let len = actlen(st);
            if len > 0 {
                let data = unsafe {
                    core::slice::from_raw_parts(p.buf_va as *const u8, len.min(p.max_pkt))
                };
                hid::feed_report(p.key, data);
            }
            // The toggle only advances on a successful transfer.
            p.toggle = !p.toggle;
            rearm(p);
        }
    }

    /// Runs a control transfer on endpoint 0.
    ///
    /// `mps` is the endpoint 0 max packet size (8 for low-speed devices).
    /// Returns the number of bytes moved in the data stage.
    pub fn control_xfer(
        &self,
        addr: u8,
        low_speed: bool,
        mps: u8,
        setup: &[u8; 8],
        data_in: bool,
        data: &mut [u8],
    ) -> Option<usize> {
        self.control_xfer_ex(addr, low_speed, mps, setup, data_in, data, false)
    }

    /// Control transfer; `quiet` suppresses the failure log. It is used for
    /// the SET_ADDRESS status stage, which QEMU rejects because it applies the
    /// new address already at SETUP time.
    fn control_xfer_ex(
        &self,
        addr: u8,
        low_speed: bool,
        mps: u8,
        setup: &[u8; 8],
        data_in: bool,
        data: &mut [u8],
        quiet: bool,
    ) -> Option<usize> {
        let mut pool = self.ctrl_pool.lock();
        pool.reset();

        let mps = (mps as usize).clamp(1, 64);
        let ls = if low_speed { TD_LS } else { 0 };

        // Buffers.
        let (setup_buf_pa, setup_buf_va) = pool.alloc(8, 8)?;
        unsafe { core::ptr::copy_nonoverlapping(setup.as_ptr(), setup_buf_va as *mut u8, 8) };
        let (data_buf_pa, data_buf_va) = if data.is_empty() {
            (0, 0)
        } else {
            pool.alloc(data.len(), 8)?
        };
        if !data.is_empty() && !data_in {
            unsafe {
                core::ptr::copy_nonoverlapping(data.as_ptr(), data_buf_va as *mut u8, data.len())
            };
        }

        // Transfer descriptors: setup, one per data packet, status.
        let n_data = if data.is_empty() { 0 } else { (data.len() + mps - 1) / mps };
        if n_data > MAX_CTRL_DATA_TDS { return None; }
        let (setup_td, _) = pool.alloc(16, 16)?;
        let mut data_td = [0u32; MAX_CTRL_DATA_TDS];
        for slot in data_td.iter_mut().take(n_data) {
            let (pa, _) = pool.alloc(16, 16)?;
            *slot = pa;
        }
        let (status_td, _) = pool.alloc(16, 16)?;

        // SETUP stage: DATA0, 8 bytes, to endpoint 0.
        td_write(
            setup_td,
            0,
            TD_C_ERR | TD_ACTIVE | ls,
            token(8, false, 0, addr, PID_SETUP),
            setup_buf_pa,
        );

        // DATA stage: packets of at most `mps` bytes; the toggle starts at
        // DATA1 and alternates per packet.
        let mut toggle = true;
        let mut off = 0usize;
        for i in 0..n_data {
            let chunk = core::cmp::min(mps, data.len() - off);
            let next = if i + 1 < n_data { data_td[i + 1] } else { status_td };
            td_write(
                data_td[i],
                next | PTR_DEPTH,
                TD_C_ERR | TD_ACTIVE | ls,
                token(chunk, toggle, 0, addr, if data_in { PID_IN } else { PID_OUT }),
                data_buf_pa + off as u32,
            );
            toggle = !toggle;
            off += chunk;
        }

        // STATUS stage: zero length, DATA1, opposite direction.
        let status_pid = if data_in && n_data > 0 { PID_OUT } else { PID_IN };
        td_write(
            status_td,
            PTR_TERM,
            TD_C_ERR | TD_ACTIVE | ls,
            token(0, true, 0, addr, status_pid),
            0,
        );

        // Link the chain and publish it.
        td_link(setup_td, (if n_data > 0 { data_td[0] } else { status_td }) | PTR_DEPTH);
        qh_set_element(self.ctrl_qh, setup_td);

        // Wait for the status stage to complete.
        let deadline = crate::time::now() + CTRL_TIMEOUT_NS;
        let mut failure = 0u32;
        let result: Option<u32> = loop {
            if let Some(err) = td_error(setup_td) {
                failure = err;
                break None;
            }
            let mut data_error = 0u32;
            for i in 0..n_data {
                if let Some(err) = td_error(data_td[i]) {
                    data_error = err;
                    break;
                }
            }
            if data_error != 0 {
                failure = data_error;
                break None;
            }
            let st = td_status(status_td);
            if st & TD_ACTIVE == 0 {
                break Some(st);
            }
            if crate::time::now() >= deadline {
                failure = 0xffff_ffff;
                break None;
            }
            core::hint::spin_loop();
        };

        // The control QH is idle again.
        qh_set_element(self.ctrl_qh, PTR_TERM);

        let status = match result {
            Some(st) => st,
            None => {
                if !quiet {
                    crate::println!(
                        "usb-uhci: xfer addr={} failed status={:#x}",
                        addr, failure
                    );
                }
                return None;
            }
        };
        if status & TD_ERROR != 0 { return None; }

        // How many bytes did the data stage move?
        let mut moved = 0usize;
        off = 0;
        for i in 0..n_data {
            let chunk = core::cmp::min(mps, data.len() - off);
            let st = td_status(data_td[i]);
            let len = actlen(st);
            moved += len;
            off += chunk;
            if len < chunk {
                break; // short packet
            }
        }
        if data_in && moved > 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data_buf_va as *const u8,
                    data.as_mut_ptr(),
                    moved.min(data.len()),
                )
            };
        }
        Some(moved)
    }

    /// Resets the device on `port` and enumerates it.
    fn enumerate_port(&self, port: usize) -> Option<Device> {
        let portsc = self.io + USBPORTSC1 + (port as u16) * 2;
        let status = unsafe { inw(portsc) };
        if status & PORTSC_CCS == 0 { return None; }

        // Port reset: PR=1, wait, PR=0, wait, then enable the port.
        unsafe { outw(portsc, PORTSC_PR) };
        delay_ms(50);
        unsafe { outw(portsc, 0) };
        delay_ms(10);
        let status = unsafe { inw(portsc) };
        if status & PORTSC_CCS == 0 {
            crate::println!("usb-uhci: port {} disconnected during reset", port);
            return None;
        }
        let low_speed = status & PORTSC_LSDA != 0;
        unsafe { outw(portsc, PORTSC_PE) };

        let mps: u8 = if low_speed { 8 } else { 64 };

        // Device descriptor (read at address 0).
        let mut desc = [0u8; 18];
        let setup = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x18, 0x00];
        if self.control_xfer(0, low_speed, mps, &setup, true, &mut desc).is_none() {
            crate::println!("usb-uhci: port {}: device descriptor read failed", port);
            return None;
        }
        if desc[1] != 0x01 {
            crate::println!("usb-uhci: port {}: not a device descriptor", port);
            return None;
        }
        let vendor = u16::from_le_bytes([desc[8], desc[9]]);
        let product = u16::from_le_bytes([desc[10], desc[11]]);

        // SET_ADDRESS: the status stage goes to the old address (address 0),
        // which QEMU rejects because it applies the new address at SETUP time.
        let addr = self.next_addr.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if addr == 0 || addr > 127 {
            crate::println!("usb-uhci: no free USB address for port {}", port);
            return None;
        }
        let setup = [0x00, 0x05, addr, 0x00, 0x00, 0x00, 0x00, 0x00];
        let _ = self.control_xfer_ex(0, low_speed, mps, &setup, false, &mut [], true);
        // The host must wait at least 10 ms before talking to the new address.
        delay_ms(12);

        // Configuration descriptor: total length first, then the whole thing.
        let mut head = [0u8; 9];
        let setup = [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 0x09, 0x00];
        if self.control_xfer(addr, low_speed, mps, &setup, true, &mut head).is_none() {
            crate::println!("usb-uhci: dev {}: config descriptor read failed", addr);
            return None;
        }
        let total = u16::from_le_bytes([head[2], head[3]]) as usize;
        if total < 9 || total > 512 {
            crate::println!("usb-uhci: dev {}: bad config length {}", addr, total);
            return None;
        }
        let mut config = alloc::vec![0u8; total];
        let setup = [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, total as u8, (total >> 8) as u8];
        if self.control_xfer(addr, low_speed, mps, &setup, true, &mut config).is_none() {
            crate::println!("usb-uhci: dev {}: config descriptor read failed", addr);
            return None;
        }

        // SET_CONFIGURATION(1).
        let setup = [0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00];
        if self.control_xfer(addr, low_speed, mps, &setup, false, &mut []).is_none() {
            crate::println!("usb-uhci: dev {}: SET_CONFIGURATION failed", addr);
            return None;
        }
        // Configuration recovery time before the first interrupt transfer.
        delay_ms(10);

        crate::println!(
            "usb-uhci: dev {} vid={:04x} pid={:04x} cfg=1 ls={}",
            addr, vendor, product, low_speed as u8
        );
        let dev = Device { addr, low_speed, mps, vendor, product, config };
        self.attach_hid(&dev);
        Some(dev)
    }
}

/// Returns the error bits of a finished TD, if any.
fn td_error(pa: u32) -> Option<u32> {
    let st = td_status(pa);
    if st & TD_ACTIVE != 0 { return None; }
    if st & TD_ERROR != 0 { return Some(st); }
    None
}

/// Sets the link pointer of a TD.
fn td_link(pa: u32, link: u32) {
    let td = p2v(pa as u64) as *mut Td;
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).link), link) }
}

/// PCI class code of the USB host controllers: class 0x0c, subclass 0x03.
const USB_HC_CLASS: u32 = 0x0c0300;
/// Programming interface of the EHCI controller (the ICH9/ICH10 report 0x0c0320).
const EHCI_PROGIF: u32 = 0x20;

/// True for a UHCI 1.0/1.1 controller (class 0x0c0300).
fn is_uhci(dev: &Dev) -> bool {
    // dev.class is the standard 24-bit PCI class code:
    // (class << 16) | (subclass << 8) | programming interface.
    dev.class & 0xffff00 == USB_HC_CLASS && dev.class & 0xff != EHCI_PROGIF
}

/// True for an EHCI 2.0 controller (class 0x0c0320).
fn is_ehci(dev: &Dev) -> bool {
    dev.class & 0xffff00 == USB_HC_CLASS && dev.class & 0xff == EHCI_PROGIF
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

/// Stops an EHCI 2.0 controller so its UHCI companion owns the ports.
///
/// The EHCI operational registers start at BAR0 + CAPLENGTH: USBCMD at
/// op + 0x00, USBSTS at op + 0x04 and PORTSC1 at op + 0x44 (bit 13 marks a
/// port owned by the UHCI companion).
fn stop_ehci(dev: &Dev) {
    let Some(bar) = dev.bars.iter().position(|b| b.mmio && b.addr != 0 && b.size != 0) else {
        crate::println!("usb-ehci: ctl {}: no MMIO window", dev.name());
        return;
    };
    let len = dev.bars[bar].size.clamp(0x1000, 0x20000);
    let cap = dev.map_bar(bar, 0, len);
    let cap_len = unsafe { core::ptr::read_volatile(cap as *const u8) } as u64;
    let op = cap + cap_len;
    // USBCMD = 0 clears RUN/STOP and the schedule enables.
    unsafe { core::ptr::write_volatile(op as *mut u32, 0) };
    // Wait for "host controller halted" (USBSTS bit 12).
    let deadline = crate::time::now() + 100_000_000;
    loop {
        let sts = unsafe { core::ptr::read_volatile((op + 0x04) as *const u32) };
        if sts & (1 << 12) != 0 { break }
        if crate::time::now() >= deadline { break }
        core::hint::spin_loop();
    }
    // Which ports the UHCI companion owns (PORTSC bit 13)?
    let n_ports = (unsafe { core::ptr::read_volatile((cap + 0x04) as *const u32) } & 0xf) as usize;
    let mut companion = 0u32;
    for i in 0..n_ports.min(4) {
        let ps = unsafe { core::ptr::read_volatile((op + 0x44 + 4 * i as u64) as *const u32) };
        if ps & 0x2000 != 0 { companion |= 1 << i; }
    }
    crate::println!(
        "usb-ehci: ctl {} stopped (UHCI companion ports={:#x})",
        dev.name(), companion
    );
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

/// Resets and starts one controller.
fn init_controller(dev: &Dev, io: u16, transport: u32) -> Option<Uhci> {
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
    let fl_pfn = frame::alloc_pages_in_range(0, 0, DMA_MAX_PFN)?;
    let fl_pa = (fl_pfn as u64) << 12;
    let fl_va = p2v(fl_pa);

    // Queue heads: the root QH (every frame points to it) and the control QH.
    let mut qh_pool = Pool::new()?;
    let (root_qh, _) = qh_pool.alloc(8, 16)?;
    let (ctrl_qh, _) = qh_pool.alloc(8, 16)?;
    let ctrl_pool = Pool::new()?;
    let int_pool = Pool::new()?;
    qh_set_link(root_qh, ctrl_qh | PTR_QH);
    qh_set_element(root_qh, PTR_TERM);
    qh_set_link(ctrl_qh, PTR_TERM);
    qh_set_element(ctrl_qh, PTR_TERM);

    for i in 0..FRAMES {
        unsafe { core::ptr::write_volatile((fl_va as *mut u32).add(i), root_qh | PTR_QH) };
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
    delay_ms(20);
    Some(Uhci {
        io,
        fl_pa,
        ports,
        root_qh,
        ctrl_qh,
        ctrl_pool: SpinLock::new(ctrl_pool),
        qh_pool: SpinLock::new(qh_pool),
        int_pool: SpinLock::new(int_pool),
        pipes: SpinLock::new(Vec::new()),
        transport,
        next_addr: core::sync::atomic::AtomicU8::new(1),
        devices: SpinLock::new(Vec::new()),
    })
}

/// Scans the scheduled interrupt endpoints of every controller.
fn poll_loop() {
    loop {
        let deadline = crate::time::now() + POLL_NS;
        {
            let ctrls = CONTROLLERS.lock();
            for ctrl in ctrls.iter() {
                ctrl.poll_pipes();
            }
        }
        let _ = crate::task::wait::wait_until(&[], Some(deadline), || -> Option<()> { None });
    }
}

/// Detects, initializes and starts every UHCI controller on the bus.
pub fn init() {
    // The EHCI must not keep the ports: the UHCI companion drives them.
    for dev in crate::pci::devices() {
        if is_ehci(dev) { stop_ehci(dev); }
    }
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
        // Each controller gets its own HID transport id: the device address
        // and endpoint are only unique inside one controller.
        let transport = hid::HID_TRANSPORT_UHCI + CONTROLLERS.lock().len() as u32;
        match init_controller(dev, io, transport) {
            Some(ctrl) => {
                crate::println!("usb-uhci: ctl {} io={:#x} ports={}", dev.name(), io, ctrl.ports);
                let ctrl = Arc::new(ctrl);
                for port in 0..ctrl.ports {
                    if let Some(dev) = ctrl.enumerate_port(port) {
                        ctrl.devices.lock().push(dev);
                    }
                }
                CONTROLLERS.lock().push(ctrl);
            }
            None => crate::println!("usb-uhci: ctl {}: init failed", dev.name()),
        }
    }
    if !CONTROLLERS.lock().is_empty() {
        crate::task::kthread::spawn("uhci-poll", poll_loop);
    }
}
