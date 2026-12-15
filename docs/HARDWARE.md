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

## ISO live (UEFI) com teclado e mouse

O pendrive e' gravado a partir de um ISO UEFI-only (ISO9660 + El Torito EFI)
que embute uma imagem FAT16 com o loader, o kernel **release**, o initramfs e a
linha de comando do kernel. Tudo e' gerado sem ferramentas externas:

```powershell
powershell -File scripts\windows\build.ps1 -Release    # kernel release (obrigatorio: o ISO nao usa o debug)
powershell -File scripts\windows\mkinitramfs.ps1      # build\initramfs.cpio (/init interativo)
powershell -File scripts\windows\mkiso.ps1            # build\ferrite-usb.img + build\ferrite.iso
```

Grave **build\ferrite.iso** no pendrive com o Rufus em modo **DD** (ou use
**build\ferrite-usb.img**, que e' a mesma carga utile sem o embrulho ISO).
Depois de alterar o kernel, rode `mkiso.ps1` de novo: o ISO carrega uma copia
do binario.

Teste antes de gravar no pendrive (OVMF, igual ao firmware da placa):

```powershell
powershell -File scripts\windows\boot-iso.ps1 -Until "USERSPACE" -Hmp "sendkey w;sendkey h;sendkey i;sendkey c;sendkey h;sendkey spc;sendkey s;sendkey h;sendkey ret" -Then "bin/sh"
```

O que funciona:

- **Teclado PS/2 (i8042)**: o driver em `kernel/src/arch/ps2.rs` converte os
  scancodes set 1 e alimenta o console TTY; as teclas aparecem na tela
  (fbcon) e no serial. O `/init` e' um pequeno shell (`docs/SHELL.md`):
  recebe a linha pronta do TTY e a executa (`which sh` responde `/bin/sh`).
- **Mouse PS/2**: vira um evdev (`/dev/input/eventN`, `PS/2 Generic Mouse`). O
  `/init` nao le o mouse: o console nao redesenha a linha, entao um evento
  impresso durante a digitacao quebraria a linha ecoada.
- **Teclado e mouse USB (EHCI)**: o driver em `kernel/src/usb/ehci.rs` agenda o
  endpoint de interrupcao de cada HID na lista periodica do EHCI (splits para
  dispositivos full-speed atras do transaction translator do hub) e alimenta o
  `evdev` (`EHCI HID Keyboard`, `EHCI HID Mouse`); validado no QEMU com
  `usb-kbd`/`usb-mouse`.
- **Boot sem ninguem digitando**: apos 5 minutos sem entrada o `/init` sai
  com status 0 e o kernel desliga limpo (`QEMU_EXIT=1`); `q` sai na hora.

O console e' a unica saida do `/init`: o prompt, o eco e a saida dos
comandos (`ferrite-init> which sh` / `/bin/sh`) saem na tela e no serial. Por
isso nada mais e escrito no console durante a digitacao -- nem o mouse, nem os
dumps por report do USB. Para ver esses dumps (diagnostico USB), acrescente
`ferrite.verbose` em `EFI\ferrite\CMDLINE.TXT` dentro da imagem FAT16 e
regrave o pendrive; a linha de comando tambem pode ser trocada no boot pelo
loader.

Layout do teclado: o padrao e' US. Para o teclado brasileiro, acrescente
`ferrite.kbd=abnt2` ao mesmo `CMDLINE.TXT`; PS/2 e USB HID usam a mesma
tabela (`kernel/src/kbd.rs`, copiada do `br-abnt2.map`), com AltGr no terceiro
nivel (`¹²³£¢¬§ªºµ°`), `ç`/`Ç`, `´`/`~`/`^` e as teclas `/ ?` e `\ |`.

Rede: o `/init` tem `curl` para `http://` (sem TLS). Para a interface
subir no boot, acrescente `ip=dhcp` ao `CMDLINE.TXT`; o DHCP grava o
nameserver em `/etc/resolv.conf` e o `curl` resolve nomes sozinho. A placa do
alvo e' Gigabit Intel (driver `igc`); no QEMU o teste usa `virtio-net-pci`.

Limites conhecidos:

- O ISO e' **somente UEFI** (nao ha entrada BIOS/CSM).
- `curl` nao fala `https`: nao existe pilha TLS no kernel nem no initramfs.
  Baixar de GitHub/GitLab exige o passo de TLS.
- A fonte do fbcon cobre so' ASCII (`0x20..=0x7e`): com `ferrite.kbd=abnt2` as
  teclas acentuadas chegam como bytes Latin-1 corretos no tty/serial, mas na
  tela aparecem em branco ate' a fonte ganhar o bloco `0x80..0xff`.
- No BIOS o caminho de entrada e' **PS/2** ("Legacy USB Support"): teclado e
  mouse USB so aparecem como teclado/mouse PS/2. No kernel o caminho e'
  **USB/EHCI** (a placa H61 so tem EHCI; dispositivos full-speed sao
  alcancados por splits atras do transaction translator do hub RMH). A
  validacao no hardware real (H61 + RMH) ainda esta pendente.
- O `screendump` do QEMU mostra o console do firmware: depois do loader mudar
  o modo GOP, o kernel escreve no framebuffer linear (2560x1600 no QEMU), que
  o `screendump` do QEMU nao captura.
## Verifying on QEMU (TCG, no KVM)

```powershell
powershell -File scripts\windows\mkinitramfs.ps1   # build\initramfs.cpio with /init
powershell -File scripts\windows\boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "init exited"
powershell -File scripts\windows\boot.ps1 -Cpu max -Kernel target\x86_64-unknown-none\release\ferrite -Initrd build\initramfs.cpio -Until "init exited"
# video evidence (fbcon is opt-in, hence -Append):
powershell -File scripts\windows\boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Append "console=ttyS0 fbcon" -Until "USERSPACE" -Shot build\fb.ppm
# digitacao intacta com mouse USB + teclado USB (e dumps HID so no verbose):
powershell -File scripts\windows\usb-terminal.ps1
```

Expected serial: `initramfs: 1 entries`, `ferrite-init: hello from Linux ABI`,
`ferrite: init exited with status 0x0`, `QEMU_EXIT=1`. Without an initramfs the
kernel prints `init ausente ou nao executavel; desligando` and powers off
cleanly instead of panicking. The screendump is a 1280x800 PPM (>3 MB) with
37 distinct RGB triples (background + the fbcon palette).

Two places where QEMU TCG is less capable than Ivy Bridge silicon, both
guarded so the same kernel binary works on both:

- `CPUID.1:ECX[24]` (TSC-deadline) is missing under TCG, so `irq.rs` detects
  it and switches to a calibrated 1 kHz periodic LAPIC timer
  (`arm_periodic`); real Ivy Bridge keeps the TSC-deadline path.
- QEMU's `IvyBridge` model does not expose PCID, so `CR4.PCIDE` stays 0 and
  `switch_to_kernel_mm` must not set CR3 bit 63 (`CR3_NOFLUSH`): it now does
  so only when `paging::has_pcid()`. Writing CR3[63] with PCIDE=0 is #GP on
  real hardware and wedged the guest at `mov cr3` on TCG.

## What each guard protects

- `HAS_AVX2` (`kernel/src/mm/frame.rs`, CPUID.7.0:EBX[5]): without it,
  `zero_huge_hybrid` executes `vmovntdq` on any 2 MiB anonymous fault → `#UD`.
- `STAC`/`CLAC` (`kernel/src/mm/uaccess.rs`, CR4 bit 21): without it, every
  user copy (`write(2)`, `read(2)`, …) faults with `#UD` on SMAP-less CPUs,
  even though the kernel only sets CR4.SMAP when the CPU supports it.
- INVPCID already had a CR3-reload fallback (`mm/paging.rs`), so Ivy Bridge
  (PCID yes, INVPCID no) boots unchanged.
