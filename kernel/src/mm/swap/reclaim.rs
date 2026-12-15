//! Synchronous reclaim: swap out cold private anonymous pages.
//!
//! Victim selection uses the PTE accessed bit as a second-chance clock: the
//! first scan clears `A` and skips; a page still with `A == 0` on a later
//! scan is compressed into zram and its PTE becomes a swap entry.

use core::sync::atomic::{AtomicU64, Ordering};
use crate::arch::cpu;
use crate::mm::vm::{Mm, MAP_SHARED, SW_MMIO, zero_pfn};
use crate::mm::{frame, paging::{self, table, A, ADDR_MASK, P, PS}, page_ptr, PAGE_SIZE};

const HUGE_BYTES: u64 = 2 << 20;

/// Watermarks (pages). v1 reclaims synchronously on the ENOMEM path.
pub const WMARK_LOW: usize = 256;   // < 1 MiB free  → reclaim
pub const WMARK_HIGH: usize = 2048; // > 8 MiB free  → stop
pub const RECLAIM_BATCH: usize = 32; // pages per pass

/// Scan up to `budget` anonymous PTEs in the current address space and swap
/// out cold ones. Returns the number of frames freed.
pub fn reclaim_some(budget: usize) -> usize {
    if budget == 0 || !super::enabled() { return 0; }
    let mm = crate::task::current().mm_ref();
    let mut total = 0usize;
    // Two passes: the first scan clears the accessed bit (second-chance
    // clock) and usually finds nothing; the second picks the now-cold pages.
    for _ in 0..2 {
        let want = budget - total;
        if want == 0 { break; }
        let got = reclaim_in_mm(mm, want);
        total += got;
        if got > 0 { break; }
    }
    total
}

/// Scan up to `budget` anon PTEs across VMAs of `mm`, swap out cold ones.
/// Returns number of frames freed.
pub fn reclaim_in_mm(mm: &Mm, budget: usize) -> usize {
    if budget == 0 || !super::enabled() { return 0; }
    let inner = mm.inner.read();
    let mut freed = 0usize;
    'outer: for (_, vma) in inner.vmas.iter() {
        if vma.file.is_some() || vma.flags & MAP_SHARED != 0 { continue; }
        let mut page = (vma.start + 4095) & !4095;
        while page < vma.end {
            if freed >= budget { break 'outer; }
            let Some(pde) = paging::pde(mm.pml4, page, false) else {
                page += PAGE_SIZE as u64;
                continue;
            };
            let d = *pde;
            if d & P == 0 {
                page += PAGE_SIZE as u64;
                continue;
            }
            if d & PS != 0 {
                page = (page & !(HUGE_BYTES - 1)) + HUGE_BYTES;
                continue;
            }
            let pt = table(d & ADDR_MASK);
            let idx = ((page >> 12) & 511) as usize;
            let atom = unsafe { &*(pt.as_ptr().add(idx) as *const AtomicU64) };
            let e = atom.load(Ordering::Acquire);
            if e & P == 0 || e & SW_MMIO != 0 {
                page += PAGE_SIZE as u64;
                continue;
            }
            let pfn = ((e & ADDR_MASK) >> 12) as usize;
            if pfn == zero_pfn() {
                page += PAGE_SIZE as u64;
                continue;
            }
            // Second-chance: clear A, skip if it was accessed since last scan.
            if e & A != 0 {
                if atom.compare_exchange(e, e & !A, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                    unsafe { cpu::invlpg(page) };
                }
                page += PAGE_SIZE as u64;
                continue;
            }
            if try_swap_out(mm, page, atom, e).is_ok() {
                freed += 1;
            }
            page += PAGE_SIZE as u64;
        }
    }
    freed
}

/// Swap out a single present anonymous page. The caller holds `mm.inner.read()`.
#[inline(never)]
fn try_swap_out(mm: &Mm, page: u64, atom: &AtomicU64, old_e: u64) -> Result<(), ()> {
    let pfn = ((old_e & ADDR_MASK) >> 12) as usize;
    if pfn == zero_pfn() { return Err(()); }
    // Pin the frame so a concurrent MADV_DONTNEED fast path cannot free it
    // while we compress it.
    frame::get(pfn);
    if atom.load(Ordering::Acquire) != old_e {
        frame::put(pfn);
        return Err(());
    }
    // Snapshot the page contents and compress into a stack buffer (no heap
    // allocation on the reclaim path).
    let mut blob = [0u8; super::zram::MAX_BLOB];
    let blob_len = {
        // SAFETY: the PTE still points to pfn and our pin keeps it allocated.
        let src = unsafe { &*(page_ptr(pfn) as *const [u8; PAGE_SIZE]) };
        match super::zram::compress_page_into(src, &mut blob) {
            Ok(n) => n,
            Err(_) => { frame::put(pfn); return Err(()); }
        }
    };
    if blob_len >= PAGE_SIZE {
        // Incompressible: swapping it out would cost a full slab frame.
        frame::put(pfn);
        return Err(());
    }
    // Allocate a swap slot and store.
    let (slot, reserve_class) = match super::store_reclaim(&blob[..blob_len]) {
        Ok(s) => s,
        Err(_) => { frame::put(pfn); return Err(()); }
    };
    // Rewrite the PTE atomically: present -> swap entry.
    let new_e = super::make_swap_entry(slot);
    if atom.compare_exchange(old_e, new_e, Ordering::AcqRel, Ordering::Acquire).is_err() {
        super::free(slot);
        frame::put(pfn);
        return Err(());
    }
    // Invalidate TLB locally and remotely before releasing frame references.
    unsafe { cpu::invlpg(page) };
    mm.shootdown_others(page, page + PAGE_SIZE as u64);
    if let Some(cls) = reserve_class {
        // The victim frame replaces the emergency slab frame we consumed.
        // zram takes over our pin reference.
        if super::replenish_reserve(cls, pfn) {
            frame::put(pfn); // PTE reference only
            return Ok(());
        }
    }
    frame::put(pfn); // PTE reference
    frame::put(pfn); // our pin reference
    Ok(())
}
