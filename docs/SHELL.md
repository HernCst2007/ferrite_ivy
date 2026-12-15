# O shell do initramfs (`/init`)

O `/init` do initramfs e' um shell interativo minimo: le uma linha do console,
executa o comando e volta ao prompt. E' um binario estatico x86-64 em Rust
`no_std`, sem libc e sem alocador, compilado por
`scripts/windows/mkinitramfs.ps1` e embalado no `build\initramfs.cpio` como
`/init` e `/bin/sh`.

Este arquivo e' a referencia dos comandos: a primeira parte descreve o que o
shell faz, a segunda e' o catalogo de comandos Linux pesquisado, com o que ja'
existe marcado.

## Como funciona

O console do kernel e' um TTY canonico com eco (`ICANON | ECHO`), entao o shell
nao edita a linha: ele recebe a linha pronta (com `\n`) e o proprio kernel ja'
mostrou o que foi digitado. O laco principal:

1. escreve o prompt `ferrite-init> ` em `fd 1`;
2. `poll(fd 0, 300 s)` -- sem entrada nesse tempo o shell sai com status 0
   (o kernel desliga limpo);
3. `read(fd 0)` devolve a linha inteira; `\n`/`\r` finais sao descartados;
4. a linha e' cortada em palavras por espaco e tab (`MAX_ARGS = 8`), sem aspas;
5. o primeiro nome e' procurado na tabela de embutidos; se nao for embutido,
   e' procurado no `PATH` e executado como programa externo;
6. nada e' impresso alem da saida do comando, para nao quebrar a linha ecoada.

`q` ou `exit` saem na hora. `help` lista os comandos.

### Limites de sintaxe

Nao ha pipes (`|`), redirecionamento (`>`, `<`, `2>&1`), `&&`/`;`, globbing
(`*`), aspas, variaveis (`$HOME`) nem scripts. Os argumentos sao palavras
literais e o maximo e' 8 por linha. Os buffers sao estaticos: linha de 512
bytes, saida de 8 KiB por leitura, caminho de 512 bytes.

## PATH e programas externos

O `PATH` padrao e' `/bin:/usr/bin:/sbin:/usr/sbin`. Um nome com `/` e' usado
como caminho; um nome sem `/` e' procurado em cada diretorio do `PATH` e aceito
se for um arquivo regular com algum bit de execucao (regra do `access(2)` para
uid 0).

O programa e' executado de verdade: `clone(SIGCHLD)` + `execve` + `wait4`,
com `argv` completo e `envp` contendo `PATH`, `HOME=/` e `TERM=linux`. O status
de saida do comando vira o status do shell.

O initramfs embute `/bin/sh` como uma copia do proprio `/init`, entao:

```
ferrite-init> which sh
/bin/sh
ferrite-init> sh
ferrite-init: hello from Linux ABI
ferrite-init: digite 'help' para os comandos
ferrite-init> q
ferrite-init> q
```

abre um shell aninhado (o segundo prompt) e volta. Os binarios precisam ser
ELF estaticos x86-64: o carregador do kernel nao roda script com `#!` neste
ponto nem resolve bibliotecas compartilhadas.

## Comandos embutidos

| Comando | Sintaxe | O que faz | Syscalls usadas |
|---|---|---|---|
| `help` | `help` | lista os comandos | `write` |
| `ls` | `ls [-l] [-a] [CAMINHO]` | lista diretorio; `-l` mostra modo/tamanho; sem argumento usa `.` | `openat(O_DIRECTORY)`, `getdents64`, `fstatat` |
| `cd` | `cd [CAMINHO]` | muda o diretorio corrente; sem argumento vai para `/` | `chdir` |
| `pwd` | `pwd` | diretorio corrente | `getcwd` |
| `cat` | `cat ARQUIVO...` | copia arquivos para a saida | `openat`, `read`, `close` |
| `head` | `head [-n N] ARQUIVO...` | primeiras `N` linhas (10 por padrao) | `openat`, `read` |
| `hexdump` | `hexdump ARQUIVO...` | bytes em hexadecimal + ASCII | `openat`, `read` |
| `echo` | `echo [-n] PALAVRA...` | escreve os argumentos; `-n` sem `\n` | `write` |
| `touch` | `touch ARQUIVO...` | cria arquivo vazio (ou abre o existente) | `openat(O_CREAT)` |
| `mkdir` | `mkdir DIRETORIO...` | cria diretorio (0755) | `mkdirat` |
| `rm` | `rm ARQUIVO...` | remove arquivos | `unlinkat` |
| `rmdir` | `rmdir DIRETORIO...` | remove diretorio vazio | `unlinkat(AT_REMOVEDIR)` |
| `stat` | `stat ARQUIVO...` | tipo, tamanho, inodo, modo, links, mtime | `fstatat` |
| `df` | `df` | espaco usado/livre de `/` | `statfs` |
| `free` | `free` | memoria total/usada/livre | le `/proc/meminfo` |
| `uptime` | `uptime` | tempo ligado + load average | le `/proc/uptime`, `/proc/loadavg` |
| `ps` | `ps` | PID e nome dos processos | `openat`, `getdents64`, le `/proc/<pid>/comm` |
| `kmsg` | `kmsg` | log do kernel | le `/proc/kmsg` |
| `uname` | `uname [-asnrvmo]` | dados do kernel (`-a` = tudo) | `uname` |
| `date` | `date` | data/hora em UTC | `clock_gettime` |
| `mount` | `mount` / `mount -t TIPO ORIGEM DESTINO` | lista (`/proc/mounts`) ou monta | `mount` |
| `umount` | `umount PONTO` | desmonta | `umount2` |
| `sleep` | `sleep SEGUNDOS` | espera | `nanosleep` |
| `whoami` | `whoami` | usuario atual (uid 0 = `root`) | `getuid` |
| `which` | `which COMANDO...` | procura o comando no `PATH` | `fstatat` |
| `export` | `export` / `export PATH=DIR:DIR` | mostra/define o `PATH` | -- |
| `poweroff` | `poweroff` | desliga | `reboot(LINUX_REBOOT_CMD_POWER_OFF)` |
| `reboot` | `reboot` | reinicia | `reboot(LINUX_REBOOT_CMD_RESTART)` |
| `q` / `exit` | `q` | sai do shell | `exit_group` |

O `PATH` e' montado no inicio e `/proc` e' montado automaticamente
(`mount("proc", "/proc", "proc")`), por isso `free`, `ps`, `kmsg`, `uptime` e
`mount` funcionam sem preparo.

## Catalogo de comandos Linux (pesquisa)

Levantamento dos comandos mais usados em um sistema Linux (utilidades
coreutils/util-linux/procps/psmisc + ferramentas de rede e edicao). A coluna
"aqui" diz se o shell do initramfs ja' cobre o caso; "nao" quase sempre quer
dizer "precisa de coisa que o kernel ainda nao tem" (pipes, processos em
segundo plano, rede, alocador, libc).

### Arquivos e diretorios

| Comando | Para que serve | aqui |
|---|---|---|
| `ls` | listar | `ls` |
| `cd`, `pwd` | navegar | `cd`, `pwd` |
| `cat`, `tac` | concatenar | `cat`; `tac` nao |
| `head`, `tail` | inicio/fim de arquivo | `head`; `tail` nao |
| `cp`, `mv`, `rm` | copiar, mover, apagar | `rm`; `cp`/`mv` nao |
| `mkdir`, `rmdir` | diretorios | sim |
| `touch` | criar/atualizar data | `touch` |
| `stat` | metadados | `stat` |
| `ln` | links | nao (`linkat` existe no kernel, falta o comando) |
| `chmod`, `chown` | permissoes/dono | nao (`fchmodat`/`fchownat` existem) |
| `find` | percorrer arvore | nao (tem `ls` recursivo so' como plano) |
| `du` | uso por diretorio | nao |
| `df` | uso do sistema de arquivos | `df` |
| `mount`, `umount` | montar | sim |
| `sync` | descarregar cache | nao |
| `hexdump`, `od`, `xxd` | inspecionar bytes | `hexdump` |

### Texto

| Comando | Para que serve | aqui |
|---|---|---|
| `echo`, `printf` | escrever | `echo` |
| `grep` | filtrar linhas | nao (precisa de pipe para uso real) |
| `sed`, `awk` | transformar texto | nao |
| `wc` | contar linhas/palavras/bytes | nao |
| `sort`, `uniq`, `cut`, `tr` | ordenar/recortar | nao |
| `less`, `more` | paginar | nao (o `cat`/`head` cobrem o essencial) |
| `tee` | escrita dupla | nao |
| `diff` | comparar | nao |

### Sistema e informacao

| Comando | Para que serve | aqui |
|---|---|---|
| `uname` | dados do kernel | `uname` |
| `date` | data/hora | `date` |
| `uptime` | tempo ligado, load | `uptime` |
| `free` | memoria | `free` |
| `df` | disco | `df` |
| `dmesg` | log do kernel | `kmsg` (mesmo dado) |
| `ps` | processos | `ps` |
| `top` | processos em tempo real | nao (precisa de terminal com redesenho) |
| `kill`, `killall` | sinais | nao (falta o comando; `kill(2)` existe) |
| `pgrep`, `pidof` | achar PID | nao (o `ps` mostra) |
| `whoami`, `id` | usuario | `whoami`; `id` nao |
| `hostname` | nome da maquina | nao (o dado esta no `uname -n`) |
| `env`, `printenv` | variaveis | so' `PATH` via `export` |
| `lscpu`, `lsblk`, `lspci`, `lsusb` | inventario de hardware | nao (o kernel loga o probe no boot) |
| `mount` | pontos montados | sim |
| `sysctl` | ajustar kernel | nao |
| `poweroff`, `reboot`, `halt` | desligar/reiniciar | `poweroff`, `reboot` |
| `clear` | limpar tela | nao (falta controle de terminal) |

### Processos e sessoes

| Comando | Para que serve | aqui |
|---|---|---|
| `ps` | listar | `ps` |
| `sleep` | esperar | `sleep` |
| `timeout` | limitar tempo | nao |
| `nohup`, `&`, `jobs`, `fg`, `bg` | segundo plano | nao (o shell nao tem job control) |
| `sh` | sub-shell | `/bin/sh` (copia do `/init`) |
| `exec` | substituir o processo | nao (falta o embutido) |
| `which` | achar no PATH | `which` |
| `env` | ver ambiente | nao |

### Rede

Nada implementado. `ping`, `ip`, `ifconfig`, `curl`, `wget`, `ss`, `nc`,
`ssh`, `git` exigem pilha de rede e libc; o kernel ainda nao expoe sockets
utilizaveis para um binario de usuario.

### Editores

`vi`, `nano`, `ed`, `sed -i`: nao. O console nao tem redesenho de linha nem
sequencias de escape processadas, o que inviabiliza um editor de tela cheia
hoje.

## Exemplos de sessao

Saida real do QEMU (serial, `console=ttyS0`):

```
ferrite-init> uname -a
Linux (none) 7.3.6-ferrite #1 SMP PREEMPT_DYNAMIC ferrite 65fcda6 x86_64 (none)
ferrite-init> df
Filesystem     1K-blocos     Usado  Disponivel  Uso%  Montado em
rootfs           2097020     15720     2081300     0%  /
ferrite-init> free
              total        used        free   available
Mem:       2097020       15720     2081300     2081300 kB
ferrite-init> uptime
up 00:00:00  load average: 0.00, 0.00, 0.00
ferrite-init> ps
  PID  CMD
    0  [0]
    1  init
ferrite-init> date
Tue Dec 15 08:28:29 UTC 2026
ferrite-init> ls -l /
-rwxr-xr-x   641352 init
drwxr-xr-x       60 bin
drwxr-xr-x      420 dev
dr-xr-xr-x        0 proc
drwxr-xr-x       40 sys
drwxr-xr-x       40 tmp
drwxr-xr-x       40 run
ferrite-init> which sh
/bin/sh
ferrite-init> q
ferrite: init exited with status 0x0
```

`ps` mostra `[0]` para a tarefa ociosa do kernel, que nao tem `comm`.
## Verificacao

- `scripts\windows\usb-terminal.ps1`: com o teclado USB, digita `which sh` e
  exige `/bin/sh` no serial, sem quebrar a linha ecoada e sem dumps de HID.
- `build\regression.ps1`: casos 5-7 (ISO/OVMF e EHCI) usam o mesmo caminho.
- `tests/initramfs/init.rs` e' o proprio shell; `scripts\windows\mkinitramfs.ps1`
  compila e linka (libcore com `--gc-sections`).

## Nota: gitoxide no host

O initramfs nao tem git nem rede, entao nao existe cliente git aqui para
substituir. O gitoxide (`gix`) entrou como ferramenta de host: binario
pre-compilado do release oficial em `%USERPROFILE%\.cargo\bin\gix.exe`
(`cargo install gitoxide` passava de 15 min de compilacao e foi abandonado).

```
gix status          # no lugar de git status
gix log -- -3       # ultimos commits
gix diff            # diff
gix clone/fetch     # rede
```

Limite do `gix` v0.62: ainda nao existe `gix add` nem `gix commit` (o
`gix commit` so' tem `verify`, `sign` e `describe`). O caminho de escrita --
staging e commit -- continua no `git` ate o upstream publicar esses comandos.