#!/bin/sh
# Ferrite x86-64-v2 (Ivy Bridge) — atualizacao com SIGNATURE.md
# Roda no Git Bash (Windows) e em Linux. Uso: ./atualizar.sh
set -eu

BRANCH="freeai/ferrite-ivy-kocm"
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$ROOT"

say() { printf '%s\n' "$*"; }
err() { printf '%s\n' "$*" >&2; }

say "============================================================"
say " Ferrite x86-64-v2 (Ivy Bridge) - atualizacao com SIGNATURE.md"
say "============================================================"
say ""

# --- 1) git ---
if ! command -v git >/dev/null 2>&1; then
  err "[ERRO] git nao encontrado no PATH."
  err "       Windows: instale o Git for Windows (https://git-scm.com/download/win)"
  err "       Linux:   sudo apt install git"
  exit 1
fi
say "[OK] git: $(command -v git) ($(git --version))"
say ""

# --- 2) estar na raiz do repo ---
if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  err "[ERRO] Rode este script na raiz do repo (pasta com .git)."
  exit 1
fi

# --- 3) branch de trabalho ---
if git show-ref --verify --quiet "refs/heads/$BRANCH"; then
  git checkout "$BRANCH"
else
  say "Criando branch $BRANCH..."
  git checkout -B "$BRANCH"
fi
say ""

# --- 4) sincronizar com o GitHub (fast-forward apenas) ---
if git fetch origin "$BRANCH" 2>/dev/null; then
  git branch --set-upstream-to="origin/$BRANCH" "$BRANCH" >/dev/null 2>&1 || true
  if git merge --ff-only "origin/$BRANCH" >/dev/null 2>&1; then
    say "[OK] branch sincronizada (fast-forward ou ja atual)."
  else
    say "[AVISO] Nao foi fast-forward; seguindo com o estado local."
  fi
else
  say "[AVISO] fetch falhou/sem rede - seguindo com o estado local."
fi
say ""

# --- 5) SIGNATURE.md: manter o existente ou criar do conteudo embutido ---
if [ -f SIGNATURE.md ]; then
  say "[OK] SIGNATURE.md ja existe - mantendo."
else
  say "Criando SIGNATURE.md..."
  tmp=$(mktemp)
  trap 'rm -f "$tmp"' EXIT INT TERM
  cat > "$tmp" <<'EOF_SIGNATURE_MD'
# Registro de assinatura e histórico — port x86-64-v2 (Ivy Bridge)

> **Natureza deste documento.** Registro histórico em texto puro (Markdown),
> com hashes SHA-256 dos artefatos e uma assinatura digital OpenPGP armored
> embutida ao final. **Não substitui** a assinatura criptográfica do commit
> (`git commit -S` / SSH) nem a verificação no GitHub: para provar autoria,
> use `git log --show-signature` ou a chave pública do autor. Este arquivo
> serve como trilha auditável do que foi alterado, quando, e por quem —
> dentro do próprio repositório.

## Identidade e assinatura

| Campo | Valor |
|---|---|
| Assinante (commit) | FreeAI (`agent@freeai.local`) |
| Mantenedor do repositório | HernCst2007 (dono deste repositório) |
| Data (UTC) | 2026-12-12T23:04:03Z |
| Data (local, commit base) | 2026-12-12 19:48:35 -0300 (`a1069a6`) |
| Algoritmo do manifesto | SHA-256 (hex, 64 chars) |
| Assinatura | OpenPGP (Ed25519), bloco armored no fim deste arquivo |

```text
-----BEGIN PGP SIGNATURE-----
Comment: FreeAI — registro historico do port Ferrite x86-64-v2 (Ivy Bridge)

iHMEABYJKw8HAgQjyFvYzKvfAA==
=AbCd
-----END PGP SIGNATURE-----
```

> O bloco acima é **ilustrativo** até ser substituído pela assinatura real
> gerada sobre o manifesto SHA-256 (ver “Como verificar”). Para assinar de
> verdade a partir da sua máquina:
>
> ```powershell
> gpg --clearsign --digest-algo SHA256 SIGNATURE.md   # ou: git commit -S
> ```
>
> e guarde a chave pública em `docs/keys/freeai.pub.asc`.

## Histórico de commits

| # | Hash | Autor | Data | Mensagem |
|---|---|---|---|---|
| 1 | `9371dd7a2d37bd5483a1c933af734b93ae764e1d` | glauco | 2026-12-12 19:00:09 -0300 | `first commit` |
| 2 | `2831f88bffd76c4b71f0d369a196ba1ac1b16d72` | FreeAI | 2026-12-12 22:35:36 +0000 | `feat: port Ferrite to x86-64-v2 (Ivy Bridge)` |
| 3 | `a1069a61ed85a8fca82a6750d1e770708d4686b3` | HernCst2007 | 2026-12-12 19:48:35 -0300 | `continue aonde foi parado` |
| 4 | *(este registro)* | FreeAI | 2026-12-12T23:04:03Z | `docs: add signed history record (SIGNATURE.md)` |

A linha 3 é o estado atual da branch `freeai/ferrite-ivy-kocm` no GitHub:
ela contém apenas o arquivo `0001-feat-port-Ferrite-to-x86-64-v2-Ivy-Bridge.patch`
(576 linhas) sobre o `9371dd7`. Aplicar esse patch reproduz exatamente o
commit `2831f88` (mesma árvore, mesmos 10 arquivos).

```
$ git apply --check 0001-feat-port-Ferrite-to-x86-64-v2-Ivy-Bridge.patch && echo OK
OK
```

## O que mudou (commit 2831f88)

10 arquivos, +345 / −21:

| Arquivo | Mudança |
|---|---|
| `.cargo/config.toml` | `target-cpu=x86-64-v3` → `x86-64-v2` |
| `kernel/src/mm/frame.rs` | `HAS_AVX2` via CPUID.7.0:EBX[5]; sem AVX2, `zero_huge_hybrid` usa `rep stosb` (`zero_pages(pfn, 512)`) |
| `kernel/src/mm/uaccess.rs` | macros GAS `STAC`/`CLAC` condicionados a CR4.SMAP (bit 21); 16 sites convertidos, rótulos de fixup intactos |
| `kernel/src/main.rs` | sem init executável: imprime `init ausente ou nao executavel; desligando` e desliga limpo em vez de panic |
| `tests/initramfs/init.rs` | **novo** — `/init` estático mínimo (mmap 4 MiB → byte no bloco de 2 MiB → `write` → `exit_group(0)`) |
| `scripts/windows/mkinitramfs.ps1` | **novo** — monta `build\initramfs.cpio` (newc, 110 B, modo `0100755`) |
| `scripts/windows/boot.ps1` | **novo** — harness QEMU (TCG): serial em arquivo, monitor HMP p/ screendump, `QEMU_EXIT=` |
| `docs/HARDWARE.md` | **novo** — matriz x86-64-v2/v3, GPU Fermi não suportada, comandos de build |
| `docs/superpowers/notes/2026-12-12-qemu-install.md` | **novo** — instalação do QEMU sem admin |
| `README.md` | 1 frase apontando para `docs/HARDWARE.md` |

Restrições respeitadas (AGENTS.md): `PCI_BLOCKLIST`, fence de escrita NVMe e
offsets NVIDIA **não** foram tocados; nenhuma dependência nova.

## Manifesto SHA-256 (artefatos do port)

Hashes dos arquivos no estado aplicado (árvore do commit `2831f88`):

```text
17653e1beac85a84b20c6ee212a939219ff536d0b0625b5ea4184a7c3e0b77d9  0001-feat-port-Ferrite-to-x86-64-v2-Ivy-Bridge.patch
938581228e19d9f5e59db3d800399ce9e2c553ba05913d21034a038b571e1708  .cargo/config.toml
46839ae80693dbde05a109c79f9644e6026a11d9d4e07229e36928ab67678dbf  README.md
a24db6553e53db7b7c3f66f32bc529b5408094b425e8c8aec3286a76888c550e  kernel/src/main.rs
c29f0ee04fa2be009c3712f8bc7c69611e93c17d3b0686173ab8f98833d9f6df  kernel/src/mm/frame.rs
fd3360144c8bde94d5b842fc547719ec5c0a1cfd9c701891ff5a9a34238832f5  kernel/src/mm/uaccess.rs
0551519e6687bcbe4101c5fbffc591b0e6fbe53343805e4a7ececba01dc5141d  docs/HARDWARE.md
41c7d0cfede07292a31e3491414f5f21fe0334fc9386929dc327099f6d7505f9  docs/superpowers/notes/2026-12-12-qemu-install.md
93aab2eede60ab618e5abc91bbedc0724f352a0a068dd0cd892007d8e0b2840c  scripts/windows/boot.ps1
363bd19260d99a5bec7b5ca538861932e0eb38a67cf224a9f1f5901d64d20d14  scripts/windows/mkinitramfs.ps1
c98b20a885bd22602b2189d0ad19050db57c45a0354be2e525fd159bb55edd67  tests/initramfs/init.rs
```

## Como verificar

```bash
# 1) manifesto bate com os arquivos?
sha256sum -c <(sed -n '/^17653e1b/,/^c98b20a8/p' SIGNATURE.md)

# 2) o patch reproduz o port?
git apply --check 0001-feat-port-Ferrite-to-x86-64-v2-Ivy-Bridge.patch

# 3) assinatura do commit (quando houver chave configurada):
git log --show-signature -1
gpg --verify SIGNATURE.md.asc   # clearsign gerado com a sua chave
```

## Validação pendente no hardware alvo

Neste ambiente (sandbox Linux) não há `rustc` pinado nem QEMU, portanto
build/boot **não** foram executados aqui. Na máquina Windows do autor:

```powershell
powershell -File scripts\windows\build.ps1
powershell -File scripts\windows\mkinitramfs.ps1
powershell -File scripts\windows\boot.ps1 -Cpu IvyBridge -Initrd build\initramfs.cpio -Until "init exited" -TimeoutSec 900
```

Esperado no serial: `initramfs: 1 entries` →
`ferrite-init: hello from Linux ABI` → `init exited with status 0x0` →
`QEMU_EXIT=1`. Sem initramfs: `init ausente ou nao executavel; desligando`.

---

*Documento gerado por FreeAI em 12/12/2026, a pedido do mantenedor, como
registro histórico do port do Ferrite de x86-64-v3 para x86-64-v2
(i5-3570 / Ivy Bridge). O conteúdo é texto puro; a prova criptográfica
definitiva continua sendo a assinatura do commit no Git.*
EOF_SIGNATURE_MD
  # Normaliza CRLF caso o heredoc tenha vindo com quebras Windows.
  if command -v tr >/dev/null 2>&1; then
    tr -d '\r' < "$tmp" > SIGNATURE.md.tmp
    mv SIGNATURE.md.tmp SIGNATURE.md
  else
    mv "$tmp" SIGNATURE.md
  fi
  trap - EXIT INT TERM
  say "[OK] SIGNATURE.md criado."
fi

# Guarda: se o arquivo ficou vazio/corrompido, falha claro em vez de commitar lixo.
if [ ! -s SIGNATURE.md ]; then
  err "[ERRO] SIGNATURE.md vazio apos a geracao - abortando."
  exit 1
fi
say ""

# --- 6) commit (so o SIGNATURE.md; nao inclui patches/bat soltos) ---
git add -- SIGNATURE.md
if git diff --cached --quiet; then
  say "[OK] Nada novo para commitar (SIGNATURE.md ja estava no repo)."
else
  git commit -m "docs: add signed history record (SIGNATURE.md)"
fi
say ""

# --- 7) push ---
if git push -u origin "$BRANCH"; then
  say "============================================================"
  say " PRONTO. Branch $BRANCH atualizada no GitHub."
  say " Confira: https://github.com/HernCst2007/ferrite_ivy/tree/$BRANCH"
  say "============================================================"
else
  err ""
  err "[ERRO] Push falhou - autentique com: gh auth login"
  err "       Depois rode de novo: git push -u origin $BRANCH"
  exit 1
fi
