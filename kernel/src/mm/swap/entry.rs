//! Swap entry encoding for non-present PTEs.
//!
//! Layout (P = 0):
//!   bit 11            SW_SWAP      — marker
//!   bits 12..52       slot index   — index into the SwapBackend's slot space
//!   bit  1            (reserved)   — swap type / soft-dirty (future: multiple devices)
//!   all other bits    0
//!
//! Distinguished from:
//!   PROT_NONE  — P=0, SW_PROTNONE (bit 9) set, frame kept in bits 12..52
//!   empty PTE  — value == 0
//!   MMIO       — P=1, SW_MMIO (bit 10) set

use crate::mm::paging::{ADDR_MASK, P};

pub const SW_SWAP: u64 = 1 << 11;
/// Mask for the slot index stored in bits 12..52 (same field as a PFN).
pub const SLOT_MASK: u64 = ADDR_MASK; // 0x000f_ffff_ffff_f000
pub const MAX_SLOTS: u64 = SLOT_MASK >> 12; // 2^40

/// Build a non-present swap-entry PTE holding `slot`.
#[inline]
pub fn make_swap_entry(slot: u64) -> u64 {
    debug_assert!(slot < MAX_SLOTS, "swap slot out of range");
    SW_SWAP | ((slot << 12) & SLOT_MASK)
}

/// True iff `pte` is a swap entry (P=0, SW_SWAP set, SW_PROTNONE clear).
#[inline]
pub fn is_swap_entry(pte: u64) -> bool {
    (pte & P) == 0 && (pte & SW_SWAP) != 0
}

/// Extract the slot index from a swap-entry PTE.
#[inline]
pub fn swap_entry_slot(pte: u64) -> u64 {
    debug_assert!(is_swap_entry(pte));
    (pte & SLOT_MASK) >> 12
}
