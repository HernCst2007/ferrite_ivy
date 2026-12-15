# Ferrite + r8168 — DNS intermitente no `apk update` (bare metal): conceito, evidências e hipóteses

> Sintoma bruto (H61, imagem com o driver `r8168` v1):
>
> ```
> WARNING: updating https://dl-cdn.alpinelinux.org/alpine/v3.25/main/...: DNS: transient error (try again later)
> WARNING: updating and opening https://dl-cdn.alpinelinux.org/alpine/v3.25/community/...: DNS: transient error (try again later)
> v3.25.1-1-g75682d141fd [https://dl-cdn.alpinelinux.org/alpine/v3.25/main]
> 1 unavailable, 1 stale; 6100 distinct packages available
> ```
>
> Contexto comparativo: no QEMU (virtio-net + SLIRP) o mesmo kernel passa em
> tudo — `apk update` OK com 28643 pacotes, `apk add tree` OK (ver
> `build/apk-serial.log` do teste de 2026-12-15). No bare metal com a
> imagem anterior à `febdff6`, os dois repositórios falhavam com o mesmo
> erro e, antes do driver, nem DHCP existia (`proto=NONE`).

Este documento estrutura o conceito a partir de pesquisa nas fontes
primárias (datasheet Realtek, código do Linux `r8169`, musl, smoltcp,
apk-tools) cruzada com o código do Ferrite. Onde a evidência conclui,
afirma-se; onde não conclui, formula-se hipótese falseável com teste
discriminante — porque a correção já aplicada entre a v1 e a v2 do
driver **não** está provada como causa-raiz (ver H1).

---

## 1. O caminho completo de uma resolução de DNS no Ferrite

```
apk (musl estático)
 └─ getaddrinfo() ── musl: lookup_name.c (__res_msend)
     ├─ lê /etc/resolv.conf ── symlink → /proc/net/pnp (dinâmico)
     └─ UDP/53 para cada nameserver, queries A+AAAA em paralelo
         └─ socket UDP do smoltcp (inet.rs, fila RX/TX)
             └─ trait net::Nic::send/recv
                 └─ r8168.rs: descritores DMA + MSI
                     └─ MAC/PHY RTL8168 → roteador (DNS proxy típico)
```

Cada camada tem um modo de falha distinto que produz **a mesma string**
`DNS: transient error (try again later)`. É por isso que o sintoma sozinho
não localiza a camada — e por isso a instrumentação (contadores/logs de
drop no driver, §4) importa mais do que novas conjecturas.

### 1.1 Camada apk

O `apk update` busca o `APKINDEX.tar.gz` de cada repositório. Se a busca
falha mas existe índice em cache, o repositório entra como **stale**
(usável, desatualizado); sem cache, entra como **unavailable**. No
relato, `main` = stale (cache de uma busca anterior bem-sucedida) e
`community` = unavailable (nunca baixou). Ou seja: **em algum momento o
DNS resolveu** — a falha é intermitente, não total. O total
(`proto=NONE`, sem driver) já foi sanado pelo r8168.

### 1.2 Camada musl (resolv.c / res_msend.c / lookup_name.c)

Fatos do código-fonte do musl (git.musl-libc.org):

- `name_from_dns()` dispara **duas queries em paralelo** (A e AAAA)
  quando a família é `AF_UNSPEC`, com IDs distintos.
- `__res_msend_rc` reenvia as queries a todos os nameservers a cada
  `timeout/attempts` (defaults do `resolvconf`: **timeout 5 s,
  attempts 2** → retry aos ~2,5 s) até esgotar a janela total.
- Respostas são aceitas só se: vêm do endereço **para o qual** a query
  foi enviada, têm o **ID correspondente** e o rcode é positivo ou
  negativo (NXDOMAIN). `SERVFAIL` (rcode 2) **não** encerra a query —
  conta para `servfail_retry` e o loop continua até o timeout.
- No retorno, `lookup_name.c` é estrito com o par:
  ```c
  if (alens[i] < 4 || (abuf[i][3] & 15) == 2) return EAI_AGAIN;
  ```
  Se **qualquer** uma das queries do par não tiver resposta utilizável
  ao fim da janela, o resultado é `EAI_AGAIN` — mesmo que a outra tenha
  respondido perfeitamente. `EAI_AGAIN` é exatamente a string
  "DNS: transient error (try again later)" do apk (via `gai_strerror`).

### 1.3 Camada smoltcp / pilha IP do Ferrite

- `inet.rs` roda smoltcp 0.14 sobre o trait `Nic`. Com `csum() == true`
  (nosso r8168 e o igc), o smoltcp **confia** na verificação de checksum
  do hardware e não reverifica no RX (comportamento `Checksum::Both` do
  lado do driver). Consequência: se entregarmos um frame corrompido
  marcado como "checksum ok", o erro aparece corrompido duas camadas
  acima; se descartarmos um frame bom, a query simplesmente expira.
- UDP/IPv4 com checksum **zero** é legal (RFC 768) e deve ser aceito —
  o `l4_ok()` do Ferrite já trata esse caso (`nic.rs:101`), e o smoltcp
  moderno idem (a issue antiga smoltcp#280 foi corrigida; na 0.14 o
  `verify_checksum` só é chamado quando `checksum_caps.udp.rx()`).
- ARP/neighbor: pacote IP para vizinho desconhecido **não fica em
  fila** no smoltcp — dispara-se a solicitação ARP e o pacote de dados
  é descartado; quem reenvia é a camada superior (TCP retransmite; o
  musl, após `timeout/attempts`). Uma primeira query DNS logo após o
  lease pode, portanto, gastar um ciclo inteiro de retry esperando o
  ARP do gateway.

### 1.4 Camada do driver (a nossa, `r8168.rs`)

#### O descritor de recepção — onde a v1 errou de dword

No RTL8168, o primeiro dword do descritor RX (**opts1**) é a palavra de
status; o segundo (**opts2**) carrega a tag VLAN (datasheet RTL8111B/8168B,
"Rx Status Descriptor-2"). Bits de opts1 que importam aqui:

| Bit | Nome | Significado |
|---|---|---|
| 31 | OWN | 1 = NIC é dona do descritor; HW limpa ao entregar o frame |
| 30 | EOR | último descritor do anel |
| 29/28 | FS/LS | primeiro/último segmento de frame multi-descritor |
| 22 | RWT | watchdog de recebimento (frame > 8192 B) |
| 21 | RES | sumário de erro (CRC/RUNT/RWT/FAE) — válido só com LS setado |
| 19 | CRC | erro de CRC |
| 18/17 | PID1/PID0 | protocolo identificado pelo HW quando RxChkSum ligado |
| 16 | IPFail | checksum IP falhou |
| 15 | UDPFail | checksum UDP/IP falhou |
| 14 | TCPFail | checksum TCP/IP falhou |

Semântica do Linux (`r8169_main.c`, caminho RX default — a referência
autoritativa, já que não temos datasheet do 8168E):

1. `status & RxRES` → descarta (com estatísticas por RWT/RUNT/CRC).
2. `pkt_size < ETH_HLEN + ETH_FCS_LEN` → descarta.
3. Frame fragmentado (sem FS+LS) → descarta (buffers de 16 KiB tornam
   isso sinônimo de "frame > MTU esperado").
4. **Checksum falho nunca descarta.** `rtl8169_rx_csum()` apenas decide
   entre `CHECKSUM_UNNECESSARY` (HW diz que passou: par
   protocolo-ok-e-sem-fail-bit) e `CHECKSUM_NONE` (a camada superior
   reverifica em software). O frame é sempre entregue.

O driver v1 do Ferrite aplicava `(opts2 & (0x7 << 14))` como critério de
drop — **dword errado**: bits 14–16 de opts2 são bits da tag VLAN. Para
tráfego sem tag, opts2 tende a zero, então é *provável* que esse erro
raramente disparasse — a remoção na v2 está correta, mas **não é
evidência de que era a causa das falhas observadas**. Hipótese honesta:
H1 abaixo, com veredito pendente do teste da imagem v2.

O que a v2 faz hoje, alinhado ao Linux dentro das limitações do trait
`Nic` (que só tem um `bool csum()`): descarta por `RxRES`/fragmento/curto
**e** reverifica em software com `ipv4_bad_header()` + `l4_ok()` antes de
entregar. Como o smoltcp confia no HW quando `csum() == true`, essa
reverificação nossa é o substituto exato do `CHECKSUM_NONE` do Linux —
mais estrita que o modelo deles, mas correta se `l4_ok()` estiver certa.

#### Moderação de interrupção

`RxConfig` bit15 (`RX128_INT_EN`, 8168C+) adia o IRQ até acumular 128
bytes ou um temporizador interno. Respostas DNS pequenas (AAAA vazio,
~40–60 bytes) dependem desse temporizador; respostas típicas a
`dl-cdn` passam de 128 bytes. Não deveria causar perda de 5 s, mas é
uma variável a isolar se H5 se confirmar.

#### TX

O caminho TX (descritor único por frame, offload v2 com `TCPHO` em
opts2 — conferido contra `rtl8169_tso_csum_v2()`, que também seta o
campo fora do caso TSO) não tem nenhum sintoma observável: DHCP fecha
(oferta+ACK são RX de broadcast e TX de unicast) e o fetch HTTPS do
`main` completou em algum momento, o que exige TX+RX de TCP funcionais
em escala.

---

## 2. Hipóteses ranqueadas

| # | Hipótese | Mecanismo | Predição observável |
|---|---|---|---|
| H1 | Máscara no dword errado (opts2) descartava respostas | v1 descartava por bits 14–16 de opts2 | Imagem v2 resolve 100%; nos logs novos, zero drops |
| H2 | Falso-positivo do `l4_ok()`/`ipv4_bad_header()` em software | Resposta DNS válida (ex.: checksum UDP zero via proxy, IP com opções) reprovada no filtro pré-smoltcp | `r8168: rx drop` com `res=false frag=false`; contadores `rx_drop` sobem junto com as falhas |
| H3 | Perda do primeiro DNS por ARP não resolvido | 1ª query ao gateway descartada pelo smoltcp; retry do musl só aos 2,5 s; se o ARP também atrasar, a janela de 5 s acaba | 2º `apk update` na mesma sessão passa sempre; `ping <gw>` antes do apk "cura" a primeira vez |
| H4 | Par A+AAAA do musl vs. DNS proxy do roteador | Proxy retorna SERVFAIL/lentidão para AAAA; `lookup_name` exige o par inteiro → `EAI_AGAIN` mesmo com A respondendo | Com `dns=1.1.1.1` explícito (boot estático) passa; com DNS do roteador falha intermitente conforme o humor do proxy |
| H5 | Wakeup perdido (MSI/ack) ou `RX128_INT_EN` | IRQ ackado antes de drenar; frame fica no anel sem novo IRQ até próximo evento | Falhas sem nenhum contador de drop subindo; comportamento muda com polling |

Nota sobre H4: ela explica por que o QEMU passa (SLIRP responde AAAA
corretamente) e o bare metal falha por roteador — e por que é
intermitente (o proxy às vezes responde AAAA a tempo, às vezes devolve
SERVFAIL ou silêncio e o musl desiste do par).

## 3. Protocolo de teste discriminante (no alvo, nesta ordem)

Registrar a saída de cada passo; parar assim que uma hipótese cair.

1. **Baseline v2**: boot limpo → `apk update` imediato.
   - Passa os dois repos → H1 era a causa (ou H3+H1 juntas). Fim.
   - Falha igual → H1 descartada como causa única; seguir.
2. **`apk update` de novo** (mesma sessão, sem reboot).
   - Passa → forte evidência de H3 (estado quente: ARP, cache DNS do
     roteador). Mitigação de produto: pre-warm de ARP no `on_link_up`
     já existe via DHCP; considerar `ping` ao gateway no init.
   - Falha de novo → H3 enfraquece; seguir.
3. **`dmesg | grep r8168`** — os contadores/logs novos (`rx drop #N
   opts1=... opts2=... res=... frag=...`) separam o driver da pilha:
   - Drops com `res=true` → HW sinalizando erro real (cabo/switch/PHY).
   - Drops com `res=false frag=false` → H2 (nosso filtro em software).
   - **Nenhum drop** mas DNS falha → o driver está entregando tudo;
     o problema está acima (H4) ou é temporização (H5/H3).
4. **Pre-warm manual**: `ping -c2 <gateway>` (se o ping existir na
   imagem; senão qualquer tráfego ao gateway) → `apk update`.
   Passar só aqui confirma H3.
5. **DNS público direto**: boot com cmdline estático
   `ip=<ip-da-lan>/24,<gw> dns=1.1.1.1` (o parser aceita `dns=`,
   `inet.rs:769`) → `apk update`.
   - Passa → H4 confirmada (proxy do roteador × par A/AAAA).
   - Falha igual → volta para H5 (testar com MSI desligado é o próximo
     experimento de código).

## 4. Instrumentação já na imagem v2+

`r8168.rs::recv` conta `rx_ok`/`rx_drop` e loga os 10 primeiros drops
com `opts1`, `opts2`, comprimento e os flags `res`/`frag` crus do
descritor. Isso transforma o próximo boot no H61 num experimento:
qualquer drop futuro vem com a evidência de hardware junto, em vez de
outra rodada de palpites.

## 5. Atualização pós-v2 — `apk add curl`: 14/14 falhas determinísticas

> `apk add curl` → 14 pacotes, 14× `DNS: transient error`, 0 B instalados.
> Cada fetch do apk refaz a resolução de `dl-cdn.alpinelinux.org`; foram
> 14 resoluções consecutivas falhando da mesma forma.

Leitura à luz das hipóteses:

- **H1 morta como explicação suficiente**: a v2 já removeu a máscara
  opts2 e o sintoma persiste integralmente.
- **Perda aleatória enfraquece (H5)**: perder pacotes em taxa suficiente
  para zerar 14 resoluções seguidas (cada uma com retry interno do
  musl) convive mal com o índice do `main` já ter baixado uma vez e com
  DHCP/TCP funcionais. Falha determinística *por resolução* aponta para
  algo sistemático no conteúdo do diálogo DNS — o par A+AAAA contra o
  proxy do roteador (H4) produz exatamente esse padrão: toda resolução
  `AF_UNSPEC` morre no AAAA (SERVFAIL ou silêncio), e o A sozinho não basta.
- H2 continua possível; só os logs de drop do driver a separam — a
  instrumentação da §4 segue sendo o experimento decisivo barato.

**Mitigação implementada**: no handler do lease DHCP (`inet.rs`), além
dos servidores do lease, `1.1.1.1` é anexado como nameserver secundário
(se ausente). O musl consulta todos os nameservers em paralelo a cada
tentativa e aceita a primeira resposta utilizável por query; com um
resolvedor público na lista, o SERVFAIL/silêncio do proxy no AAAA deixa
de ser fatal, porque o par A+AAAA se completa pelo 1.1.1.1. É a mesma
filosofia do fallback da `febdff6` (que só disparava sem option 6),
estendida ao caso "option 6 presente mas ruim".

Trade-off registrado: queries passam a ir também ao resolvedor público
(mesmo regime do fallback já existente). Se o T3 (logs de drop do
driver) mostrar drops, esta mitigação deve ser revertida em favor da
correção no caminho RX.

**Confirmação pendente no alvo**: `apk update` sem warnings +
`dmesg | grep r8168` sem `rx drop`. Persistindo a falha, H2/H5 voltam
ao topo e os logs de drop decidem.

## 5.1 Atualização — DNS resolvido; community falha em I/O no download

> ```
> WARNING: updating and opening .../community/.../APKINDEX.tar.gz: I/O error
> v3.25.1-1-g75682d141fd [https://dl-cdn.alpinelinux.org/alpine/v3.25/main]
> 1 unavailable, 0 stale; 6100 distinct packages available
> ```

Leitura: a mitigação da §5 funcionou — o erro mudou de categoria
(`DNS:` → `I/O error`) e o `main` saiu de *stale* para fresco
(`0 stale`), ou seja, resolução + TCP + TLS + download completo do
índice do `main` passaram. H4 estava certa no essencial.

O `community` agora falha **depois** do DNS: erro de I/O na abertura/
transferência do arquivo (o índice do community é bem maior que o do
main). Hipóteses para a próxima rodada, em ordem:

1. **Transient/throughput sob carga**: download grande derruba a
   conexão (timeout do fetch do apk, janela TCP pequena do smoltcp,
   ACKs em rajada). Predição: repetir `apk update` às vezes passa;
   `apk add curl` (deps no `main`) funciona mesmo com o community caído.
2. **Drops de RX sob rajada no r8168**: a switch/router entrega em
   rajada gigabit; se o dreno via MSI/softirq não acompanhar, frames
   somem e o TCP/TLS percebe como erro de I/O. Predição: linhas
   `r8168: rx drop` no `dmesg` correlacionadas com os downloads grandes,
   e nenhuma nos downloads pequenos (índice main).
3. **Corrupção silenciosa sob carga**: checksum confiado ao HW —
   improvável dado que o TLS do `main` passou com MAC íntegro.

Experimento discriminante (no alvo): `apk update` de novo →
`apk add curl` → `dmesg | grep r8168`. Se (1) passar na repetição, era
transient. Se drops aparecerem só nos downloads grandes, H2/H5 voltam
como problema de throughput do caminho RX sob rajada.

## 5.2 Atualização — instabilidade entre boots (timeout + DNS), handler NAPI-style

> Boot seguinte: `main` falha com `Operation timed out`, `community`
> com `DNS: transient error`; `apk add curl` em seguida falha os dois
> por DNS e `curl` some do índice (cache zerado a cada boot, initramfs).
> Comportamento por boot: ora resolve e fecha o `main`, ora nada —
> alta variância entre boots, falhas em camadas diferentes (resolução
> *e* transferência).

Esse padrão (funciona às vezes, em camadas diferentes) é a assinatura
típica de **wakeup perdido** no caminho de recepção, não de filtro de
pacote determinístico: uma resposta DNS ou um segmento TCP que chega
sem gerar dreno da fila fica invisível até o próximo evento casual
(retry do musl, ACK, timeout do smoltcp) — e às vezes o próximo evento
demora mais que a janela do apk.

Mecanismo suspeito no handler v1/v2: o status era lido, filtrado pela
máscara e ackado; um frame que aterrissa entre a leitura e o ack tem
o bit limpo pelo ack sem novo IRQ (o evento foi consumido). Bits fora
da máscara também nunca eram ackados (ficavam latcheados).

**Correção implementada (padrão NAPI do Linux, adaptado)**:

1. Handler: lê o status, **mascara o dispositivo** (`IntrMask=0`),
   ack de **todos** os bits lidos, marca `irq_masked`, acorda a pilha.
2. `recv()`: ao esvaziar o anel, **desmascara e re-checa uma vez** —
   frame que chegou durante o mascaramento está com o bit latcheado e
   dispara IRQ ao desmascarar; se o re-check o vir, entrega no mesmo pase.
3. `RX128_INT_EN` removido do `RxConfig`: a moderação que o Linux usa
   não é necessária agora que o mascaramento até drenar já coalesce,
   e ela atrasa justamente as respostas DNS pequenas e solitárias.

**Confirmação pendente**: 2–3 boots seguidos com `apk update` +
`apk add curl` estáveis *e* `dmesg | grep r8168` sem drops. Se a
instabilidade persistir sem drops, os próximos suspeitos são
EEE/Green-Ethernet do PHY (link flapping — procurar `link down/up`
repetido no dmesg) e temporização do smoltcp sob rajada.

## 6. Fontes

- Realtek RTL8111B/RTL8168B Registers DataSheet 1.0 —
  `people.freebsd.org/~wpaul/RealTek/RTL8111B_8168B_Registers_DataSheet_1.0.pdf`
  (C+CR/RxChkSum; Rx Status Descriptor-1/-2: OWN/EOR/FS/LS/RES/RWT/CRC, opts2 = VLAN tag)
- Linux `r8169_main.c` (torvalds/linux) — enum `rtl_rx_desc_bit`
  (PID/IPFail/UDPFail/TCPFail em opts1), `rtl8169_rx_csum()`,
  `rtl8169_check_rx_desc_error()`, `rtl_rx()`, `rtl8169_tso_csum_v2()`
  (`TCPHO_SHIFT` também fora do TSO)
- musl — `src/network/lookup_name.c` (par A/AAAA, `EAI_AGAIN` no par),
  `src/network/res_msend.c` (janela `timeout/attempts`, match por
  ID+origem, retry em SERVFAIL), `src/network/resolvconf.c` (defaults)
  via git.musl-libc.org
- smoltcp — issue #280 (checksum UDP zero em IPv4) e `ChecksumCapabilities`
  na 0.14 em uso
- apk-tools — `src/app_fetch.c` (semântica stale/unavailable do cache
  de índices)
- Ferrite — `kernel/src/net/{inet.rs,nic.rs,r8168.rs}`,
  `docs/research/igc/` (padrão de pesquisa do driver Intel)

## 7. Revisões pós-pesquisa (Linux/FreeBSD/OpenBSD/foruns)

| Fonte | Achado | Mudança no Ferrite |
|---|---|---|
| FreeBSD `if_re` via driver Ranix (testado em rev 0x15/XID 0x541) | Desliga ASPM; início com travas ordenadas; bus-master por último; MTPS/INTRMOD; bits C+ TXENB/RXENB/PCI_MRW; DrvLoad em ver>=40; sequência PHY clause-22 (reset+advertise) | ASPM/ECPM off via PCIe Link Control; RO+NS limpos no Device Control (anéis em RAM cacheada precisam de snoop; OWN write-back não pode ultrapassar dados); `pci.enable()` só após anéis válidos, TE/RE por último; MTPS=16, INTRMOD=0; CPlusCmd += 0x000b; CFG1 DrvLoad ver>=40 |
| Linux `r8169` (phy_config) | Disable EEE em 8168E-v2+ (`MDIO_AN_EEE_ADV=0`); `rtl_supports_eee` ver>=34; ASPM desabilitado quando plataforma não declara seguro | EEE advertisement zerado via MMD AN reg 60 para ver>=32; ASPM off incondicional |
| rust_so_kernel (driver Rust p/ 8168H) + fóruns Debian/Radxa | 8168H: gigabit cai ~400 ms após subir, repetidamente com EEE ligado; estabiliza a 100 Mb | Mesmo item EEE acima; se flapping persistir no H61, próximo passo é a tabela EPHY da XID exata |
| OpenBSD `re(4)` | TX poll pode ser ignorado com transmissão em curso; re-kick necessário | `flush()` dispara doorbell sempre que houver `dirty>0`, não só frames novos |
| Linux netdev 2024 / Ranix (polling) | IRQ é transição 0→não-zero de `status & mask`; wakeup perdido é possível | Já corrigido (§5.2); adicionado fallback de polling de 5 ms (kthread `r8168-poll`): dano de qualquer wakeup perdido limitado a ~5 ms em vez de timeout do musl |

### Auditoria Rust (skill actionbook/rust-skills)

Aplicadas as skills `domain-embedded`, `unsafe-checker` e
`m07-concurrency` do repositório
https://github.com/actionbook/rust-skills (clonado em `/tmp/rust-skills`,
uso em modo skills-only, sem instalar o plugin/hooks no Ferrite):

- **domain-embedded**: o "no heap" da skill não se aplica — o Ferrite é um
  kernel `no_std` *com* allocator; `Vec` fixo de endereços físicos dos
  anéis é aceitável. ISR não bloqueia: handler não toma lock, só chama
  `inet::wake()` (wake não-bloqueante) e `kthread::enqueue`.
- **unsafe-checker**: todos os blocos `unsafe` de `r8168.rs` ganharam
  comentários `// SAFETY:` (acessores MMIO voláteis, `p2v`/direct-map e
  páginas DMA vazadas de propósito, contrato de `desc_word`, janelas de
  vida das fatias RX/TX). `unsafe impl Send` de `RxQ`/`TxQ` documentado
  como válido somente porque todo acesso é via `SpinLock`.
- **m07-concurrency**: contadores com `Relaxed` (estatística), troca
  `irq_masked` com `AcqRel`, mutex nunca tomado no handler — conforme.
  Nenhum `unwrap()` no driver (grep limpo).
