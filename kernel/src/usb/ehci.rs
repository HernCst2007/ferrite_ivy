//! EHCI 2.0 USB host controller driver (polling, no IRQ).
//!
//! The H61 (Cougar Point) board exposes no UHCI at all: both USB 2.0 host
//! controllers are EHCI, and the full/low-speed devices sit behind the
//! integrated Rate Matching Hub. They are reached through that hub's
//! transaction translator (split transactions in the queue head) and their
//! HID reports are polled with GET_REPORT, since the kernel has no interrupt
//! routing for USB.

use alloc::format;
use alloc::sync::Arc;
use alloc::vec::Vec;
use super::hid;
use super::hid_parse::{
    parse_hid_interfaces, parse_keyboard_report_desc, parse_mouse_report_desc, HidInterface,
    KeyboardLayout, MouseLayout,
};
use super::Pool;
use crate::mm::p2v;
use crate::pci::Dev;
use crate::sync::SpinLock;

/// PCI class code of the USB host controllers: class 0x0c, subclass 0x03.
const USB_HC_CLASS: u32 = 0x0c0300;
/// Programming interface of the EHCI controller (the ICH9/ICH10 report 0x0c0320).
pub(crate) const EHCI_PROGIF: u32 = 0x20;

// Operational registers, relative to BAR0 + CAPLENGTH.
const USBCMD: u64 = 0x00;
const USBSTS: u64 = 0x04;
const USBINTR: u64 = 0x08;
const CTRLDSSEGMENT: u64 = 0x10;
const PERIODICLISTBASE: u64 = 0x14;
const ASYNCLISTADDR: u64 = 0x18;
const CONFIGFLAG: u64 = 0x40;
const PORTSC1: u64 = 0x44;

// USBCMD bits.
const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const CMD_ASE: u32 = 1 << 5;
/// Interrupt on async advance doorbell: the controller acknowledges it once it
/// has walked past the current queue heads.
const CMD_IAAD: u32 = 1 << 6;
// USBSTS bits.
const STS_IAA: u32 = 1 << 5;
const STS_HALT: u32 = 1 << 12;
/// Configured flag: the controller owns the ports instead of the companions.
const FLAG_CF: u32 = 1;

// PORTSC bits.
const PORT_CONNECT: u32 = 1 << 0;
const PORT_CSC: u32 = 1 << 1;
const PORT_PE: u32 = 1 << 2;
const PORT_PEC: u32 = 1 << 3;
const PORT_OCC: u32 = 1 << 5;
const PORT_RESET: u32 = 1 << 8;
const PORT_POWER: u32 = 1 << 12;
const PORT_OWNER: u32 = 1 << 13;
/// Write-1-to-clear change bits: never write them back as 0.
const PORT_RWC: u32 = PORT_CSC | PORT_PEC | PORT_OCC;

// qTD token: status in the low byte, then PID, C_ERR, length and toggle.
const QTD_ACTIVE: u32 = 1 << 7;
const QTD_HALT: u32 = 1 << 6;
const QTD_DBE: u32 = 1 << 5;
const QTD_BABBLE: u32 = 1 << 4;
const QTD_XACT: u32 = 1 << 3;
const QTD_ERROR: u32 = QTD_HALT | QTD_DBE | QTD_BABBLE | QTD_XACT;
const QTD_CERR: u32 = 3 << 10;
const QTD_TOGGLE: u32 = 1 << 31;
/// End of list marker for qTD/QH pointers.
const LIST_END: u32 = 1;
/// Queue head link type tag (bits 2:1).
const QH_TYPE: u32 = 1 << 1;

// PID codes placed in the qTD token (EHCI Table 3-16).
const PID_OUT: u32 = 0;
const PID_IN: u32 = 1;
const PID_SETUP: u32 = 2;

// Queue head info1 fields (EHCI 3.6.2).
const QH_CONTROL_EP: u32 = 1 << 27;
const QH_HEAD: u32 = 1 << 15;
const QH_TOGGLE_CTL: u32 = 1 << 14;
const QH_HIGH_SPEED: u32 = 2 << 12;
const QH_LOW_SPEED: u32 = 1 << 12;
/// Transaction translator multiplier (info2 bits 31:30).
const QH_MULT_1: u32 = 1 << 30;
/// NAK counter reload used for high-speed queues.
const QH_RL_HS: u32 = 4 << 28;

/// USB speed of an enumerated device: 0 full, 1 low, 2 high.
type Speed = u8;
const SPEED_FULL: Speed = 0;
const SPEED_LOW: Speed = 1;
const SPEED_HIGH: Speed = 2;

/// Control transfer timeout.
const CTRL_TIMEOUT_NS: u64 = 2_000_000_000;

/// Why a control transfer ended without data.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CtrlErr {
    /// The device kept the transfer pending (NAK) past the timeout.
    Timeout,
    /// The controller reported an error (stall, babble, transaction error) or
    /// the transfer pool ran out of room.
    Failed,
}
/// Configuration descriptor ceiling, as in the UHCI driver.
const MAX_CONFIG: usize = 512;
/// Largest HID report read with GET_REPORT.
const MAX_REPORT: usize = 64;
/// Largest HID report descriptor.
const MAX_RDESC: usize = 256;
/// Hub port reset timeout.
const HUB_RESET_TIMEOUT_NS: u64 = 2_000_000_000;
const MAX_HUB_DEPTH: u8 = 4;
/// HID poll interval.
const POLL_NS: u64 = 10_000_000;
/// Per-device GET_REPORT budget: an idle device holds the request with NAKs,
/// so the whole poll interval must not be spent on one pipe.
const POLL_TIMEOUT_NS: u64 = 3_000_000;
/// Consecutive GET_REPORT failures before a HID pipe is given up.
const HID_FAILS: u32 = 20;

/// An EHCI transfer descriptor. The first eight dwords are EHCI 3.5; when
/// HCCPARAMS advertises 64-bit addressing (this PCH does) the controller reads
/// and writes the five high buffer-pointer dwords of Appendix B as well, so a
/// 32-byte descriptor would make it take the following structure for address
/// bits 63:32.
#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct Qtd {
    next: u32,
    alt_next: u32,
    token: u32,
    buf: [u32; 5],
    buf_hi: [u32; 5],
}

/// An EHCI queue head; the tail is the qTD overlay the controller writes back
/// while the queue is active, with the Appendix B high buffer pointers.
#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct Qh {
    next: u32,
    info1: u32,
    info2: u32,
    current: u32,
    qtd_next: u32,
    alt_next: u32,
    token: u32,
    buf: [u32; 5],
    buf_hi: [u32; 5],
}

/// A USB device as seen by the controller.
#[derive(Clone, Copy)]
struct Device {
    addr: u8,
    /// Endpoint 0 max packet size.
    mps: u8,
    speed: Speed,
    /// (hub address, hub port) of the transaction translator, when behind one.
    tt: Option<(u8, u8)>,
}

/// A HID interface whose reports are polled with GET_REPORT.
struct HidPipe {
    key: u32,
    dev: Device,
    iface: u8,
    kind: Kind,
    fails: u32,
    /// Last raw report logged by `usbdbg` (diagnostics).
    last: [u8; 16],
    /// Length of `last` (diagnostics).
    last_len: u8,
}

enum Kind {
    /// Keyboard pipe: the report layout when the device describes its reports,
    /// None when it only speaks the boot protocol.
    Keyboard(Option<KeyboardLayout>),
    Mouse(MouseLayout),
}

/// An EHCI controller.
pub struct Ehci {
    /// Virtual address of the operational registers.
    op: u64,
    /// Root hub port count.
    ports: usize,
    /// Shared control queue head (physical address).
    ctrl_qh: u32,
    /// Control transfer descriptors and data buffers.
    pool: SpinLock<Pool>,
    /// HID transport discriminator of this controller (unique per controller).
    transport: u32,
    /// Next USB address to hand out.
    next_addr: core::sync::atomic::AtomicU8,
    /// Polled HID interfaces.
    hid: SpinLock<Vec<HidPipe>>,
    /// `usbdbg`: log descriptors and raw report changes.
    dbg: bool,
}

static CONTROLLERS: SpinLock<Vec<Arc<Ehci>>> = SpinLock::new(Vec::new());

// ===== Queue head / transfer descriptor accessors =====

/// `alt` is where the controller continues when a data stage ends early: a
/// short packet retires the qTD and follows this link, and with an end marker
/// it would halt the whole queue instead.
fn qtd_write(pa: u32, next: u32, alt: u32, token: u32, buf: u32) {
    let td = p2v(pa as u64) as *mut Qtd;
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).next), next);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).alt_next), alt);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).buf), [buf, 0, 0, 0, 0]);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).buf_hi), [0; 5]);
        // The active bit goes last: the controller may fetch the descriptor
        // as soon as the chain is linked.
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*td).token), token);
    }
}

fn qtd_token(pa: u32) -> u32 {
    let td = p2v(pa as u64) as *const Qtd;
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*td).token)) }
}

/// Writes the endpoint half of a queue head and activates its first qTD.
fn qh_activate(qh: u32, info1: u32, info2: u32, first: u32) {
    let hw = p2v(qh as u64) as *mut Qh;
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).token), 0);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).alt_next), LIST_END);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).info1), info1);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).info2), info2);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).qtd_next), first);
    }
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}

fn qh_init(qh: u32, next: u32, info1: u32) {
    let hw = p2v(qh as u64) as *mut Qh;
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).next), next | QH_TYPE);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).info1), info1);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).info2), 0);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).qtd_next), LIST_END);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).alt_next), LIST_END);
        // A halted queue head blocks the async schedule, and the head of the
        // reclamation list is never meant to be halted.
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).token), 0);
    }
}

/// Encodes a qTD token: transfer length, PID, DATA toggle and active status.
fn td_token(len: usize, pid: u32, toggle: bool) -> u32 {
    ((len as u32) & 0x7fff) << 16
        | (if toggle { QTD_TOGGLE } else { 0 })
        | QTD_CERR
        | (pid << 8)
        | QTD_ACTIVE
}

fn delay_ms(ms: u64) {
    let end = crate::time::now() + ms * 1_000_000;
    while crate::time::now() < end { core::hint::spin_loop(); }
}

fn is_ehci(dev: &Dev) -> bool {
    dev.class & 0xffff00 == USB_HC_CLASS && dev.class & 0xff == EHCI_PROGIF
}

impl Ehci {
    fn r32(&self, off: u64) -> u32 {
        unsafe { core::ptr::read_volatile((self.op + off) as *const u32) }
    }

    fn w32(&self, off: u64, v: u32) {
        unsafe { core::ptr::write_volatile((self.op + off) as *mut u32, v) }
    }

    /// Info1 (endpoint attributes) of the shared control queue head.
    fn dev_info1(dev: &Device, mps: usize) -> u32 {
        let addr = dev.addr as u32;
        if dev.speed == SPEED_HIGH {
            QH_RL_HS | QH_HIGH_SPEED | QH_TOGGLE_CTL | (64 << 16) | addr
        } else {
            let eps = if dev.speed == SPEED_LOW { QH_LOW_SPEED } else { 0 };
            eps | QH_CONTROL_EP | QH_TOGGLE_CTL | ((mps as u32) << 16) | addr
        }
    }

    /// Info2: split transaction fields for devices behind a transaction
    /// translator, high-speed multiplier otherwise.
    fn dev_info2(dev: &Device) -> u32 {
        if dev.speed == SPEED_HIGH {
            QH_MULT_1
        } else {
            let (hub, port) = dev.tt.unwrap_or((0, 0));
            QH_MULT_1 | ((port as u32) << 23) | ((hub as u32) << 16)
        }
    }

    /// Runs a control transfer on endpoint 0 of `dev`.
    ///
    /// Returns the number of bytes moved in the data stage. The data stage is
    /// one qTD (the controller splits it into max-packet transactions), so a
    /// short packet retires it and the status stage still runs.
    fn control(
        &self,
        dev: &Device,
        setup: &[u8; 8],
        data_in: bool,
        data: &mut [u8],
    ) -> Result<usize, CtrlErr> {
        self.control_timed(dev, setup, data_in, data, CTRL_TIMEOUT_NS)
    }

    /// Same as `control`, giving up after `timeout_ns`.
    fn control_timed(
        &self,
        dev: &Device,
        setup: &[u8; 8],
        data_in: bool,
        data: &mut [u8],
        timeout_ns: u64,
    ) -> Result<usize, CtrlErr> {
        let mut pool = self.pool.lock();
        pool.reset();

        let (setup_pa, setup_va) = pool.alloc(8, 32).ok_or(CtrlErr::Failed)?;
        unsafe { core::ptr::copy_nonoverlapping(setup.as_ptr(), setup_va as *mut u8, 8) };
        let (data_pa, data_va) = if data.is_empty() {
            (0, 0)
        } else {
            pool.alloc(data.len(), 32).ok_or(CtrlErr::Failed)?
        };
        if !data_in && !data.is_empty() {
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), data_va as *mut u8, data.len()) };
        }
        let (setup_td, _) = pool.alloc(core::mem::size_of::<Qtd>(), 32).ok_or(CtrlErr::Failed)?;
        let (status_td, _) = pool.alloc(core::mem::size_of::<Qtd>(), 32).ok_or(CtrlErr::Failed)?;
        let (data_td, _) = if data.is_empty() {
            (status_td, 0)
        } else {
            pool.alloc(core::mem::size_of::<Qtd>(), 32).ok_or(CtrlErr::Failed)?
        };

        // STATUS: zero length, DATA1, opposite direction of the data stage.
        let status_pid = if data_in && !data.is_empty() { PID_OUT } else { PID_IN };
        qtd_write(status_td, LIST_END, LIST_END, td_token(0, status_pid, true), 0);

        // DATA: starts at DATA1; the controller alternates within the qTD.
        if !data.is_empty() {
            let pid = if data_in { PID_IN } else { PID_OUT };
            qtd_write(data_td, status_td, status_td, td_token(data.len(), pid, true), data_pa);
        }

        // SETUP: 8 bytes, DATA0.
        qtd_write(
            setup_td,
            if data.is_empty() { status_td } else { data_td },
            LIST_END,
            td_token(8, PID_SETUP, false),
            setup_pa,
        );
        qh_activate(self.ctrl_qh, Self::dev_info1(dev, dev.mps as usize), Self::dev_info2(dev), setup_td);

        // The queue stays linked; poll the descriptors for completion.
        let deadline = crate::time::now() + timeout_ns;
        let mut failure = 0u32;
        let result = loop {
            let st = qtd_token(status_td);
            if st & QTD_ACTIVE == 0 { break Some(st) }
            if !data.is_empty() {
                let t = qtd_token(data_td);
                if t & QTD_ERROR != 0 { failure = t; break None }
            }
            let t = qtd_token(setup_td);
            if t & QTD_ERROR != 0 { failure = t; break None }
            if crate::time::now() >= deadline {
                self.cancel();
                return Err(CtrlErr::Timeout);
            }
            core::hint::spin_loop();
        };
        let status = match result {
            Some(st) => st,
            None => {
                crate::println!(
                    "usb-ehci: xfer addr={} failed status={:#x} setup={:#010x} data={:#010x} status={:#010x}",
                    dev.addr, failure, qtd_token(setup_td), qtd_token(data_td), qtd_token(status_td)
                );
                if data_in && !data.is_empty() {
                    let mut got = [0u8; 8];
                    let n = data.len().min(8);
                    unsafe {
                        core::ptr::copy_nonoverlapping(data_va as *const u8, got.as_mut_ptr(), n)
                    };
                    crate::println!("usb-ehci: xfer addr={} buffer={:02x?}", dev.addr, &got[..n]);
                }
                return Err(CtrlErr::Failed);
            }
        };
        if status & QTD_ERROR != 0 {
            crate::println!(
                "usb-ehci: xfer addr={} status error {:#x} data={:#010x}",
                dev.addr, status, qtd_token(data_td)
            );
            return Err(CtrlErr::Failed);
        }

        if data.is_empty() {
            return Ok(0);
        }
        let remaining = ((qtd_token(data_td) >> 16) & 0x7fff) as usize;
        let moved = data.len().saturating_sub(remaining);
        if data_in && moved > 0 {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data_va as *const u8,
                    data.as_mut_ptr(),
                    moved.min(data.len()),
                )
            };
        }
        Ok(moved)
    }

    /// Stops a transfer the controller never finished and waits until it has
    /// walked past the queue head, so the descriptors can be reused.
    ///
    /// Without this a device that keeps a GET_REPORT pending would leave the
    /// async list pointing into the transfer pool the next caller rewrites.
    fn cancel(&self) {
        let hw = p2v(self.ctrl_qh as u64) as *mut Qh;
        unsafe {
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).qtd_next), LIST_END);
            core::ptr::write_volatile(core::ptr::addr_of_mut!((*hw).token), QTD_HALT);
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.w32(USBCMD, CMD_RUN | CMD_ASE | CMD_IAAD);
        let deadline = crate::time::now() + 100_000_000;
        while self.r32(USBSTS) & STS_IAA == 0 {
            if crate::time::now() >= deadline {
                crate::println!("usb-ehci: async advance doorbell ignored");
                return;
            }
            core::hint::spin_loop();
        }
        self.w32(USBSTS, STS_IAA);
        self.w32(USBCMD, CMD_RUN | CMD_ASE);
    }

    /// Reads descriptors and configures a device sitting at address 0 behind
    /// `tt` (or on the root hub at high speed), then binds it.
    fn probe(&self, speed: Speed, tt: Option<(u8, u8)>, depth: u8) -> bool {
        let mut dev = Device { addr: 0, mps: if speed == SPEED_HIGH { 64 } else { 8 }, speed, tt };

        // Device descriptor: 8 bytes first to learn bMaxPacketSize0.
        let get_desc8 = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x08, 0x00];
        let mut hdr = [0u8; 8];
        let Ok(n) = self.control(&dev, &get_desc8, true, &mut hdr) else {
            return false;
        };
        if n < 8 || hdr[1] != 0x01 {
            crate::println!("usb-ehci: no device descriptor (len={} type={:#x})", n, hdr.get(1).copied().unwrap_or(0));
            return false;
        }
        dev.mps = match hdr[7] {
            8 | 16 | 32 | 64 => hdr[7],
            _ => 8,
        };
        if speed == SPEED_LOW { dev.mps = 8 }

        let addr = self.next_addr.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if addr == 0 || addr > 127 {
            crate::println!("usb-ehci: no free USB address");
            return false;
        }
        let set_addr = [0x00, 0x05, addr, 0x00, 0x00, 0x00, 0x00, 0x00];
        if self.control(&dev, &set_addr, false, &mut []).is_err() {
            crate::println!("usb-ehci: SET_ADDRESS failed");
            return false;
        }
        delay_ms(10);
        dev.addr = addr;

        let mut desc = [0u8; 18];
        let get_desc18 = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00];
        if self.control(&dev, &get_desc18, true, &mut desc).is_err() {
            crate::println!("usb-ehci: dev {}: device descriptor read failed", addr);
            return false;
        }

        let mut head = [0u8; 9];
        let get_cfg9 = [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 0x09, 0x00];
        if self.control(&dev, &get_cfg9, true, &mut head).is_err() {
            crate::println!("usb-ehci: dev {}: config descriptor read failed", addr);
            return false;
        }
        let total = u16::from_le_bytes([head[2], head[3]]) as usize;
        if total < 9 || total > MAX_CONFIG {
            crate::println!("usb-ehci: dev {}: bad config length {}", addr, total);
            return false;
        }
        let mut config = alloc::vec![0u8; total];
        let get_cfg = [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, total as u8, (total >> 8) as u8];
        if self.control(&dev, &get_cfg, true, &mut config).is_err() {
            crate::println!("usb-ehci: dev {}: config descriptor read failed", addr);
            return false;
        }
        let cfg_value = config.get(5).copied().unwrap_or(1);
        let set_cfg = [0x00, 0x09, cfg_value, 0x00, 0x00, 0x00, 0x00, 0x00];
        if self.control(&dev, &set_cfg, false, &mut []).is_err() {
            crate::println!("usb-ehci: dev {}: SET_CONFIGURATION failed", addr);
            return false;
        }
        delay_ms(10);

        let vid = u16::from_le_bytes([desc[8], desc[9]]);
        let pid = u16::from_le_bytes([desc[10], desc[11]]);
        let speed_str = match speed {
            SPEED_HIGH => "high",
            SPEED_LOW => "low",
            _ => "full",
        };
        crate::println!(
            "usb-ehci: dev {} {} vid={:04x} pid={:04x} class={:02x} tt={:?}",
            addr, speed_str, vid, pid, desc[4], dev.tt
        );

        // Hub: configure its ports and enumerate what is behind them.
        if desc[4] == 0x09 && depth < MAX_HUB_DEPTH {
            self.probe_hub(&dev, depth + 1);
            return true;
        }
        self.attach_hid(&dev, vid, pid, &config);
        true
    }

    /// Powers and resets the ports of a hub, then probes each child device.
    fn probe_hub(&self, hub: &Device, depth: u8) {
        let mut hd = [0u8; 16];
        let get_hub = [0xA0, 0x06, 0x00, 0x29, 0x00, 0x00, 16, 0x00];
        if self.control(hub, &get_hub, true, &mut hd).is_err() {
            crate::println!("usb-ehci: hub {}: hub descriptor read failed", hub.addr);
            return;
        }
        let ports = hd[2].min(15);
        let pwr_good = (hd[5] as u64 * 2).clamp(20, 500);
        crate::println!("usb-ehci: hub {} ports={} power_good={}ms", hub.addr, ports, pwr_good);
        for port in 1..=ports {
            let power = [0x23, 0x03, 8, 0x00, port, 0x00, 0x00, 0x00]; // SET_FEATURE(PORT_POWER)
            let _ = self.control(hub, &power, false, &mut []);
        }
        delay_ms(pwr_good);

        for port in 1..=ports {
            let get_st = [0xA3, 0x00, 0x00, 0x00, port, 0x00, 0x04, 0x00];
            let mut st = [0u8; 4];
            if self.control(hub, &get_st, true, &mut st).is_err() { continue }
            if u16::from_le_bytes([st[0], st[1]]) & 1 == 0 { continue } // PORT_CONNECTION

            let reset = [0x23, 0x03, 4, 0x00, port, 0x00, 0x00, 0x00]; // SET_FEATURE(PORT_RESET)
            if self.control(hub, &reset, false, &mut []).is_err() { continue }
            delay_ms(50);

            // The hub clears the reset bit when the port reset completes.
            let deadline = crate::time::now() + HUB_RESET_TIMEOUT_NS;
            let mut done = false;
            while crate::time::now() < deadline {
                if self.control(hub, &get_st, true, &mut st).is_err() { break }
                if u16::from_le_bytes([st[0], st[1]]) & (1 << 4) == 0 { done = true; break }
                delay_ms(10);
            }
            let clear_reset = [0x23, 0x01, 20, 0x00, port, 0x00, 0x00, 0x00]; // CLEAR_FEATURE(C_PORT_RESET)
            let _ = self.control(hub, &clear_reset, false, &mut []);
            if !done {
                crate::println!("usb-ehci: hub {} port {}: reset timed out", hub.addr, port);
                continue;
            }
            if self.control(hub, &get_st, true, &mut st).is_err() { continue }
            let status = u16::from_le_bytes([st[0], st[1]]);
            if status & 2 == 0 {
                crate::println!("usb-ehci: hub {} port {}: not enabled ({:#06x})", hub.addr, port, status);
                continue;
            }
            let speed = if status & (1 << 9) != 0 {
                SPEED_LOW
            } else if status & (1 << 10) != 0 {
                SPEED_HIGH
            } else {
                SPEED_FULL
            };
            // The translator is the nearest upstream high-speed hub.
            let tt = if speed == SPEED_HIGH {
                None
            } else if hub.speed == SPEED_HIGH {
                Some((hub.addr, port as u8))
            } else {
                hub.tt
            };
            if speed != SPEED_HIGH && tt.is_none() {
                crate::println!("usb-ehci: hub {} port {}: full/low-speed device without a TT", hub.addr, port);
                continue;
            }
            crate::println!("usb-ehci: hub {} port {}: connected (speed={})", hub.addr, port, speed);
            self.probe(speed, tt, depth);
        }
    }

    /// Creates the input devices and polled pipes of a HID interface.
    fn attach_hid(&self, dev: &Device, vid: u16, pid: u16, config: &[u8]) {
        for iface in parse_hid_interfaces(config) {
            if iface.ep == 0 { continue }
            // Nothing can be said about an interface that declares no boot
            // protocol and has no report descriptor.
            if iface.protocol == 0 && iface.rdesc_len == 0 { continue }
            // SET_IDLE(0): the device reports only when its state changes
            // instead of repeating the last report on every poll.
            self.set_idle(dev, iface.number);
            match iface.protocol {
                // Boot keyboard (protocol 1) and boot mouse (protocol 2).
                1 => {
                    // A device that describes its reports numbers them, and the
                    // report data then starts with the ID byte: read the
                    // descriptor and stay in the report protocol. Only devices
                    // without a usable descriptor fall back to the boot
                    // protocol, whose report has no ID byte.
                    let kbd = self.keyboard_layout(dev, &iface);
                    if kbd.is_none() {
                        self.set_protocol(dev, iface.number, 0);
                    }
                    self.register_keyboard(dev, vid, pid, &iface, kbd);
                }
                2 => {
                    let Some(layout) = self.mouse_layout(dev, &iface) else {
                        crate::println!("usb-ehci: dev {}: HID mouse report descriptor not understood", dev.addr);
                        continue;
                    };
                    self.register_mouse(dev, vid, pid, &iface, layout);
                }
                // Many keyboards and some mice announce no boot protocol at
                // all (bInterfaceProtocol 0): their report descriptor says
                // what they are.
                other => {
                    if let Some(kbd) = self.keyboard_layout(dev, &iface) {
                        self.register_keyboard(dev, vid, pid, &iface, Some(kbd));
                    } else if let Some(layout) = self.mouse_layout(dev, &iface) {
                        self.register_mouse(dev, vid, pid, &iface, layout);
                    } else {
                        crate::println!(
                            "usb-ehci: dev {}: HID interface {} (protocol {}) not understood",
                            dev.addr, iface.number, other
                        );
                    }
                }
            }
        }
    }

    /// Registers a keyboard interface and its polled pipe.
    fn register_keyboard(
        &self,
        dev: &Device,
        vid: u16,
        pid: u16,
        iface: &HidInterface,
        kbd: Option<KeyboardLayout>,
    ) {
        let key = hid::hid_key(self.transport, dev.addr, iface.ep);
        let phys = format!("usb-ehci-{}/input{}", dev.addr, iface.number);
        if hid::keyboard_device(key, "EHCI HID Keyboard".into(), phys, vid, pid).is_none() { return }
        self.hid.lock().push(HidPipe {
            key, dev: *dev, iface: iface.number, kind: Kind::Keyboard(kbd), fails: 0,
            last: [0; 16], last_len: 0,
        });
        crate::println!(
            "usb-ehci: hid keyboard dev={} ep={} maxpkt={} speed={} layout={:?}",
            dev.addr, iface.ep, iface.max_pkt, dev.speed,
            kbd.map(|l| (l.report_id, l.report_len, l.n_keys))
        );
    }

    /// Registers a mouse interface and its polled pipe.
    fn register_mouse(
        &self,
        dev: &Device,
        vid: u16,
        pid: u16,
        iface: &HidInterface,
        layout: MouseLayout,
    ) {
        let key = hid::hid_key(self.transport, dev.addr, iface.ep);
        let phys = format!("usb-ehci-{}/input{}", dev.addr, iface.number);
        if hid::mouse_device(key, "EHCI HID Mouse".into(), phys, vid, pid, layout).is_none() { return }
        self.hid.lock().push(HidPipe {
            key, dev: *dev, iface: iface.number, kind: Kind::Mouse(layout), fails: 0,
            last: [0; 16], last_len: 0,
        });
        crate::println!(
            "usb-ehci: hid mouse dev={} ep={} maxpkt={} speed={} rid={:?}",
            dev.addr, iface.ep, iface.max_pkt, dev.speed, layout.report_id
        );
    }

    /// Logs a raw report descriptor in 32-byte lines when `usbdbg` is set.
    fn log_desc(&self, tag: &str, desc: &[u8]) {
        if !self.dbg { return }
        crate::println!("usb-ehci: {} rdesc {} bytes", tag, desc.len());
        for chunk in desc.chunks(32) {
            crate::println!("usb-ehci:   {:02x?}", chunk);
        }
    }

    /// Parses the report descriptor; falls back to the boot layout.
    fn mouse_layout(&self, dev: &Device, iface: &HidInterface) -> Option<MouseLayout> {
        if iface.rdesc_len > 0 {
            let req = (iface.rdesc_len as usize).min(MAX_RDESC);
            let mut rdesc = alloc::vec![0u8; req];
            let setup = [
                0x81, 0x06, 0x00, 0x22, iface.number, 0x00,
                req as u8, (req >> 8) as u8,
            ];
            if let Ok(got) = self.control(dev, &setup, true, &mut rdesc) {
                self.log_desc("mouse", &rdesc[..got]);
                if let Some(layout) = parse_mouse_report_desc(&rdesc[..got]) {
                    self.set_protocol(dev, iface.number, 1);
                    if let (Some(xf), Some(yf)) = (layout.x, layout.y) {
                        crate::println!(
                            "usb-ehci: mouse layout rid={:?} btns={} x=({},{}b) y=({},{}b) wheel={:?} min_bytes={}",
                            layout.report_id, layout.n_buttons,
                            xf.bit_off, xf.bit_len, yf.bit_off, yf.bit_len,
                            layout.wheel.map(|w| (w.bit_off, w.bit_len)),
                            layout.min_bytes
                        );
                    }
                    return Some(layout);
                }
                if self.dbg {
                    crate::println!("usb-ehci: mouse rdesc did not parse; boot layout");
                }
            }
        }
        if iface.protocol != 2 { return None }
        self.set_protocol(dev, iface.number, 0);
        Some(MouseLayout::boot())
    }

    /// Reads the report descriptor of a keyboard interface and extracts its
    /// input layout (modifier byte, keycodes and report ID).
    fn keyboard_layout(&self, dev: &Device, iface: &HidInterface) -> Option<KeyboardLayout> {
        if iface.rdesc_len == 0 { return None }
        let req = (iface.rdesc_len as usize).min(MAX_RDESC);
        let mut rdesc = alloc::vec![0u8; req];
        let setup = [
            0x81, 0x06, 0x00, 0x22, iface.number, 0x00,
            req as u8, (req >> 8) as u8,
        ];
        let got = self.control(dev, &setup, true, &mut rdesc).ok()?;
        self.log_desc("keyboard", &rdesc[..got]);
        let layout = parse_keyboard_report_desc(&rdesc[..got]);
        if self.dbg {
            match layout {
                Some(l) => crate::println!(
                    "usb-ehci: keyboard layout rid={:?} mod={}b key={}b n={} len={}",
                    l.report_id, l.mod_off, l.key_off, l.n_keys, l.report_len
                ),
                None => crate::println!("usb-ehci: keyboard rdesc did not parse; boot protocol"),
            }
        }
        layout
    }

    fn set_protocol(&self, dev: &Device, iface: u8, protocol: u8) {
        let setup = [0x21, 0x0B, protocol, 0x00, iface, 0x00, 0x00, 0x00];
        let _ = self.control(dev, &setup, false, &mut []);
    }

    /// SET_IDLE(0): infinite idle rate, a report only on a state change.
    fn set_idle(&self, dev: &Device, iface: u8) {
        let setup = [0x21, 0x0A, 0x00, 0x00, iface, 0x00, 0x00, 0x00];
        let _ = self.control(dev, &setup, false, &mut []);
    }

    /// Polls every HID interface with GET_REPORT(INPUT).
    fn poll_hid(&self) {
        let mut pipes = self.hid.lock();
        for pipe in pipes.iter_mut() {
            if pipe.fails >= HID_FAILS { continue }
            let (rid, len) = match &pipe.kind {
                Kind::Mouse(layout) => (layout.report_id, MAX_REPORT),
                Kind::Keyboard(Some(l)) => (l.report_id, l.report_len.min(MAX_REPORT)),
                Kind::Keyboard(None) => (None, 8),
            };
            let mut buf = [0u8; MAX_REPORT];
            let setup = [
                0xA1, 0x01, 0x01, rid.unwrap_or(0), pipe.iface, 0x00,
                len as u8, 0x00,
            ];
            let got = match self.control_timed(&pipe.dev, &setup, true, &mut buf[..len], POLL_TIMEOUT_NS) {
                Ok(n) => n,
                // A device may hold an input report until there is new data,
                // so an idle mouse is not a failing pipe.
                Err(CtrlErr::Timeout) => continue,
                Err(CtrlErr::Failed) => {
                    pipe.fails += 1;
                    if pipe.fails == HID_FAILS {
                        crate::println!(
                            "usb-ehci: hid dev {}: GET_REPORT keeps failing, poll stopped",
                            pipe.dev.addr
                        );
                    }
                    continue;
                }
            };
            pipe.fails = 0;
            // A device can repeat the last report, and a relative report (a
            // mouse delta) must be applied once: identical bytes carry no new
            // input, so they are dropped.
            let raw = &buf[..got.min(16)];
            let repeat = raw.len() == pipe.last_len as usize && raw == &pipe.last[..raw.len()];
            if self.dbg && !repeat {
                crate::println!(
                    "usb-ehci: hid dev={} iface={} got={} raw={:02x?}",
                    pipe.dev.addr, pipe.iface, got, raw
                );
            }
            pipe.last = [0; 16];
            pipe.last[..raw.len()].copy_from_slice(raw);
            pipe.last_len = raw.len() as u8;
            if repeat { continue }
            match &pipe.kind {
                Kind::Keyboard(layout) => {
                    // The report data starts with the report ID when the device
                    // numbers its reports; some devices answer GET_REPORT
                    // without it.
                    let payload: &[u8] = match (layout, rid) {
                        (Some(l), Some(id)) if l.report_id == Some(id) && got > 0 && buf[0] == id => {
                            &buf[1..got]
                        }
                        _ => &buf[..got],
                    };
                    match layout {
                        Some(l) => {
                            // Rebuild the 8-byte boot report the HID layer expects.
                            let mut boot = [0u8; 8];
                            let mo = (l.mod_off / 8) as usize;
                            if mo < payload.len() { boot[0] = payload[mo]; }
                            for i in 0..l.n_keys as usize {
                                let ko = (l.key_off / 8) as usize + i;
                                if 2 + i < 8 && ko < payload.len() { boot[2 + i] = payload[ko]; }
                            }
                            hid::feed_report(pipe.key, &boot);
                        }
                        None => {
                            if got >= 8 { hid::feed_report(pipe.key, &buf[..8]) }
                        }
                    }
                }
                Kind::Mouse(layout) => match layout.report_id {
                    // GET_REPORT answers without the report ID byte.
                    Some(id) if got > 0 && buf[0] != id => {
                        let mut report = [0u8; MAX_REPORT + 1];
                        report[0] = id;
                        report[1..=got].copy_from_slice(&buf[..got]);
                        hid::feed_report(pipe.key, &report[..got + 1]);
                    }
                    _ if got > 0 => hid::feed_report(pipe.key, &buf[..got]),
                    _ => {}
                },
            }
        }
    }

    /// Resets a root hub port and probes what is attached to it.
    fn probe_root_port(&self, index: usize) {
        let reg = PORTSC1 + 4 * index as u64;
        let status = self.r32(reg);
        crate::println!("usb-ehci: port {} portsc={:#010x}", index + 1, status);
        if status & PORT_CONNECT == 0 { return }
        if status & PORT_OWNER != 0 {
            crate::println!("usb-ehci: port {} owned by a companion controller", index + 1);
            return;
        }

        // The controller holds PORT_RESET set until software clears it: the
        // root port is reset for TDRSTR (50 ms) and then "resetting" is
        // finished by writing the bit back as zero, followed by a handshake
        // of up to 1 ms (ehci-hub.c, USB 2.0 7.1.7.5).
        let cur = self.r32(reg);
        self.w32(reg, (cur & !(PORT_RWC | PORT_PE)) | PORT_RESET);
        delay_ms(50);
        let cur = self.r32(reg);
        self.w32(reg, cur & !(PORT_RWC | PORT_RESET));
        let deadline = crate::time::now() + 2_000_000;
        while self.r32(reg) & PORT_RESET != 0 {
            if crate::time::now() >= deadline {
                crate::println!("usb-ehci: port {}: reset handshake timed out", index + 1);
                break;
            }
            core::hint::spin_loop();
        }
        // TRSTRCY: recovery time before the first token to the device.
        delay_ms(10);
        let st = self.r32(reg);
        self.w32(reg, (st & !PORT_RWC) | PORT_CSC | PORT_PEC);
        crate::println!("usb-ehci: port {} after reset: portsc={:#010x}", index + 1, st);
        // PORTSC has no speed field on a standard EHCI: the controller enables
        // the port only when the device completed the high-speed chirp.
        // PE=0 after a completed reset means a full/low-speed device, which
        // this PCH would hand to a companion controller - and it has none, so
        // an EHCI root port cannot reach it.
        if st & PORT_PE == 0 {
            crate::println!("usb-ehci: port {}: not enabled after reset, no companion", index + 1);
            return;
        }
        self.probe(SPEED_HIGH, None, 0);
    }
}

/// Finds the USBLEGSUP capability and takes the controller from the BIOS.
fn bios_handoff(dev: &Dev, hcc: u32, op: u64) {
    let mut ext = ((hcc >> 8) & 0xff) as u16;
    let mut handed = false;
    let mut guard = 0;
    while ext != 0 && guard < 16 {
        let cap = dev.r32(ext);
        if cap == 0 || cap == 0xffff_ffff { break }
        if cap as u8 == 1 {
            crate::println!("usb-ehci: legacy cap at {:#x} = {:#010x}", ext, cap);
            // Legacy support capability: claim ownership if the BIOS has it.
            if cap & (1 << 16) != 0 {
                dev.w8(ext + 3, 1); // HC OS owned semaphore
                let deadline = crate::time::now() + 1_000_000_000;
                while dev.r32(ext) & (1 << 16) != 0 && crate::time::now() < deadline {
                    delay_ms(10);
                }
                if dev.r32(ext) & (1 << 16) != 0 {
                    dev.w8(ext + 2, 0); // clear SMI enable, the BIOS is stuck
                }
                handed = true;
            }
            dev.w32(ext + 4, 0); // legacy control/status: no SMIs
            crate::println!(
                "usb-ehci: legacy cap after handoff = {:#010x} (took={})",
                dev.r32(ext), handed
            );
        }
        ext = ((cap >> 8) & 0xff) as u16;
        guard += 1;
    }
    if handed {
        // Ports the BIOS powered may be left in a stale state.
        unsafe { core::ptr::write_volatile((op + CONFIGFLAG) as *mut u32, 0) };
        crate::println!("usb-ehci: configflag cleared for the handoff");
    }
}

fn init_controller(dev: &Dev) -> Option<Ehci> {
    dev.enable();
    let bar = dev.bars.iter().position(|b| b.mmio && b.addr != 0 && b.size != 0)?;
    let len = dev.bars[bar].size.clamp(0x1000, 0x20000);
    let base = dev.map_bar(bar, 0, len);
    let cap_len = unsafe { core::ptr::read_volatile(base as *const u8) } as u64;
    let hcs = unsafe { core::ptr::read_volatile((base + 0x04) as *const u32) };
    let hcc = unsafe { core::ptr::read_volatile((base + 0x08) as *const u32) };
    let ports = (hcs & 0xf) as usize;
    let op = base + cap_len;
    crate::println!(
        "usb-ehci: ctl {} caplen={} hcs={:#x} hcc={:#x} ports={}",
        dev.name(), cap_len, hcs, hcc, ports
    );
    if ports == 0 { return None }
    bios_handoff(dev, hcc, op);

    // Queue head page: async ring head + the shared control queue head.
    let mut qh_page = Pool::new()?;
    let (async_qh, _) = qh_page.alloc(128, 32)?;
    let (ctrl_qh, _) = qh_page.alloc(128, 32)?;
    qh_init(async_qh, ctrl_qh, QH_HEAD);
    qh_init(ctrl_qh, async_qh, 0);

    // Controller reset (EHCI 2.3.1), then the schedules.
    unsafe { core::ptr::write_volatile((op + USBINTR) as *mut u32, 0) };
    unsafe { core::ptr::write_volatile((op + USBCMD) as *mut u32, CMD_RESET) };
    let deadline = crate::time::now() + 300_000_000;
    while unsafe { core::ptr::read_volatile((op + USBCMD) as *const u32) } & CMD_RESET != 0 {
        if crate::time::now() >= deadline {
            crate::println!("usb-ehci: ctl {}: reset timed out", dev.name());
            return None;
        }
        delay_ms(1);
    }
    unsafe { core::ptr::write_volatile((op + USBSTS) as *mut u32, 0x3f) }; // ack change bits
    unsafe { core::ptr::write_volatile((op + CTRLDSSEGMENT) as *mut u32, 0) };
    unsafe { core::ptr::write_volatile((op + PERIODICLISTBASE) as *mut u32, 0) };
    unsafe { core::ptr::write_volatile((op + ASYNCLISTADDR) as *mut u32, async_qh) };

    let ctrl = Ehci {
        op,
        ports,
        ctrl_qh,
        pool: SpinLock::new(Pool::new()?),
        transport: 0,
        next_addr: core::sync::atomic::AtomicU8::new(1),
        hid: SpinLock::new(Vec::new()),
        dbg: false,
    };
    // Intel needs the controller running before the root hub reports a
    // connect (ehci_run: CMD_RUN, then CONFIGFLAG, then wait for HCHalted=0).
    // The ports are not routed to companions on this chipset, and the devices
    // need EHCI plus the hub TT.
    unsafe { core::ptr::write_volatile((op + USBCMD) as *mut u32, CMD_RUN | CMD_ASE) };
    let ps_before = unsafe { core::ptr::read_volatile((op + PORTSC1) as *const u32) };
    unsafe { core::ptr::write_volatile((op + CONFIGFLAG) as *mut u32, FLAG_CF) };
    delay_ms(5);
    let cf = unsafe { core::ptr::read_volatile((op + CONFIGFLAG) as *const u32) };
    let ps_after = unsafe { core::ptr::read_volatile((op + PORTSC1) as *const u32) };
    crate::println!(
        "usb-ehci: configflag={:#x} port1 before={:#010x} after={:#010x} qtd={} qh={}",
        cf, ps_before, ps_after,
        core::mem::size_of::<Qtd>(), core::mem::size_of::<Qh>()
    );
    let sts = unsafe { core::ptr::read_volatile((op + USBSTS) as *const u32) };
    if sts & STS_HALT != 0 {
        crate::println!("usb-ehci: ctl {}: halted after start (sts={:#x})", dev.name(), sts);
        return None;
    }
    // Root hub port power, when the controller switches it.
    if hcs & (1 << 4) != 0 {
        for i in 0..ports {
            let reg = PORTSC1 + 4 * i as u64;
            let v = unsafe { core::ptr::read_volatile((op + reg) as *const u32) };
            if v & PORT_POWER == 0 {
                unsafe { core::ptr::write_volatile((op + reg) as *mut u32, (v & !PORT_RWC) | PORT_POWER) };
            }
        }
        // Give a switched port supply time to come up before the connect
        // status is trusted (10 ms is the minimum rise for a hub).
        delay_ms(20);
    }
    Some(ctrl)
}

fn poll_loop(ctrl: Arc<Ehci>) {
    loop {
        ctrl.poll_hid();
        let deadline = crate::time::now() + POLL_NS;
        let _ = crate::task::wait::wait_until(&[], Some(deadline), || -> Option<()> { None });
    }
}

/// Detects, initializes and starts every EHCI controller on the bus.
pub fn init() {
    for dev in crate::pci::devices() {
        if !is_ehci(dev) { continue }
        let Some(mut ctrl) = init_controller(dev) else {
            crate::println!("usb-ehci: ctl {}: init failed", dev.name());
            continue;
        };
        ctrl.transport = hid::HID_TRANSPORT_EHCI + CONTROLLERS.lock().len() as u32;
        ctrl.dbg = super::debug();
        let ctrl = Arc::new(ctrl);
        crate::println!("usb-ehci: ctl {} ports={}", dev.name(), ctrl.ports);
        for port in 0..ctrl.ports {
            ctrl.probe_root_port(port);
        }
        CONTROLLERS.lock().push(ctrl);
    }
    for ctrl in CONTROLLERS.lock().clone() {
        crate::task::kthread::spawn("ehci-poll", move || poll_loop(ctrl));
    }
}