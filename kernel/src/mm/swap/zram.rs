//! zram backend: compressed page images in RAM, packed into 4 KiB slab frames.
//!
//! Each slot stores one lz4 block (size-prefixed) in a slab chunk of
//! 256/512/1024/2048/4096 bytes. Several slots share a frame when their blobs
//! are small, so swapping pages out really returns frames to the buddy
//! allocator. A frame is returned to buddy once all its chunks are free.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use lz4_flex::block::{compress_into_with_table, compress_prepend_size, decompress_into, uncompressed_size, HASH_TABLE_U16_LEN};
use crate::errno::{EINVAL, EIO, ENOMEM, KResult};
use crate::mm::{frame, page_ptr, PAGE_SIZE};
use crate::sync::SpinLock;
use super::SwapBackend;

pub const ZRAM_SLOTS: u64 = 8 * 1024;

const NCLASS: usize = 5;
const CHUNK_SIZE: [usize; NCLASS] = [256, 512, 1024, 2048, 4096];
const CHUNKS_PER_FRAME: [u32; NCLASS] = [16, 8, 4, 2, 1];
const NO_PFN: usize = usize::MAX;

#[derive(Clone, Copy)]
struct SlotMeta {
    frame_idx: u32,
    len: u16,
    class: u8,
    chunk: u8,
}
impl SlotMeta {
    const EMPTY: Self = Self { frame_idx: u32::MAX, len: 0, class: 0, chunk: 0 };
}

#[derive(Clone, Copy)]
struct FrameRec {
    /// Backing frame PFN, or `NO_PFN` when the slot is unused.
    pfn: usize,
    /// Bit `i` set means chunk `i` is free.
    free_mask: u32,
}
impl FrameRec {
    const EMPTY: Self = Self { pfn: NO_PFN, free_mask: 0 };
}

struct State {
    slots: Box<[SlotMeta]>,
    free_slots: Vec<u64>,
    frames: [Vec<FrameRec>; NCLASS],
    /// Emergency frame per class, used only when no normal chunk exists and
    /// the buddy allocator has no free page. Refilled by reclaim.
    reserve: [FrameRec; NCLASS],
}

struct Zram {
    state: SpinLock<State>,
    bytes_used: AtomicU64,
}

#[inline]
fn full_mask(class: usize) -> u32 { (1u32 << CHUNKS_PER_FRAME[class]) - 1 }

#[inline]
fn class_for(len: usize) -> usize {
    let mut c = 0;
    while c + 1 < NCLASS && len > CHUNK_SIZE[c] { c += 1; }
    c
}

/// Worst-case size of a compressed page blob with its 4-byte size prefix.
pub const MAX_BLOB: usize = 4608;

/// Reusable 4K hash table so reclaim does not allocate on the heap under
/// memory pressure. The lock serializes compressors.
static COMPRESS_TABLE: SpinLock<[u16; HASH_TABLE_U16_LEN]> = SpinLock::new([0u16; HASH_TABLE_U16_LEN]);

/// Compress a 4 KiB page into a Vec<u8> (len in 1..=4096+overhead).
pub fn compress_page(page_bytes: &[u8; PAGE_SIZE]) -> KResult<Vec<u8>> {
    Ok(compress_prepend_size(page_bytes))
}

/// Compress a 4 KiB page into caller-provided `out` (size-prefixed), with no
/// heap allocation. Returns the blob length (4 + compressed size).
pub fn compress_page_into(page_bytes: &[u8; PAGE_SIZE], out: &mut [u8; MAX_BLOB]) -> KResult<usize> {
    let mut table = COMPRESS_TABLE.lock();
    let n = compress_into_with_table(&page_bytes[..], &mut out[4..], &mut *table).map_err(|_| EIO)?;
    out[..4].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
    Ok(n + 4)
}

/// Decompress `blob` into exactly PAGE_SIZE bytes (zero-padded if short).
pub fn decompress_page(blob: &[u8], out: &mut [u8; PAGE_SIZE]) -> KResult<()> {
    let (size, payload) = uncompressed_size(blob).map_err(|_| EIO)?;
    if size > PAGE_SIZE { return Err(EIO); }
    let n = decompress_into(payload, out).map_err(|_| EIO)?;
    if n > PAGE_SIZE { return Err(EIO); }
    if n < PAGE_SIZE { out[n..].fill(0); }
    Ok(())
}

impl Zram {
    fn take_chunk(st: &mut State, class: usize) -> Option<(u32, u8, usize)> {
        for (fi, fr) in st.frames[class].iter_mut().enumerate() {
            if fr.pfn != NO_PFN && fr.free_mask != 0 {
                let ch = fr.free_mask.trailing_zeros() as u8;
                fr.free_mask &= !(1u32 << ch);
                return Some((fi as u32, ch, fr.pfn));
            }
        }
        None
    }

    /// Release the chunk owned by `meta`; returns the PFN to `frame::put` if
    /// its slab frame became completely free.
    fn release_chunk(st: &mut State, meta: SlotMeta) -> usize {
        if meta.len == 0 { return NO_PFN; }
        let c = meta.class as usize;
        if c >= NCLASS { return NO_PFN; }
        if let Some(fr) = st.frames[c].get_mut(meta.frame_idx as usize) {
            if fr.pfn != NO_PFN {
                fr.free_mask |= 1u32 << meta.chunk;
                if fr.free_mask == full_mask(c) {
                    let pfn = fr.pfn;
                    fr.pfn = NO_PFN;
                    fr.free_mask = 0;
                    return pfn;
                }
            }
        }
        NO_PFN
    }

    fn store_internal(&self, slot: u64, blob: &[u8]) -> KResult<Option<usize>> {
        if blob.is_empty() || blob.len() > PAGE_SIZE { return Err(EINVAL); }
        let s = slot as usize;
        if s >= ZRAM_SLOTS as usize { return Err(EINVAL); }
        let class = class_for(blob.len());
        let mut st = self.state.lock();
        let old = st.slots[s];
        let mut drop_pfn = NO_PFN;
        if old.len != 0 {
            drop_pfn = Self::release_chunk(&mut st, old);
            st.slots[s] = SlotMeta::EMPTY;
            self.bytes_used.fetch_sub(old.len as u64, Ordering::Relaxed);
        }
        let mut used_reserve = None;
        let placed = match Self::take_chunk(&mut st, class) {
            Some(v) => Some(v),
            None => match frame::alloc_page() {
                Some(pfn) => {
                    if let Some(i) = st.frames[class].iter().position(|fr| fr.pfn == NO_PFN) {
                        st.frames[class][i] = FrameRec { pfn, free_mask: full_mask(class) & !1 };
                        Some((i as u32, 0u8, pfn))
                    } else {
                        let i = st.frames[class].len();
                        st.frames[class].push(FrameRec { pfn, free_mask: full_mask(class) & !1 });
                        Some((i as u32, 0u8, pfn))
                    }
                }
                None => {
                    let r = st.reserve[class];
                    if r.pfn != NO_PFN && r.free_mask != 0 {
                        let ch = r.free_mask.trailing_zeros() as u8;
                        let mut fr = r;
                        fr.free_mask &= !(1u32 << ch);
                        st.reserve[class] = FrameRec::EMPTY;
                        let i = st.frames[class].len();
                        st.frames[class].push(fr);
                        used_reserve = Some(class);
                        Some((i as u32, ch, fr.pfn))
                    } else {
                        None
                    }
                }
            },
        };
        let Some((fi, ch, pfn)) = placed else {
            drop(st);
            if drop_pfn != NO_PFN { frame::put(drop_pfn); }
            return Err(ENOMEM);
        };
        let off = ch as usize * CHUNK_SIZE[class];
        // SAFETY: `st` serializes access to the slab frame; the chunk is ours.
        unsafe {
            core::ptr::copy_nonoverlapping(blob.as_ptr(), page_ptr(pfn).add(off), blob.len());
        }
        st.slots[s] = SlotMeta {
            frame_idx: fi,
            len: blob.len() as u16,
            class: class as u8,
            chunk: ch,
        };
        drop(st);
        if drop_pfn != NO_PFN { frame::put(drop_pfn); }
        self.bytes_used.fetch_add(blob.len() as u64, Ordering::Relaxed);
        Ok(used_reserve)
    }
}

impl SwapBackend for Zram {
    fn nr_slots(&self) -> u64 { ZRAM_SLOTS }

    fn alloc_slot(&self) -> Option<u64> { self.state.lock().free_slots.pop() }

    fn store(&self, slot: u64, blob: &[u8]) -> KResult<()> {
        self.store_internal(slot, blob).map(|_| ())
    }

    fn store_with_reserve(&self, slot: u64, blob: &[u8]) -> KResult<Option<usize>> {
        self.store_internal(slot, blob)
    }

    fn add_reserve(&self, class: usize, pfn: usize) -> bool {
        if class >= NCLASS { return false; }
        let mut st = self.state.lock();
        if st.reserve[class].pfn != NO_PFN { return false; }
        st.reserve[class] = FrameRec { pfn, free_mask: full_mask(class) };
        true
    }

    fn load(&self, slot: u64, out: &mut [u8]) -> KResult<usize> {
        let s = slot as usize;
        if s >= ZRAM_SLOTS as usize { return Err(EINVAL); }
        let st = self.state.lock();
        let m = st.slots[s];
        if m.len == 0 { return Err(EINVAL); }
        let n = m.len as usize;
        if out.len() < n { return Err(ENOMEM); }
        let c = m.class as usize;
        if c >= NCLASS { return Err(EINVAL); }
        let fr = st.frames[c].get(m.frame_idx as usize).ok_or(EINVAL)?;
        if fr.pfn == NO_PFN { return Err(EINVAL); }
        let off = m.chunk as usize * CHUNK_SIZE[c];
        // SAFETY: slot owns this chunk while it is allocated (state lock held).
        let src = unsafe { core::slice::from_raw_parts(page_ptr(fr.pfn).add(off), n) };
        out[..n].copy_from_slice(src);
        Ok(n)
    }

    fn free(&self, slot: u64) {
        let s = slot as usize;
        if s >= ZRAM_SLOTS as usize { return; }
        let mut st = self.state.lock();
        let m = st.slots[s];
        let mut drop_pfn = NO_PFN;
        if m.len != 0 {
            drop_pfn = Self::release_chunk(&mut st, m);
            self.bytes_used.fetch_sub(m.len as u64, Ordering::Relaxed);
        }
        st.slots[s] = SlotMeta::EMPTY;
        st.free_slots.push(slot);
        drop(st);
        if drop_pfn != NO_PFN { frame::put(drop_pfn); }
    }

    fn bytes_used(&self) -> u64 { self.bytes_used.load(Ordering::Relaxed) }
}

pub fn create() -> KResult<&'static dyn SwapBackend> {
    let mut slots = Vec::with_capacity(ZRAM_SLOTS as usize);
    slots.resize_with(ZRAM_SLOTS as usize, || SlotMeta::EMPTY);
    let mut free = Vec::with_capacity(ZRAM_SLOTS as usize);
    for s in (0..ZRAM_SLOTS).rev() { free.push(s); }
    // Pre-size the per-class frame tables so growing them never allocates on
    // the swap-out path under memory pressure.
    let frames: [Vec<FrameRec>; NCLASS] = core::array::from_fn(|c| {
        Vec::with_capacity((ZRAM_SLOTS / CHUNKS_PER_FRAME[c] as u64) as usize)
    });
    // Pre-reserve one slab frame per class. This lets the first swap-out run
    // even when the faulting allocation just saw zero free frames: storing
    // into the reserved slab needs no allocation and frees the victim frame.
    let mut reserve = [FrameRec::EMPTY; NCLASS];
    for c in 0..NCLASS {
        if let Some(pfn) = frame::alloc_page() {
            reserve[c] = FrameRec { pfn, free_mask: full_mask(c) };
        }
    }
    let z = Box::leak(Box::new(Zram {
        state: SpinLock::new(State {
            slots: slots.into_boxed_slice(),
            free_slots: free,
            frames,
            reserve,
        }),
        bytes_used: AtomicU64::new(0),
    }));
    Ok(z as &'static dyn SwapBackend)
}
