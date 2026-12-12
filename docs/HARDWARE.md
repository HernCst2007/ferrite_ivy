# Supported hardware levels

Ferrite ships in two build profiles. The default (`.cargo/config.toml`) is
**x86-64-v2**, which boots on Ivy Bridge and later; the upstream x86-64-v3
profile remains available explicitly and does not regress.

| Profile | CPUs | AVX2 2 MiB zeroing | `stac`/`clac` | Notes |
|---|---|---|---|---|
| `x86-64-v2` (default) | Ivy Bridge+ (i5-3570: AVX, SSE4.2, x2APIC, TSC-deadline, XSAVEOPT, PCID) | runtime-detected: `rep stosb` fallback (`frame::HAS_AVX2`) | gated on CR4.SMAP (`STAC`/`CLAC` macros in `mm/uaccess.rs`) | no AVX2/BMI2/FMA emitted by LLVM |
| `x86-64-v3` | Haswell+ (incl. Raptor Lake) | AVX2 `vmovntdq` streaming (unchanged) | executed when SMAP is on (unchanged) | full `--config` flag set below |

The vDSO (`vdso/build.sh`) is built `x86-64-v2` in both profiles: it is small
ring-3 code that is correct on v3 hardware and avoids a second knob.

## Building

Requires the pinned toolchain targets on `nightly-2026-10-11`
(`rust-toolchain.toml`): `x86_64-unknown-none` for the kernel, plus
`x86_64-unknown-linux-gnu` for the vDSO and the test `/init`:

```sh
rustup target add x86_64-unknown-none x86_64-unknown-linux-gnu --toolchain nightly-2026-10-11
cargo build            # x86-64-v2 (default)
cargo build --release
```

x86-64-v3 build (RUSTFLAGS *replace* the config flags, so the full set is
required):

```sh
cargo build --release --config 'target.x86_64-unknown-none.rustflags=["-C","relocation-model=static","-C","code-model=kernel","-C","force-frame-pointers=yes","-C","target-cpu=x86-64-v3"]'
```

Windows host (no WSL/KVM): `scripts/windows/build.ps1` puts Git's `sh` on PATH
and falls back to `rust-lld -flavor gnu` for the vDSO link.

## GPU

NVIDIA Fermi (GeForce G210, CC 1.2) is **not supported**: the OpenRM 620.x
layer never drove it, and this port does not change that. On such hardware the
only display is the firmware framebuffer (`fbcon`, `efifb=`); there is no
GOP/DRM desktop, Wayland, or CUDA. `--features nvidia` / `nvdriver` remain
Haswell+/RTX-class builds only.

## Verifying on QEMU (TCG, no KVM)

```powershell
powershell -File scripts\windows\mkinitramfs.ps1   # build\initramfs.cpio with /init
powershell -File scripts\windows\boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "init exited"
powershell -File scripts\windows\boot.ps1 -Cpu max -Kernel target\x86_64-unknown-none\release\ferrite -Initrd build\initramfs.cpio -Until "init exited"
```

Expected serial: `initramfs: 1 entries`, `ferrite-init: hello from Linux ABI`,
`ferrite: init exited with status 0x0`, `QEMU_EXIT=1`. Without an initramfs the
kernel prints `init ausente ou nao executavel; desligando` and powers off
cleanly instead of panicking.

## What each guard protects

- `HAS_AVX2` (`kernel/src/mm/frame.rs`, CPUID.7.0:EBX[5]): without it,
  `zero_huge_hybrid` executes `vmovntdq` on any 2 MiB anonymous fault → `#UD`.
- `STAC`/`CLAC` (`kernel/src/mm/uaccess.rs`, CR4 bit 21): without it, every
  user copy (`write(2)`, `read(2)`, …) faults with `#UD` on SMAP-less CPUs,
  even though the kernel only sets CR4.SMAP when the CPU supports it.
- INVPCID already had a CR3-reload fallback (`mm/paging.rs`), so Ivy Bridge
  (PCID yes, INVPCID no) boots unchanged.
