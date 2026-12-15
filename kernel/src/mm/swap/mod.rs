//! Core swap subsystem: slot allocator + backend abstraction.
use core::sync::atomic::{AtomicU64, Ordering};
use crate::errno::{ENOMEM, KResult};
use crate::sync::SpinLock;

pub mod entry;
pub mod reclaim;
pub mod zram;

pub use entry::{is_swap_entry, make_swap_entry, swap_entry_slot, SW_SWAP};

/// A swap backend owns a slot space `[0, nr_slots)` and stores
/// variable-length compressed page images per slot.
pub trait SwapBackend: Send + Sync {
    fn nr_slots(&self) -> u64;

    /// Allocate one free slot, returning its index.
    /// O(1) amortized via a free-list.
    fn alloc_slot(&self) -> Option<u64>;

    /// Store a (compressed) page image into `slot`. Overwrites any prior content.
    /// `blob` length is in `[1, 4096]`; a blob of length 4096 means "incompressible"
    /// and the backend MAY store it raw (still consumes one RAM frame).
    fn store(&self, slot: u64, blob: &[u8]) -> KResult<()>;

    /// Load the compressed image for `slot` into `out` and return the real length.
    /// `out` must be at least 4096 bytes.
    fn load(&self, slot: u64, out: &mut [u8]) -> KResult<usize>;

    /// Free `slot`, returning it to the free-list and releasing backing storage.
    fn free(&self, slot: u64);

    /// Bytes of RAM currently consumed by stored blobs (for accounting/watermarks).
    fn bytes_used(&self) -> u64;

    /// Store for reclaim; returns the slab class whose emergency reserve was
    /// consumed (if any), so the caller can refill it with the victim frame.
    fn store_with_reserve(&self, slot: u64, blob: &[u8]) -> KResult<Option<usize>> {
        self.store(slot, blob)?;
        Ok(None)
    }

    /// Give one frame back to the emergency reserve of `class`. Returns true
    /// if the backend took ownership of the frame.
    fn add_reserve(&self, _class: usize, _pfn: usize) -> bool { false }
}

pub struct SwapInfo {
    backend: SpinLock<Option<&'static dyn SwapBackend>>,
    /// Pages loaded from swap since boot (diagnostics).
    stat_in: AtomicU64,
    /// Pages stored into swap since boot (diagnostics).
    stat_out: AtomicU64,
}

static SWAP: SwapInfo = SwapInfo {
    backend: SpinLock::new(None),
    stat_in: AtomicU64::new(0),
    stat_out: AtomicU64::new(0),
};

pub fn enable(b: &'static dyn SwapBackend) { *SWAP.backend.lock() = Some(b); }
pub fn disable() { *SWAP.backend.lock() = None; }
pub fn enabled() -> bool { SWAP.backend.lock().is_some() }

/// Boot-time setup: create the zram backend and enable it. Failure is not
/// fatal; the kernel continues without swap.
pub fn init() {
    match zram::create() {
        Ok(b) => {
            enable(b);
            crate::println!("swap: zram enabled, {} slots", b.nr_slots());
        }
        Err(_) => crate::println!("swap: zram init failed (continuing without swap)"),
    }
}

/// Allocate a slot and store `blob`. Returns the slot index.
pub fn store(blob: &[u8]) -> KResult<u64> {
    let guard = SWAP.backend.lock();
    let b = match *guard {
        Some(b) => b,
        None => return Err(ENOMEM),
    };
    let slot = b.alloc_slot().ok_or(ENOMEM)?;
    if let Err(e) = b.store(slot, blob) {
        b.free(slot);
        return Err(e);
    }
    drop(guard);
    SWAP.stat_out.fetch_add(1, Ordering::Relaxed);
    Ok(slot)
}

/// Like `store`, but also reports the slab class whose emergency reserve was
/// used (the reclaim caller replaces it with the victim frame).
pub fn store_reclaim(blob: &[u8]) -> KResult<(u64, Option<usize>)> {
    let guard = SWAP.backend.lock();
    let b = match *guard {
        Some(b) => b,
        None => return Err(ENOMEM),
    };
    let slot = b.alloc_slot().ok_or(ENOMEM)?;
    let used = match b.store_with_reserve(slot, blob) {
        Ok(u) => u,
        Err(e) => { b.free(slot); return Err(e); }
    };
    drop(guard);
    SWAP.stat_out.fetch_add(1, Ordering::Relaxed);
    Ok((slot, used))
}

/// Refill the emergency reserve of `class` with `pfn`.
pub fn replenish_reserve(class: usize, pfn: usize) -> bool {
    let guard = SWAP.backend.lock();
    match *guard {
        Some(b) => b.add_reserve(class, pfn),
        None => false,
    }
}

pub fn load(slot: u64, out: &mut [u8]) -> KResult<usize> {
    let guard = SWAP.backend.lock();
    let b = match *guard {
        Some(b) => b,
        None => return Err(ENOMEM),
    };
    let n = b.load(slot, out);
    drop(guard);
    let n = n?;
    SWAP.stat_in.fetch_add(1, Ordering::Relaxed);
    Ok(n)
}

pub fn free(slot: u64) {
    let guard = SWAP.backend.lock();
    if let Some(b) = *guard { b.free(slot); }
}

/// Duplicate the compressed image of `slot` into a new slot. Used by fork so
/// the child owns an independent slot (no shared-slot refcount in v1).
pub fn duplicate(slot: u64) -> KResult<u64> {
    let mut buf = [0u8; crate::mm::PAGE_SIZE];
    let n = load(slot, &mut buf)?;
    store(&buf[..n])
}

/// `(pages_in, pages_out, bytes_used)` since boot.
pub fn stats() -> (u64, u64, u64) {
    let bytes = {
        let guard = SWAP.backend.lock();
        match *guard { Some(b) => b.bytes_used(), None => 0 }
    };
    (
        SWAP.stat_in.load(Ordering::Relaxed),
        SWAP.stat_out.load(Ordering::Relaxed),
        bytes,
    )
}
