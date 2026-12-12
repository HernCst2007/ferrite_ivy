# Port do Ferrite para x86-64-v2 (Ivy Bridge) e bring-up de userspace — design

**Data:** 2026-12-12
**Alvo de teste:** QEMU emulando `-cpu IvyBridge` (TCG, sem KVM) e `-cpu max` (v3)
**Repo base:** `github.com/lxe/ferrite` @ `1220426`

## Intenção e por quê

O Ferrite exige `x86-64-v3` (AVX2/BMI2/FMA) e foi validado em Raptor Lake +
RTX 5090. A máquina do usuário é um **i5-3570** (Ivy Bridge: AVX, F16C, SSE4.2,
x2APIC, TSC-deadline, XSAVE/OSXSAVE/XSAVEOPT, PCID; **sem** AVX2/BMI2/FMA/SMAP/
INVPCID) com **GeForce G210** (Fermi, CC 1.2).

O kernel tem ABI Linux completa, unpacker de initramfs newc e `/init` como
caminho padrão. O objetivo é fazer isso funcionar de fato nesse nível de CPU:
um binário ELF Linux estático executa, faz syscalls, e o kernel o encerra
limpo — não apenas "chega até o estágio USERSPACE".

## Objetivos

- Build com `target-cpu=x86-64-v2` sem `#UD` e sem AVX2 emitido pelo LLVM.
- Caminho AVX2 explícito (zeragem de 2 MiB) protegido por detecção em runtime.
- `stac`/`clac` condicionados a CR4.SMAP (Ivy Bridge não tem SMAP).
- `/init` estático em initramfs newc executa, escreve no serial e encerra com
  status 0; sem initramfs, o kernel imprime mensagem clara e desliga limpo.
- Boot verificado em `-cpu IvyBridge` (TCG) e build v3 verificado em `-cpu max`.
- Vídeo verificado por `screendump` (PPM 1280x800 com conteúdo), além do serial.
- Nenhuma regressão para hardware v3.

## Não-objetivos

- GPU NVIDIA (Fermi 1.2 nunca será suportada por OpenRM 620.x), Wayland, desktop,
  OpenGL/Vulkan. No hardware real o vídeo se limita ao framebuffer que o firmware
  entregar (`efifb=`); sem GOP, sem tela.
- Bare metal. Sem mitigação de side-channel, bootloader escrevendo em ESP,
  GPU/rede sem driver e nenhuma recuperação se o boot quebrar o Windows.
- Testes ABI diferenciais (`compare.sh`), selfhost, CUDA, USB, áudio: exigem host
  Linux com KVM e não podem rodar aqui.
- Drivers desta placa-mãe (rede fica virtio-net).

## Restrições

- Host **Windows 10 IoT**, sem WSL, sem admin, sem KVM → QEMU em TCG (lento).
- Toolchain `nightly-2026-10-11`; falta o target `x86_64-unknown-linux-gnu`
  (necessário para o vDSO e para o init) — instalar no toolchain fixado.
- `kernel/build.rs` chama `sh ../vdso/build.sh`; o `sh` está em
  `C:\Program Files\Git\usr\bin` (fora do PATH). `ld.lld` não existe no PATH;
  o `rust-lld` do `llvm-tools` existe e aceita `-flavor gnu`.
- Sem admin: QEMU instalado em diretório do usuário.
- AGENTS.md: não tocar em `PCI_BLOCKLIST`, no fence de escrita NVMe, nem nos
  offsets NVIDIA. As mudanças aqui não encostam nesses arquivos.

## O que muda

### 1. Perfil de CPU

`.cargo/config.toml`: `target-cpu=x86-64-v3` → `x86-64-v2`.
`vdso/build.sh`: idem. `x86-64-v2` garante SSE4.2/POPCNT/CX16/LAHF, todos
presentes no Ivy Bridge, e remove AVX2/BMI2/FMA da emissão do LLVM.

Build v3 continua possível com o conjunto **completo** de flags (`RUSTFLAGS`
substitui o do config, não complementa):

```sh
cargo build --release --config \
  'target.x86_64-unknown-none.rustflags=["-C","relocation-model=static","-C","code-model=kernel","-C","force-frame-pointers=yes","-C","target-cpu=x86-64-v3"]'
```

O vDSO permanece em v2 em ambos os builds: é código pequeno de usuário, correto
em v3, e evita um segundo knob.

### 2. Caminho AVX2 com detecção em runtime

`kernel/src/mm/frame.rs`: `zero_huge_hybrid` usa `vmovntdq` (AVX2) sem checagem.
Adicionar `static HAS_AVX2: AtomicBool`, inicializado em `frame::init` por
CPUID.7.0:EBX[5] (mesmo padrão de `HAS_INVPCID` em `mm/paging.rs`), e no início
de `zero_huge_hybrid` cair para `zero_pages(pfn, 512)` (rep stosb) quando não há
AVX2. Em Haswell+ nada muda.

### 3. `stac`/`clac` condicionados a SMAP

`kernel/src/mm/uaccess.rs` executa `stac`/`clac` incondicionais em 5 rotinas
(18 ocorrências). Em CPU sem SMAP isso é `#UD`. Em vez de um flag global e de
uma chamada de inicialização, as duas instruções viram macros GAS que leem
**CR4.SMAP**, que é a fonte de verdade e já é setado por `arch::smp` só quando a
CPU suporta:

```gas
.macro STAC
    mov %cr4, %r11
    bt $21, %r11
    jnc .Lskip\@
    stac
.Lskip\@:
.endm
```

(idem `CLAC` com bit 21 e `clac`). `%r11` é caller-saved e não é usado por
nenhuma dessas rotinas. Os rótulos de fixup (`uaccess_insn`, `uaccess_clear_s`,
etc.) permanecem nas mesmas instruções, então o handler de page fault não muda.

### 4. Sem initramfs: parada limpa

`kernel/src/main.rs::start_init`: se `execve` do init falhar (caso "sem
initramfs"), imprimir `ferrite: init ausente ou nao executavel; desligando` e
chamar `power::poweroff(0)` em vez de `panic!`. Os `panic!` de alocação de fd
permanecem: só disparam com init presente, e aí falhar alto é correto.

### 5. Initramfs e `/init`

- `tests/initramfs/init.rs`: binário estático `#![no_std]` com `_start` em
  `global_asm!`: `mmap(0, 4 MiB, RW, ANON|PRIVATE, -1, 0)`, escreve 1 byte no
  bloco de 2 MiB alinhado dentro da região (dispara `alloc_huge_at` →
  `zero_huge_hybrid`), depois `write(1, msg, len)` e `exit_group(0)`.
  Compilado com o `rustc` fixado para `x86_64-unknown-linux-gnu` (`--emit=obj`)
  e linkado com `rust-lld -flavor gnu -static -nostdlib -e _start`.
- `scripts/windows/mkinitramfs.ps1`: monta cpio **newc** (`070701`) com a entrada
  `init` (S_IFREG|0755) e `TRAILER!!!`, com padding de 4 bytes. Sem dependências
  externas.
- O kernel já descompacta e resolve `/init`; nenhuma mudança no unpacker.

### 6. Harness no Windows

- `scripts/windows/build.ps1`: coloca `Git\usr\bin` no PATH e define `LD` para o
  `rust-lld` com `-flavor gnu` quando `ld.lld` não existe; roda `cargo build`.
- `scripts/windows/boot.ps1`: sobe QEMU com `-cpu` parametrizado, serial em
  arquivo, monitor HMP em TCP; espera um marcador, opcionalmente faz
  `screendump` e encerra o QEMU; devolve código de saída e o serial.
- `kernel/build.rs`: `expect("vdso build")` vira mensagem dizendo que falta `sh`
  e onde ele está no Windows.

### 7. Documentação

`docs/HARDWARE.md` (novo): matriz de suporte — v2 (Ivy Bridge+), v3 (Haswell+),
como compilar para cada um, estado do GPU (Fermi não suportado; framebuffer
simples apenas), e o que cada caminho condicional protege (AVX2, SMAP).

## Verificação

1. `rustup target add x86_64-unknown-linux-gnu --toolchain nightly-2026-10-11`.
2. `scripts/windows/build.ps1` e `scripts/windows/build.ps1 -Release` compilam.
3. Boot IvyBridge sem initramfs: serial chega a `ferrite: [5/5] USERSPACE` e
   termina na mensagem de init ausente + desligamento, sem `#UD`, sem `PANIC`;
   QEMU sai com código 1.
4. Boot IvyBridge com `build/initramfs.cpio`: `ferrite: initramfs: 1 entries`,
   depois `ferrite-init: hello from Linux ABI` e
   `ferrite: init exited with status 0x0`; QEMU sai com código 1.
5. Vídeo: `screendump` durante o boot produz PPM 1280x800 com conteúdo não
   uniforme (klog desenhado).
6. Build v3 (flags completas) bootado em `-cpu max`: mesmo resultado do item 4.
7. Regressão de build: `--release` e `--release --features lockdep`.

## Riscos e mitigações

| Risco | Mitigação |
|---|---|
| Não conseguir QEMU sem admin | 1º instalador NSIS de qemu.weilnetz.de com `/S /D=C:\Users\costa\tools\qemu`; 2º MSYS2 + `pacman -S mingw-w64-x86_64-qemu` |
| `rust-lld -flavor gnu` não servir como `ld.lld` para o vDSO | já validado: linka um ELF ET_EXEC estático de teste |
| `sh` do Git não aceitar o script do vDSO no Windows | o script é POSIX puro; se falhar, rodar com `bash` do Git |
| Modelo `IvyBridge` do QEMU não expor `tsc-deadline`/`x2apic`/`xsaveopt` | usar `-cpu IvyBridge,+flag` e registrar; o alvo é o conjunto real do i5-3570 |
| TCG não implementar algo do kernel (timers, IPI) | distinguir falha de emulação de falha de CPU pelo estágio exato do klog |
| initramfs cpio malformado (padding) | o kernel imprime a contagem de entradas; 0 ou erro = script errado |
| CR4 lido a cada cópia custar caro | 3 instruções previsíveis contra `rep movsb`; medir só se houver regressão |

## O que fica para o implementador

- Ordem dos passos, comandos exatos, estrutura interna dos scripts PowerShell.
- Nomes finais de arquivos de log/screenshot.
- Se `-cpu IvyBridge` precisar de flags extras no QEMU.