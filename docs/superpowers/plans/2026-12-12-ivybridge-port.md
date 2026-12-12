# Port do Ferrite para x86-64-v2 (Ivy Bridge) — plano de implementação

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** fazer o kernel Ferrite compilar em `x86-64-v2` e executar um `/init`
ELF Linux estático em CPU Ivy Bridge (sem AVX2, sem SMAP) sob QEMU TCG, sem
`#UD` e sem panic.

**Architecture:** duas mudanças de capacidade de CPU (perfil de build e guardas
de runtime para AVX2 e SMAP), uma parada limpa quando não há init, e um init
mínimo em initramfs cpio newc que exercita cópia para usuário, mmap com página
de 2 MiB e `exit_group`. A validação é sempre um boot QEMU com asserções sobre o
serial, o código de saída e um `screendump`.

**Tech Stack:** Rust `#![no_std]` (kernel), Rust `rustc` nightlies fixados,
`rust-lld`, QEMU TCG, PowerShell 5.1 para o harness no Windows.

**Spec:** `docs/superpowers/specs/2026-12-12-ivybridge-port-design.md`

## Global Constraints

- Repo: `C:\Users\costa\ferrite`, branch `main`. Toolchain fixado em
  `nightly-2026-10-11` (`rust-toolchain.toml`).
- Nenhuma mudança em `PCI_BLOCKLIST`, no fence de escrita NVMe nem nos offsets
  NVIDIA (AGENTS.md).
- Nenhuma dependência nova; nenhum `unsafe` novo fora do código de baixo nível
  já marcado (`asm!`/`global_asm!`).
- Comportamento em CPU v3 não pode regredir: o caminho AVX2 continua idêntico e
  o `stac`/`clac` continua sendo executado quando CR4.SMAP está ligado.
- Todos os comandos rodam de `C:\Users\costa\ferrite`. Build: `cargo build`
  (target vem de `.cargo/config.toml`; artefato em
  `target/x86_64-unknown-none/debug/ferrite`).
- Commits pequenos, mensagem `feat:`/`fix:`/`docs:`/`test:`.
- Nenhum teste pode depender de rede, de GPU ou de hardware real.

## Review Focus

- CPU sem AVX2 executando `vmovntdq` → `#UD` na primeira falha de página anônima
  de 2 MiB; coberto pelo `mmap` do init na Task 6.
- CPU sem SMAP executando `stac`/`clac` → `#UD` em qualquer `write(2)`; coberto
  pelo `write` do init na Task 6.
- Modelo `-cpu IvyBridge` do QEMU sem uma flag que o kernel usa → boot trava num
  estágio; as Tasks 3 e 6 exigem `[5/5] USERSPACE` no serial.
- initramfs cpio desalinhado → o kernel ignora entradas em silêncio; a Task 5
  exige `initramfs: 1 entries`.
- Status de saída do PID 1 mapeado errado → desligamento com código errado; a
  Task 6 exige `QEMU_EXIT=1` com `init exited with status 0x0`.
- Regressão do caminho rápido em v3 → a Task 7 boota o build v3 em `-cpu max`
  até o mesmo marcador.

---

### Task 1: Build do kernel no Windows

**Files:**
- Create: `scripts/windows/build.ps1`
- Modify: `vdso/build.sh` (linker e nível de CPU)
- Modify: `kernel/build.rs` (mensagem quando falta `sh`)

**Interfaces:**
- Produces: `scripts/windows/build.ps1 [-Release]` — compila o kernel com o
  toolchain fixado e imprime o caminho do binário; define `LD` para o
  `rust-lld -flavor gnu` quando `ld.lld` não está no PATH.

- [ ] **Step 1: Reproduzir a falha**

Run: `cargo build 2>&1 | Select-Object -Last 15`
Expected: FAIL com `vdso build` (o `sh` não está no PATH) ou com `ld.lld: not found`.

- [ ] **Step 2: Instalar o target que falta**

Run: `rustup target add x86_64-unknown-linux-gnu --toolchain nightly-2026-10-11`
Expected: `info: component 'rust-std' for target 'x86_64-unknown-linux-gnu' is up to date` (ou download concluído).

- [ ] **Step 3: Escrever `scripts/windows/build.ps1`**

Deve: prefixar `C:\Program Files\Git\usr\bin` no `$env:PATH` quando `sh` não
existir; se `Get-Command ld.lld` falhar, definir
`$env:LD = "<sysroot>\lib\rustlib\x86_64-pc-windows-msvc\bin\rust-lld.exe -flavor gnu"`
usando `rustc --print sysroot` do toolchain fixado; rodar
`cargo build` (com `--release` se `-Release`); sair com `$LASTEXITCODE`.

- [ ] **Step 4: Ajustar `vdso/build.sh`**

Trocar `-C target-cpu=x86-64-v3` por `-C target-cpu=x86-64-v2` e a linha do
linker por `$LD -shared -nostdlib ...`, com `LD=${LD:-ld.lld}` no topo. O `LD`
pode conter espaços (caminho + `-flavor gnu`), então a expansão precisa ser sem
aspas.

- [ ] **Step 5: Mensagem útil em `kernel/build.rs`**

Trocar `.status().expect("vdso build")` por `unwrap_or_else` com panic que diga:
`vdso build: cannot run 'sh' (<erro>); on Windows add <Git>/usr/bin to PATH`.

- [ ] **Step 6: Verificar**

Run: `powershell -File scripts/windows/build.ps1` e
`powershell -File scripts/windows/build.ps1 -Release`
Expected: ambos exit 0 e `target/x86_64-unknown-none/debug/ferrite` existe.

- [ ] **Step 7: Commit**

```bash
git add scripts/windows/build.ps1 vdso/build.sh kernel/build.rs
git commit -m "build: build the kernel on Windows with Git sh and rust-lld"
```

---

### Task 2: QEMU e harness de boot

**Files:**
- Create: `scripts/windows/boot.ps1`
- Create: `docs/superpowers/notes/2026-12-12-qemu-install.md` (opcional, só se o instalador exigir desvio)

**Interfaces:**
- Produces: `scripts/windows/boot.ps1 -Cpu <model> [-Kernel <path>] [-Initrd <path>] [-Until <regex>] [-Shot <ppm>] [-TimeoutSec 600] [-Port 4444]`
  — sobe o QEMU, grava o serial em `build\last-serial.log`, espera `-Until`,
  opcionalmente faz `screendump`, encerra o QEMU e imprime `QEMU_EXIT=<n>`.

- [ ] **Step 1: Instalar o QEMU sem admin**

Baixar o `qemu-w64-setup-*.exe` mais recente de `https://qemu.weilnetz.de/w64/`
e instalar com `Start-Process -Wait -ArgumentList "/S","/D=C:\Users\costa\tools\qemu"`.
Expected: `C:\Users\costa\tools\qemu\qemu-system-x86_64.exe` existe.

- [ ] **Step 2: Escrever `scripts/windows/boot.ps1`**

Argumentos do QEMU: `-machine q35 -cpu $Cpu -smp 4 -m 2G -vga std -display none
-serial file:build\last-serial.log -no-reboot
-device isa-debug-exit,iobase=0xf4,iosize=4
-monitor tcp:127.0.0.1:$Port,server,nowait -kernel $Kernel -append console=ttyS0`,
mais `-initrd $Initrd` quando fornecido.

Criar `build\` se não existir. Loop: a cada 500 ms reler o serial; sair quando `$Until` casar, quando o
processo terminar ou no timeout. Depois (se `-Shot`): abrir `TcpClient` na porta,
enviar `screendump <caminho>\n`, aguardar 1,5 s, enviar `quit\n`. Por fim
imprimir o código de saída (`$p.ExitCode`, `QEMU_EXIT=...`) e as últimas 60
linhas do serial.

- [ ] **Step 3: Controle positivo do harness**

Run: `powershell -File scripts/windows/boot.ps1 -Cpu max -Until "\[5/5\] USERSPACE" -TimeoutSec 300`
Expected: o serial contém `ferrite: [5/5] USERSPACE` e o processo termina em
panic de init ausente. Isso prova que o harness funciona antes de culpar o CPU.

- [ ] **Step 4: Reproduzir o problema no Ivy Bridge**

Run: `powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -TimeoutSec 300`
Expected: o serial **não** contém `[5/5] USERSPACE`; termina em exceção de CPU
(`invalid opcode` / triple fault) ou o QEMU reinicia. Este é o bug a corrigir.

- [ ] **Step 5: Commit**

```bash
git add scripts/windows/boot.ps1
git commit -m "test: add a QEMU boot harness with serial, exit code and screendump"
```

---

### Task 3: Perfil de build x86-64-v2

**Files:**
- Modify: `.cargo/config.toml:4`
- Modify: `vdso/build.sh` (já tocado na Task 1, linha do `target-cpu`)

**Interfaces:**
- Consumes: `scripts/windows/build.ps1`, `scripts/windows/boot.ps1` (Task 1/2).

- [ ] **Step 1: Trocar o nível de CPU**

`.cargo/config.toml`: `-C target-cpu=x86-64-v3` → `-C target-cpu=x86-64-v2`.
Confirmar que `vdso/build.sh` já usa `x86-64-v2`.

- [ ] **Step 2: Verificar que o kernel chega ao estágio 5 no Ivy Bridge**

Run: `powershell -File scripts/windows/build.ps1; powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Until "USERSPACE" -TimeoutSec 600`
Expected: serial contém `ferrite: [5/5] USERSPACE` e **não** contém
`invalid opcode`. O panic `cannot exec init` ainda é esperado nesta task.

- [ ] **Step 3: Commit**

```bash
git add .cargo/config.toml vdso/build.sh
git commit -m "build: target x86-64-v2 so the kernel boots on Ivy Bridge"
```

---

### Task 4: Sem initramfs, desligar limpo

**Files:**
- Modify: `kernel/src/main.rs` (`start_init`, o `panic!` de `execve`)

**Interfaces:**
- Produces: mensagem de serial `ferrite: init ausente ou nao executavel; desligando`
  seguida de `power::poweroff(0)`.

- [ ] **Step 1: Substituir o panic**

No `if let Err(e) = task::exec::execve(...)`, trocar o `panic!` por
`println!` da mensagem acima seguido de `crate::power::poweroff(0)`. Manter o
`e` fora da mensagem (é `KResult` e não precisa aparecer).

- [ ] **Step 2: Verificar**

Run: `powershell -File scripts/windows/build.ps1; powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Until "desligando" -TimeoutSec 600`
Expected: serial contém a mensagem, não contém `panicked`, e imprime `QEMU_EXIT=1`.

- [ ] **Step 3: Commit**

```bash
git add kernel/src/main.rs
git commit -m "fix: power off cleanly when there is no init to run"
```

---

### Task 5: Initramfs com `/init` (reproduz o `#UD`)

**Files:**
- Create: `tests/initramfs/init.rs`
- Create: `scripts/windows/mkinitramfs.ps1`

**Interfaces:**
- Produces: `build/initramfs.cpio` contendo `init` (modo `0100755`), e a string de
  serial `ferrite-init: hello from Linux ABI`.

- [ ] **Step 1: Escrever o init**

`tests/initramfs/init.rs`, só `#![no_std]` + `global_asm!`, sem função Rust:

```
_start:
  mmap(0, 4 MiB, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)   # syscall 9
  se retorno >= 0: rcx = (retorno + 0x1fffff) & -0x200000; *(u8*)rcx = 1
  write(1, msg, len)                                                      # syscall 1
  exit_group(0)                                                           # syscall 231
```

A escrita no bloco alinhado de 2 MiB força `alloc_huge_at` → `zero_huge_hybrid`
(caminho AVX2). O `write` força `uaccess_copy` (caminho `stac`).

- [ ] **Step 2: Escrever `scripts/windows/mkinitramfs.ps1`**

Compila: `rustc --edition 2024 --crate-type lib --emit=obj --crate-name init
--target x86_64-unknown-linux-gnu -C panic=abort -C opt-level=2
-C relocation-model=static -o build\init.o tests\initramfs\init.rs`, depois
`rust-lld -flavor gnu -static -nostdlib -e _start -o build\init build\init.o`.
Criar `build\` se não existir. Monta cpio newc: cabeçalho de 110 bytes = `070701` + 13 campos hex de 8 dígitos
(`ino, mode, uid, gid, nlink, mtime, filesize, devmajor, devminor, rdevmajor,
rdevminor, namesize, check`), nome `init\0` alinhado em 4, dados alinhados em 4,
e uma entrada final `TRAILER!!!` com tamanho 0. Grava `build\initramfs.cpio`.
Saída esperada: os dois arquivos existem, `init.o` tem ~1 KB.

- [ ] **Step 3: Rodar o boot com init (deve falhar)**

Run: `powershell -File scripts/windows/mkinitramfs.ps1; powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "hello from Linux ABI" -TimeoutSec 900`
Expected: serial contém `ferrite: initramfs: 1 entries` e **não** contém
`hello from Linux ABI`; aparece `invalid opcode` ou o kernel para no primeiro
fault de userspace. Esse é o teste que falha para a Task 6.

- [ ] **Step 4: Commit**

```bash
git add tests/initramfs/init.rs scripts/windows/mkinitramfs.ps1
git commit -m "test: add a minimal static init and a newc initramfs builder"
```

---

### Task 6: Guardas de AVX2 e SMAP (userspace roda)

**Files:**
- Modify: `kernel/src/mm/frame.rs` (`HAS_AVX2`, `frame::init`, `zero_huge_hybrid`)
- Modify: `kernel/src/mm/uaccess.rs` (macros `STAC`/`CLAC` e as 18 substituições)

**Interfaces:**
- Consumes: `tests/initramfs/init.rs` e `build/initramfs.cpio` (Task 5).
- Produces: `HAS_AVX2` privado do módulo; macros GAS `STAC`/`CLAC`.

- [ ] **Step 1: Confirmar a falha atual**

Run: `powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "hello from Linux ABI" -TimeoutSec 900`
Expected: FAIL (sem o marcador, como na Task 5).

- [ ] **Step 2: Adicionar detecção e fallback de AVX2**

Em `mm/frame.rs`, junto de `PCP_*`:
`static HAS_AVX2: core::sync::atomic::AtomicBool = ...new(false);`
No início de `pub fn init(regions: &[(u64, u64)])`, gravar
`HAS_AVX2.store(crate::cpu::cpuid(7, 0).1 & (1 << 5) != 0, Ordering::Relaxed);`
No início de `zero_huge_hybrid(pfn, fault_off)`:
`if !HAS_AVX2.load(Ordering::Relaxed) { zero_pages(pfn, 512); return; }`

- [ ] **Step 3: Verificar que o `#UD` migrou para o `stac`**

Run: `powershell -File scripts/windows/build.ps1; powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "hello" -TimeoutSec 900`
Expected: FAIL ainda, agora no syscall de escrita (sem `#UD` na zeragem). Se o
serial já mostrar o marcador, pule o Step 4.

- [ ] **Step 4: Condicionar `stac`/`clac` a CR4.SMAP**

No topo do `global_asm!` de `mm/uaccess.rs`, logo após `.text`, definir:

```gas
.macro STAC
    mov %cr4, %r11
    bt $21, %r11
    jnc .Lskip\@
    stac
.Lskip\@:
.endm
.macro CLAC
    mov %cr4, %r11
    bt $21, %r11
    jnc .Lskip\@
    clac
.Lskip\@:
.endm
```

Substituir as 18 ocorrências de `stac`/`clac` dentro do bloco por `STAC`/`CLAC`.
Não renomear os rótulos de fixup (`uaccess_insn`, `uaccess_fixup`,
`uaccess_nofault_insn`, `uaccess_nofault_fixup`, `uaccess_runs_nofault_insn`,
`uaccess_runs_nofault_fixup`, `uaccess_clear_s`, `uaccess_clear_e`,
`uaccess_clear_fixup`, `uaccess_cmpxchg_insn`, `uaccess_cmpxchg_fixup`) nem
mover a instrução que cada um marca.

- [ ] **Step 5: Verificar que o init roda**

Run (desligamento):
`powershell -File scripts/windows/build.ps1; powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "init exited" -TimeoutSec 900`
Expected: serial com `ferrite: initramfs: 1 entries`,
`ferrite-init: hello from Linux ABI`, `ferrite: init exited with status 0x0`,
sem `invalid opcode`, e `QEMU_EXIT=1`.

Run (vídeo, antes do desligamento):
`powershell -File scripts/windows/boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "USERSPACE" -Shot build\fb.ppm -TimeoutSec 900`
Expected: `build\fb.ppm` existe com mais de 3.000.000 bytes; amostrar os bytes
de pixel (`$b[15..]` de 3 em 3) e obter mais de 8 triplas RGB distintas.

- [ ] **Step 6: Commit**

```bash
git add kernel/src/mm/frame.rs kernel/src/mm/uaccess.rs
git commit -m "fix: guard AVX2 zeroing and stac/clac for CPUs without those features"
```

---

### Task 7: Evidência v3 e documentação

**Files:**
- Create: `docs/HARDWARE.md`
- Modify: `README.md` (uma linha em "Scope and current state" apontando para `docs/HARDWARE.md`)

**Interfaces:**
- Consumes: tudo acima.

- [ ] **Step 1: Build v3 com as flags completas**

Run:
```
cargo build --release --config 'target.x86_64-unknown-none.rustflags=["-C","relocation-model=static","-C","code-model=kernel","-C","force-frame-pointers=yes","-C","target-cpu=x86-64-v3"]'
```
Expected: exit 0, binário em `target/x86_64-unknown-none/release/ferrite`.

- [ ] **Step 2: Boot v3 em `-cpu max`**

Run: `powershell -File scripts/windows/boot.ps1 -Cpu max -Kernel target\x86_64-unknown-none\release\ferrite -Initrd build\initramfs.cpio -Until "init exited" -TimeoutSec 900`
Expected: mesmo resultado da Task 6, Step 5 (marcador e `QEMU_EXIT=1`).

- [ ] **Step 3: Boot do binário v2 em `-cpu max`**

Run: `powershell -File scripts/windows/boot.ps1 -Cpu max -Initrd build\initramfs.cpio -Until "init exited" -TimeoutSec 900`
Expected: mesmo resultado. Nenhum dos dois pode entrar no fallback `rep stosb`
sem necessidade — se o serial não indicar, a evidência é o boot passar.

- [ ] **Step 4: Escrever `docs/HARDWARE.md`**

Tabela: `x86-64-v2` (Ivy Bridge+; AVX2 zeragem → `rep stosb`; SMAP ausente →
`STAC`/`CLAC` viram no-op), `x86-64-v3` (Haswell+; caminhos rápidos),
GPU (Fermi não suportada; só framebuffer de firmware), e os comandos de build
para cada nível (incluindo o `--config` completo para v3 e os targets rustup
`x86_64-unknown-none` + `x86_64-unknown-linux-gnu` no toolchain fixado).

- [ ] **Step 5: Verificar regressão de build**

Run: `powershell -File scripts/windows/build.ps1 -Release` e
`cargo build --release --features lockdep`
Expected: ambos exit 0.

- [ ] **Step 6: Commit**

```bash
git add docs/HARDWARE.md README.md
git commit -m "docs: document supported CPU levels and the Ivy Bridge path"
```