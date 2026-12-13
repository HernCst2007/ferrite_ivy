//! x2APIC (local), IOAPIC (device IRQs), TSC-deadline timer.
use crate::arch::cpu::*;
use crate::mm::paging;

pub const TIMER_VEC: u8 = 240;
pub const RESCHED_VEC: u8 = 241;
pub const KICK_VEC: u8 = 242;
pub const TLB_SHOOTDOWN_VEC: u8 = 243;
pub const SPURIOUS_VEC: u8 = 255;
pub const IRQ_BASE: u8 = 32;

const X2APIC_EOI: u32 = 0x80B;
const X2APIC_SVR: u32 = 0x80F;
const X2APIC_ICR: u32 = 0x830;
const X2APIC_LVT_TIMER: u32 = 0x832;
const X2APIC_ID: u32 = 0x802;
const X2APIC_TMICT: u32 = MSR_X2APIC_TMICT;
const X2APIC_TDCR: u32 = MSR_X2APIC_TDCR;

/// True when CPUID.1:ECX[24] (TSC-deadline) is present. QEMU TCG does NOT
/// implement it (warning: "TCG doesn't support requested feature:
/// CPUID[eax=01h].ECX.tsc-deadline"), so the deadline timer silently never
/// fires there and the scheduler never switches to PID 1. Real Ivy Bridge
/// hardware has it. Cached after first BSP detection; APs read the same value.
static HAS_TSC_DEADLINE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static PERIODIC_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// LAPIC timer frequency in Hz, calibrated once for the periodic fallback.
/// Atomics (not `static mut`) so they can be read from log/format code
/// without tripping Rust 2024's `static_mut_refs` deny.
static PERIODIC_HZ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// Divide value programmed into TDCR for the periodic fallback (1 << n).
static PERIODIC_DIV: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

/// Detect TSC-deadline support (CPUID.1:ECX[24]).
pub fn has_tsc_deadline() -> bool {
    HAS_TSC_DEADLINE.load(core::sync::atomic::Ordering::Relaxed)
}
fn detect_tsc_deadline() {
    let (_, _, ecx1, _) = cpuid(1, 0);
    HAS_TSC_DEADLINE.store(ecx1 & (1 << 24) != 0, core::sync::atomic::Ordering::Relaxed);
}

/// Calibrate the LAPIC bus clock for the periodic fallback: program divide=1,
/// load TMICT=0xFFFF_FFFF, time how long the counter takes to count down
/// 10 ms worth of bus cycles using the invariant TSC.
/// Only called on the BSP before APs start (single-threaded calibration).
fn calibrate_periodic() {
    unsafe {
        // Periodic mode, divide 1 (TDCR=0b1011), unmask, vector TIMER_VEC.
        wrmsr(X2APIC_TDCR, 0b1011);
        wrmsr(X2APIC_LVT_TIMER, (0b01 << 17) | TIMER_VEC as u64);
        wrmsr(X2APIC_TMICT, 0xFFFF_FFFF);
        let t0 = crate::time::now();
        // Wait until TMCCT has counted down a full 10 ms of bus time: poll
        // until either the counter wrapped (very fast bus) or 20 ms elapsed.
        // Simpler robust method: measure counts consumed in exactly 10 ms.
        let mut spins = 0u64;
        while crate::time::now().saturating_sub(t0) < 10_000_000 && spins < 200_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        let cnt0 = rdmsr(MSR_X2APIC_TMCCT);
        let t1 = crate::time::now();
        // Second sample 10 ms later: delta counts / delta seconds = bus Hz.
        let mut spins = 0u64;
        while crate::time::now().saturating_sub(t1) < 10_000_000 && spins < 200_000_000 {
            core::hint::spin_loop();
            spins += 1;
        }
        let cnt1 = rdmsr(MSR_X2APIC_TMCCT);
        let dt_ns = crate::time::now().saturating_sub(t1).max(1);
        let elapsed = cnt0.wrapping_sub(cnt1) as u64; // counts consumed in dt_ns
        let hz = (elapsed as u128 * 1_000_000_000u128 / dt_ns as u128) as u64;
        PERIODIC_HZ.store(if hz == 0 { 100_000_000 } else { hz }, core::sync::atomic::Ordering::Relaxed);
        PERIODIC_DIV.store(1, core::sync::atomic::Ordering::Relaxed);
        // Keep the timer running in periodic mode; count is reloaded by HW.
        PERIODIC_READY.store(true, core::sync::atomic::Ordering::Relaxed);
        crate::println!(
            "ferrite: lapic timer: no TSC-deadline (CPUID.1:ECX[24]=0), periodic fallback at {} Hz (divide {})",
            PERIODIC_HZ.load(core::sync::atomic::Ordering::Relaxed),
            PERIODIC_DIV.load(core::sync::atomic::Ordering::Relaxed)
        );
    }
}

static mut IOAPIC: u64 = 0;
/// 0 = off (bare metal or -kvm-pv-ipi), 1 = KVM PV IPI via Intel `vmcall`, 2 = AMD `vmmcall`.
static KVM_PV_IPI_MODE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

fn detect_kvm_pv_ipi() {
    let (_, _, ecx1, _) = cpuid(1, 0);
    if ecx1 & (1 << 31) == 0 { return } // no hypervisor
    let (max_hv, ebx, ecx, edx) = cpuid(0x4000_0000, 0);
    if ebx != 0x4b4d_564b || ecx != 0x564b_4d56 || edx != 0x0000_004d || max_hv < 0x4000_0001 {
        return; // not KVM ("KVMKVMKVM\0\0\0")
    }
    let (feat, _, _, _) = cpuid(0x4000_0001, 0);
    if feat & (1 << 11) == 0 { return } // KVM_FEATURE_PV_SEND_IPI disabled
    let (_, vb, _, _) = cpuid(0, 0);
    let mode = if vb == 0x6874_7541 { 2u8 } else { 1u8 }; // AuthenticAMD -> vmmcall, else vmcall
    KVM_PV_IPI_MODE.store(mode, core::sync::atomic::Ordering::Release);
}

/// Local x2APIC setup shared by BSP and every AP (two-step xAPIC->x2APIC enable per Intel SDM).
pub fn init_local() {
    unsafe {
        let mut base = rdmsr(MSR_APIC_BASE);
        if base & (1 << 11) == 0 {
            base |= 1 << 11;
            wrmsr(MSR_APIC_BASE, base);
        }
        if base & (1 << 10) == 0 {
            base |= 1 << 10;
            wrmsr(MSR_APIC_BASE, base);
        }
        wrmsr(0x828, 0); // clear ESR
        wrmsr(X2APIC_SVR, 0x100 | SPURIOUS_VEC as u64);
        detect_tsc_deadline();
        if has_tsc_deadline() {
            // TSC-deadline mode (deadline = 0 disarms the timer until programmed)
            wrmsr(X2APIC_LVT_TIMER, (0b10 << 17) | TIMER_VEC as u64);
            wrmsr(MSR_TSC_DEADLINE, 0);
        } else if crate::arch::gdt::cpu_id_safe() == 0 && !PERIODIC_READY.load(core::sync::atomic::Ordering::Relaxed) {
            // BSP without TSC-deadline (e.g. QEMU TCG): calibrate the periodic
            // LAPIC timer; APs reuse the calibrated constants via APIC base/init.
            calibrate_periodic();
        } else if PERIODIC_READY.load(core::sync::atomic::Ordering::Relaxed) {
            // AP without TSC-deadline: same periodic programming as the BSP.
            // arm_periodic() is defined below; it programs TDCR/LVT/TMICT.
            arm_periodic();
        } else {
            // AP before BSP calibration finished (should not happen: APs start
            // after BSP init_local) -- leave timer masked; BSP calibration will
            // enable it on next reprogram. Mask bit 16 set.
            wrmsr(X2APIC_LVT_TIMER, (1 << 16) | TIMER_VEC as u64);
        }
    }
}

pub fn init(ioapic_phys: u64) {
    unsafe {
        // mask the legacy 8259s
        outb(0x21, 0xff);
        outb(0xa1, 0xff);
        init_local();
        detect_kvm_pv_ipi();
        IOAPIC = paging::ioremap(ioapic_phys, 0x20, false);
        let n = ((ioapic_read(1) >> 16) & 0xff) + 1;
        for i in 0..n { ioapic_write(0x10 + 2 * i, 1 << 16); }
    }
}

pub fn apic_id() -> u32 { unsafe { rdmsr(X2APIC_ID) as u32 } }

/// Send an INIT IPI (assert) to `apic_id` via x2APIC ICR.
pub fn send_init_ipi(apic_id: u32) {
    unsafe { wrmsr(X2APIC_ICR, ((apic_id as u64) << 32) | (0b101 << 8) | (1 << 14)) }
}
/// Send a Startup IPI (SIPI) to `apic_id` starting at physical page `page << 12`.
pub fn send_sipi(apic_id: u32, page: u8) {
    unsafe { wrmsr(X2APIC_ICR, ((apic_id as u64) << 32) | (0b110 << 8) | (1 << 14) | page as u64) }
}
/// Intel SDM Vol 3A §10.12.9: `WRMSR` to x2APIC ICR (0x830) is weakly ordered
/// and NOT a serializing instruction. Issue `mfence; lfence` (Linux
/// `weak_wrmsr_fence()`) so all prior memory stores (e.g. page-table updates
/// and `SD_PENDING_MASK`) are globally visible before any remote core receives
/// the IPI.
#[inline(always)]
fn x2apic_wrmsr_fence() {
    unsafe { core::arch::asm!("mfence; lfence", options(nostack, preserves_flags)) };
}

/// Send a fixed-delivery IPI of `vec` to `apic_id`.
#[inline]
pub fn send_ipi(apic_id: u32, vec: u8) {
    x2apic_wrmsr_fence();
    unsafe { wrmsr(X2APIC_ICR, ((apic_id as u64) << 32) | (1 << 14) | vec as u64) }
}
/// Send a fixed-delivery IPI of `vec` to every logical CPU in `cpu_mask`.
/// Uses KVM paravirtualized `KVM_HC_SEND_IPI` (single hypercall for all targets)
/// when running under KVM with PV IPIs enabled, falling back to per-CPU x2APIC ICR.
#[inline]
pub fn send_ipi_mask(cpu_mask: u64, vec: u8) {
    let mode = KVM_PV_IPI_MODE.load(core::sync::atomic::Ordering::Relaxed);
    if mode != 0 && cpu_mask.count_ones() > 1 {
        let mut min_apic = u32::MAX;
        let mut max_apic = 0u32;
        let mut m = cpu_mask;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            let a = crate::arch::smp::apic_id_of(c);
            if a < min_apic { min_apic = a; }
            if a > max_apic { max_apic = a; }
        }
        if max_apic - min_apic < 128 {
            let mut lo = 0u64;
            let mut hi = 0u64;
            let mut m = cpu_mask;
            while m != 0 {
                let c = m.trailing_zeros() as usize;
                m &= m - 1;
                let off = crate::arch::smp::apic_id_of(c) - min_apic;
                if off < 64 { lo |= 1u64 << off; } else { hi |= 1u64 << (off - 64); }
            }
            let icr = (1u64 << 14) | (vec as u64); // APIC_INT_ASSERT | APIC_DM_FIXED | vector
            let ret: i64;
            unsafe {
                if mode == 1 {
                    core::arch::asm!(
                        "push rbx",
                        "mov rbx, {lo}",
                        "vmcall",
                        "pop rbx",
                        inout("rax") 10u64 => ret,
                        lo = in(reg) lo,
                        in("rcx") hi,
                        in("rdx") min_apic as u64,
                        in("rsi") icr,
                    );
                } else {
                    core::arch::asm!(
                        "push rbx",
                        "mov rbx, {lo}",
                        "vmmcall",
                        "pop rbx",
                        inout("rax") 10u64 => ret,
                        lo = in(reg) lo,
                        in("rcx") hi,
                        in("rdx") min_apic as u64,
                        in("rsi") icr,
                    );
                }
            }
            if ret >= 0 { return }
        }
    }
    x2apic_wrmsr_fence();
    let mut m = cpu_mask;
    while m != 0 {
        let c = m.trailing_zeros() as usize;
        m &= m - 1;
        unsafe { wrmsr(X2APIC_ICR, ((crate::arch::smp::apic_id_of(c) as u64) << 32) | (1 << 14) | vec as u64) };
    }
}
/// Send an NMI to all other CPUs (used by panic to freeze the system).
pub fn send_nmi_others() {
    x2apic_wrmsr_fence();
    // Shorthand 0b11 = all excluding self, delivery mode 0b100 = NMI, level = assert
    unsafe { wrmsr(X2APIC_ICR, (0b11 << 18) | (0b100 << 8) | (1 << 14)) }
}
/// Send a targeted NMI to a specific CPU's APIC ID (used by the hard-lockup watchdog).
pub fn send_nmi(apic_id: u32) {
    x2apic_wrmsr_fence();
    unsafe { wrmsr(X2APIC_ICR, ((apic_id as u64) << 32) | (0b100 << 8) | (1 << 14)) }
}

unsafe fn ioapic_read(reg: u32) -> u32 {
    unsafe {
        core::ptr::write_volatile(IOAPIC as *mut u32, reg);
        core::ptr::read_volatile((IOAPIC + 0x10) as *const u32)
    }
}
unsafe fn ioapic_write(reg: u32, v: u32) {
    unsafe {
        core::ptr::write_volatile(IOAPIC as *mut u32, reg);
        core::ptr::write_volatile((IOAPIC + 0x10) as *mut u32, v);
    }
}

/// Route a legacy GSI (edge, active high) to vector IRQ_BASE+gsi on CPU 0.
pub fn route(gsi: u32) {
    unsafe {
        let dest = apic_id() as u64;
        let lo = (IRQ_BASE as u32 + gsi) as u64;
        ioapic_write(0x10 + 2 * gsi + 1, (dest << 24) as u32);
        ioapic_write(0x10 + 2 * gsi, lo as u32);
    }
}

#[inline]
pub fn eoi() { unsafe { wrmsr(X2APIC_EOI, 0) } }

pub fn set_deadline(tsc: u64) {
    if has_tsc_deadline() {
        unsafe { wrmsr(MSR_TSC_DEADLINE, tsc) }
    } else {
        // Periodic fallback (e.g. QEMU TCG without TSC-deadline): the LAPIC
        // reloads TMICT on every expiry, ticking at a fixed calibrated rate.
        arm_periodic();
    }
}

/// (Re)arm the periodic LAPIC timer. No-op when TSC-deadline is present or
/// calibration has not run yet.
pub fn arm_periodic() {
    if has_tsc_deadline() || !PERIODIC_READY.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let div = PERIODIC_DIV.load(core::sync::atomic::Ordering::Relaxed).max(1);
    let hz = PERIODIC_HZ.load(core::sync::atomic::Ordering::Relaxed);
    if hz == 0 { return }
    // 1 kHz cadence: count = bus_hz / 1000 / divide (divide register is 1).
    let count = ((hz / 1000) / div as u64).max(1);
    unsafe {
        wrmsr(X2APIC_TDCR, 0b1011);
        wrmsr(X2APIC_LVT_TIMER, (0b01 << 17) | TIMER_VEC as u64);
        wrmsr(X2APIC_TMICT, count.min(u32::MAX as u64));
    }
}

/// MSI/MSI-X vectors: 56..=127 (32..=55 belong to the IOAPIC's 24 GSIs).
pub const MSI_FIRST: u8 = 56;
pub const MSI_COUNT: usize = 72;
static MSI: [core::sync::atomic::AtomicUsize; MSI_COUNT] = [const { core::sync::atomic::AtomicUsize::new(0) }; MSI_COUNT];
static MSI_CTX_FN: [core::sync::atomic::AtomicUsize; MSI_COUNT] = [const { core::sync::atomic::AtomicUsize::new(0) }; MSI_COUNT];
static MSI_CTX_ARG: [core::sync::atomic::AtomicUsize; MSI_COUNT] = [const { core::sync::atomic::AtomicUsize::new(0) }; MSI_COUNT];

/// Claim a free MSI vector that calls `handler` (in interrupt context, before EOI).
pub fn alloc_msi(handler: fn()) -> Option<u8> {
    use core::sync::atomic::Ordering;
    for (i, h) in MSI.iter().enumerate() {
        if h.compare_exchange(0, handler as usize, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            MSI_CTX_FN[i].store(0, Ordering::Release);
            return Some(MSI_FIRST + i as u8);
        }
    }
    None
}

/// Claim a free MSI vector that calls `handler(vec, ctx)` (in interrupt context, before EOI).
pub fn alloc_msi_ctx(handler: fn(u8, usize), ctx: usize) -> Option<u8> {
    use core::sync::atomic::Ordering;
    for (i, h) in MSI.iter().enumerate() {
        if h.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            MSI_CTX_ARG[i].store(ctx, Ordering::Release);
            MSI_CTX_FN[i].store(handler as usize, Ordering::Release);
            return Some(MSI_FIRST + i as u8);
        }
    }
    None
}

/// Release a previously allocated MSI vector.
pub fn free_msi(vec: u8) {
    if vec >= MSI_FIRST && ((vec - MSI_FIRST) as usize) < MSI_COUNT {
        let idx = (vec - MSI_FIRST) as usize;
        MSI_CTX_FN[idx].store(0, core::sync::atomic::Ordering::Release);
        MSI_CTX_ARG[idx].store(0, core::sync::atomic::Ordering::Release);
        MSI[idx].store(0, core::sync::atomic::Ordering::Release);
    }
}

/// Address/data pair that delivers `vec` to this CPU (edge, fixed delivery).
pub fn msi_message(vec: u8) -> (u64, u32) { (0xFEE0_0000 | ((apic_id() as u64 & 0xff) << 12), vec as u32) }

/// Address/data pair that delivers `vec` to a specific logical `cpu_id`
/// (for SMP Stage 6 MSI-X interrupt affinity: GPU RM / multi-queue NIC).
pub fn msi_message_cpu(vec: u8, cpu_id: usize) -> (u64, u32) {
    let dest = crate::arch::smp::apic_id_of(cpu_id) as u64;
    (0xFEE0_0000 | ((dest & 0xff) << 12), vec as u32)
}

/// Mask all IOAPIC entries, legacy 8259 PICs, and disarm the local APIC timer
/// right before `kexec` enters a new kernel image.
pub fn quiesce_all() {
    unsafe {
        outb(0x21, 0xff);
        outb(0xa1, 0xff);
        wrmsr(MSR_TSC_DEADLINE, 0);
        wrmsr(X2APIC_LVT_TIMER, (1 << 16) | TIMER_VEC as u64);
        if IOAPIC != 0 {
            let n = ((ioapic_read(1) >> 16) & 0xff) + 1;
            for i in 0..n { ioapic_write(0x10 + 2 * i, 1 << 16); }
        }
    }
}

pub fn dispatch(vec: u8, from_user: bool) {
    crate::arch::gdt::percpu().acct_intr.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let wd_idle = crate::time::watchdog_irq_enter();
    match vec {
        v if v >= MSI_FIRST && (v as usize) < MSI_FIRST as usize + MSI_COUNT => {
            let idx = (v - MSI_FIRST) as usize;
            let h = MSI[idx].load(core::sync::atomic::Ordering::Acquire);
            if h == 1 {
                let cf = MSI_CTX_FN[idx].load(core::sync::atomic::Ordering::Acquire);
                if cf != 0 {
                    let arg = MSI_CTX_ARG[idx].load(core::sync::atomic::Ordering::Acquire);
                    (unsafe { core::mem::transmute::<usize, fn(u8, usize)>(cf) })(v, arg);
                }
            } else if h != 0 {
                (unsafe { core::mem::transmute::<usize, fn()>(h) })();
            }
            eoi();
        }
        TIMER_VEC => { eoi(); crate::time::timer_irq(wd_idle, from_user); }
        RESCHED_VEC => { eoi(); crate::task::sched::set_need_resched(); }
        KICK_VEC => { eoi(); }
        TLB_SHOOTDOWN_VEC => { crate::mm::vm::tlb_shootdown_ipi(); eoi(); }
        SPURIOUS_VEC => {}
        v if v == IRQ_BASE + 4 => { crate::tty::serial_irq(); eoi(); }
        v if v == IRQ_BASE + 1 => { crate::arch::ps2::keyboard_irq(); eoi(); }
        v if v == IRQ_BASE + 12 => { crate::arch::ps2::mouse_irq(); eoi(); }
        _ => { eoi(); }
    }
    crate::time::watchdog_irq_exit(wd_idle);
}
