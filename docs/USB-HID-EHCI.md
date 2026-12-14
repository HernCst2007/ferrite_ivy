# USB HID no hardware real: teclado e mouse (EHCI/UHCI)

Relatório de trabalho. Data: 2026-12-14. Branch: `freeai/ferrite-ivy-kocm`.
Plano e histórico completo: `.superpowers/sdd/2026-12-13-usb-uhci/progress.md`.

## 1. Objetivo

Fazer o teclado e o mouse USB funcionarem no Ferrite rodando na placa real
(H61 / ICH10, apenas EHCI + UHCI), e parar o log infinito do mouse.

Sintomas relatados pelo usuário:

- O teclado USB não respondia.
- O log do mouse aparecia sem parar: cada prompt era seguido de
  `mouse dx=257 dy=257 btn=0`.

## 2. O que estava errado (causas achadas)

1. **Interface HID com `bInterfaceProtocol = 0` era descartada.** O driver
   comparava o protocolo com 1 (teclado) e 2 (mouse). Muitos teclados reais
   (NKRO, gamer) e alguns mouses declaram protocolo 0: o que eles são está
   apenas no Report Descriptor.
2. **Relatório repetido era entregue de novo.** O dispositivo repete o último
   relatório a cada consulta. Para um relatório relativo (delta de mouse), isso
   multiplica o movimento e gera uma linha de log por consulta.
3. **Nenhum `SET_IDLE`.** Sem `SET_IDLE(0)` o dispositivo continua reportando no
   seu ritmo de idle em vez de só na mudança de estado.
4. **Teclado em boot protocol quando o dispositivo numera os relatórios.** Já
   corrigido na rodada anterior (EHCI 2.0): o relatório de um teclado que usa
   Report ID começa pelo byte de ID e o relatório boot de 8 bytes desalinha
   tudo. Agora o driver lê o descritor e fica em report protocol.
5. **`dx=257 dy=257` vinha do offset errado do mouse.** O valor 257 = 0x0101 são
   dois bytes de 1 lido na posição errada do relatório. Com o dedupe ele aparece
   uma vez; os bytes crus (`raw=[..]`) mostram o offset real.

## 3. Arquivos alterados nesta rodada

`git diff --stat` (nada foi commitado):

```
 AGENTS.md                   |   1 +
 kernel/src/usb/ehci.rs      | 222 ++++++++++++++++++++++++++++-------
 kernel/src/usb/hid_parse.rs | 130 ++++++++++++++++++++
 kernel/src/usb/mod.rs       |   7 +
 kernel/src/usb/uhci.rs      |  23 +++
 scripts/verify-parsers.sh   |  56 +++++++++++
```

### `kernel/src/usb/ehci.rs`

- `Kind` passou de `Keyboard` para `Keyboard(Option<KeyboardLayout>)`: guarda o
  layout quando o dispositivo descreve os relatórios, `None` quando só fala
  boot protocol.
- `HidPipe` ganhou `last: [u8; 16]` e `last_len: u8` (último relatório cru).
- `Ehci` ganhou `dbg: bool`; é preenchido com `super::debug()` (flag `usbdbg`).
- `attach_hid` reescrito:
  - sai cedo se `protocol == 0` e não há descritor;
  - chama `set_idle(dev, iface.number)` em toda interface HID;
  - protocolo 1: lê o layout do teclado; se não parsear, cai para
    `SET_PROTOCOL(0)` (boot) e registra sem layout;
  - protocolo 2: mouse como antes;
  - protocolo 0 ou desconhecido: tenta teclado e depois mouse pelo descritor;
    se nada servir, loga `HID interface N (protocol X) not understood`.
- Novos `register_keyboard` e `register_mouse`: criam o device HID, guardam o
  pipe e logam (`layout=(rid, len, n_keys)` no teclado).
- Novo `log_desc`: imprime o descritor cru em linhas de 32 bytes, só com `usbdbg`.
- Novo `keyboard_layout`: `GET_DESCRIPTOR(REPORT)` + `parse_keyboard_report_desc`.
- Novo `set_idle`: `SET_IDLE(0)` (`0x21, 0x0A, 0, 0, iface, 0`), idle infinito.
- `poll_hid`:
  - o comprimento vem do layout (`report_len` do teclado, `MAX_REPORT` no mouse,
    8 no boot);
  - compara o relatório cru com o anterior; se for igual, não loga, não entrega
    e dá `continue` (dedupe do relatório repetido);
  - com `usbdbg`, loga `raw=[..]` apenas quando o relatório muda;
  - teclado: tira o byte de Report ID quando presente e remonta o relatório boot
    de 8 bytes que a camada HID consome.

### `kernel/src/usb/hid_parse.rs`

- Novo `pub struct KeyboardLayout`: `report_id`, `mod_off`, `key_off`, `n_keys`,
  `report_len`.
- Novo `pub fn parse_keyboard_report_desc(desc: &[u8]) -> Option<KeyboardLayout>`:
  percorre o Report Descriptor, acompanha Usage Page, Report Size/Count/ID e
  Usage Min/Max, e acha o byte de modificadores (8 bits, usages 0xE0..0xE7) e o
  array de keycodes (8 bits, 1..=16 slots, usage max >= 0x04).
  `report_len` inclui o byte de Report ID quando o dispositivo numera relatórios.

### `kernel/src/usb/mod.rs`

- Novo `pub(crate) fn debug() -> bool`: verdadeiro quando a cmdline tem `usbdbg`.

### `kernel/src/usb/uhci.rs`

- `IntrPipe` ganhou `last`/`last_len`; `Uhci` ganhou `dbg`.
- `poll_hid` loga `raw=[..]` só quando o relatório muda.
- Só diagnóstico: o UHCI não recebeu o protocolo 0 nem o dedupe.

### `AGENTS.md`

- Nova linha na tabela de flags: `usbdbg` — loga cada Report Descriptor e cada
  mudança de relatório cru (EHCI/UHCI).

### `scripts/verify-parsers.sh`

- Novo teste `hid_boot_keyboard_report_id`: descritor de teclado com Report ID 1
  (`report_len` 9) e o mesmo descritor sem ID (`report_len` 8). Confere
  `mod_off`, `key_off` e `n_keys`.

## 4. Verificações feitas

- **Build release**: exit 0, sem warnings.
- **Testes de parser no host**: 8/8 verdes, incluindo o novo
  `hid_boot_keyboard_report_id`.
- **QEMU** (IvyBridge, ICH9 EHCI, `usb-kbd` + `usb-mouse`, cmdline com `usbdbg`):
  - `ferrite-init: got: hi` e `got: q` — teclado funciona pelo EHCI;
  - `mouse dx=20 dy=10 btn=0` — mouse funciona;
  - **1 linha de mouse** com a imagem nova (antes: infinitas);
  - log: `usb-ehci: hid keyboard ... layout=Some((None, 8, 6))`,
    `usb-ehci: mouse layout rid=None btns=5 x=(8,8b) ...`.
- **Imagem final regravada**: `build\ferrite-usb.img`, 16.777.216 bytes,
  14/12 12:55, `cmdline.txt` = `console=ttyS0 fbcon usbdbg`;
  `build\ferrite.iso` 16.824.320 bytes. Kernel release
  SHA256 `515bb9c4f4421d7f6fd5f7f6cb38c9a4a7ab2cda3d034ab49b07800e1c3def8e`.
- **Não verificado**: o hardware real. O QEMU não reproduz low-speed, BIOS
  legacy, nem os tempos da spec.

## 5. Rodadas anteriores (contexto)

- **UHCI 1.1**: detecção PCI (`0x0c0300`), control transfers, enumeração,
  teclado e mouse com poll por GET_REPORT, chave HID única por controlador.
- **EHCI 2.0**: o EHCI deixou de ser apenas parado e ganhou driver (root hub, TT
  splits, descritores de 64 bits, reset de porta com handshake, HID por
  GET_REPORT). Teclado passou a usar report protocol quando o dispositivo
  numera relatórios.
- **Flag `usbdbg`**: dump do descritor cru e de cada mudança de relatório; sem a
  flag o log é igual ao de produção.

## 6. Como reproduzir

```sh
# build
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/windows/build.ps1 -Release

# testes de parser (precisa do PowerShell no Windows)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File build/run-vp.ps1

# imagem do pendrive
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/windows/mkiso.ps1

# QEMU com EHCI + teclado + mouse
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/windows/boot.ps1 -Cpu IvyBridge -Kernel target/x86_64-unknown-none/release/ferrite -Initrd build/initramfs.cpio -Append "console=ttyS0 fbcon usbdbg" -QemuExtra "-usb -device usb-kbd,bus=usb-bus.0 -device usb-mouse,bus=usb-bus.0"
```

## 7. Pendências

1. **Teste na H61 real.** Gravar `build\ferrite-usb.img` no pendrive e fotografar
   o começo da tela (só há tela, sem serial). Procurar:
   - `usb-ehci: hid keyboard dev=.. layout=Some((..))` — o teclado foi achado;
   - `usb-ehci: HID interface N (protocol X) not understood` — o teclado ainda
     não é reconhecido;
   - `usb-ehci: hid dev=.. raw=[..]` — os bytes crus dizem o offset real do
     mouse (de onde vem `dx=257 dy=257`).
2. Se o teclado não aparecer, instrumentar `parse_hid_interfaces` e a
   enumeração do hub.
3. Se o mouse errar o eixo, corrigir `parse_mouse_report_desc` com os bytes crus
   e regravar a imagem.
4. Rodar `build/regression.ps1` (7 cenários) quando o comportamento estabilizar.
5. Nada foi commitado. A árvore tem 6 arquivos modificados e 3 arquivos não
   rastreados (`Ps2-kbc.png`, `rufus.com`,
   `ajustes-finais-na-asteria-v2-0-0.json`).
