# Driver UHCI 1.1 para teclado e mouse USB na H61 - design

## Intencao e por que

O hardware alvo (i5-3570 / H61, ICH10) expoe **2x UHCI 1.1 + 1x EHCI 2.0** e **nenhum xHCI**.
O Ferrite so tem driver xHCI, entao hoje nao existe qualquer USB funcional nessa maquina.
Os unicos perifericos do usuario sao USB (teclado e mouse, ambos low-speed), e a rota
"BIOS Legacy USB Support => emulacao PS/2" esta morta: o i8042 da placa responde `0xFF`
em 0x64 (barramento flutuando => controlador inerte), confirmado na foto do boot real.

O caminho do OSDev para I8042 diz o mesmo: *inicializar os controladores USB e desligar o
Legacy Support antes de tocar no PS/2*. Ou seja, o que falta e exatamente o driver USB.

Objetivo: **teclado e mouse USB funcionando no hardware real**, entregues como
`build/ferrite-usb.img` (pendrive UEFI), com o driver validado em QEMU antes de o usuario
gravar o pendrive.

## Objetivos

- Driver UHCI 1.1 minimo no kernel: enumeracao + HID boot (teclado e mouse) por **polling**.
- Input funcional: eventos em `/dev/input/eventN` (evdev) **e** eco de tecla no console.
- Reaproveitar a camada HID que ja existe (tabelas de keycode, parser de report descriptor).
- Validar em QEMU (`ich9-usb-uhci1/2`, topologia identica a H61) antes do hardware real.
- Zero regressao no caminho xHCI existente.

## Nao-objetivos

- EHCI como host, OHCI, xHCI novo, hubs USB, MSC/UVC over USB, OTG, loader de modulos.
- Refatorar o core xHCI em "transporte USB generico".
- Suporte a dispositivos high-speed (o pendrive e lido pelo firmware UEFI, antes do kernel).
- Consertar o i8042 (fora de escopo: nenhum PS/2 na maquina, e a rota PS/2 esta morta).

## Restricoes

- Sem dependencias novas; kernel `no_std`; sem alocacoes dinamicas por transferencia.
- Sem roteamento INTx generico de PCI no kernel => **polling** (decisao ja tomada antes).
- Log do kernel em texto puro (AGENTS.md): identificadores em ingles, sem ANSI.
- `/init` nao atendido continua saindo 0 (timeout de 5 min).
- Nada de push no remoto sem pedido explicito; build local apenas.
- Nao mexer no `PCI_BLOCKLIST` (AGENTS.md).

## Abordagens consideradas

| # | Abordanca | Trade-off | Veredito |
|---|---|---|---|
| A | BIOS "Legacy USB Support" => PS/2 | Zero codigo, mas depende do i8042, que esta inerte (0xFF) nesta placa | **Descartada** |
| B | Driver UHCI 1.1 proprio no kernel | ~500-700 linhas; eh o hardware real; Linux e SeaBIOS provaram o caminho; QEMU tem modelo identico | **Escolhida** |
| C | Driver EHCI | EHCI nao fala com low-speed: depende do companion (UHCI). So complements B | Descartada |
| D | Portar o driver UHCI do Linux | ~5k linhas, GPL, desproporcional ao objetivo | Descartada |
| E | Refatorar xHCI em transporte generico | Mais elegante, mas arrisca o caminho xHCI que ja funciona e e muito maior que o necessario (YAGNI) | Descartada |

Por que B vence: e a unica opcao que resolve o problema real com o menor diff, e o unico
caminho que OSDev, Linux e SeaBIOS convergem.

## O que muda

### 1. `kernel/src/usb/uhci.rs` (novo, autossuficiente)

**Deteccao** - PCI class `0x0C03` (subclass `0x00`/`0x01` = UHCI 1.0/1.1).
- Habilitar o device: `PCI_COMMAND |= 0x5` (I/O Space + Bus Master). O `pci::Dev::enable()`
  atual usa `0x6` (memoria + bus master) e **nao** habilita I/O => o UHCI precisa do proprio
  ajuste.
- Base de E/S: **nao fixar BAR**. SeaBIOS usa BAR4 e o QEMU registra os 0x20 bytes no BAR4;
  o Linux usa o primeiro BAR de E/S. Implementacao: sondar cada BAR de E/S e validar com
  **PORTSC bit 7** (sempre 1; `0xFFFF` = registro inexistente) - mesma heuristica do
  `uhci_count_ports()` do Linux. Assim o driver funciona nos dois.

**Init do controlador** (ordem do SeaBIOS, `src/hw/usb-uhci.c`):
1. `USBLEGSUP` no **config space PCI offset 0xC0** <- `0x8f00` (limpa bits R/WC: desliga a
   emulacao legada/SMI do BIOS; nao habilita PIRQ, porque usamos polling).
2. `USBCMD = HCRESET`, espera, `USBINTR = 0`, `USBCMD = 0`.
3. Frame list: 1024 entradas x 4 B, pagina de 4 KB alinhada, `FLBASEADD`; `SOF = 0x40`; `FRNUM = 0`.
4. `USBCMD = RS | CF | MAXP` (0xC1).

**Schedule** - QH obrigatorio (`element` = TD, `link` = proximo QH). Uma unica cadeia de QH;
os 1024 entries da frame list apontam para ela => poll de 1 ms.

**Portas** - `PORTSC1`/`PORTSC2`: `CCS` (conectado), `LSDA` (low-speed). Reset: `PR=1`
-> 50 ms -> `PR=0` -> 10 ms -> `PE=1`. Quantidade de portas via bit 7.

**Transferencia de controle** - SETUP + DATA(s) + STATUS em um QH:
- SETUP = DATA0; primeiro pacote de dados = DATA1, alternando; STATUS = DATA1 na direcao oposta.
- O UHCI **nao** alterna o toggle sozinho: o host mantem o estado por endpoint.
- Low-speed: `TD_CTRL_LS` (bit 26) em todo TD e **MPS = 8 bytes** (o wiki do OSDev e o Linux
  highlight: 7 no campo de tamanho para low-speed).
- Campo de tamanho do token = `(maxpkt - 1) << 21` (tamanho do *pacote*, nao da transferencia).
- `uhci_explen(n)`, PIDs `0x2D`/`0x69`/`0xE1`.

**Enumeracao** - `SET_ADDRESS`, `GET_DESCRIPTOR(device)`, `GET_DESCRIPTOR(config)`,
`SET_CONFIGURATION`. Endereco USB 1..127 por controlador.

**HID** - `SET_PROTOCOL`, `SET_IDLE(0)`; endpoint Interrupt IN com um TD re-armado a cada
frame; o poll le o status do TD (`ACTIVE` limpo, sem bits de erro) e entrega o report.
O toggle do endpoint so avanca em transferencia bem-sucedida (NAK nao avanca).

### 2. `kernel/src/usb/hid.rs` (gancho neutro de transporte)

Mudanca minima, sem mexer no caminho xHCI:
- Chave de identificacao do dispositivo HID passa de `(slot, dci)` para um `u32` com
  discriminador de transporte: `(transport << 16) | (dev << 8) | ep`
  (xHCI: transport 1, dev = slot, ep = dci; UHCI: transport 2, dev = endereco USB, ep = endpoint).
  Isso evita colisao entre slot xHCI e endereco UHCI.
- Extrair de `attach()` a parte que monta o `InputDevice` e registra o `HidInst` para duas
  funcoes `pub(crate)`: `keyboard_device(...)` e `mouse_device(..., layout)`.
- `pub(crate) fn feed_report(key: u32, data: &[u8])` -> chama o `on_hid_report` existente
  (que ja decodifica teclado boot de 8 bytes, mouse pelo `MouseLayout`, CapsLock e eco VT).
- `HID_TO_KEY`, `MOD_KEYS` e `hid_to_vt_bytes` viram `pub(crate)` (reuso, sem duplicar tabela).
- `hid_parse::parse_mouse_report_desc` / `MouseLayout` ja sao `pub`: o driver UHCI busca o
  report descriptor pelo endpoint de controle e parseia com o codigo existente.

### 3. `kernel/src/usb/mod.rs` + `kernel/src/main.rs`

- `pub mod uhci;` e `usb::uhci::init()` chamado depois de `task::kthread::init()`
  (o driver cria uma kthread de poll).

### 4. `kernel/src/arch/ps2.rs`

- Incluir o status lido de 0x64 na linha `ps2:` (1 linha de diagnostico) para o proximo
  boot real distinguir "i8042 inerte" de "i8042 presente".

### 5. `tests/initramfs/init.rs`

- `IDLE_MS`: 30 s -> 5 min, para o usuario digitar com calma no teste do hardware real
  (boot nao atendido continua saindo 0).

### 6. Artefato

- `build/ferrite-usb.img` reconstruido (16 MiB, FAT16, bootavel UEFI) com o kernel novo.

## Verificacao

1. **Build**: `cargo build --release` limpo; build `--features lockdep` sem warning novo.
2. **QEMU - UHCI**: `-device ich9-usb-uhci1` + `-device usb-kbd,bus=uhci1.0` +
   `-device usb-mouse,bus=uhci1.0`; `sendkey` via HMP => eco de tecla no console;
   evento de mouse => `/dev/input/eventN`.
3. **QEMU - UHCI 2 controladores**: `ich9-usb-uhci1` e `ich9-usb-uhci2`, um dispositivo em
   cada, para exercitar o enderecamento por controlador.
4. **Regressao**: os 6 cenarios de `build/regression.ps1` (IvyBridge idle, `-cpu max`, sem
   initrd, evidencia de video, ISO mouse/teclado) continuam verdes (`QEMU_EXIT=1`).
5. **Hardware real**: usuario grava `build/ferrite-usb.img` no pendrive e boota na H61.
   Criterio de sucesso: linhas `usb-uhci:` no log com os 2 controladores, o teclado e o mouse
   enumerados, eco de tecla no console e cursor/movimento do mouse.

## Riscos e mitigacoes

| Risco | Mitigacao |
|---|---|
| BAR de E/S inesperado na placa | Sondar todos os BARs + validacao PORTSC bit 7 (funciona em QEMU e no hardware) |
| Firmware deixou o EHCI rodando e "segurando" as portas | Parar o EHCI (USBCMD sem RS) e marcar as portas como companion (PORTSC bit 13 = owner), como o SeaBIOS faz |
| Mouse sem boot protocol | Reaproveitar o report descriptor + `hid_parse` (caminho que o xHCI ja usa), com fallback boot de 3 bytes |
| Teclado em porta sem companion | Na ICH10 todas as 6 portas tem companion; o log mostra CCS por porta/controlador |
| Timing de reset de porta | 50 ms com `PR` + 10 ms depois de soltar, conforme spec/SeaBIOS/wiki |
| i8042 inerte | Sem fallback PS/2: se o UHCI falhar, o teclado nao volta por outra via (risco assumido e conhecido) |
| QEMU != hardware | Topologia identica (`ich9-usb-uhci1/2`); o hardware real so e verificado pelo usuario no boot |

## O que fica para o implementador

- Ordem de implementacao: (1) `uhci.rs` com deteccao + init + portas, (2) controle de
  transferencia, (3) enumeracao, (4) HID + poll, (5) hook em `hid.rs`, (6) wiring,
  (7) `/init` 5 min, (8) testes QEMU, (9) regressao, (10) `.img` novo + commit local.
- Cada etapa com log proprio (`usb-uhci:`) para o boot real ser diagnosticavel.
