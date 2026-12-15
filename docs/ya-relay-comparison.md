# yagna's old network library (ya-relay) next to golem-p2p

Status: phase 1, 2026-12-15. How ya-relay, the network library yagna
ships, carries traffic; a tool that measures it the way
`smoltcp-experiments` measures golem-p2p; the first figures of both on one
machine over loopback; and a proposal for measuring both on the same shaped
network. Every statement is marked *source* (read from the code at the
revisions below, with file and line), *measured* (the runs of section 9) or
*inferred* (explained from the code, not tested by a run of its own).

Revisions:

* ya-relay at 7cbe72a7 (`ya-relay-client` 0.8.0, `ya-relay-stack` 0.5.1,
  smoltcp 0.10.0), the revision yagna pins for the client. Paths without a
  repository name are ya-relay paths at this revision.
* yagna `main` at d947d94f (`yagna ...` paths). It pins the client at
  7cbe72a7 and, for the VPN's own TCP stack, `ya-relay-stack` 0.5.0 at
  c92a75b0 (`yagna Cargo.toml:300-301`).
* yagna's branch `golem-p2p` at db400ff6 (`yagna/golem-p2p ...` paths), for
  the golem-p2p column.
* golem-p2p: this repository.

## 1. Summary

**What the old stack is** (source, sections 2 to 7). Each node has one UDP
socket. Everything for a peer goes in `Forward` packets: a 23-byte header
(session ID, slot, flags) and a payload encrypted with AES-256-GCM-SIV under
a key from the two processes' session keys. Two of the three channels,
reliable (GSB calls) and transfer (file transfer), are TCP connections of a
user-space TCP stack (smoltcp 0.10) inside the yagna process, one per
channel and direction; the third, unreliable (VPN packets), is one packet
per message with no delivery guarantee. The TCP has no congestion control,
sends at most its 128 KiB send buffer per round trip and runs its timers on
a 250 ms tick. Two nodes talk directly only if the relay server can reach
one of them unsolicited; otherwise every packet goes through the relay
server, which forwards UDP by slot with no rate limit. There is no hole
punching. The whole stack runs on one thread.

**Loopback figures** (measured, section 9; medians of 3 runs):

| | ya-relay | golem-p2p |
|---|---|---|
| bulk, one connection, direct, MiB/s | 118 | 1110 (TCP in a stream: 776) |
| bulk, relayed, MiB/s | 105 | 173 (TCP in a stream: 147) |
| node CPU per GiB, sender / receiver, direct, s | 7.6 / 8.4 | 0.91 / 0.86 |
| node CPU per GiB, relayed, s | 8.0 / 9.0 | 3.7 / 5.9 |
| relay server CPU per GiB, s | 8.7 | 10.2 |
| peak memory, node / relay server, MiB | 10 to 15 / 8.4 | 20 to 26 / 10 to 13 |
| connect, direct / relayed, ms | 1 / 1 | 1 / 5 to 6 |
| request p50 alone, direct / relayed, ms | 0.62 / 1.14 | 0.70 / 1.08 |
| request p50 beside bulk, direct / relayed, ms | 1.19 / 1.30 | 0.64 / 3.46 |

**Where the old library is worse** (each with its evidence below):

* **Slower and dearer per byte**: on loopback, one ya-relay connection
  carries a tenth of a golem-p2p stream and costs eight to ten times the
  CPU per GiB at each end (measured; section 9, table A). The limit is one
  thread of the receiving node (0.97 of a core); encryption takes a third
  of it (175 MiB/s without, measured).
* **No congestion control, and a window fixed by the send buffer**
  (source, section 3): at most 128 KiB per round trip per connection,
  3.5 MiB/s at 36 ms and 0.83 MiB/s at 150 ms (inferred), against 33 and
  8 MiB/s per golem-p2p stream (`crates/golem-p2p/src/tuning.rs:15-18`).
  Raising the buffer does not help: at 256 KiB the receiver's socket
  already drops and the rate falls, at 1 MiB and more it collapses below
  1 MiB/s (measured, table D).
* **No hole punching** (source, section 5): two nodes that are not both
  reachable unsolicited always talk through the relay server.
* **Requests beside bulk, direct**: 1.19 ms beside a transfer against
  golem-p2p's 0.64 ms, while carrying a tenth of the data (measured,
  table B).
* **Head-of-line blocking between GSB calls**: all calls to a peer share
  one TCP connection; a large call doubles the answer time of the small
  ones beside it (2.50 against 1.19 ms; measured, table B).
* **No back-pressure on received data** and unbounded queues inside the
  stack (source, section 7): a slow consumer makes memory grow instead of
  slowing the sender down.
* **Weaker encryption setup** (source and inferred, section 4): one session key
  per process (no forward secrecy within its life), packet headers and
  control packets unencrypted, and an unencrypted fallback when the peer
  offers none.
* **Unreliable channel loses under load**: 30 % of messages lost at the
  receiving socket when sent as fast as possible (measured); nothing
  paces it.

**Where the old library is better or equal** (measured unless marked):

* **Smaller**: half the memory per node (10 to 15 against 20 to 26 MiB) and
  two thirds of the relay server's (8.4 against 12.7 MiB under load).
* **A cheaper relay server per GiB**: 8.7 against iroh-relay's 10.2 CPU
  seconds (and 12.4 for TCP in a stream), with its packets forwarded as
  plain UDP, no TLS or TCP.
* **Request latency alone**: equal, or a little lower direct (0.62 against
  0.70 ms direct, 1.14 against 1.08 relayed); golem-p2p opens a QUIC
  stream per request.
* **Requests beside bulk on the relayed path**: lower (1.30 against
  3.46 ms), because its small window never fills a queue, while golem-p2p
  fills the relayed path (QUIC's round trip grows from 0.7 to 2.7 ms and
  it loses 0.2 to 0.3 % of its packets), carrying 1.7 times the data.
* **Connecting through the relay**: 1 ms against 5 to 6 ms, and no wait
  for a home relay at start (golem-p2p with `--relay-only` starts in
  about 257 ms, ya-relay in 1 to 115 ms with the server's proof of work).
* **Simpler on the wire**: one UDP protocol for everything, the relay
  server included (inferred from source).

## 2. Channels and the wire

| channel | on the wire | what yagna puts on it | golem-p2p |
|---|---|---|---|
| reliable | a TCP connection of the virtual stack to port 1 of the peer's virtual IPv6 address, one per direction (`client/src/transport/tcp_registry.rs:23-43`, `:490-492`); its IP packets in `Forward` packets, flags `ENCRYPTED` (`client/src/direct_session.rs:204-213`) | every GSB call to `/net/...` and `/from/A/to/B/...` (`yagna core/net/src/hybrid/service.rs:188-221`), one message per call with a 4-byte length in front (`:1330`, `client/src/transport/transport_sender.rs:114-118`, `crates/proto/src/codec/forward.rs:183-190`) | a new QUIC stream per call (`yagna/golem-p2p core/net/src/p2p/transport.rs:178-230`) |
| transfer | the same, port 2 | `/transfer/net/...` (`service.rs:195-201`, `:228-235`): file transfer (gftp, `yagna exe-unit/components/transfer/src/gftp.rs:47`, `:93`; `yagna core/gftp/src/gftp.rs:142`) in 40 KiB chunks (`yagna core/gftp/src/gftp.rs:21`), 8 chunk requests at a time on the provider (`yagna exe-unit/components/transfer/src/gftp.rs:24`, `:59`) | the same as reliable: a stream per call (`yagna/golem-p2p core/net/src/p2p/mod.rs:55-61`) |
| unreliable | one `Forward` packet per message with `UNRELIABLE_FLAG` (`crates/proto/src/proto.rs:25`, `:66-77`), not framed (`service.rs:1329`) | the VPN's IP packets, `/udp/net/NODE/vpn/NET/raw` (`yagna core/vpn/src/network.rs:892-897`, `yagna core/vpn/src/requestor.rs:439`) | one long-lived stream per (caller, callee) pair, in order; QUIC datagrams only with `YA_NET_VPN_DATAGRAMS=on` (`yagna/golem-p2p core/net/src/p2p/mod.rs:61-80`) |

* **The `Forward` packet** (source): a 23-byte header, a 1-byte tag, a
  16-byte session ID, a 4-byte slot and 2 bytes of flags
  (`crates/proto/src/proto.rs:20-27`, `:105-111`). Slot 0 means "for the
  peer of this session"; any other slot is, from a node to the relay
  server, the destination's number at the server, and from the server to a
  node, the source's (`server/src/server/forward.rs:125-132`). Encrypted
  payloads carry a 12-byte nonce and a 16-byte tag
  (`client/src/encryption.rs:15`, `:125-135`). Session setup,
  registration, pings and reverse-connection requests are protobuf packets
  (`crates/proto/src/codec/datagram.rs:25-50`).
* **Datagram size** (source; measured: the tool reports `mtu` 1370): the
  virtual interface's IP MTU is 1500 minus 74 bytes of headers as the
  library counts them (Ethernet 14, IPv6 40, "UDP" 20;
  `crates/stack/src/packet.rs:10-14`) minus 56 bytes of its own (a tag of
  up to 5, the header of 23, which holds the tag already, nonce and tag
  28): 1370 (`client/src/config.rs:170-173`,
  `crates/core/src/udp_stream.rs:119-160`). `YA_NET_MTU` changes the 1500.
  A full packet carries 1421 bytes of UDP payload (23 + 28 + 1370).
* **The UDP socket** (source): one per node, bound to `YA_NET_BIND_URL`
  (yagna: `udp://0.0.0.0:11500`, `yagna core/net/src/config.rs:39-40`), with
  the kernel's default buffer sizes: the library sets none
  (`crates/core/src/udp_stream.rs:26-36`). On the measuring machine the
  default receive buffer is 212 992 bytes.

## 3. The TCP stack

* **Where it runs** (source): smoltcp 0.10.0 in `ya-relay-stack` 0.5.1,
  one virtual interface per node in the yagna process, IPv6 addresses made
  from node IDs (`client/src/transport/tcp_registry.rs:494-512`). The VPN
  has a second, separate stack (`ya-relay-stack` 0.5.0, smoltcp 0.8.1;
  `docs/smoltcp-versions.md`, section 11); it is not part of this
  comparison. All of it runs on the thread that runs the client: the
  stack, the routers and the per-packet tasks are local tasks
  (`crates/stack/src/network.rs:691`, `:731`,
  `client/src/transport/virtual_layer.rs:320`, `:330`, `:469`; yagna's,
  too: `yagna core/net/src/hybrid/service.rs:238`); only the proof of
  work of the session setup runs elsewhere (section 6).
* **Buffers** (source): receive 4 MiB, send 128 KiB, both allocated whole
  when the socket is made (`crates/stack/src/socket.rs:508-518`, `:537-539`).
  yagna does not change them (`yagna core/net/src/hybrid/service.rs:263-269`).
  A peer can have four connections (reliable and transfer, each direction;
  `tcp_registry.rs:34-43`), 16.5 MiB of buffers, resident only as far as
  they are used (inferred; the nodes peak at 10 to 15 MiB, measured).
* **Segment and window** (inferred from source): MSS 1310 (1370 minus 40
  for IPv6 and 20 for TCP). The receiver offers up to 4 MiB (window scale
  7); the sender keeps at most its send buffer, 128 KiB, unacknowledged, so
  the send buffer is the window: at most 128 KiB per round trip, 3.5 MiB/s at
  36 ms, 1.4 MiB/s at 90 ms, 0.83 MiB/s at 150 ms, for each connection.
* **Settings** (source): Nagle off, delayed ACK 40 ms, keep-alive 30 s,
  timeout 120 s (`crates/stack/src/socket.rs:20-30`, `:411-417`). The
  variable that turns Nagle on is `YA_NET_TCP_ACK_DELAY` (`:15`); the delay
  is `YA_NET_TCP_ACK_DELAY_MS` (`:14`).
* **No congestion control** (source): smoltcp 0.10.0 has none; the sender
  sends whatever the window allows, at once. Its retransmission timeout
  follows the round trip down to 10 ms (`RTTE_MIN_RTO`, smoltcp 0.10.0
  `src/socket/tcp.rs:150`).
* **Timers** (source): the stack is polled when a packet arrives
  (`client/src/transport/virtual_layer.rs:269-277`), when the application
  writes, and every 250 ms (`YA_NET_STACK_POLL_MS`,
  `crates/stack/src/network.rs:377-385`, `:729-740`). smoltcp's own next
  timer (`poll_delay`) is not used, so a delayed ACK or a retransmission
  waits for the next packet or the next tick (inferred).

## 4. Encryption

* **On in yagna's build** (source): yagna's default features include
  `encryption` (`yagna Cargo.toml:13`, `:27`), which turns on
  `ya-relay-client/encryption` (`yagna core/net/Cargo.toml:12`). Not
  `encryption-strict`.
* **Keys** (source): each process makes one secp256k1 session key at start
  (`client/src/config.rs:178`); the session handshake carries it, bound to
  the node's identities by their signatures
  (`client/src/session/session_initializer.rs:246-322`). The AES-256-GCM-SIV
  key is the ECDH secret of the two session keys
  (`client/src/encryption.rs:41-63`, `crates/core/src/crypto.rs:34`). The
  same session key serves every session of the process until it restarts
  (inferred: no forward secrecy within a process's life).
* **What it covers** (source): the payload of every `Forward` packet, all
  three channels, direct and relayed (`client/src/routing_session.rs:68-73`).
  Not covered: the `Forward` header (session ID, slot, flags) and all control
  packets (session setup, registration, pings, reverse connection), which
  never pass `encrypt` (inferred: `routing_session.rs:71` is its only use on
  the data path).
* **Not strict** (source): a peer that offers no encryption gets a session
  without it (`encryption.rs:47-60`), and such a session accepts unencrypted
  packets (`client/src/session.rs:1980-1986`, `:2009-2011`).
* **golem-p2p**: QUIC with TLS 1.3 on every connection, ephemeral X25519
  per connection, no unencrypted mode (`docs/design.md`, section 4).

## 5. Paths: direct, reverse, relayed

* **Order** (source): direct, then reverse, then relayed
  (`client/src/session.rs:1120-1210`). No hole punching: the list of methods
  ends with "Here should be NAT punching type(s) defined in the future"
  (`session.rs:132-137`).
* **Direct** (source): only to a peer that the relay server lists with
  public endpoints (`session.rs:1238-1249`). The server lists a node's
  address only if a ping from a second server socket reached the node at the
  address it registered from (`server/src/server/register.rs:95-170`,
  `server/src/server/ip_checker.rs:94-110`): 1 s timeout, 3 retries 200 ms
  apart (`ip_checker.rs:29-41`), the result cached for 60 s per address
  (`register.rs:108-109`). A node behind a NAT or a firewall that drops
  unsolicited UDP is never public.
* **Reverse** (source): if we are public and the peer is not, the server
  asks the peer to connect to us (`session.rs:1272-1340`), waiting 3 s and
  then 13 s (`client/src/config.rs:195-196`).
* **Relayed** (source): otherwise every packet goes to the relay server with
  the destination's slot (`client/src/direct_session.rs:186-200`). The
  server looks up the source session and the destination slot, re-encodes
  the packet and sends it from a task spawned per packet
  (`server/src/server/forward.rs:92-155`).
* **Limits in the relay server** (source): none on rate or size. The client
  obeys `PauseForwarding` (`client/src/session.rs:1761-1768`), but this
  server never sends it (no use outside the client and the protocol
  definitions). One worker thread and one `SO_REUSEPORT` socket per CPU
  (`server/src/server.rs:59-68`, `server/src/udp_server.rs:84-105`,
  `server/src/udp_server/socket.rs:242`), a receive buffer of 4 MiB asked
  for (`udp_server.rs:91`, `udp_server/socket.rs:252-254`; the kernel caps
  it at `net.core.rmem_max`), at most 32 requests in progress per worker
  (`server.rs:61`, `udp_server.rs:120`); forwarded packets are not counted
  against that (`forward.rs:139-153`).
* **golem-p2p**: iroh. Direct after hole punching, the relay coordinating
  it; until then, or when it fails, the QUIC packets go over the node's
  TLS connection to its home relay, which cannot read them
  (`docs/design.md`, sections 4 and 9).

## 6. Sessions: setup, keep-alive, reconnect

* **Setup** (source): with the relay server, a session request, a
  proof-of-work challenge (difficulty 16 by default,
  `server/src/server/session.rs:67-68`; solved on a blocking thread,
  `crates/core/src/challenge.rs:36`), a signed answer, then registration
  with the address check of section 5. With a peer, the same handshake with
  difficulty 1 (`client/src/config.rs:180`), directly or through the server,
  then `ResumeForwarding` (`client/src/session/session_initializer.rs:203-360`).
  Request timeout 3 s (yagna, `yagna core/net/src/config.rs:47-48`),
  challenge timeout 8 s (`client/src/config.rs:194`). Then each channel's
  TCP handshake. Two round trips for the session and one for TCP before the
  first byte (inferred).
* **Keep-alive** (source): a session that was silent for the expiration
  time (yagna 15 s, `yagna core/net/src/config.rs:45-46`; the library's
  default is 25 s, `client/src/config.rs:185-187`) gets up to three pings
  200 ms apart and is closed if none is answered
  (`client/src/session/expire.rs:19-60`,
  `client/src/raw_session.rs:198-220`). The TCP connections have their own
  keep-alive and timeout (section 3).
* **Reconnect** (source): the session with the relay server is set up again
  with exponential backoff up to 300 s
  (`client/src/session/keep_alive.rs:13-72`, `client/src/config.rs:188`);
  yagna starts without the server if it cannot reach it (`FailFast::No`,
  `yagna core/net/src/hybrid/service.rs:268`). Sessions with peers come
  back on the next packet; the TCP connections outlive a lost session
  (`client/src/session.rs:150-158`,
  `client/src/transport/virtual_layer.rs:461-467`).
* **golem-p2p**: a QUIC handshake and a Hello/Welcome exchange; QUIC
  keep-alives every 5 s, idle timeout 30 s; a timed-out request fails alone
  (`docs/design.md`, section 7).

## 7. Queues and what they do when full

| queue | bound | when full | where |
|---|---|---|---|
| application to TCP | a channel of 1 per connection, then the 128 KiB send buffer | the sender waits | `crates/stack/src/network.rs:671-698` |
| TCP to UDP | none: an unbounded event queue, one spawned task per packet | grows | `network.rs:756-760`, `client/src/transport/virtual_layer.rs:441-470` |
| to the socket | a channel of 100 per node, then `send_to` | the sender waits | `crates/core/src/udp_stream.rs:78-104` |
| socket receive buffer | kernel default (212 992 bytes here) | the kernel drops | `udp_stream.rs:26-36` |
| into the stack | none: the device's queue, emptied by the poll that follows each packet | grows | `crates/stack/src/device.rs:91-94`, `client/src/transport/virtual_layer.rs:269-277` |
| TCP to application | none: the stack's ingress channel and `ForwardReceiver` are unbounded; yagna adds a task per payload and a queue of 8 per peer and channel | grows; the receive window does not close (inferred) | `network.rs:97-98`, `:756-760`, `client/src/transport.rs:26`, `virtual_layer.rs:404-431`; `yagna core/net/src/hybrid/service.rs:769-834` |
| unreliable send | no queue of its own: encrypted and put into the channel of 100 | the sender waits | `client/src/routing_session.rs:55-90` |
| relay server | 4 MiB socket buffer (asked for), a spawned task per forwarded packet | the kernel drops | `server/src/udp_server.rs:91`, `server/src/server/forward.rs:139-153` |

So (inferred): nothing in the library drops a packet; the kernel's socket
buffers do. A slow application does not slow its peer down: received data
waits in memory without a bound. The only brake on a sender is its 128 KiB
send buffer, and the only brake on unreliable messages is the socket.

golem-p2p (source): QUIC flow control, 1.25 MB per stream and 10 MB
unacknowledged per connection by default, Cubic congestion control
(`crates/golem-p2p/src/tuning.rs:76-101`, `:157-170`); a stream that the
application does not read stops its sender.

## 8. The measuring tool

`ya-relay-measure/` measures ya-relay the way `smoltcp-experiments listen`
and `dial` measure golem-p2p. It is a crate of its own outside the
workspace (an empty `[workspace]`, its own `Cargo.lock`, the toolchain
ya-relay pins, 1.97.0), so the old library's dependencies stay out of the
workspace's lock file and its security checks. It depends on
`ya-relay-client`, `ya-relay-core` and `ya-relay-server` at 7cbe72a7 with
the `encryption` feature, as yagna builds them (`--no-default-features`
builds it without).

Commands, all on real UDP sockets, each a process of its own:

* `server -- ARGS`: the relay server of the same revision, started as its
  binary starts it (`ya_relay_server::run`), with the server's own options;
  without its metrics and web endpoints.
* `nat --listen ADDR --server ADDR`: a port-restricted NAT in front of one
  node, for relayed runs on one machine. ya-relay uses the relayed path
  only when the relay server cannot reach a node unsolicited (section 5);
  on loopback it always can, and neither the client nor the server has a
  setting to skip the direct path. The node is given the NAT's address as
  its relay; the NAT sends everything on to the server from one socket
  connected to the server, so the server's address check from its second
  socket does not reach the node. Neither the library nor the server is
  changed. The NAT costs one user-space hop each way at each node; its CPU
  time is reported apart.
* `listen --relay URL`: a node that prints a `ready` line (node ID, whether
  the server found it public) and serves runs.
* `dial --relay URL --to NODE_ID`: a node that connects, makes one run and
  prints one JSON line.

A run: bulk data on one channel (`--channel reliable|transfer|unreliable`,
or `none`) for `--duration` (10 s), upload or download, in messages of
`--chunk` (64 KiB, what `smoltcp-experiments` writes at a time; unreliable:
`--datagram`, 1300 bytes); and with `--requests`, a request of 100 bytes on
the reliable channel answered with 1000 bytes, one at a time, a new one
every 20 ms (or at once if the answer came later). Requests beside bulk on
the transfer channel are yagna's GSB calls beside a file transfer; beside
bulk on the reliable channel, calls behind a large call. All messages use
yagna's framing (section 2); control messages go on the reliable channel
before and after the data.

Reported, with the field names of `smoltcp-experiments`: `total`
(`mib_s`, the steady rate `steady_mib_s` over the second half of the
receiver's first-to-last byte, `ttfb_ms`), `cpu` per end (user and system
seconds, cores, the busiest thread), `memory` per end (peak and current
resident), `path` (`direct` or `relay` at start and end, `bind_ms`: the
client's start with its server session and registration, `connect_ms`:
the session with the peer and the reliable channel's TCP handshake),
`requests` (p50, p90, p99, max), `unreliable` (sent, received, lost),
`socket_drops` per end (the kernel's drop counter of the node's socket) and,
with `--counters`, the library's own packet and byte counters. The library
counts no retransmissions (smoltcp 0.10 does not expose them) and drops
nothing itself (section 7), so the socket drop counter is the loss counter.

yagna's settings are the defaults; every deviation is a flag:

| setting | default (yagna) | flag |
|---|---|---|
| relay server | none | `--relay udp://HOST:PORT` |
| bind address | `127.0.0.1:0` (yagna: `0.0.0.0:11500`) | `--bind` |
| session expiration | 15 s | `--session-expiration` |
| session request timeout | 3 s | `--session-request-timeout` |
| TCP receive buffer | 4 MiB | `--tcp-rx-buffer` |
| TCP send buffer | 128 KiB | `--tcp-tx-buffer` |
| library counters | off (yagna records none) | `--counters` |
| encryption | on | build with `--no-default-features` |
| identity | a throwaway key per process (yagna: its identity service) | none |

Differences from yagna that remain (inferred): the tool hands received
payloads to its counters inline, where yagna spawns a task per payload and
decodes GSB messages (`yagna core/net/src/hybrid/service.rs:769-834`), so
its CPU figures are the library's, a lower bound for yagna. The same holds
for golem-p2p: `smoltcp-experiments` does not include the GSB layer of
yagna's `golem-p2p` branch.

ya-relay's own examples measure other things: `client/examples/perf.rs`
the relay server's answers per second and how many connections it holds,
`client/examples/saturate.rs` the reliable channel's rate every few
seconds, without yagna's framing, CPU, latency or a relayed path. The tool
does not use them.

**Changes to `smoltcp-experiments`** for the same cells: `--requests`
(the same request and answer on a new stream per request, as yagna's
`golem-p2p` branch opens one per GSB call; `--conns 0` for requests
alone), and `memory` and `ttfb_ms` in its report.

**`ya-relay-measure/compare.py`** runs the cells of section 9 for both
libraries, with fresh processes for every run (relay server, NATs or a
local iroh relay with a self-signed certificate, both nodes), reads the
servers' CPU and peak memory from `/proc`, and writes every run's report
and a summary with median and range:

    python3 ya-relay-measure/compare.py \
        --ya-relay-measure target/release/ya-relay-measure \
        --smoltcp-experiments target/release/smoltcp-experiments \
        --iroh-relay iroh-relay --relay-cert relay.crt --relay-key relay.key \
        --out results --runs 3 --duration 10s --cpus 0,2,4,6,8,10,12,14

One run by hand, direct:

    B=target/release/ya-relay-measure
    $B server -- --listen-on 127.0.0.1:47470 &
    $B listen --relay udp://127.0.0.1:47470 --runs 1 &   # prints node_id
    $B dial --relay udp://127.0.0.1:47470 --to NODE_ID --channel transfer \
        --requests --duration 10s

Relayed: start `$B nat --listen 127.0.0.1:47471 --server 127.0.0.1:47470`
and another on 47472, and give each node one of them as `--relay`.

## 9. Loopback figures

**Conditions** (measured). One machine (Intel i9-13900), loopback, no
shaping. All processes of a run (relay server, NATs, both nodes) on the
same eight cores, one hardware thread each, nothing else on them; fresh
processes for every run; bulk for 10 s; three runs per cell, given as
median (range). Both libraries with encryption as shipped. ya-relay: the
tool of section 8 with yagna's settings; the relay server with one worker
per core it was given (8) and warnings-only logging (the server binary's
default logs every packet). golem-p2p: `smoltcp-experiments` with
golem-p2p's defaults; "stream" is one plain QUIC stream (`--carrier
raw`), "TCP in a stream" is smoltcp 0.14 TCP set like ya-relay's (MTU
1370, receive buffer 4 MiB, send buffer 128 KiB, Nagle off, delayed ACK
40 ms, no congestion control) on one stream, where yagna's old channel is
TCP. Relayed: ya-relay through the NATs of section 8 and its relay
server; golem-p2p with `--relay-only` through a local iroh-relay built
from the iroh revision in `Cargo.lock`, over HTTPS with a self-signed
certificate. All 72 runs completed on the intended path.

CPU per GiB: a process's user and system seconds over the run, per GiB
the receiver got. Busiest thread: the cores used by the process's busiest
thread. Peak memory: the process's peak resident size.

**Table A: bulk upload, one connection** (measured)

| library, carrier | path | steady MiB/s | CPU s/GiB sender | CPU s/GiB receiver | CPU s/GiB relay server | receiver's busiest thread | peak MiB sender / receiver / relay |
|---|---|---|---|---|---|---|---|
| ya-relay reliable | direct | 118 (117-118) | 7.59 (7.57-7.62) | 8.42 (8.42-8.48) | - | 0.97 | 10.1 / 13.8 / 8.0 |
| ya-relay transfer | direct | 118 (116-118) | 7.64 (7.61-7.69) | 8.50 (8.49-8.51) | - | 0.97 | 10.2 / 14.2 / 7.9 |
| ya-relay reliable, no encryption | direct | 175 (170-176) | 5.75 (5.73-5.78) | 5.47 (5.46-5.48) | - | 0.94 | 10.1 / 13.7 / 8.0 |
| golem-p2p stream | direct | 1110 (1105-1134) | 0.91 (0.91-0.93) | 0.86 (0.86-0.87) | - | 0.94 | 20.2 / 20.8 / - |
| golem-p2p TCP in a stream | direct | 776 (774-781) | 1.31 (1.30-1.32) | 1.31 (1.30-1.32) | - | 1.00 | 20.3 / 26.2 / - |
| ya-relay reliable | relay | 105 (105-107) | 7.97 (7.93-8.00) | 9.01 (8.99-9.02) | 8.70 (8.63-8.70) | 0.93 | 10.2 / 14.6 / 8.4 |
| ya-relay transfer | relay | 105 (105-109) | 7.99 (7.81-8.00) | 9.09 (8.92-9.10) | 8.69 (8.62-8.84) | 0.93 | 10.2 / 14.5 / 8.4 |
| ya-relay reliable, no encryption | relay | 168 (167-168) | 5.97 (5.93-5.99) | 5.59 (5.54-5.60) | 8.35 (8.26-8.46) | 0.92 | 9.7 / 14.3 / 8.3 |
| golem-p2p stream | relay | 173 (171-174) | 3.65 (3.64-3.67) | 5.93 (5.89-6.01) | 10.2 (10.2-10.3) | 1.00 | 21.3 / 21.0 / 12.7 |
| golem-p2p TCP in a stream | relay | 147 (143-148) | 4.85 (4.81-5.07) | 6.91 (6.89-7.23) | 12.4 (12.3-13.0) | 1.00 | 20.4 / 24.5 / 10.8 |

* The NATs of the relayed ya-relay runs cost 7.8 CPU seconds per GiB each
  (measured); that is the measuring set-up, not ya-relay, and is left out
  above. They do not limit the rate: without encryption the same path
  carries 168 MiB/s.
* In every bulk run one thread is the limit (measured: 0.92 to 1.00 of a
  core in the receiver, or in the sender without encryption). On loopback
  the round trip is about 0.1 ms, so ya-relay's 128 KiB window is not what
  limits it here (inferred); on a real path it is (table D, section 3).
* Average rates (first to last byte) are within 2 % of the steady rates;
  the first byte arrives 1.4 to 1.8 ms after the receiver's start of the
  run for ya-relay, 0.6 ms (direct) and 2.7 ms (relayed) for golem-p2p.

**Table B: requests** of 100 bytes answered with 1000 bytes, one at a time,
a new one every 20 ms, about 475 per run; p50 / p99 / max in ms (measured).
Every request was answered in every run.

| library | path | alone | beside bulk on transfer (stream) | beside bulk on reliable | bulk MiB/s meanwhile |
|---|---|---|---|---|---|
| ya-relay | direct | 0.62 / 0.84 / 0.91 | 1.19 / 2.25 / 3.20 | 2.50 / 3.79 / 6.18 | 117 / 118 |
| ya-relay, no encryption | direct | - | 0.68 / 1.18 / - | - | 177 |
| golem-p2p | direct | 0.70 / 0.99 / 1.07 | 0.64 / 1.14 / 1.75 | - | 1105 |
| ya-relay | relay | 1.14 / 1.69 / 1.99 | 1.30 / 2.45 / 2.67 | 2.62 / 4.25 / 4.76 | 104 / 105 |
| golem-p2p | relay | 1.08 / 1.53 / 1.73 | 3.46 / 4.61 / 4.86 | - | 176 |

* Beside bulk on the reliable channel, yagna's case of a small GSB call
  behind a large one, ya-relay's answers take twice as long as beside the
  transfer channel: one TCP connection carries both (measured).
* golem-p2p relayed under load: QUIC's round trip grows from 0.73 ms to
  2.7 ms, and it loses 0.2 to 0.3 % of its packets (about 550 congestion
  events per run; measured, QUIC counters). Cubic fills the queues on the
  relayed path (node to relay over TCP and TLS, relay to node); the
  request waits behind them (inferred).
* The relayed ya-relay figures include two passes through the NATs each
  way, which golem-p2p's do not have.

**Table C: setup** (measured, all runs)

| | ya-relay | golem-p2p |
|---|---|---|
| start: endpoint up, relay server session and registration, ms | 1 to 115 (median 18 direct, 21 relayed) | 10 to 11 direct; 254 to 263 relayed (`--relay-only`, until the home relay is up) |
| connect: peer session and first channel, ms | 0 to 3 | 1 to 2 direct; 4 to 6 relayed |

ya-relay's start varies with the proof of work the relay server asks for
(difficulty 16; inferred).

**Table D: ya-relay's send buffer** (bulk on reliable, direct unless
marked; measured)

| send buffer | steady MiB/s | average MiB/s | receiver socket drops per run | sender socket drops per run |
|---|---|---|---|---|
| 128 KiB (as shipped) | 118 (117-118) | 118 (117-118) | 0 to 34 | 0 |
| 256 KiB | 109 (107-109) | 108 (107-109) | 10 501 to 13 451 | 0 |
| 1 MiB | 0.94 (0.56-1.04) | 1.55 (0.88-1.57) | 5 367 to 5 928 | 0 |
| 4 MiB | 0.44 (0.34-0.97) | 2.04 (1.17-3.18) | 11 888 to 25 999 | 1 157 to 2 688 |
| 4 MiB, relayed | 0.31 (0.23-0.67) | 1.42 (1.33-3.18) | 10 886 to 12 509 | 727 to 1 476 |

The receiving socket has the kernel's default buffer (212 992 bytes here),
which the library does not raise. With no congestion control, a send
buffer larger than that sends bursts the socket cannot hold; the losses
are repaired by timeouts that, when nothing arrives, wait for the stack's
250 ms poll (section 3), and every retransmission is again a burst
(inferred). Raising the kernel's limit needs root, which the measuring
machine does not give; the shaped network can (section 10). So the window
cannot be raised as shipped, and 128 KiB per round trip is the ceiling on a
real path.

**Unreliable channel** (measured): sent as fast as one task can, 1300-byte
messages: 213 (213-213) MiB/s arrive direct, 215 (215-215) relayed; 30 to
32 % of the messages sent (26 to 30 % relayed) are lost, all at the
receiving socket (0.56 to 0.82 million drops per run). No golem-p2p cell:
yagna's `golem-p2p` branch carries VPN packets on a stream by default.

**Library counters** (measured, one run with `--counters`, 113 MiB/s): 0.95
million TCP packets out and 0.46 million back (one ACK per two segments)
for 1.19 GB, the same count at both ends. The library has packet and byte
counters only, no retransmissions or drops.

**What loopback cannot show** (needs the shaped network of section 10):
the rate at a real round trip (128 KiB per round trip, inferred from
source); behaviour under loss without congestion control; several flows
through one bottleneck and their fairness; the relay servers at a rate
limit; queueing delay at a bottleneck queue (where table B's relayed result
suggests ya-relay's small window helps its latency); and NATs, where
ya-relay relays and golem-p2p punches holes.

## 10. Both libraries on one shaped network (proposal, not built)

The simulator of golem-p2p (`docs/simulated-network.md`) replaces iroh's
sockets and cannot carry ya-relay, which opens its own UDP socket. The
common ground is the kernel: real UDP sockets in network namespaces joined
by veth pairs, shaped with tc (netem for delay and loss, tbf for rate and
queue). That needs root and the `sch_netem` module, which a GitHub-hosted
runner has (the relay test already uses netem,
`harness/relay-test/netem.sh`); the measuring machine of section 9 has
neither.

**Network** (one runner; four namespaces, six with the NATs of the
relayed cells):

    node a --- veth ---+
                       |
    node b --- veth ---+-- router (forwarding only)
                       |
    relay  --- veth ---+   (ya-relay server and iroh relay, side by side)

* Each node has an access link: on its own veth, netem with half of the
  cell's round trip and the cell's loss, then tbf with the cell's rate
  (uplink); on the router's veth towards it, tbf with the same rate
  (downlink). The relay's link is not shaped, a server in a data centre.
  So the direct path a-b and the relayed path a-relay-b have the same round
  trip and the same bottleneck, and relayed against direct shows what the
  relay costs, not a longer path.
* The bottleneck queue: tbf holds one bandwidth-delay product of the cell
  (rate times round trip, at least 100 packets); netem's own limit is set
  so that it never drops (as `netem.sh` sizes it), and the statistics show
  that it did not.
* Relayed cells: each node behind a NAT of its own, two more namespaces
  with nftables masquerade, unsolicited packets dropped (port-restricted).
  ya-relay then relays by itself, as it would behind a home router (section
  5); golem-p2p gets `--relay-only`. One extra cell without the flag shows
  what golem-p2p does there unaided: hole punching, then direct.
* Both relays run as built from the revisions of section 9: the ya-relay
  server from `ya-relay-measure server`, iroh-relay with a self-signed
  certificate for the relay namespace's address.

**Cells**: rate 100 and 500 Mbit/s; round trip 36, 90 and 150 ms; loss 0
and 0.1 % (each direction); direct and relayed; 1 flow and 4 flows (four
node pairs, so that ya-relay, which puts all of a pair's file transfer on
one TCP connection, and golem-p2p get the same number of senders): 48
network cells. In each, one workload per library, run 30 s: bulk upload
with requests beside it (ya-relay: transfer channel; golem-p2p: one stream),
which gives the rate and the answer time under load in one run. Once per
round trip, requests alone. The settings as shipped; for ya-relay also the
send buffer raised to one bandwidth-delay product in the 0-loss, 1-flow,
direct cells, once with the kernel's defaults and once with
`net.core.rmem_default` raised to match (table D: as shipped, the socket
drops the bursts).

**Order**: both libraries in the same job on the same runner, interleaved
(ya-relay, golem-p2p, ya-relay, ...), three runs each; a cell is never
compared across runners.

**A cell is valid when**:

1. every run completed (exit 0) and its path was the cell's at the start
   and at the end (`path` in the report; for ya-relay also the listener's
   `public`);
2. before the runs, the round trip between the namespaces (ping) is the
   cell's within 1 ms, and a kernel TCP transfer (iperf3, 10 s, only in
   0-loss cells) reaches at least 90 % of the cell's rate: the shaping is
   what it says;
3. the qdisc statistics after the runs show no netem drops beyond the
   configured loss (within its binomial spread) and no drops at netem's
   limit; drops at the tbf queue are reported, they are part of the
   result;
4. no process's busiest thread used more than 0.9 of a core (otherwise the
   cell is marked CPU-bound: it measures the runner, not the network);
5. the three runs of a library are within 20 % of their median in steady
   rate; if not, the cell runs once more and the spread is reported.

Reported per cell: steady rate, request p50 and p99 under load, CPU seconds
per GiB per process, the sockets' drop counters, the qdisc drops, and for
golem-p2p QUIC's losses and round trip.

**Workflow**: `workflow_dispatch` with the cells as inputs (rates, round
trips, losses, paths, flows, runs, duration). A build job builds
`smoltcp-experiments` and `ya-relay-measure` (each with its own toolchain)
and iroh-relay, and keeps the binaries. Six measuring jobs, one per rate
and round trip, each sets up the namespaces (a script beside `netem.sh`,
with `up`, `shape`, `stats` and `down`), runs its 8 network cells with
`compare.py` (to be taught `ip netns exec` and the namespaces' addresses),
and publishes `results.jsonl` and `summary.md`. A last job merges the
summaries into one table.

**Cost** (inferred): a run of 30 s takes about 40 s with start and stop;
a network cell takes 6 runs (two libraries, three each), plus the kernel
TCP check, about 4.5 minutes; the raised buffers of ya-relay add about 25
minutes. 48 cells: about 4 hours of measuring, split over six jobs of
about 45 minutes each with their setup, plus about 15 minutes of build:
some 285 runner minutes per full matrix, about an hour from start to end.
Standard GitHub-hosted runners are not billed for a public repository; on
a private one this is a few dollars per matrix. A first, smaller pass (1
flow, 0 loss: 12 cells, without the raised buffers) takes about 75 runner
minutes.

**What it leaves out**: yagna itself (the GSB layer above both libraries),
the VPN (ya-relay's unreliable channel carrying the VPN's own TCP), more
than two nodes per relay, and real NATs and paths; the relay test between
runners covers the last for golem-p2p.
