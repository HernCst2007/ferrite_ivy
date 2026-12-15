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

O shell poe o console em modo cru (`TCGETS`/`TCSETS` com `lflag = 0`: sem
`ICANON`, sem `ECHO`, sem `ISIG`) e edita a linha ele mesmo. O laco:

1. escreve o prompt `ferrite-init /CAMINHO> ` (o diretorio atual via `getcwd`);
2. le um byte por vez com `poll(fd 0, 300 s)` -- sem entrada nesse tempo o
   shell sai com status 0 (o kernel desliga limpo);
3. edita a linha em um buffer estatico (cursor, backspace, Delete, historico);
4. no Enter, quebra a linha em estagios de pipeline e palavras (espaco/tab);
5. `cd` e `export` rodam no proprio processo (mudam o estado do shell);
   qualquer outro comando -- embutido ou externo -- roda em um filho
   (`clone(SIGCHLD)`), com os `fd` 0/1 redirecionados quando pedido.

`q`, `exit` e Ctrl-D com a linha vazia saem na hora. `help` lista os comandos.

### Teclas do editor

| Tecla | Efeito |
|---|---|
| `Enter` | executa a linha |
| `Backspace` (`^H`/`^?`) | apaga o caracter antes do cursor |
| `Delete` (`ESC [ 3 ~`) | apaga o caracter no cursor |
| `<- ` / `-> ` | move o cursor um caracter |
| `Home` / `End` (`ESC [ H`/`F`, `^A`/`^E`) | inicio / fim da linha |
| `^U` | apaga a linha inteira |
| `^K` | apaga do cursor ate o fim |
| `^W` | apaga a palavra antes do cursor |
| `^C` | cancela a linha e volta ao prompt |
| `^L` | limpa a tela (mesmo que `clear`) |
| `seta cima` / `seta baixo` | historico (8 entradas de ate 128 bytes) |
| `^D` | com a linha vazia, sai |

O cursor so anda com `\b` e o redesenho usa "apaga e reescreve": nenhuma
sequencia de escape ANSI vai para o log serial, que continua texto puro. Por
isso `clear` limpa rolando `\n` (linhas do `TIOCGWINSZ`) em vez de `ESC[2J`.

### Redirecionamento e pipes

```
ferrite-init> echo hi > /f          # cria/trunca
ferrite-init> echo x >> /f          # anexa
ferrite-init> cat < /f              # entrada padrao do filho
ferrite-init> ls / | head -n 2      # pipe entre dois comandos
```

`>`, `>>` e `<` aceitam a forma separada (`> /f`) e a colada (`>/f`). Cada
estagio do pipe roda em um filho: embutidos tambem, o que da semantica de
subshell (`cd /proc | ...` nao muda o diretorio do shell). O pipe e' do kernel
(`pipe2`/`dup3`), entao o leitor ve EOF quando o escritor fecha.

### Limites de sintaxe

Nao ha `&&`, `||`, `;`, `2>`, `<<`, globbing (`*`), aspas, variaveis
(`$HOME`) nem scripts. Os argumentos sao palavras literais, no maximo 8 por
comando e 4 estagios por pipeline. Buffers estaticos: linha de 512 bytes,
saida de 8 KiB por leitura, caminho de 512 bytes.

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

abre um shell aninhado (o segundo prompt) e volta.

Scripts com `#!` funcionam: o `execve` do kernel le a primeira linha, resolve
o interpretador e repassa o caminho do script como argumento (ate 4 niveis de
recursao, `binfmt_script`). Como o initramfs so' tem `/bin/sh` (copia do
`/init`), este e' o script util hoje:

```
ferrite-init> echo #!/bin/sh > /s
ferrite-init> chmod 755 /s
ferrite-init> /s
ferrite-init: hello from Linux ABI
```

Binarios externos precisam ser ELF x86-64; ELF dinamico funciona se o
`PT_INTERP` (`ld-linux`) existir no initramfs, e bibliotecas compartilhadas
nao estao embutidas.

## Comandos embutidos

| Comando | Sintaxe | O que faz | Syscalls usadas |
|---|---|---|---|
| `help` | `help` | lista os comandos | `write` |
| `ls` | `ls [-l] [-a] [CAMINHO]` | lista diretorio; `-l` mostra modo/tamanho; sem argumento usa `.` | `openat(O_DIRECTORY)`, `getdents64`, `fstatat` |
| `cd` | `cd [CAMINHO]` | muda o diretorio corrente; sem argumento vai para `/` | `chdir` |
| `pwd` | `pwd` | diretorio corrente | `getcwd` |
| `cat` | `cat [ARQUIVO...]` | copia arquivos (ou a entrada padrao) para a saida | `openat`, `read`, `close` |
| `head` | `head [-n N] [ARQUIVO...]` | primeiras `N` linhas (10 por padrao), ou da entrada padrao | `openat`, `read` |
| `hexdump` | `hexdump ARQUIVO...` | bytes em hexadecimal + ASCII | `openat`, `read` |
| `curl` | `curl [-o ARQ] [-i] [-I] [-d DADOS] [-X MET] [-L] URL` | baixa `http://` (DNS proprio) | `socket`, `connect`, `sendto`, `recvfrom`, `poll` |
| `echo` | `echo [-n] PALAVRA...` | escreve os argumentos; `-n` sem `\n` | `write` |
| `touch` | `touch ARQUIVO...` | cria arquivo vazio (ou abre o existente) | `openat(O_CREAT)` |
| `chmod` | `chmod MODO ARQUIVO...` | muda permissoes; `MODO` octal (`755`) | `fchmodat` |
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
| `clear` | `clear` | limpa a tela rolando linhas | `ioctl(TIOCGWINSZ)`, `write` |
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
| `chmod`, `chown` | permissoes/dono | `chmod`; `chown` nao (`fchownat` existe) |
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
| `grep` | filtrar linhas | nao (o pipe ja' existe; falta o comando) |
| `sed`, `awk` | transformar texto | nao |
| `wc` | contar linhas/palavras/bytes | nao |
| `sort`, `uniq`, `cut`, `tr` | ordenar/recortar | nao |
| `less`, `more` | paginar | nao (o `cat`/`head` cobrem o essencial) |
| `tee` | escrita dupla | nao (o `>` cobre o caso comum) |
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
| `clear` | limpar tela | `clear` (rolagem) |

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

O kernel expoe as syscalls de socket (`socket`, `connect`, `sendto`,
`recvfrom`, `shutdown`, `getsockopt`) sobre a pilha smoltcp, e o `/init` usa
isso para um cliente HTTP:

```
ferrite-init> curl -i http://example.com/ | head -n 4
HTTP/1.1 200 OK
...
ferrite-init> curl -o /tmp/x http://10.0.2.2:8000/hello.txt
ferrite-init> cat /tmp/x
```

| Comando | Para que serve | aqui |
|---|---|---|
| `curl` | baixar HTTP | `curl` (`-o`, `-i`, `-I`, `-d`, `-X`, `-L`) |
| `wget` | baixar HTTP | nao (o `curl` cobre) |
| `ping`, `ip`, `ifconfig` | diagnostico de rede | nao (o DHCP loga no boot) |
| `nc`, `ss` | sockets avulsos | nao |
| `ssh`, `git` | remoto/versionamento | nao (falta TLS e libc) |

Para ter rede no initramfs, o boot precisa de `ip=dhcp` na linha de comando: o
cliente DHCP do kernel configura a interface e grava o nameserver em
`/etc/resolv.conf` (e em `/proc/net/pnp`). O `curl` le' esse arquivo e faz a
consulta DNS pelo proprio socket UDP.

Limites: **sem TLS**, entao so' `http://` (um `https://` e' recusado como URL
invalida); sem proxy; sem `-u`/`-H`; um URL por vez; redirecionamento `-L` so'
quando o `Location` e' absoluto; o corpo de `-d` cabe em 900 bytes e o
cabecalho da resposta em 4 KiB.

### Editores

`vi`, `nano`, `ed`, `sed -i`: nao. O fbcon do kernel implementa VT102
(`ESC[2J`, `ESC[K`, posicionamento de cursor, alt-screen `1049`), mas o console
entrega **o mesmo stream** para o fbcon e para o COM1: qualquer TUI escreveria
escapes ANSI no log serial, o que a regra de pureza do projeto proibe. Falta um
fan-out ciente do destino (fbcon cru, serial com texto puro) antes de rodar
programas de tela cheia.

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