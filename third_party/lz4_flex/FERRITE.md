# ferrite changes to lz4_flex 0.11.5

Vendored from the upstream 0.11.5 crate for the zram swap backend
(`kernel/src/mm/swap/zram.rs`).

- `FERRITE.md`: this note.
- `Cargo.toml`: trimmed to the block codec used by ferrite. The optional
  `twox-hash` dependency for the frame format is removed; ferrite does not
  enable `frame`, and the kernel disables default features (`no_std` + `alloc`
  block API only).

- `block/hashtable.rs`, `block/compress.rs`: added `HashTable4KU16Ref` and
  `compress_into_with_table()` so reclaim can compress with a caller-provided
  4K hash table and no heap allocation (upstream `compress_into` allocates the
  table with `vec!`, which fails under the memory pressure reclaim runs in).
