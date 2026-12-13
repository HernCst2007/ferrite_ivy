# Design: ISO live UEFI + teclado/mouse PS/2 (i5-3570 / H61)

Data: 2026-12-13
Branch: freeai/ferrite-ivy-kocm

## Objetivo

Gerar um ISO que sobe no i5-3570 (UEFI, placa Intel H61) por pendrive, e que
nesse boot tenha **teclado e mouse funcionando**: tecla digitada aparece na tela
e no serial; movimento/botao do mouse aparece no console.

Fora de escopo agora: instalador em disco (fica para depois), GPU/Wayland,
compositor grafico/cursor desenhado na tela.

## Estado atual (por que precisa de trabalho)

- Placa H61 tem **so EHCI (USB 2.0)** (`VEN_8086&DEV_1C2D/1C26`); o kernel tem
  **so xHCI**. Sem driver EHCI/UHCI, nenhum dispositivo USB e' enumerado.
- O kernel **nao tem driver PS/2 (i8042)**.
- `/init` do initramfs so imprime uma linha e dorme: nao ha shell nem consumidor
  de `/dev/input/eventN`, entao mesmo com driver nao haveria o que testar na tela.
- `fbcon` e' opt-in no cmdline (`fbcon` ou `console=tty0`); o loader UEFI passa
  `efifb=` e o console de tela funciona no hardware real.
- O console TTY (`kernel/src/tty.rs`) ja tem line discipline com ECHO e
  `console_feed_bytes()`; o driver USB HID ja usa esse caminho.
- `input::register()` cria `/dev/input/eventN`, e `EVIOCGBIT` ja e' implementado.

## Decisoes

1. **Driver PS/2 (i8042)** em `kernel/src/arch/ps2.rs`, em vez de escrever um
   driver EHCI. Motivos: menor codigo; o H61 tem controlador PS/2 no LPC;
   teclado/mouse USB normalmente aparecem como PS/2 quando o BIOS tem
   "Legacy USB Support" ligado; e' testavel de forma automatica no QEMU
   (PS/2 e' o padrao do q35, e da' para injetar tecla/mouse pelo QMP).
   Risco assumido: se o BIOS nao fizer emulacao legacy em modo UEFI, so um
   teclado/mouse PS/2 fisico funciona; nesse caso o caminho seguinte e' EHCI
   (registrado como trabalho futuro).

2. **Teclado** converte scancode set 1 (traducao ligada explicitamente pelo
   driver, config bit 6 do i8042) em:
   - ASCII/controle -> `tty::console_feed_bytes()` (digitar aparece na hora, com
     ECHO do kernel, na tela e no serial);
   - (fora do escopo desta entrega) eventos `KEY_*` -> `input::register()`: o
     aceite e' o eco no console TTY, nao um `/dev/input/eventN` de teclado; o
     mouse continua evdev-only. Teclado evdev fica como trabalho futuro.

3. **Mouse** gera apenas evdev (`REL_X`, `REL_Y`, `BTN_LEFT/RIGHT/MIDDLE`); nada
   de cursor desenhado. O `/init` le e imprime os eventos.

4. **`/init` interativo** (Rust `no_std`, syscalls cruas, sem libc):
   abre `/dev/tty`, imprime prompt, le linhas e as ecoa de volta; encontra o
   mouse varrendo `/dev/input/event0..7` com `EVIOCGBIT(0)` e usando o primeiro
   com `EV_REL`; `poll()` nos dois fds. Sai com `exit_group(0)` em `Ctrl-D` ou
   na tecla `q` na linha de comando, mantendo o boot anterior (hello + status 0)
   quando nao ha entrada. Um `nanosleep` inicial curto preserva a janela de
   screendump usada no aceite de video.

5. **ISO UEFI** gerado por `scripts/windows/mkiso.ps1`:
   - FAT16 (`efiboot.img`) com `\EFI\BOOT\BOOTX64.EFI` (loader) e
     `\EFI\ferrite\{ferrite,initramfs.cpio,cmdline.txt}`;
   - `build/ferrite.iso`: ISO9660 + El Torito (entrada EFI apontando para a FAT);
   - `build/ferrite-usb.img`: a mesma FAT, para Rufus/Etcher em modo DD.
   - `cmdline.txt`: `console=ttyS0 fbcon`.
   - Kernel de **release** (3,7 MB) e sem debug info, nao o debug de 61 MB.

6. **Sem dependencia nova**: nada de xorriso/oscdimg; o gerador e' PowerShell puro
   (mesmo estilo de `mkinitramfs.ps1`), e a validacao usa o OVMF que ja vem no QEMU.

## Arquivos

- Create: `kernel/src/arch/ps2.rs` (~350 linhas: i8042, teclado set 1, mouse 3 bytes)
- Modify: `kernel/src/arch/mod.rs` (pub mod ps2), `kernel/src/main.rs` (`ps2::init()`),
  `kernel/src/irq.rs` (rotas GSI 1/12 e dispatch `IRQ_BASE+1`/`+12`)
- Rewrite: `tests/initramfs/init.rs` (shell minimo + leitor evdev de mouse)
- Create: `scripts/windows/mkiso.ps1`
- Modify: `scripts/windows/boot.ps1` (opcao `-Iso`, ou um harness separado para OVMF+cdrom)
- Modify: `docs/HARDWARE.md` (secao do ISO e do PS/2, com o risco de Legacy USB)

## Aceite

1. Build: `build.ps1 -Release` e `cargo build --features lockdep` exit 0.
2. ISO em OVMF: `qemu -cdrom build/ferrite.iso` chega a `initramfs: 1 entries`,
   `ferrite-init:` prompt na tela e no serial.
3. Teclado: QMP `input-send-event` (ou HMP `sendkey`) de `h`, `i`, `ret`; o
   serial mostra `hi` ecoado e a linha devolvida pelo shell.
4. Mouse: QMP `input-send-event` com `rel x=10,y=-5` + botao; o serial mostra
   `mouse dx=10 dy=-5 btn=...`.
5. Regressao: `-cpu IvyBridge` sem initrd continua `init ausente ... QEMU_EXIT=1`;
   `-Shot` continua gerando PPM com >8 cores.
6. Hardware real: pendrive gravado com Rufus (DD) sobe em UEFI, teclado digita e
   mouse imprime eventos **se** o BIOS expuser o PS/2 (a confirmar no PC).

## Riscos

- **Legacy USB Support**: sem ele, teclado/mouse USB nao chegam ao i8042 em modo
  UEFI. Mitigacao: testar com periferico PS/2 fisico; senao, driver EHCI depois.
- ISO e' **UEFI-only** (El Torito EFI). BIOS legado nao sobe.
- `mouse events` provam o caminho, nao um cursor na tela.
- Formato de scancode varia por firmware; o driver fixa set 1 traduzido e
  reconfigura o controlador, o que cobre BIOS/UEFI modernos.
