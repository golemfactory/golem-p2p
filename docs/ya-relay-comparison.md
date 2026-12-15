# yagna's old network library (ya-relay) next to golem-p2p

Status: phase 2, 2026-12-15. How ya-relay, the network library yagna
ships, carries traffic; a tool that measures it the way
`smoltcp-experiments` measures golem-p2p; the first figures of both on one
machine over loopback; parallel TCP connections of yagna's VPN inside one
direct connection, old and new (section 11); and a workflow that
measures both on the same shaped network (section 10, built; only a
smoke test has run). Every statement is marked *source* (read
from the code at the revisions below, with file and line), *measured* (the
runs of sections 9 and 11) or *inferred* (explained from the code, not
tested by a run of its own).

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

* **Parallel VPN connections** (measured on loopback, section 11):
  uploads hold with 1 and 2 connections (161 and 158 MiB/s) and fall to
  about a third from 5 connections up (53 to 59 MiB/s), with connections
  silent for up to 10 s: every connection sends its 128 KiB window at
  once, the VM's UDP socket (the kernel's default, 208 KiB) overflows,
  and smoltcp 0.8.1 resends the whole window after each loss, about as
  many segments as it delivers. Downloads give the requestor's
  application far less than the VM sends (42 MiB/s with one connection,
  10 with 10 and 20, of 73 to 87 sent), unevenly between connections:
  nothing slows the sender down, the requestor's one thread is
  saturated, and the rest waits in its memory (up to 2.5 GiB). On a real
  line the windows add up in the bottleneck's queue instead (inferred;
  section 10 has those cells, not yet run).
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
* **Parallel VPN uploads with one or two connections, or with larger
  socket buffers**: no loss of rate; with the UDP sockets' buffers at
  8 MiB the old stack's upload holds 158 to 168 MiB/s for 1 to 20
  connections, evenly shared (section 11).

**golem-p2p's VPN as shipped degrades too** (measured, section 11): in
downloads its rate falls with the number of connections, from 774 MiB/s
with one to 393 with 20, as the VM's windows overrun its stream-drop
queue and the VM waits out timeouts of 1 s; in uploads it holds. The
configuration proposed for it holds in both directions.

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
before and after the data. `--channel vpn --connections N` runs N TCP
connections of yagna's VPN inside the unreliable channel instead
(section 11).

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

## 10. Both libraries on one shaped network (built; no figures yet)

The simulator of golem-p2p (`docs/simulated-network.md`) replaces iroh's
sockets and cannot carry ya-relay, which opens its own UDP socket. The
common ground is the kernel: real UDP sockets in network namespaces joined
by veth pairs, shaped with tc. That needs root and the `sch_netem` and
`sch_tbf` modules, which a GitHub-hosted runner has and the measuring
machine of sections 9 and 11 has not. Built as
`.github/workflows/relay-compare.yml`, `harness/relay-test/netns.sh` (the
network) and `harness/relay-test/relay_compare.py` (the cells). One smoke
run (5 s per run, one run each) has tested the workflow and found three
faults, fixed since (below); it gives no figures of the libraries. Direct
paths only: no relay carries data.

**Network** (one runner, four namespaces, all addresses private to it):

    dialer (requestor)  10.81.1.2 --- veth ---+
    listener (VM)       10.81.2.2 --- veth ---+-- router (forwards, shapes)
    ya-relay server     10.81.3.2 --- veth ---+

* All shaping is in the router, on its link towards the receiving node:
  netem (half the cell's round trip and the cell's loss; its limit of
  100 000 packets is never reached) and tbf under it (the cell's rate; a
  queue of one bandwidth-delay product, at least two frames, and a burst
  of one millisecond at the rate). So a packet passes, in this order, the
  delay, the loss, the queue and the rate of its direction; the
  bottleneck is in front of the receiving node, as on a real line, and
  its drops are not seen by the sender's sockets. The nodes' own links
  have no qdisc.
* The ya-relay server's link has no qdisc; it serves registration and the
  start of the direct session only, and its packets to a node pass that
  node's shaping in the router like every other packet to it. golem-p2p's
  nodes run without a relay and connect with each other's signed record
  (`--require-direct`).
* Every veth end's offloads are off (every feature that is on and can be
  switched off; `up` fails if GSO, TSO, GRO or UDP segmentation stays
  on). That does not stop a node's kernel from building segmentation
  batches (GSO): kernel TCP always does (source: Linux, since 4.13), and
  the runner's kernel takes QUIC's UDP batches with checksum offload off
  (measured, below). A batch passes the qdisc of the node's own link
  whole and is split into packets only after it, on the way into the
  veth. Hence no qdisc at the nodes: the router receives every packet on
  its own, and its qdiscs see it so.
* Filters on every veth end count the packets longer than 1514 (a frame),
  3000 and 10000 bytes, before the link's qdisc. Those on the router's
  links must count none; each run's report has the count (if the runner's
  kernel lacks the filters, `cls_basic` and `em_meta`, the runs go on and
  are marked as not proven). Those on the nodes' links count the batches
  each sender builds, which are allowed there. tc counts a batch as its
  packets, with their bytes, about 1514 bytes each. A full packet of the
  old VPN is 1619 bytes of UDP payload, so it crosses the network as two
  IP fragments, as on a real path with an MTU of 1500.
* The kernel's socket buffer limits (`net.core.rmem_max`, `wmem_max`,
  `rmem_default`, `wmem_default`) are pinned: `socket_buffers: stock`
  sets all four to 212 992 bytes (Linux's usual default), `8MiB` to
  8 MiB. ya-relay's sockets get the default, golem-p2p's ask for more and
  get the maximum. They are set in the root namespace and, where the
  kernel keeps them per namespace, in each node's; read back where a
  node's sockets find them; and kept with the job's results.
* The measuring processes run as the runner's user, not as root: `up`
  installs a copy of `nsenter` with the one capability it needs to enter a
  namespace, so that each node is a process of its own that can be
  stopped by its PID.

**What the first smoke run found** (measured; a GitHub-hosted runner with
an AMD EPYC 9V45, 4 cores and Linux 7.0). Its netem sat on each node's
own link. There the filter for packets longer than 1514 bytes counted
81 877 packets and 123 959 898 bytes (1513.98 bytes per packet) in the
shaping check alone (ping and 20 s of iperf3), and by the end
302 581 616 of the 411 073 029 bytes the dialer's node sent; on the
router's links the same filter counted none. A packet longer than a
frame that tc counts as several packets of at most a frame is a
segmentation batch. The batches went on after the check, when only the
two libraries ran, and ya-relay sends datagram by datagram
(`udp_stream.rs:78-104`): so they were QUIC's (inferred). netem decides
its delay and its loss once per packet it is given (source: Linux,
`net/sched/sch_netem.c`): so it delayed kernel TCP's and QUIC's batches
whole and ya-relay's packets one by one, and in a loss cell it would
have dropped them so. The delay is the same for a batch as for its
packets; the loss is not, which would have made the loss cells unequal
between the libraries and the iperf3 yardstick in them wrong. tbf in
the router saw single packets. Hence netem moved into the router. The
same run lost every run's network counters (tc's JSON for a filter with
a match on the packet length is not valid JSON; they are read from its
text now, and a part that cannot be read no longer loses the others)
and failed its round-trip check on the first ping, which waits for
address resolution (now one ping before, not counted, and the median as
the gate).

**Cells.** A cell is a workload on a network (rate, round trip, loss):

* `bulk`: one bulk upload of 30 s with requests beside it, ya-relay's
  transfer channel (row `transfer`) against one golem-p2p stream (row
  `stream`); optionally the transfer channel's send buffer raised to one
  bandwidth-delay product (`transfer-tx`) and several node pairs at once
  (each pair its own processes, all through the same bottleneck).
* `vpn`: N TCP connections inside one direct connection, as in section 11:
  rows `old`, `shipped` and `proposed` (and on request `old-tx`, `old-udp`
  and `old-log`), upload and download. The proposed row's budget per pair
  is the path's bytes (rate times round trip, plus the queue: two
  bandwidth-delay products); `old-tx` raises the old stack's send buffer
  to one.

Preset `first`:

| group | rates, Mbit/s | round trips, ms | loss | connections or pairs |
|---|---|---|---|---|
| bulk | 20, 100, 500 | 36, 90, 150 | 0 | 1 |
| vpn | 100 | 36 | 0 | 1, 2, 5, 10, 20 |
| vpn | 20, 500 | 36 | 0 | 1, 5, 20 |
| vpn | 100 | 90, 150 | 0 | 1, 5, 20 |
| bulk | 100 | 36, 90 | 0.1 % | 1 |
| vpn | 100 | 36, 90 | 0.1 % | 1, 5, 20 |

The cell at 20 Mbit/s and 36 ms is where the old stack's VPN should break
on a real line if it breaks anywhere (inferred from the source, section
11.1): each connection sends up to its 128 KiB send buffer at once, with
nothing to pace it, and the bottleneck's queue is one bandwidth-delay
product, about 88 KiB. Five connections put 640 KiB into that queue at
once. At 100 Mbit/s and 36 ms the line and the queue hold about 880 KiB:
five windows (640 KiB) fit, twenty (2.5 MiB) do not; the sweep there
has 1, 2, 5, 10 and 20 connections, and every run keeps each
connection's bytes per second. Preset `smoke` runs one bulk cell and the
VPN with 5 connections at 100 Mbit/s and 36 ms and the bulk cell with
0.1 % loss, 5 s per run, one run each. Other cells, e.g. the
raised send buffers or four node pairs, go in the `cells` input:
`bulk@100mbit/36ms/0%@4@transfer,transfer-tx,stream` or
`vpn@100mbit/90ms/0%@1,5,20@old,old-tx`.

**Order.** The cells on one network run in one job on one runner, one run
at a time, interleaved: each of the three repetitions goes through every
row of every cell before the next. Nothing is compared across runners.

**A run counts when** (the merged summary lists the runs that do not,
with the reason, and keeps them in the tables):

1. it completed and its path was direct at the start and at the end (for
   ya-relay, the listener was also reachable unsolicited, `public`);
2. before the runs, the round trip between the namespaces is the cell's
   within 1 ms (the median of 20 pings after one that is not counted, as
   it waits for address resolution; minimum, mean, maximum and that first
   one are reported), and a kernel TCP transfer each way (iperf3, Cubic,
   10 s) reaches at least 90 % of the cell's rate. Without loss the
   transfer is a gate; with loss it is a yardstick, a row of the table
   beside the others. A job whose check fails, or whose network fails
   rule 3 during it, has all its runs marked;
3. in each direction netem lost as many packets as the cell's loss
   explains, within four standard deviations of the binomial either way
   (counted as the packets the link was given, less those it passed on
   and those tbf's queue dropped; netem's own drop count, which includes
   tbf's, is reported beside it); the router's filters were there and
   counted no packet longer than the MTU; and nothing was dropped outside
   the shaping (the veths' transmit drops, and the kernel's input queues
   of `/proc/net/softnet_stat`, which count the whole runner). Drops at the
   tbf queue are part of the result and reported;
4. no process's busiest thread used more than 0.9 of a core (otherwise it
   measures the runner, not the network);
5. the runs of a row are within 20 % of their median in steady rate; if
   not, the row runs once more and the summary says so.

**Reported**: per bulk cell, the steady rate, request p50 and p99, CPU
seconds per GiB at each end, the sockets' drops and the bottleneck's
drops, beside kernel TCP. Per VPN cell, the figures of section 11, and
each connection's bytes per second (`per-second.csv`). Per row, the
bottleneck's drops and netem's losses in each direction and the drops
outside the shaping; and the packet sizes: the share of each sender's
packets that left its stack in batches (over 1514, 3000 and 10000
bytes), and the router's count, which must be 0. Every run keeps its
processes' standard error, its command lines and the network's counters
before and after it, as read and as tc printed them; every job keeps the
addresses, routes, qdiscs and offloads as `up` left them and at the end,
the shaping check with the counters around it, and the runner's CPU
model, core count, kernel and socket buffer limits.

**Workflow**: started by hand (`workflow_dispatch`) with `preset`
(`smoke`, `first` or `none`), `cells` and `socket_buffers`. A plan job
lists the jobs; a build job builds `ya-relay-measure` with the toolchain
its `rust-toolchain.toml` pins and `smoltcp-experiments` twice with
golem-p2p's (as `Cargo.lock` pins it, for the shipped row and the bulk
cells; with `build-measurement.sh`, for the proposed row), with cargo's
cache; one measuring job per network; a merge job puts every job's
results into one table (the job summary and an artifact, with the raw
`results.jsonl`).

**Cost** (estimated from the first smoke run: its build took 8.5 minutes
without cargo's cache, its measuring job under 2 minutes, and each run
0.6 to 4.9 s more than its 5 s, the most in the old stack's rows):
`smoke` about 5 runner minutes in 2 jobs, plus the build; `first` about 290
runner minutes in 11 jobs, at most about 380 if rule 5 adds a run to
every row, plus the build. Its longest job (100 Mbit/s, 36 ms, 96 runs)
takes about an hour; with the jobs in parallel, the merged table comes
about 70 to 85 minutes after the start. Standard GitHub-hosted runners
are not billed for a public repository.

**Changed from the proposal of phase 1**: direct paths only (no NAT
namespaces, no relayed cells and no iroh-relay; `ya-relay-measure nat`
stays, unused); the bottleneck is one tbf per direction in the router
instead of one at each node's uplink and downlink, the same for two
links of equal rate; the queue is one bandwidth-delay product without the
floor of 100 packets (the smallest cell has about 60); the VPN cells are
new, the four node pairs and the raised send buffers are no longer in
the default cells; rule 5 makes one more run instead of rerunning the
cell; and, after the first smoke run, all shaping is on the router's
links, none on the nodes' (above). That run also corrected this
section's earlier claim, inferred from the source, that with checksum
offload off the kernel refuses QUIC's batches.

**Not built: the kernel's TCP at the far end** (proposal). In the VPN
cells the VM is smoltcp 0.14 with Cubic (section 11.2), not Linux. With
namespaces at hand, the VM can be the kernel, as in the simulator's
kernel node (`docs/kernel-tcp-over-quic.md`, section 2): a TUN device in
a namespace of the VM's own inside the listener's node (TAP for the old
stack, whose frames are Ethernet), the run's connections ordinary kernel
sockets opened by the existing agent, which hands the device to the
measuring process. What it takes: in `ya-relay-measure`, a TAP path that
writes the VM's frames into the device and reads its frames back
(about a day); in `smoltcp-experiments`, the kernel node of `sim` used by
the router carrier (about a day, the agent and the device exist);
`netns.sh` makes the VM's namespace and device per job, and the driver
adds a far-end setting (half a day); and a first CI run to debug, since
neither can run on the measuring machine (half a day). Runner time grows
only by the rows run twice (stand-in and kernel), up to half again for
the VPN cells. What it would add: Linux's SACK, RACK and tail loss probes
as the sender of downloads and Linux's receive buffer autotuning as the
receiver of uploads, the case the VPN serves.

**Tested so far**: one smoke run of the workflow, which ran every part
(the namespaces, the offloads, the counting filter, tbf, netem, the
entering helper, iperf3, every row and the merge); the network script
with shellcheck and a dry run of its commands; the workflow with
actionlint and zizmor; and the driver end to end on loopback
(`RC_LOOPBACK=1`, the network script replaced by a stand-in that prints
the counters as tc and ip print them, the filters' text as the runner
printed it). The
changes after the smoke run (netem in the router with tbf under it, the
three filters, the reading of the counters, the ping) have run only in
that loopback test: the measuring machine cannot make namespaces, so the
next smoke run is their test.

**What it leaves out**: yagna itself above the libraries (GSB, the
websocket of the VPN, the exe unit), relayed paths, NATs and real paths,
more than one pair per network except in the free-form cells, and IPv6.

## 11. Parallel TCP connections in one direct connection: the VPN

The case of yagna's VPN: a requestor's application opens several TCP
connections to a provider's VM, and all of them run inside the one
peer-to-peer connection of the two nodes. This section compares the old
stack with golem-p2p for 1 to 20 connections on a direct path, on
loopback. Marked as in the rest of the document.

### 11.1 The old stack's VPN path (source)

yagna `main` at d947d94f; the VPN's TCP stack is `ya-relay-stack` 0.5.0 at
c92a75b0 (`stack ...` paths below) on `ya-smoltcp` 0.1.0, which is smoltcp
0.8.1 (`docs/smoltcp-versions.md`, section 3).

The requestor's end, in the order a packet takes:

| step | what happens | when it cannot keep up | where |
|---|---|---|---|
| application to the VPN | a websocket per connection; each frame is sent to the `Vpn` actor, which spawns the write into the stack and answers at once | nothing waits: writes pile up in the actor (inferred) | `yagna core/vpn/src/requestor.rs:258-273`, `core/vpn/src/network.rs:551-598` |
| the stack | smoltcp 0.8.1 on a TAP interface, MTU 1400 (IP MTU 1386, MSS 1346); per connection a receive buffer of 4 MiB and a send buffer of 128 KiB; Nagle off, delayed ACK 40 ms; no congestion control | the send buffer holds the writer | `network.rs:943-963` (`StackConfig::default()`, `:948`), `stack socket.rs:21-30`, `:371-376`, `:464-474` |
| polling | after every packet that arrives and every 250 ms (`YA_NET_STACK_POLL_MS`); smoltcp's own timers are not used, so retransmissions and delayed ACKs wait for the next poll | | `network.rs:244`, `:689-690`; `stack network.rs:349-358` |
| connecting | a connection not established within 5 s fails | | `stack socket.rs:17`, `network.rs:436` |
| stack to the actor | an unbounded queue of egress events; one loop hands them to the actor one at a time and waits for each | grows | `network.rs:846-876` |
| actor to the net service | the Ethernet frame as a GSB push to `/udp/net/PEER/vpn/NET/raw` | | `network.rs:754-797` (`push_raw_as`, `:774`) |
| net service | the frame in a GSB envelope (a 4-byte length, protobuf `CallRequest` with caller, address, request ID and `no_reply`), a task per packet that takes the peer's unreliable sender | grows: a task per packet | `yagna core/net/src/hybrid/service.rs:182-188`, `:642-690` (task: `:673`), `core/net/src/hybrid/codec.rs:8-20`, `:71-86` |
| ya-relay | the unreliable channel: one encrypted `Forward` packet per message (section 2), into the node's channel of 100, then `send_to` | the sender waits | `crates/core/src/udp_stream.rs:78-104` |
| the wire | a full frame (1400 bytes: an IP packet of 1386 and the Ethernet header) is a 1568-byte message, 1619 bytes of UDP payload: above the library's soft maximum of 1426, which logs a warning for every such packet and sends it, and above 1472, so on a path with an MTU of 1500 every full packet goes in two IP fragments | | `udp_stream.rs:93-97`, `:119-134` |
| the peer's socket | the kernel's default receive buffer (212 992 bytes here); the library sets none | **the kernel drops** | `udp_stream.rs:26-36` |
| arriving | a task per payload puts it into a queue of 8 per peer and transport; each task has its own sender, so none waits for room | grows: a task per packet | `service.rs:769-827` (task: `:818-820`), `:829-842` |
| to the VPN | one loop decodes the queue in order and spawns a task per packet that pushes it to the `Vpn` actor | grows | `service.rs:845-905`, `:907-950` |
| into the stack | the actor gives the frame to the stack and polls it | | `network.rs:612-694` (`:689-690`) |
| stack to the application | an unbounded queue of ingress events; one loop hands them to the actor one at a time and waits for each; the actor puts the payload into the connection's channel of 1 to its websocket | grows; the receive window does not close (inferred) | `network.rs:817-844`, `:697-751` |

yagna logs at `info` unless `RUST_LOG` says otherwise
(`yagna core/serv/src/main.rs:546-550`), so the soft maximum's warning is
written for every full VPN packet.

So (inferred from the table): on the whole path only the kernel's UDP
socket drops a packet, and every other queue grows or waits. The two actor
loops share the actor with the arriving packets: each arriving packet is a
message to the actor too, so under load the application's data waits
behind the packets in the actor's mailbox. What smoltcp 0.8.1 does about a
lost packet (`docs/smoltcp-versions.md`, section 2): a fast retransmit at
the third duplicate ACK and a retransmission timeout both resend
everything from the first unacknowledged byte (go-back-N), there is no
SACK and no congestion control, and its timers run on the 250 ms tick.
Each connection does this on its own: nothing paces or limits the
connections together.

### 11.2 What is measured

Three rows, the same workload in each: the requestor (the dialer) opens N
TCP connections to the VM (the listener) at once and sends (upload) or
receives (download) for 30 s, the sending application writing as fast as
its stack takes the data (64 KiB at a time in the old row); N is 1, 2, 5,
10 or 20. Each node does its network work on one thread (the old row in
one single-threaded runtime, as an actix system runs; golem-p2p's with one
tokio worker).

* **old**: `ya-relay-measure --channel vpn` (`src/vpn.rs`). The requestor
  runs the VPN stack of the table above, built from the same revision
  with the same settings, and its packets take the same path: the same
  GSB envelope (its encoding checked by a test), a task per packet on
  the way out, a task per packet into a queue of 8 and a task per packet
  to the stack on the way in, one actor for the stack with a mailbox of
  16 (actix's default) that serves the arriving packets and the stack's
  egress and ingress loops, and ya-relay's unreliable channel in a direct
  session, encrypted. What differs (inferred): the actor is a task with a
  queue instead of an actix actor; the application is a loop that waits
  until the stack takes each write (yagna's websocket does not wait, see
  the table); there is no websocket, GSB router or exe unit; the
  soft maximum's warnings are filtered out (row old-log keeps them); and
  each end reads every TCP segment for the figures below, which costs
  CPU on its thread (all rows do this).
* **shipped**: `smoltcp-experiments listen` and `dial --carrier router`
  (its README): the stacks and carriers of the simulator on a real
  golem-p2p connection, set as yagna's branch `golem-p2p` ships the VPN
  (`docs/smoltcp-versions.md`, section 11): smoltcp 0.8.1, the
  `stream-drop` carrier with a queue of 1024 packets per direction, IP
  MTU 1386, Nagle off, delayed ACK 40 ms, the 250 ms poll tick, receive
  buffers of 4 MiB and the send budget of 512 KiB per peer shared by the
  peer's connections (`tcp.buffers = "shared-send"`, as
  `yagna/golem-p2p core/vpn/src/budget.rs` shares it). QUIC as golem-p2p
  ships it, the binary built from `Cargo.lock` as it is.
* **proposed**: the same with the configuration that
  `docs/datagram-carrier.md` and `docs/multi-connection.md` (section 7)
  propose: the datagram carrier with back-pressure, smoltcp 0.14.0 with
  SACK recovery and 32 out-of-order ranges (build `smol`), no congestion
  control in TCP (QUIC's Cubic paces it), one budget per pair shared by
  send and receive (`tcp.buffers = "shared"`, 4 MiB here; on a real path,
  the path's bytes), smoltcp's own timers, Nagle off and delayed ACK
  40 ms as yagna sets them. The IP MTU is that of the largest datagram,
  1161 bytes.

The VM is the same stand-in in every row (`docs/smoltcp-versions.md`,
section 11, explains why not smoltcp without congestion control): smoltcp
0.14.0 with Cubic, buffers of 4 MiB, Nagle off, delayed ACK 40 ms, on its
own timers. It is not Linux's TCP: no SACK, a minimum timeout of 1 s. In
the proposed row's build it also has 32 out-of-order ranges instead of 4.

Two more rows of the old stack show the cause of what the first shows:
**old-udp**, both nodes' UDP socket buffers raised to 4 MiB
(`--udp-buffer`; the kernel grants 8 MiB, what golem-p2p's sockets get on
this machine, where `net.core.rmem_max` is 4 MiB), and **old-log**
(11.5). The old stack's send buffer is not what is too small on loopback:
raised to 4 MiB (row old-tx) it made one connection overflow the VM's
socket at once and carry 5.9 MiB/s (one trial run of 5 s, measured); it
was not swept here, and section 10's cells have it as a row to ask for.

Per cell, from each connection's bytes per second at the receiving
application: the total over the first 30 s, each connection's rate (min,
median, max), Jain's fairness index (1: equal, 1/N: one connection has
all), the longest time a connection got no data (before its first byte,
between two bytes, or after its last), the seconds in which no connection
got data, the connections that got nothing in the second half, the
connections not established within 5 s (yagna gives up then), and the
total against the same row with one connection. Then the sender's
retransmitted segments and timeouts (classified from the packets with
each version's rules, `smoltcp-experiments/src/sniffer.rs`), the kernel's
drop counter of each end's UDP socket, CPU seconds per GiB, the busiest
thread, peak memory, and where packets waited: the old path's queues (the
most messages arrived and not yet in the stack, the most send tasks not
finished), the packets above ya-relay's soft maximum (11.5), and the
stream-drop queue's drops.

**Conditions** (measured): as in section 9, one machine, loopback, the
processes of a run on the same eight cores, fresh processes for every run,
three runs per cell, interleaved, given as median (range): 120 runs of
rows old, old-udp, shipped and proposed, then 12 of row old-log; every
run kept, stalled or not.

### 11.3 What loopback can show and what it cannot

Loopback has no round trip to speak of (0.05 ms), no rate limit and no
queue but the sockets' own. So it shows what the stacks and their
processes do with as much data as they can take: where a queue overflows
when the receiving process falls behind, what a stack does about a loss,
how fair it is between connections, and where a node runs out of its one
thread. It cannot show what windows do on a long path: a window of
128 KiB per connection limits nothing at 0.05 ms, while at 36 ms it caps a
connection at 3.5 MiB/s (section 3), so that more connections carry more
there. Nor can it show the bottleneck queue of a real line, which the
connections of a node share: that is section 10's work. And its socket
buffers are this machine's: the receive buffer of a ya-relay socket is
the kernel's default (212 992 bytes here and on most Linux systems), while
golem-p2p's sockets ask for more and get the maximum, 8 MiB here
(`net.core.rmem_max` is 4 MiB, which Linux doubles); on a machine with a
smaller maximum they get less.

### 11.4 Loopback figures

**Table V1: upload, the requestor sends** (measured). Total: the
connections' bytes at the receiving application in the first 30 s, per
second, median (range) of three runs; vs 1 conn: the median total against
the same row's with one connection; per connection and Jain: medians of
the runs; longest gap: the longest time one connection got no data,
median (range); zero s: seconds in which no connection got data; silent:
connections that got nothing in the second half; late: connections not
established within 5 s.

| row | conns | total MiB/s | vs 1 conn | per conn min / median / max | Jain | longest gap s | zero s | silent | late |
|---|---|---|---|---|---|---|---|---|---|
| old | 1 | 161 (160-161) | 1 | 161 / 161 / 161 | 1 | 0.0031 (0.0011-0.0036) | 0 | 0 | 0 |
| old | 2 | 158 (125-158) | 0.98 | 77.2 / 79.2 / 81.1 | 1 | 0.0054 (0.0042-3.2) | 0 | 0 | 0 |
| old | 5 | 53.3 (52.4-56) | 0.33 | 7.38 / 11.5 / 11.6 | 0.97 | 10 (0.023-10) | 0 | 0 | 0 |
| old | 10 | 56.4 (51.5-58.3) | 0.35 | 5.32 / 5.78 / 5.81 | 1 | 0.91 (0.048-1.6) | 0 | 0 | 0 |
| old | 20 | 59 (52.4-76.6) | 0.37 | 1.99 / 3.12 / 3.12 | 1 | 10 (0.066-10) | 0 | 0 | 0 |
| old-udp | 1 | 161 (160-163) | 1 | 161 / 161 / 161 | 1 | 0.0026 (0.001-0.0029) | 0 | 0 | 0 |
| old-udp | 2 | 158 (157-159) | 0.99 | 77.3 / 79.2 / 81.1 | 1 | 0.0028 (0.0024-0.0057) | 0 | 0 | 0 |
| old-udp | 5 | 159 (159-160) | 0.99 | 30.7 / 31.6 / 33.4 | 1 | 0.01 (0.0099-0.013) | 0 | 0 | 0 |
| old-udp | 10 | 168 (168-168) | 1 | 16.2 / 16.2 / 18.4 | 1 | 0.01 (0.01-0.013) | 0 | 0 | 0 |
| old-udp | 20 | 167 (146-167) | 1 | 8.04 / 8.51 / 8.57 | 1 | 0.026 (0.024-0.027) | 0 | 0 | 0 |
| shipped | 1 | 854 (847-857) | 1 | 854 / 854 / 854 | 1 | 0.003 (0.0026-0.0034) | 0 | 0 | 0 |
| shipped | 2 | 846 (846-853) | 0.99 | 423 / 423 / 423 | 1 | 0.0028 (0.0027-0.0028) | 0 | 0 | 0 |
| shipped | 5 | 847 (842-850) | 0.99 | 169 / 169 / 170 | 1 | 0.0029 (0.0028-0.0039) | 0 | 0 | 0 |
| shipped | 10 | 837 (834-842) | 0.98 | 83.4 / 83.4 / 84.9 | 1 | 0.026 (0.0027-0.041) | 0 | 0 | 0 |
| shipped | 20 | 811 (809-824) | 0.95 | 40.1 / 40.7 / 41.6 | 1 | 0.041 (0.029-0.041) | 0 | 0 | 0 |
| proposed | 1 | 693 (693-694) | 1 | 693 / 693 / 693 | 1 | 0.0021 (0.002-0.0022) | 0 | 0 | 0 |
| proposed | 2 | 688 (683-689) | 0.99 | 343 / 344 / 345 | 1 | 0.0017 (0.0017-0.0019) | 0 | 0 | 0 |
| proposed | 5 | 688 (670-689) | 0.99 | 137 / 137 / 140 | 1 | 0.0019 (0.0017-0.0031) | 0 | 0 | 0 |
| proposed | 10 | 685 (674-686) | 0.99 | 66.7 / 69.7 / 69.7 | 1 | 0.0021 (0.0017-0.0034) | 0 | 0 | 0 |
| proposed | 20 | 678 (674-681) | 0.98 | 33.2 / 33.2 / 36 | 1 | 0.043 (0.0017-1) | 0 | 0 | 0 |

**Table V2: download, the VM sends** (measured; columns as in V1).

| row | conns | total MiB/s | vs 1 conn | per conn min / median / max | Jain | longest gap s | zero s | silent | late |
|---|---|---|---|---|---|---|---|---|---|
| old | 1 | 42.1 (14.4-54.7) | 1 | 42.1 / 42.1 / 42.1 | 1 | 1 (1-1) | 0 | 0 | 0 |
| old | 2 | 30.3 (9.54-68.5) | 0.72 | 7.42 / 15.2 / 22.9 | 0.79 | 0.17 (0.12-10) | 0 | 0 | 0 |
| old | 5 | 28.4 (9.75-32.4) | 0.68 | 2.71 / 4.37 / 9.4 | 0.8 | 8.3 (1-8.8) | 0 | 0 | 0 |
| old | 10 | 10.2 (9.79-10.6) | 0.24 | 0.411 / 0.805 / 2.56 | 0.72 | 10 (8.4-11) | 0 | 0 | 0 |
| old | 20 | 10.6 (10.3-11.1) | 0.25 | 0.143 / 0.403 / 1.71 | 0.67 | 9.7 (5.5-9.7) | 0 | 0 | 0 |
| old-udp | 1 | 9.01 (8.92-9.27) | 1 | 9.01 / 9.01 / 9.01 | 1 | 0.0041 (0.0031-0.0051) | 0 | 0 | 0 |
| old-udp | 2 | 9.68 (8.7-9.74) | 1.1 | 1.94 / 4.84 / 7.5 | 0.76 | 0.22 (0.11-0.43) | 0 | 0 | 0 |
| old-udp | 5 | 10.3 (9.37-10.6) | 1.1 | 0.724 / 1.9 / 3.65 | 0.78 | 0.58 (0.22-0.81) | 0 | 0 | 0 |
| old-udp | 10 | 10.3 (10.2-10.7) | 1.1 | 0.415 / 0.995 / 1.81 | 0.83 | 1.9 (1.8-2.1) | 0 | 0 | 0 |
| old-udp | 20 | 11.8 (11.2-12) | 1.3 | 0.171 / 0.631 / 0.945 | 0.88 | 4.6 (3.6-4.9) | 0 | 0 | 0 |
| shipped | 1 | 774 (773-774) | 1 | 774 / 774 / 774 | 1 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 2 | 715 (712-770) | 0.92 | 357 / 357 / 358 | 1 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 5 | 542 (523-658) | 0.7 | 97 / 101 / 142 | 0.98 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 10 | 578 (420-667) | 0.75 | 44.9 / 53.3 / 109 | 0.92 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 20 | 393 (243-493) | 0.51 | 10.6 / 14.7 / 40.7 | 0.91 | 1 (1-1.1) | 0 | 0 | 0 |
| proposed | 1 | 697 (696-702) | 1 | 697 / 697 / 697 | 1 | 0.0019 (0.0019-0.0028) | 0 | 0 | 0 |
| proposed | 2 | 693 (691-701) | 0.99 | 346 / 347 / 348 | 1 | 0.0017 (0.0007-0.0032) | 0 | 0 | 0 |
| proposed | 5 | 697 (695-700) | 1 | 139 / 139 / 142 | 1 | 0.0022 (0.0017-0.003) | 0 | 0 | 0 |
| proposed | 10 | 693 (691-695) | 0.99 | 66.3 / 69.5 / 71.7 | 1 | 0.0033 (0.0021-1) | 0 | 0 | 0 |
| proposed | 20 | 689 (686-690) | 0.99 | 33.5 / 33.6 / 36.6 | 1 | 0.0018 (0.0017-1) | 0 | 0 | 0 |

**Table V3: losses and cost** (measured, median (range) of three runs).
Written: what the sending application wrote, per second of the run.
Retransmitted segments and timeouts: the sender's, all connections
together, read from the packets. Socket drops: the kernel's drop counter
of each end's UDP socket. Stream-drop queue drops: the packets the
shipped carrier dropped at each end. CPU per GiB: per GiB received,
counting what arrived after the 30 s too. Peak MiB: the requestor's peak
resident memory.

| direction | row | conns | written MiB/s | retransmitted segments | timeouts | socket drops req / VM | stream-drop queue drops req / VM | CPU s/GiB req / VM | busiest thread req / VM | peak MiB req |
|---|---|---|---|---|---|---|---|---|---|---|
| upload | old | 1 | 161 (160-161) | 0 | 0 | 0 / 0 | - / - | 5.71 (5.6-5.72) / 6.35 (6.34-6.4) | 0.84 (0.82-0.84) / 0.94 | 11.2 (11.1-11.2) |
| upload | old | 2 | 158 (125-158) | 0 (0-558359) | 0 (0-1315) | 0 / 0 (0-15195) | - / - | 5.62 (5.62-7.27) / 6.47 (6.46-8.2) | 0.81 (0.81-0.83) / 0.94 (0.94-0.94) | 11.7 (11.6-38.8) |
| upload | old | 5 | 53.4 (52.5-56.1) | 1684079 (1639840-1689650) | 2372 (2338-2940) | 0 / 13848 (6439-19087) | - / - | 19.2 (18.3-19.5) / 19.2 (18.2-19.5) | 0.94 / 0.94 (0.94-0.94) | 16.1 (15.7-18.5) |
| upload | old | 10 | 56.5 (51.6-58.4) | 1538077 (1488429-1620022) | 479 (99-582) | 0 / 4773 (1081-7314) | - / - | 18.1 (17.5-19.9) / 18 (17.4-19.7) | 0.94 (0.94-0.94) / 0.93 (0.93-0.93) | 20.3 (19.4-21.2) |
| upload | old | 20 | 59.1 (52.6-76.7) | 1491348 (1198642-1508299) | 96 (55-307) | 0 / 4089 (731-4935) | - / - | 17.4 (13.4-19.5) / 17.3 (13.3-19.1) | 0.94 (0.94-0.94) / 0.93 (0.92-0.94) | 28.3 (27.7-29.2) |
| upload | old-udp | 1 | 161 (160-163) | 0 | 0 | 0 / 0 | - / - | 5.59 (5.56-5.71) / 6.37 (6.29-6.39) | 0.82 (0.82-0.85) / 0.94 (0.94-0.94) | 11.2 (11.2-11.2) |
| upload | old-udp | 2 | 158 (157-159) | 0 | 0 | 0 / 0 | - / - | 5.62 (5.59-5.63) / 6.46 (6.42-6.52) | 0.81 (0.81-0.82) / 0.94 (0.94-0.94) | 11.8 (11.7-11.8) |
| upload | old-udp | 5 | 159 (159-160) | 0 | 0 | 0 / 0 | - / - | 5.57 (5.55-5.59) / 6.42 (6.41-6.44) | 0.81 (0.81-0.82) / 0.94 (0.94-0.94) | 14.5 (14.2-15.9) |
| upload | old-udp | 10 | 168 (168-169) | 0 | 0 | 0 / 0 | - / - | 5.66 (5.64-5.67) / 6.08 (6.07-6.09) | 0.87 (0.87-0.87) / 0.94 (0.94-0.94) | 15.6 (15.3-21.6) |
| upload | old-udp | 20 | 167 (146-168) | 0 | 0 | 0 / 0 | - / - | 5.95 (5.8-6.96) / 6.12 (6.1-7) | 0.91 (0.89-0.93) / 0.94 (0.94-0.94) | 22 (21.5-26.8) |
| upload | shipped | 1 | 854 (847-857) | 0 | 0 | 0 / 0 | 0 / 0 | 1.2 (1.19-1.21) / 1.09 (1.09-1.1) | 1 (1-1) / 0.91 (0.91-0.91) | 23.9 (23.6-24.1) |
| upload | shipped | 2 | 846 (846-853) | 0 | 0 | 0 / 0 | 0 / 0 | 1.21 (1.2-1.21) / 1.1 (1.1-1.11) | 1 (1-1) / 0.92 (0.91-0.92) | 24.1 (24.1-24.5) |
| upload | shipped | 5 | 847 (842-850) | 0 | 0 | 0 / 0 | 0 / 0 | 1.21 (1.2-1.21) / 1.11 (1.11-1.12) | 1 (1-1) / 0.92 (0.92-0.93) | 24.3 (24.2-25.1) |
| upload | shipped | 10 | 837 (834-842) | 0 | 0 | 0 / 0 | 0 / 0 | 1.22 (1.21-1.22) / 1.14 (1.13-1.14) | 1 (0.99-1) / 0.93 (0.93-0.93) | 24.5 (24-25.2) |
| upload | shipped | 20 | 811 (809-824) | 0 | 0 | 0 / 0 | 0 / 0 | 1.24 (1.23-1.24) / 1.19 (1.19-1.19) | 0.98 (0.98-0.99) / 0.94 (0.94-0.96) | 25.3 (24.8-25.4) |
| upload | proposed | 1 | 693 (693-694) | 0 | 0 | 0 / 0 | 0 / 0 | 1.47 (1.47-1.48) / 1.3 (1.29-1.3) | 1 (1-1) / 0.88 (0.88-0.88) | 27.4 (27.2-27.6) |
| upload | proposed | 2 | 688 (683-689) | 0 | 0 | 0 / 0 | 0 / 0 | 1.49 (1.49-1.5) / 1.31 (1.31-1.34) | 1 (1-1) / 0.88 (0.87-0.9) | 27.8 (27.8-27.9) |
| upload | proposed | 5 | 688 (670-689) | 0 | 0 | 0 / 0 | 0 / 0 | 1.49 (1.48-1.53) / 1.34 (1.34-1.36) | 1 (1-1) / 0.9 (0.89-0.9) | 27.9 (27.8-28.1) |
| upload | proposed | 10 | 686 (674-686) | 0 | 0 | 0 / 0 | 0 / 0 | 1.49 (1.49-1.52) / 1.35 (1.34-1.35) | 1 (1-1) / 0.9 (0.89-0.9) | 28 (27.7-28.3) |
| upload | proposed | 20 | 678 (674-681) | 0 (0-576) | 0 (0-6) | 0 / 0 | 0 / 0 | 1.51 (1.5-1.52) / 1.37 (1.36-1.37) | 1 / 0.91 (0.9-0.91) | 27.9 (27.9-28) |
| download | old | 1 | 72.8 (68.5-75.8) | 455 (356-1136) | 6 (5-6) | 264 (182-763) / 0 (0-5) | - / - | 12.5 (12.4-13.9) / 9.29 (9.11-9.64) | 0.82 (0.82-0.86) / 0.62 (0.57-0.63) | 1122 (791-1806) |
| download | old | 2 | 75.7 (68.7-76.1) | 662 (363-2828) | 4 (3-7) | 539 (170-1072) / 57 (24-191) | - / - | 14.9 (14.3-18.8) / 10.7 (10.2-14.2) | 0.99 (0.93-1) / 0.71 (0.67-0.75) | 1851 (1538-2207) |
| download | old | 5 | 75 (73.2-76) | 2215 (919-4369) | 14 (12-17) | 1108 (466-2617) / 97 (0-1664) | - / - | 14.8 (14.6-19.6) / 10.5 (10-14.2) | 0.97 (0.96-0.99) / 0.68 (0.68-0.7) | 1497 (1484-2204) |
| download | old | 10 | 79.2 (77.5-82.4) | 946 (908-2170) | 10 (7-18) | 478 (386-1035) / 814 (748-948) | - / - | 23.7 (23.5-24.3) / 16.9 (16.9-17.2) | 1 / 0.71 (0.7-0.72) | 2312 (2248-2401) |
| download | old | 20 | 80.6 (78.4-81.3) | 3747 (2384-15240) | 25 (24-59) | 1562 (1075-7899) / 1201 (1066-5834) | - / - | 28.2 (25.9-29.4) / 20.9 (18.7-21.3) | 1 (1-1) / 0.72 (0.71-0.75) | 2301 (2295-2371) |
| download | old-udp | 1 | 87 (84.8-87.2) | 20 (13-30) | 0 | 0 / 0 | - / - | 18.3 (17.9-18.4) / 13.4 (13.2-13.6) | 1 (1-1) / 0.74 (0.72-0.74) | 2575 (2518-2583) |
| download | old-udp | 2 | 78.7 (75.4-80.3) | 6 (3-9) | 0 | 0 / 0 | - / - | 19.2 (19.1-19.4) / 13.7 (13.6-13.8) | 1 (1-1) / 0.71 (0.7-0.71) | 2295 (2195-2381) |
| download | old-udp | 5 | 76.1 (75.1-80.5) | 18 (5-20) | 0 | 0 / 0 | - / - | 20.9 (19.6-21.1) / 15.1 (14.8-16.1) | 1 (1-1) / 0.76 (0.7-0.76) | 2212 (2143-2357) |
| download | old-udp | 10 | 76.8 (76.6-78.3) | 17 (14-19) | 0 | 0 / 0 | - / - | 24.5 (23.7-25) / 18 (17.7-18.6) | 1 (1-1) / 0.74 (0.72-0.76) | 2260 (2237-2272) |
| download | old-udp | 20 | 75 (73-78.8) | 23 (17-39) | 0 | 0 / 0 | - / - | 30.2 (30-31.1) / 22.8 (22.5-22.9) | 1 / 0.75 (0.72-0.76) | 2188 (2137-2303) |
| download | shipped | 1 | 774 (773-775) | 991 (371-1407) | 4 | 0 / 0 | 0 / 556 (222-838) | 1.09 (1.08-1.1) / 1.14 (1.14-1.14) | 0.82 (0.82-0.83) / 0.86 (0.86-0.86) | 27.8 (27.7-28.2) |
| download | shipped | 2 | 715 (713-770) | 832 (754-914) | 12 (10-12) | 0 / 0 | 0 / 457 (436-478) | 1.09 (1.09-1.09) / 1.14 (1.14-1.14) | 0.76 (0.76-0.8) / 0.8 (0.8-0.83) | 32.1 (31.4-33.1) |
| download | shipped | 5 | 543 (524-659) | 2216 (1969-2462) | 68 (67-72) | 0 / 0 | 0 / 1462 (1343-1598) | 1.13 (1.12-1.14) / 1.17 (1.16-1.18) | 0.58 (0.57-0.73) / 0.6 (0.59-0.76) | 43.1 (42.1-43.1) |
| download | shipped | 10 | 580 (421-668) | 5539 (4345-6555) | 194 (190-211) | 0 / 0 | 0 / 3482 (3012-4098) | 1.17 (1.17-1.17) / 1.21 (1.2-1.21) | 0.65 (0.47-0.74) / 0.68 (0.48-0.76) | 62.6 (62.2-63) |
| download | shipped | 20 | 396 (245-495) | 8567 (6952-8598) | 487 (470-506) | 0 / 0 | 0 / 5808 (4763-5853) | 1.22 (1.21-1.23) / 1.26 (1.25-1.26) | 0.46 (0.29-0.57) / 0.47 (0.29-0.59) | 103 (102-103) |
| download | proposed | 1 | 697 (697-702) | 0 | 0 | 0 / 0 | 0 / 0 | 1.31 (1.3-1.37) / 1.47 (1.46-1.47) | 0.9 (0.89-0.93) / 1 | 26.2 (26.1-27.2) |
| download | proposed | 2 | 693 (692-701) | 0 | 0 | 0 / 0 | 0 / 0 | 1.35 (1.32-1.38) / 1.48 (1.46-1.48) | 0.92 (0.89-0.93) / 1 (1-1) | 31.3 (30.5-31.9) |
| download | proposed | 5 | 697 (695-701) | 0 | 0 | 0 / 0 | 0 / 0 | 1.35 (1.34-1.37) / 1.47 (1.46-1.47) | 0.92 (0.92-0.93) / 1 (1-1) | 43.1 (43-44.8) |
| download | proposed | 10 | 694 (692-697) | 0 (0-4) | 0 (0-4) | 0 / 0 | 0 / 0 | 1.35 (1.35-1.36) / 1.48 (1.47-1.48) | 0.92 (0.91-0.92) / 1 (1-1) | 64 (63-64.7) |
| download | proposed | 20 | 692 (689-692) | 0 (0-4) | 0 (0-4) | 0 / 0 | 0 / 0 | 1.37 (1.36-1.37) / 1.49 (1.48-1.49) | 0.92 (0.92-0.92) / 1 | 103 (103-103) |

**Table V4: the old path's queues** (measured, the most at any time in a
run, median (range)): messages that arrived from the peer and had not
reached the stack yet (tasks waiting for the actor), and send tasks not
finished.

| direction | row | conns | waiting to reach the stack, most, req / VM | send tasks not finished, most, req / VM |
|---|---|---|---|---|
| upload | old | 1 | 6 / 95 (89-98) | 1 / 2 |
| upload | old | 2 | 10 (8-171) / 179 (142-384) | 1 / 4 (4-213) |
| upload | old | 5 | 166 (128-174) / 384 (354-384) | 1 / 217 (215-225) |
| upload | old | 10 | 162 (162-254) / 384 (343-384) | 1 / 206 (162-231) |
| upload | old | 20 | 196 (139-277) / 384 (316-384) | 1 / 231 (184-250) |
| upload | old-udp | 1 | 7 (6-9) / 87 (85-98) | 1 / 2 |
| upload | old-udp | 2 | 8 (8-9) / 186 (175-196) | 1 / 4 |
| upload | old-udp | 5 | 10 / 384 (380-384) | 1 / 10 |
| upload | old-udp | 10 | 12 (11-12) / 384 | 1 / 13 (12-13) |
| upload | old-udp | 20 | 19 (16-20) / 384 | 1 / 17 (16-20) |
| download | old | 1 | 349 (323-354) / 187 (178-221) | 1 / 283 (274-456) |
| download | old | 2 | 668 (441-949) / 319 (280-384) | 1 / 488 (364-1589) |
| download | old | 5 | 536 (494-605) / 364 (302-384) | 1 / 687 (598-1071) |
| download | old | 10 | 707 (643-1097) / 384 | 1 / 793 (389-1287) |
| download | old | 20 | 712 (609-1753) / 384 (338-384) | 1 / 701 (694-4162) |
| download | old-udp | 1 | 692 (592-896) / 384 (256-384) | 1 / 431 (307-624) |
| download | old-udp | 2 | 599 (449-640) / 256 (249-384) | 1 / 432 (401-595) |
| download | old-udp | 5 | 677 (435-982) / 341 (276-372) | 1 / 325 (262-630) |
| download | old-udp | 10 | 602 (491-1148) / 310 (256-384) | 1 / 393 (350-929) |
| download | old-udp | 20 | 614 (545-737) / 296 (206-384) | 1 / 427 (387-457) |

### 11.5 Where the old stack degrades, and why

**Uploads, from 5 connections up** (measured, V1 and V3). With 1 and 2
connections the old stack carries 161 and 158 MiB/s. From 5 connections
up the total falls to about a third of that: 53, 56 and 59 MiB/s with 5,
10 and 20 connections (0.33 to 0.37 of one connection's). The loss is
shared evenly (Jain's index 0.97 to 1), but in two of the three runs with
5 and with 20 connections a connection got nothing for 10 s. In every run
with 5 or more connections the VM's socket dropped (731 to 19 087
datagrams per run), the senders resent 1.2 to 1.7 million segments per
run, about as many as they delivered (at 53 to 59 MiB/s, some 1.2 to 1.4
million segments of 1346 bytes in 30 s), and the CPU per GiB rose
threefold at both ends (from 5.6 to 6.5 seconds to 17 to 19). With 2
connections one run of three dropped too (15 195 datagrams, 125 MiB/s).

Why, step by step:

1. Each connection of the old stack sends what its send buffer holds as
   soon as it holds it: up to 128 KiB, about 98 full segments, with no
   congestion control to spread them (source, section 3), each segment in
   a UDP datagram of its own, 1619 bytes. N connections put up to N times
   that on the way at once, and nothing between the stack and the socket
   paces them (source, 11.1).
2. On loopback the only queue that can overflow is the VM's UDP socket:
   212 992 bytes, which the kernel charges per datagram with its buffer,
   about 2.3 KiB for a datagram of 1619 bytes, so about 90 datagrams,
   less than one connection's window (inferred). Whether it overflows
   depends on how fast the VM's thread empties it: with one connection it
   never did, with two once in three runs, with five or more always
   (measured, V3).
3. Every drop costs a whole window: smoltcp 0.8.1 resends everything from
   the first unacknowledged byte, at the third duplicate ACK or at a
   timeout (source, `docs/smoltcp-versions.md`, section 2), so the resent
   segments arrive in the same bursts and meet the same full socket, and
   the VM receives again what it already has. After three timeouts in a
   row without a round-trip sample, smoltcp 0.8.1 doubles its estimate,
   up to its maximum timeout of 10 s (`ya-smoltcp 0.1.0
   src/socket/tcp.rs:67-68`, `:141-163`; source): the gaps of 10 s in V1
   are a connection waiting out that maximum (inferred).
4. With the two sockets' buffers raised to 8 MiB (row old-udp) nothing is
   dropped, nothing is resent, and the total stays at 158 to 168 MiB/s
   for every N, evenly shared (measured). So the cause is the socket's
   overflow and what go-back-N does after it, not the number of
   connections as such; the number matters because it multiplies the
   unpaced windows.

**Downloads** (measured, V2 and V3). In every old and old-udp row the
VM's sender wrote 73 to 87 MiB/s (medians), but the requestor's
application got much less of it within the 30 s: 42 MiB/s with one
connection (14 to 55 in the three runs), 30 and 28 with 2 and 5, 10 and
11 with 10 and 20 (0.24 and 0.25 of one connection's). From 2 connections
up the connections are served unevenly (Jain's index 0.67 to 0.8), and
from 5 up some get nothing for 8 to 10 s. The rest waits in the
requestor: its peak memory is 0.8 to 2.5 GiB, and the data arrives after
the sender has stopped. With the socket buffers raised (old-udp) nothing
is dropped, and the application gets 9 to 12 MiB/s for every N: less
than the old row with 1 to 5 connections.

Why:

1. Nothing on the requestor's way in slows the sender down: the stack's
   ingress loop takes the data out of each connection's receive buffer
   into an unbounded queue, so the 4 MiB receive window does not close
   while the application lags (source, 11.1), and the VM sends as fast as
   the requestor's socket and stack take packets (measured: written). What
   the application has not taken waits in the requestor's memory
   (measured: peak memory).
2. The limit is the requestor's one thread: its busiest thread is at
   0.82 with one connection (row old) and at 0.93 to 1.0 in every other
   old and old-udp download. Each arriving packet costs it work before
   the application gets any data, and the same actor serves the arriving
   packets and the ingress events, with hundreds of packets queued for it
   at any time (measured, V4). What the application gets is what is left
   of the thread (inferred).
3. How much is left depends on how much arrives, which the VM's sender
   decides: smoltcp 0.14 with Cubic backs off at each loss. With the
   kernel's default socket the requestor drops (170 to 7 899 datagrams
   per run), which slows the sender; with one connection that leaves room
   for the application. More connections, each backing off on its own,
   or no drops at all (old-udp) keep the thread full, and the application
   gets about 10 MiB/s (inferred from the drops, the busiest thread and
   the rates written and received, all measured).
4. The gaps of 8 to 10 s are the VM's timeouts after the requestor's
   socket dropped: smoltcp 0.14 waits at least 1 s and doubles the wait
   at each timeout in a row (`smoltcp 0.14.0 src/socket/tcp.rs:155-159`,
   `:257`; source). Without drops (old-udp) the longest gaps are 0.2 to
   4.6 s with 2 to 20 connections, the uneven service alone.

So in downloads the number of connections changes the total on loopback
(42 to 10 MiB/s), but through the sender's back-off on a saturated
requestor, not through anything the stack does per connection. On a real
line the requestor's thread has to keep up only with the line: at
100 Mbit/s, 12 MiB/s, it needs about 0.15 of a core at the 12.5 CPU
seconds per GiB measured here (inferred), so this overload needs a faster
line or a busier requestor. What it shows for any line is the missing
back-pressure: when the application or the requestor's thread is slower
than the sender, memory grows instead of the window closing.

**The warning per packet** (row old-log, measured: three runs each of 1
and 5 connections, both directions, after the others). With the soft
maximum's warning logged, as yagna's default level does, the sending
node writes one line per full packet: 3.4 million lines in a 30 s upload
with one connection, 113 000 per second, and 61 000 per second at the VM
in downloads. In the one-connection upload this cost the requestor 6.9
CPU seconds per GiB instead of 5.7 and the rate fell from 161 to 147 MiB/s
(147 to 152 in the three runs), 9 % less. With 5 connections, and in
downloads, the difference is within the spread of the runs (52 against
53 MiB/s up with 5; 60 against 42 and 11 against 28 down with 1 and 5,
where both rows vary from run to run by a factor of two to three). The
warnings went to a file here; to a terminal or a system journal they
may cost more (inferred).

### 11.6 golem-p2p's rows

**Shipped** (measured). Uploads hold: 854 MiB/s with one connection, 811
with 20 (0.95), no drops, no retransmissions. Downloads degrade with the
number of connections: 774, 715, 542, 578 and 393 MiB/s with 1, 2, 5,
10 and 20 connections (0.51 of one connection's at 20, with a range of
245 to 495), evenly shared but with every connection stopping for about
1 s in every run, with one connection too. The VM's stream-drop queue
(1024 packets) dropped 556 packets per run with one connection and 5 808
with 20, and the VM's timeouts rose from 4 to 487 per run. Why
(inferred): the VM's Cubic windows, up to 4 MiB per connection, overrun
the queue of 1024 packets, which drops what does not fit; the VM's
smoltcp recovers by timeouts of at least 1 s; and with one thread serving
all connections their timers run together, so they pause together (the
connections of a run have the same longest gap, 1.002 to 1.08 s,
measured). This is the VPN as yagna's `golem-p2p` branch ships it, and
it degrades with the number of connections as plainly as the old stack
does, in the other direction.

**Proposed** (measured): 693 to 678 MiB/s up and 697 to 689 down from 1
to 20 connections (0.98 and 0.99 of one connection's), evenly shared, no
drops, and no retransmission in 27 of its 30 runs (576 segments in one,
4 in two).

On loopback both golem-p2p rows are limited by one thread of a node, not
by the network (busiest thread 0.9 to 1.0 at the sending or the
receiving end), so their totals are the cost of their stacks and
carriers on one core, not what a line would carry; that the proposed row
carries less than the shipped one in uploads (693 against 854 MiB/s) is
that cost. Without losses the old stack costs four to six times as much
CPU per GiB (5.6 to 6.5 s against 1.1 to 1.5 s).

### 11.7 Do five windows of 128 KiB overflow the 208 KiB socket?

Yes, on this machine (measured, V3): with 5 connections the VM's socket
dropped in every run (6 439 to 19 087 datagrams in 30 s), with 2 in one
run of three, with 1 in none, and with the buffers at 8 MiB in no run at
any number of connections. Five connections' windows are 640 KiB of TCP
payload, about 490 datagrams, against a socket that holds about 90
(inferred, 11.5). Two did not overflow it in two runs of three because
the VM's thread emptied it about as fast as the requestor's thread could
fill it. Where the receiving thread is slower, or busy with something
else, fewer connections are enough (inferred).

### 11.8 On a real line

What loopback cannot show (11.3) is the line's own queue. There the
windows add up in front of the bottleneck: at 20 Mbit/s and 36 ms one
bandwidth-delay product is about 88 KiB, so the line and a queue of that
size hold about 176 KiB. One connection's window of 128 KiB fits; two
connections' do not, and five keep 640 KiB in flight, with no congestion
control to back off (inferred from the source). Each drop there costs a
whole window, as on loopback. Section 10's preset `first` has that cell
(20 Mbit/s, 36 ms, 1, 5 and 20 connections) and the same at 100 and
500 Mbit/s and at 90 and 150 ms; until it has run, this is a prediction,
not a result.
