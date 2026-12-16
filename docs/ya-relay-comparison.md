# yagna's old network library (ya-relay) next to golem-p2p

Status: phase 3, 2026-12-16. How ya-relay, the network library yagna
ships, carries traffic; a tool that measures it the way
`smoltcp-experiments` measures golem-p2p; the first figures of both on one
machine over loopback; parallel TCP connections of yagna's VPN inside one
direct connection, old and new (section 11); and both on the same shaped
network (section 10: three full runs, the second with a real VM's frames in
every VPN row and a VM stand-in, the third with Linux's TCP as the VM; the
first run's old VPN rows stand for paths with a smaller MTU). Every
statement is marked *source* (read from the code at the revisions below,
with file and line), *measured* (the runs of sections 9, 10 and 11),
*simulated* (section 10.2: the old stack's own
code on a simulated line, `vpn-download-sim/`) or *inferred* (explained
from the code, not tested by a run of its own).

Revisions:

* ya-relay at 7cbe72a7 (`ya-relay-client` 0.8.0, `ya-relay-stack` 0.5.1,
  smoltcp 0.10.0), the revision yagna pins for the client. Paths without a
  repository name are ya-relay paths at this revision.
* yagna `main` at d947d94f (`yagna ...` paths). It pins the client at
  7cbe72a7 and, for the VPN's own TCP stack, `ya-relay-stack` 0.5.0 at
  c92a75b0 (`yagna Cargo.toml:300-301`).
* yagna's branch `golem-p2p` at db400ff6 (`yagna/golem-p2p ...` paths), for
  the golem-p2p column.
* ya-runtime-vm, the runtime of the provider's VMs, at v0.5.3 (4049117) and
  v0.6.0 (`ya-runtime-vm ...` paths), for the VM's VPN interface.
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

**VPN connections on a shaped line** (measured, section 10.5, the third
run: the old stack's requestor and golem-p2p's, each against Linux's TCP
as the VM behind a real VM's interface). MiB/s over 30 s, medians of 3
runs (4 where a row ran once more): the total, the slowest connection and
the longest time any connection got nothing (s). A line written
`100 × 36` is 100 Mbit/s with a round trip of 36 ms. * marks a row whose
runs do not count (a thread above 0.9 of a core in every run), (*) one
whose runs count but one of three. The question that started this
comparison, five TCP connections at once inside one direct connection,
is row N = 5. Uploads, the requestor sends and Linux receives:

| line | N | old | shipped | proposed |
|---|---|---|---|---|
| 20 × 36 | 1 | 1.84 / 1.84 / 0.11 | 2.17 / 2.17 / 0.074 | 2.05 / 2.05 / 1.0 |
| 20 × 36 | 5 | 1.41 / 0.15 / 10 | 2.17 / 0.43 / 0.085 | 2.13 / 0.41 / 1.1 |
| 20 × 36 | 20 | 1.32 / 0.017 / 10 | 2.17 / 0.11 / 0.13 | 2.13 / 0.10 / 1.1 |
| 100 × 36 | 1 | 3.42 / 3.42 / 0.11 | 10.5 / 10.5 / 0.073 | 10.6 / 10.6 / 0.080 |
| 100 × 36 | 2 | 6.84 / 3.42 / 0.11 | 10.6 / 5.28 / 0.073 | 10.6 / 5.32 / 0.080 |
| 100 × 36 | 5 | 9.24 / 1.85 / 0.14 | 10.6 / 2.11 / 0.089 | 10.3 / 2.06 / 1.0 |
| 100 × 36 | 10 | 5.55 / 0.11 / 10 | 10.6 / 1.06 / 0.096 | 10.3 / 1.03 / 1.1 |
| 100 × 36 | 20 | 5.19 / 0.056 / 20 | 10.5 / 0.53 / 0.13 | 10.3 / 0.51 / 1.1 |
| 500 × 36 | 1 | 3.40 / 3.40 / 0.11 | 13.6 / 13.6 / 0.073 | 51.1* / 51.1 / 1.0 |
| 500 × 36 | 5 | 17.0 / 3.39 / 0.12 | 13.4 / 2.69 / 0.090 | 52.9* / 10.3 / 0.086 |
| 500 × 36 | 20 | 23.7* / 1.15 / 0.94 | 13.3 / 0.66 / 0.13 | 47.5(*) / 2.32 / 1.1 |
| 100 × 90 | 1 | 1.36 / 1.36 / 0.27 | 5.42 / 5.42 / 0.18 | 10.3 / 10.3 / 0.23 |
| 100 × 90 | 5 | 6.80 / 1.36 / 0.30 | 5.36 / 1.07 / 0.22 | 10.4 / 2.08 / 0.21 |
| 100 × 90 | 20 | 4.03 / 0.042 / 20 | 5.36 / 0.27 / 0.31 | 10.1 / 0.48 / 1.2 |
| 100 × 150 | 1 | 0.813 / 0.813 / 0.45 | 3.22 / 3.22 / 0.30 | 9.99 / 9.99 / 0.33 |
| 100 × 150 | 5 | 4.07 / 0.81 / 0.48 | 3.18 / 0.64 / 0.35 | 10.2 / 2.03 / 0.34 |
| 100 × 150 | 20 | 9.13 / 0.46 / 0.58 | 3.18 / 0.16 / 0.49 | 9.90 / 0.48 / 1.3 |
| 100 × 36, 0.1 % loss | 1 | 2.02 / 2.02 / 0.11 | 1.55 / 1.55 / 0.073 | 1.37 / 1.37 / 1.1 |
| 100 × 36, 0.1 % loss | 5 | 2.32 / 0.11 / 20 | 1.49 / 0.30 / 0.089 | 1.33 / 0.24 / 1.5 |
| 100 × 36, 0.1 % loss | 20 | 2.23 / 0.0084 / 28 | 1.64 / 0.081 / 0.19 | 1.40 / 0.061 / 2.5 |
| 100 × 90, 0.1 % loss | 1 | 0.914 / 0.914 / 0.27 | 0.847 / 0.847 / 0.18 | 0.768 / 0.768 / 3.6 |
| 100 × 90, 0.1 % loss | 5 | 2.34 / 0.18 / 20 | 0.860 / 0.17 / 0.22 | 0.651 / 0.10 / 6.6 |
| 100 × 90, 0.1 % loss | 20 | 2.28 / 0.018 / 25 | 0.737 / 0.037 / 0.33 | 0.598 / 0.022 / 7.8 |

Downloads, Linux sends and the requestor's TCP receives:

| line | N | old | shipped | proposed |
|---|---|---|---|---|
| 20 × 36 | 1 | 0.563 / 0.563 / 2.2 | 1.84 / 1.84 / 2.0 | 2.13 / 2.13 / 0.079 |
| 20 × 36 | 5 | 0.982 / 0.13 / 9.2 | 1.78 / 0.25 / 2.2 | 2.14 / 0.42 / 0.15 |
| 20 × 36 | 20 | 1.54 / 0.025 / 9.2 | 2.05 / 0.012 / 11 | 2.14 / 0.11 / 0.31 |
| 100 × 36 | 1 | 2.04 / 2.04 / 4.6 | 6.51 / 6.51 / 0.80 | 10.6 / 10.6 / 0.073 |
| 100 × 36 | 2 | 1.89 / 0.023 / 11 | 6.95 / 3.43 / 0.81 | 10.6 / 5.00 / 0.090 |
| 100 × 36 | 5 | 3.05 / 0.019 / 11 | 9.49 / 1.00 / 1.5 | 10.7 / 1.94 / 0.15 |
| 100 × 36 | 10 | 5.38 / 0.18 / 9.2 | 10.3 / 0.25 / 1.6 | 10.7 / 1.04 / 0.19 |
| 100 × 36 | 20 | 6.05 / 0.054 / 9.2 | 10.5 / 0.18 / 3.0 | 10.7 / 0.51 / 0.23 |
| 500 × 36 | 1 | 33.2 / 33.2 / 0.72 | 9.37 / 9.37 / 0.62 | 49.8 / 49.8 / 0.11 |
| 500 × 36 | 5 | 37.8(*) / 2.23 / 3.1 | 16.8 / 2.46 / 1.1 | 53.1* / 7.62 / 0.15 |
| 500 × 36 | 20 | 38.8* / 0.65 / 5.9 | 24.8 / 0.46 / 4.2 | 53.1* / 2.31 / 0.23 |
| 100 × 90 | 1 | 0.452 / 0.452 / 27 | 3.80 / 3.80 / 0.85 | 10.3 / 10.3 / 0.18 |
| 100 × 90 | 5 | 2.43 / 0.035 / 29 | 5.87 / 0.57 / 1.5 | 10.5 / 1.34 / 0.40 |
| 100 × 90 | 20 | 5.61 / 0.070 / 11 | 8.56 / 0.13 / 3.0 | 10.5 / 0.48 / 0.58 |
| 100 × 150 | 1 | 0.611 / 0.611 / 27 | 2.48 / 2.48 / 1.1 | 9.76 / 9.76 / 0.30 |
| 100 × 150 | 5 | 1.57 / 0.045 / 18 | 4.40 / 0.39 / 1.6 | 10.2 / 1.13 / 0.67 |
| 100 × 150 | 20 | 5.69 / 0.020 / 9.2 | 4.84 / 0.065 / 2.9 | 10.3 / 0.44 / 0.95 |
| 100 × 36, 0.1 % loss | 1 | 1.19 / 1.19 / 2.2 | 1.77 / 1.77 / 3.5 | 1.30 / 1.30 / 0.073 |
| 100 × 36, 0.1 % loss | 5 | 3.24 / 0.018 / 11 | 1.55 / 0.12 / 12 | 1.41 / 0.23 / 0.87 |
| 100 × 36, 0.1 % loss | 20 | 6.52 / 0.088 / 9.2 | 1.53 / 0.013 / 15 | 1.58 / 0.067 / 3.0 |
| 100 × 90, 0.1 % loss | 1 | 0.422 / 0.422 / 12 | 0.609 / 0.609 / 8.1 | 0.868 / 0.868 / 0.18 |
| 100 × 90, 0.1 % loss | 5 | 3.30 / 0.14 / 19 | 0.752 / 0.061 / 14 | 0.754 / 0.079 / 4.1 |
| 100 × 90, 0.1 % loss | 20 | 6.78 / 0.012 / 29 | 0.585 / 0.0046 / 44 | 0.746 / 0.019 / 20 |

* **Old uploads: the window, until the windows overrun the line's queue.**
  One connection carries its send buffer, 128 KiB, per round trip and no
  more: 3.42, 1.36 and 0.81 MiB/s at 36, 90 and 150 ms at 100 Mbit/s, 3.40
  at 500, a fixed ceiling of the stack (source, section 3); at 20 Mbit/s
  the line (1.84, of the frames' 1.88; in one run of four the bottleneck
  dropped 36 795 packets from the third second on, and it got 1.39). More
  connections add windows as long as they fit the line and its queue
  (11.8): 9.24 MiB/s with 5 at 100 × 36. Beyond that the bottleneck drops
  (147 345 and 194 471 packets per run with 10 and 20 connections at
  100 × 36), smoltcp 0.8.1 resends everything from the first lost byte
  (go-back-N), and a connection that gets no answer waits out timeouts of
  up to 10 s: slowdown and stalls (5.55 and 5.19 MiB/s with 10 and 20
  connections at 100 × 36, the slowest connection at 0.11 and 0.056, gaps
  of 10 and 20 s; 1.41 with 5 at 20 × 36, 4.03 with 20 at 100 × 90). No IP
  fragment is made. Linux as the receiver changed little against the
  stand-in (10.5).
* **Where the old library wins in uploads.** *Random loss*: with no
  congestion control each connection keeps its window, while golem-p2p's
  rows carry all connections in one QUIC connection whose one Cubic backs
  off at every loss: 2.02 to 2.32 MiB/s at 100 × 36 with 0.1 % loss
  against 1.33 to 1.64, and 2.34 and 2.28 with 5 and 20 connections at
  90 ms against 0.60 to 0.86; but from 5 connections up the old row's
  connections stall for 20 to 28 s at a time. *Many connections on long
  or fast lines, against shipped's send budget* of 512 KiB per peer and
  round trip (13.9 MiB/s at 36 ms, 5.6 at 90 ms, 3.3 at 150 ms): 6.80
  against 5.36 with 5 connections at 100 × 90, 4.07 and 9.13 against 3.18
  with 5 and 20 at 100 × 150, 17.0 against 13.4 with 5 at 500 × 36 (23.7
  with 20, with the requestor's thread above 0.9 of a core: those runs do
  not count). The proposed configuration, whose budget is the path's
  bytes, carries 9.9 to 10.4 MiB/s on those lines at 100 Mbit/s.
* **Old downloads: a fifth of the line with one connection, stalls with
  more, and silence at long round trips** (measured; the cause from the
  source and the VM's counters, 10.5). One connection got 2.04 MiB/s at
  100 × 36 (shipped 6.51, proposed 10.6), 0.56 at 20 × 36, and 0.45 and
  0.61 at 90 and 150 ms, where it got nothing after its first seconds
  (gaps of 27 s). With 2 to 20 connections at 100 × 36 the total was 1.89
  to 6.05 MiB/s, the slowest connection 0.02 to 0.18, gaps of 9 to 11 s.
  The cause is the requestor's TCP, smoltcp 0.8.1 in yagna's VPN: it
  offers SACK in its SYN but, as the side that opens the connection, never
  notes the VM's answer, and so sends no SACK block (source; a fourth
  defect beside the three of 10.2). Linux, which agreed to SACK, then
  repaired its losses by tail loss probes and timeouts alone, with no fast
  recovery in 76 of the row's 78 runs (measured; one each in the other
  two, both with 0.1 % loss). Each timeout repairs one hole and the next
  hole waits for the next timeout, which doubles (0.6, 1.2, 2.3, 4.6,
  9.2 s, measured), because without TCP timestamps, which 0.8.1 does not
  offer, an acknowledged retransmission gives Linux no round trip to reset
  it with (inferred). Where the receiver already holds 32 ranges of data
  out of order, the first of the three defects refuses the retransmission
  itself and the connection stays silent to the end of the run (inferred:
  at 90 and 150 ms with one connection in every run, and one connection of
  one run with 2 connections at 100 × 36). At 500 × 36 the old row does
  better: 33.2 MiB/s with one connection (shipped 9.37, proposed 49.8),
  because the requestor's receive window, 4 MiB, holds Linux's flight to
  about what the line and its queue take, and the bottleneck dropped 0 to
  231 packets per run.
* **golem-p2p's downloads.** Shipped's requestor runs the same smoltcp
  0.8.1 and sends no SACK block either: Linux repairs its losses by probes
  and timeouts alone (12 timeouts per run with one connection at 100 × 36,
  18 at 500 × 36). Its losses are those of the stream-drop queue in front
  of QUIC (639 per run with one connection at 100 × 36), and between its
  timeouts QUIC keeps the line full (10.6 to 10.8 MiB/s in the best ten
  seconds with one connection at 100 × 36), but with one connection the
  line idles while it waits: 6.51 MiB/s there, 9.5 to 10.5 from 5
  connections up, 3.8 and 2.48 with one at 90 and 150 ms, 9.37 at
  500 × 36, with gaps of 0.8 to 3 s at 100 × 36 and 11 s with 20
  connections at 20 × 36. The proposed configuration (smoltcp 0.14, which
  sends SACK blocks) got 10.6 to 10.7 MiB/s at 100 × 36 for every N, 10.3
  and 9.76 with one connection at 90 and 150 ms and 49.8 at 500 × 36, with
  SACK recoveries, no timeout and no gap over 0.23 s at 100 × 36 (10.5).
* **The proposed configuration's blemish: one timeout per connection at
  the start of uploads to Linux.** From 5 connections up at 100 × 36 one
  retransmission timeout of 1 s per connection in its first two seconds
  (5, 9 to 10 and 18 to 20 per run with 5, 10 and 20 connections); the
  same with one connection at 20 × 36, with 20 at 90 and 150 ms, and 0 or
  1 per run at 500 × 36 (measured). QUIC's start overruns the line's queue
  (28 to 95 drops per run at 100 × 36, as many with the stand-in), and the
  sender's SACK recovery starts only at the third duplicate ACK, which
  Linux, merging its ACKs and raising its window, does not always send
  (inferred, 10.5). It costs about 3 % of the total (10.3 MiB/s against
  10.6 with 1 and 2 connections and against 10.7 with the stand-in as the
  VM, which causes none) and a gap of 1 s.
* **With the VM stand-in instead of Linux** (smoltcp 0.14 with Cubic and
  no SACK: sections 10.1 to 10.4, and beside these rows at 100 × 36 in
  the third run) uploads come within about 1 % of the figures above but
  for the proposed row's timeout at the start (above) and the old row
  with 20 connections (5.80 against 5.19 MiB/s at 100 × 36), while
  downloads measure the stand-in's sender: with one connection at
  100 × 36 0.86, 8.26 and 3.04 MiB/s for old, shipped and proposed against
  Linux's 2.04, 6.51 and 10.6 (10.5).

Bulk transfers and requests beside them do not involve the VPN (sections
10.3 and 10.4).

**Where the old library is worse** (each with its evidence below):

* **Parallel VPN connections on loopback** (measured, section 11):
  uploads hold with 1 and 2 connections (148 and 147 MiB/s) and fall to
  about a third from 5 connections up (48 to 57 MiB/s), with connections
  silent for up to 10 s: every connection sends its 128 KiB window at
  once, the VM's UDP socket (the kernel's default, 208 KiB) overflows,
  and smoltcp 0.8.1 resends the whole window after each loss, about as
  many segments as it delivers. Downloads give the requestor's
  application far less than the VM sends (51 MiB/s with one connection,
  9 to 13 with 2 to 20, of 62 to 78 sent), unevenly between connections:
  nothing slows the sender down, the requestor's one thread is
  saturated, and the rest waits in its memory (up to 2.3 GiB).
* **VPN connections on a shaped line** (measured, section 10.5): one
  connection's upload is held to 128 KiB per round trip (3.4 MiB/s at
  36 ms, 0.81 at 150 ms, whatever the line's rate); more connections than
  the line and its queue hold bring slowdown and stalls (5.55 MiB/s with
  10 connections at 100 Mbit/s and 36 ms, against 9.24 with 5; gaps of 10
  to 20 s); and downloads from a Linux VM get 2.04 MiB/s with one
  connection at 100 × 36, 0.45 and 0.61 at 90 and 150 ms, and connections
  silent for 9 to 29 s with more, because the requestor's TCP sends no
  SACK block and has three defects in its receiving code (source, measured
  and simulated, sections 10.2 and 10.5).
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
* **Parallel VPN uploads with one or two connections, or with larger socket
  buffers**: no loss of rate; with the UDP sockets' buffers at 8 MiB the old
  stack's upload holds 128 to 153 MiB/s for 1 to 20 connections, evenly
  shared (section 11).
* **VPN uploads under random loss, and with many connections against
  shipped's send budget** (measured, section 10.5, Linux as the VM; the
  stand-in's rows of 10.1 and 10.4 point the same way, with higher old
  totals under loss): 2.02 to 2.32 MiB/s at 100 Mbit/s, 36 ms and 0.1 %
  loss against 1.33 to 1.64 for golem-p2p's rows (0.91 to 2.34 against
  0.60 to 0.86 at 90 ms), the old row ahead with one connection too,
  though with stalls of 20 to 28 s from 5 connections up; 6.80 against
  5.36 MiB/s with 5 connections at 100 Mbit/s and 90 ms, 4.07 and 9.13
  against 3.18 with 5 and 20 at 150 ms, 17.0 against 13.4 with 5 at
  500 Mbit/s and 36 ms. The proposed configuration gets 9.9 to 10.4 at
  100 Mbit/s there.
* **VPN downloads at 500 Mbit/s, against shipped** (measured, section
  10.5): 33.2 MiB/s with one connection at 500 Mbit/s and 36 ms against
  shipped's 9.37, and 37.8 with 5 against 16.8 (one of the three old runs
  had a thread above 0.9 of a core); the proposed configuration gets 49.8
  with one connection (53.1 with 5, with a thread at its limit in every
  run). The old row's 38.8 with 20 connections had the listener's thread
  at its limit in every run and does not count.
* **VPN downloads under random loss, in total** (measured, section 10.5):
  with 5 and 20 connections at 100 Mbit/s and 0.1 % loss, 3.24 and
  6.52 MiB/s at 36 ms against 1.41 to 1.58 for golem-p2p's rows, 3.30 and
  6.78 at 90 ms against 0.59 to 0.75 (kernel TCP, one connection each
  way: 1.8 to 2.0 and 0.8 to 1.0): each Linux sender backs off at its own
  losses only, while golem-p2p carries all connections under one Cubic
  (inferred). But single connections wait 9 to 29 s at a time (the
  slowest at 0.012 to 0.14 MiB/s), and with one connection the old row is
  the slowest (1.19 and 0.42 against 1.30 to 1.77 and 0.61 to 0.87).
* **Bulk under random loss** (measured, section 10.4): the transfer
  channel, which has no congestion control, keeps its window: 2.88 MiB/s
  at 100 Mbit/s, 36 ms and 0.1 % loss, against 1.29 for a golem-p2p
  stream and 2.7 for kernel TCP; 1.29 against 0.70 and 1.03 at 90 ms.
* **Requests beside bulk on a shaped line**: 36.2 ms (the round trip)
  beside the transfer channel against 61.7 ms beside a golem-p2p stream
  at 100 Mbit/s and 36 ms, because the transfer uses a quarter of the
  line and builds no queue, while the stream fills the bottleneck's
  (measured, section 10.3).

**golem-p2p's VPN as shipped degrades too** (measured, section 11): in
downloads its rate falls with the number of connections, from 784 MiB/s
with one to 339 and 456 with 10 and 20, as the VM's windows overrun its
stream-drop queue and the VM waits out timeouts of 1 s; in uploads it
holds. On the shaped line (section 10.5, the third run, Linux as the VM)
its send budget of 512 KiB per round trip, a limit in bytes, caps its
uploads at the budget's rate whatever the line: 13.3 to 13.6 MiB/s at
500 Mbit/s and 36 ms, 5.4 at 90 ms and 3.2 at 150 ms; at 20 Mbit/s it adds
about 190 ms of queue to every connection (round trips of 229 to 234 ms at
the median against the path's 36; the second run, 10.1). Its downloads
have the old requestor's TCP, smoltcp 0.8.1, which sends Linux no SACK
block: Linux repairs the losses at its stream-drop queue by probes and
timeouts alone, and it gets 6.51 MiB/s with one connection at 100 Mbit/s
and 36 ms, 3.8 and 2.48 at 90 and 150 ms, 9.37 to 24.8 at 500 Mbit/s;
without loss its gaps reach 11 s (20 connections at 20 Mbit/s), with 0.1 %
loss 44 s. The configuration proposed for it holds in both directions on
loopback and on the shaped line without loss (82 to 90 % of the line at 20
and 100 Mbit/s and every round trip, every connection served about
evenly); its weak points there are random loss (one congestion controller
for all connections; the connections' round trips grow to 0.5 to 0.7 s at
36 ms and up to 2.7 s at 90 ms while their data waits for it, in the
second run), CPU (one thread at 47 to 53 MiB/s on a four-core runner) and,
in uploads to a Linux VM, a timeout of 1 s per connection at the start
from 5 connections up (above).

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

## 10. Both libraries on one shaped network

The simulator of golem-p2p (`docs/simulated-network.md`) replaces iroh's
sockets and cannot carry ya-relay, which opens its own UDP socket. The
common ground is the kernel: real UDP sockets in network namespaces joined
by veth pairs, shaped with tc. That needs root and the `sch_netem` and
`sch_tbf` modules, which a GitHub-hosted runner has and the measuring
machine of sections 9 and 11 has not. Built as
`.github/workflows/relay-compare.yml`, `harness/relay-test/netns.sh` (the
network) and `harness/relay-test/relay_compare.py` (the cells). Two smoke
runs (5 s per run, one run each) tested the workflow; the first found
three faults, fixed since (below). The first full run (preset `first`,
512 runs of 30 s in 11 jobs, one runner each) found four faults of the
harness, and a review of its figures a fifth, all fixed since (below);
the fifth, the VM stand-in's MTU, made its old VPN rows the fragmenting
case. The second full run (preset `second`, 523 runs in 10 jobs, the
check valid on every network) gives the VPN results of sections 10.1,
10.2 and 10.4 and the bulk cells of the five networks whose check failed
in the first; the first run's other bulk cells stand (10.3, 10.4), and
its fragmenting rows are compared with the second run's `old-frag`
(10.1). The third full run (preset `third`, 493 runs in 7 jobs, the check
valid on every network) has Linux's TCP as the VM in every VPN row and
the stand-in's three rows beside them at 100 Mbit/s and 36 ms: section
10.5 and the summary. Direct paths only: no relay carries data.

**Network** (one runner, five namespaces, all addresses private to it):

    dialer (requestor)  10.81.1.2 --- veth ---+
    listener (VM side)  10.81.2.2 --- veth ---+-- router (forwards, shapes)
    ya-relay server     10.81.3.2 --- veth ---+
    VM (Linux's TCP)    a TAP device, which the listener reads and writes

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
  old VPN to or from a real VM is 1453 bytes of UDP payload, one IP
  packet of 1481 bytes (section 11.1). In the fragmenting case (row
  `old-frag`) it is 1619 bytes: the sending node's kernel splits it into
  two IP fragments, and the receiving node's kernel puts them together
  again before the process sees them. It keeps at most 4 MiB of
  fragments per namespace, each for at most 30 s
  (`net.ipv4.ipfrag_high_thresh` and `ipfrag_time`, Linux's defaults for
  a new namespace; source). Each run reports both nodes' fragments made
  and reassemblies, and the job's environment the limits.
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

**What the first full run found in the harness** (measured; runners
with 4 cores of AMD EPYC 9V45 or 9V74, Intel Xeon 6973P-C, 6975P-C or
Platinum 8573C, Linux 7.0; each network on one runner):

* *The gate measured kernel TCP, not the line.* The round trip was the
  cell's in every network, but kernel TCP's 10 s stayed below 90 % of the
  rate in five: 17.7 and 17.9 Mbit/s at 20 Mbit/s and 150 ms; 89.8 up at
  100 Mbit/s and 90 ms; 83.0 and 83.7 at 100 and 150 ms; 230.6 and 231.6
  at 500 and 90 ms; 142.0 and 144.5 at 500 and 150 ms. iperf3's
  per-second records were not kept, so the ramp cannot be shown from
  them. At 500 Mbit/s both transfers held about 2.6 MB in flight on
  average (230.6 Mbit/s for 90 ms, 142 for 150 ms), the same at two round
  trips: a window limit, not a ramp, which would hold less at the longer
  one (inferred). Linux's default window maxima, 4 MiB to send and 6 MiB
  to receive, of which only part becomes window, are below the path and
  its queue there (11.25 MB at 90 ms; inferred, the runners' values were
  not recorded). At 100 Mbit/s and 150 ms, below that limit, the upload's
  565 retransmissions show slow start overrunning the queue, after which
  Cubic grows back over seconds (inferred). Now the gate measures the
  line itself: UDP offered at 110 % of the rate each way (four streams,
  datagrams of 1400 bytes, 10 s); what arrives, counted in frames, must
  be within -10 % and +5 % of the rate. Netem's loss comes before the
  queue and leaves it full, so the gate holds in the loss cells too.
  Kernel TCP stays beside it, not a gate: Cubic for 30 s, as long as a
  run, with windows up to 64 MiB in the nodes' namespaces, its
  per-second records kept.
* *golem-p2p's rows did not wait for their data.* 48 runs, all of them
  golem-p2p's (the old rows always completed), ended with "run did not
  complete in time"; 13 rows had no complete run and 5 more only two or
  three of four (every run of the second run completed). The router carrier
  waited 10 s beyond the 30 s (`run.grace`) for what the senders had
  written. In a download the VM writes into send buffers of 4 MiB per
  connection, so up to 80 MiB were still to come at the end; at the 1.4 to
  2 MiB/s of those rows that takes up to 150 s. In nearly all of those runs
  data was still arriving in seconds 30 to 40 (measured). The total counts
  the first 30 s only and is not changed. The two runs of the proposed
  upload with 20 connections at 100 Mbit/s, 90 ms and 0.1 % loss are the
  exception: one connection stopped at 35.8 s with 29 KiB outstanding and a
  retransmission timeout of 4.3 to 5.7 s, after its round trip had grown to
  1.3 to 1.8 s (median; measured); that is the same deadline, not a
  connection that never closes (inferred; the second run confirms it: all
  four of its runs of that row completed, in 34 to 44 s). Now golem-p2p's
  rows run with `run.grace` at 300 s; a run waits only until it is done.
* *Packets still in netem counted as lost.* In the checks of the two 0 %
  cells at 20 Mbit/s and 90 and 150 ms, rule 3 flagged 44 and 68, and
  124 and 122, packets as dropped by netem where none should be: at the
  second reading netem still held them in its delay (its queue length
  was exactly that; measured). The balance now subtracts what netem,
  with tbf under it, held at the second reading beyond the first, and a
  merge reads the kept raw counters again, so the first run's records
  give the corrected result: the network at 20 Mbit/s and 90 ms is valid,
  and one run at 100 Mbit/s and 150 ms flagged with a negative count is
  no longer.
* *At 500 Mbit/s the runner set some figures.* 22 runs had a thread above
  0.9 of a core (rule 4): every proposed upload, the old upload with
  20 connections and the old downloads with 5 and 20. Their figures are
  shown, marked, and do not count.
* *The VM stand-in's interface was not a real VM's* (found by a review of
  the figures, not by the run). It had the requestor's MTU, frames of
  1400 bytes (IP MTU 1386), while the VM runtime gives a VM's VPN interface
  an IP MTU of 1220 (source, section 11.1). So the VM advertised an MSS of
  1346 instead of 1180, the requestor's segments followed it, and every full
  frame of the old rows, both ways, was 1619 bytes of UDP payload in two IP
  fragments instead of 1453 bytes in one packet. The old rows of the run are
  kept as the fragmenting case (`old-frag`, which keeps that VM): what real
  yagna does on a path with an MTU below 1481 bytes (section 11.8). The
  shipped rows had the same VM: segments of 1346 bytes instead of 1180,
  carried in a QUIC stream and not fragmented; their figures are marked. The
  proposed rows had both ends at the largest datagram, 1161 bytes, which a
  real VM gets too (11.2): their framing is unchanged. Only the old VPN rows
  made fragments (measured: up to 2.1 million per run); the bulk rows and
  golem-p2p's rows made none and reassembled none, so the bulk cells (10.3,
  and the bulk rows of 10.4) stand. Now every row's VM has an IP MTU of 1220
  (`ya-relay-measure --vm-mtu`, `node.1.tcp.mtu` for golem-p2p's rows).

The run also showed what the network counters had not reported: the
receiving node's IP reassembly (section 11.8). Its counters were in the
raw readings; each run's report and the summary have them now.

**What the second run found in the harness** (measured; runners as in
the first run): a run of `old-frag` left fragments behind that timed out
in the next runs' counters. The kernel gives up a reassembly 30 s after
its first fragment, so the halves left over at the end of an `old-frag`
run time out during the next run or two, which in `second` are the
shipped row's of the same cell: its downloads at 100 × 36 show 4 to 479
reassembly time-outs per run at the requestor, its upload with one
connection at 100 × 36 and 0.1 % loss 1 301 at the VM, while it sent no
fragment. In the smoke run before it the old row's downloads with 5 and
10 connections showed 313 and 46. No run's traffic was disturbed
(inferred): only fragmented datagrams need the reassembly memory, and the
next `old-frag` run on the runner started more than 30 s later. Now a
run of `old-frag` ends only when neither node holds a fragment
(`/proc/net/sockstat`), at most 32 s after its traffic, and reports how
long it waited; its time-outs are its own.

**Cells.** A cell is a workload on a network (rate, round trip, loss):

* `bulk`: one bulk upload of 30 s with requests beside it, ya-relay's
  transfer channel (row `transfer`) against one golem-p2p stream (row
  `stream`); optionally the transfer channel's send buffer raised to one
  bandwidth-delay product (`transfer-tx`) and several node pairs at once
  (each pair its own processes, all through the same bottleneck).
* `vpn`: N TCP connections inside one direct connection, as in section 11:
  rows `old`, `shipped` and `proposed` (and on request `old-tx`,
  `old-udp`, `old-log`), upload and download, the VM Linux with the
  interface of a real VM (IP MTU 1220, below); on request the same with
  the VM stand-in (`old-standin`, `shipped-standin`, `proposed-standin`,
  at 1220 too, and `old-frag`), and `shipped-014` and `proposed-stock`,
  golem-p2p's rows with smoltcp 0.14.0 as released (below). The proposed
  row's budget per pair is the path's bytes (rate times round trip, plus
  the queue: two bandwidth-delay products); `old-tx` raises the old
  stack's send buffer to one; `old-frag` gives the stand-in the
  requestor's MTU, 1386, as the first full run had it, so that full frames
  are split into IP fragments (section 11.8).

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
five windows (640 KiB) fit, twenty (2.5 MiB) do not; the sweep there has
1, 2, 5, 10 and 20 connections, and every run keeps each connection's
bytes per second. Preset `smoke` (5 s per run, one run each) covers five
networks: the bulk cell at 100 Mbit/s and 36 ms with and without loss, the
VPN there with 1 and 10 connections in every row (Linux's and the
stand-in's), the VPN with 20 connections at 20 and at 500 Mbit/s and 36 ms
in the rows with Linux, and the bulk cell at 500 Mbit/s and 150 ms, whose
check failed in the first run. Preset `second` follows the first run:
every VPN cell of `first` again, `old-frag` beside the other rows at
100 Mbit/s and 36 ms with and without loss, and the bulk cells of the five
networks whose check failed (above); 492 runs in 10 jobs. `first` and
`second` had the stand-in, and their presets name its rows. Preset
`third`: `second`'s VPN cells with Linux as the VM, and the stand-in's
three rows beside them at 100 Mbit/s and 36 ms with 1, 5 and 20
connections, on the same runner (468 runs in 7 jobs). Preset `fourth`:
rows `shipped`, `shipped-014`, `proposed` and `proposed-stock` with 1, 5
and 20 connections both ways at 100 Mbit/s and 36 ms and 90 ms without
loss and 36 ms with 0.1 % loss, Linux as the VM (216 runs in 3 jobs);
preset `fourth-smoke` the two stock rows at 100 Mbit/s and 36 ms with 1, 5
and 20 connections, 5 s, once (12 runs), and `smoke` has them too. Other
cells, e.g. the raised send buffers or four node pairs, go in the `cells`
input: `bulk@100mbit/36ms/0%@4@transfer,transfer-tx,stream` or
`vpn@100mbit/90ms/0%@1,5,20@old,old-tx`.

**The rows with smoltcp as released** (as built; source unless marked;
not run yet). Does golem-p2p's VPN work with smoltcp 0.14.0 exactly as
released, and with what hiccups? Two rows beside the two they come from,
on the same runner, with Linux as the VM:

* `shipped-014`: `shipped` with only the requestor's TCP changed, from
  `ya-smoltcp` 0.1.0 (smoltcp 0.8.1) to smoltcp 0.14.0: the stream-drop
  carrier with its queue of 1024 packets, the send budget of 512 KiB per
  peer, receive buffers of 4 MiB, the 250 ms poll tick, Nagle off, the
  delayed ACK of 40 ms, the MTU of 1386 and no congestion control in TCP,
  all as in `shipped`, and QUIC as `Cargo.lock` pins it.
* `proposed-stock`: `proposed` without its smoltcp patches: the datagram
  carrier with back-pressure, the send side of the shared budget (the
  tool's, not smoltcp's), no congestion control in TCP (QUIC's Cubic),
  Nagle off, the delayed ACK of 40 ms, the MTU of 1386, smoltcp's own
  timers, and QUIC as in `proposed` (noq 1.6.0 with noq-proto's gap limit
  raised, `smoltcp-experiments/patches/`).

What `proposed`'s smoltcp carries, and what the stock rows keep of it:

| | `proposed` (build `smol`) | `shipped-014`, `proposed-stock` |
|---|---|---|
| SACK recovery (`smoltcp-0.14.0-sack-recovery-2.diff`; on: `tcp.sack-recovery`) | in the source, on | not in the source |
| a settable minimum timeout (the same diff; `tcp.min-rto`) | in the source, not set: smoltcp's 1 s | not in the source: smoltcp's 1 s |
| two fixes of the same diff that act whatever the switch: a fast retransmit the device refused stays owed until it is sent or an ACK passes it; an ACK that finds the retransmission timer idle with data outstanding re-arms it | in the source, acting | not in the source |
| a limit on the receive window (`smoltcp-0.14.0-recv-limit.diff`) | in the source, on (`tcp.buffers = "shared"`) | not in the source |
| out-of-order ranges (smoltcp's own feature `assembler-max-segment-count-32`; its default is 4) | 32 | 32 |
| congestion control in TCP | none | none |
| buffers | `shared`: both sides within the pair's budget | `shipped-014` as `shipped`; `proposed-stock` the send side shared, every receive buffer the budget's size |

Sharing the receive side needs the receive-limit patch: smoltcp as
released advertises what its buffer has room for. So `proposed-stock`
gives every socket a receive buffer of the budget's size (`tcp.buffers =
"shared-send"`): with one connection what `proposed` allows it, with 5 and
20 five and twenty times as much in all. The 32 ranges are a feature of
smoltcp's own and what yagna's 0.8.1 has (`ya-smoltcp` 0.1.0
`src/storage/assembler.rs:89`); with smoltcp's default of 4 the version
swap would also cut what the receiver can keep out of order (inferred).
Both rows' smoltcp is the crates.io package 0.14.0, the source every tool
of the repository now pins (`=0.14.0`; crates.io's package was published
from cbfe05f, the revision of the fork pinned before, with the same
sources). `shipped-014` is `smoltcp-experiments` built with `--locked` as
`Cargo.lock` pins it, with that feature; `proposed-stock` is
`build-measurement.sh`'s build `stock`, which stops unless its smoltcp
comes from the registry. In both the tool's switches for the patched
smoltcp stay off (`router::SMOLTCP_PATCHED`,
`router::SMOLTCP_RECV_LIMIT`), and the tool refuses `tcp.sack-recovery`,
`tcp.min-rto` and `tcp.buffers = "shared"` there. Separate builds rather
than a switch on the patched one: with SACK recovery off its two fixes
above still act. The summary has the rows in every table and adds one of
the requestor's TCP as the sender in uploads: segments sent again, fast
retransmits and of them those that went out late, timeouts, missed fast
retransmits, holes resent, duplicate ACKs received (read from its packets
with smoltcp's rules, as in 11.2; smoltcp keeps no counters).

**Order.** The cells on one network run in one job on one runner, one run
at a time, interleaved: each of the three repetitions goes through every
row of every cell before the next, uploads before downloads and, for each
number of connections, the rows in the order the cell names them. Nothing
is compared across runners. A run of `old-frag` ends
only when neither node holds a fragment (the second run's finding,
above).

**A run counts when** (the merged summary lists the runs that do not,
with the reason, and keeps them in the tables):

1. it completed and its path was direct at the start and at the end (for
   ya-relay, the listener was also reachable unsolicited, `public`);
2. before the runs, the round trip between the namespaces is the cell's
   within 1 ms (the median of 20 pings after one that is not counted, as
   it waits for address resolution; minimum, mean, maximum and that first
   one are reported), and the line carries the cell's rate each way,
   within -10 % and +5 % (iperf3, UDP offered at 110 % of the rate, 10 s,
   counted in frames). Kernel TCP beside it (iperf3, Cubic, 30 s each
   way, windows up to 64 MiB) is a yardstick, a row of the bulk table. A
   job whose check fails, or whose network fails rule 3 during it, has
   all its runs marked;
3. in each direction netem lost as many packets as the cell's loss
   explains, within four standard deviations of the binomial either way
   (counted as the packets the link was given, less those it passed on,
   those tbf's queue dropped and those the two held at the end beyond
   the start; netem's own drop count, which includes tbf's, is reported
   beside it); the router's filters were there and
   counted no packet longer than the MTU; and nothing was dropped outside
   the shaping (the veths' transmit drops, and the kernel's input queues
   of `/proc/net/softnet_stat`, which count the whole runner), nor, in a
   row with Linux as the VM, by the VM's device (its drops either way
   during the run, as the agent counts them) or on the way into it.
   Drops at the tbf queue are part of the result and reported;
4. no process's busiest thread used more than 0.9 of a core (otherwise it
   measures the runner, not the network), the VM's agent included;
5. the runs of a row are within 20 % of their median in steady rate; if
   not, the row runs once more and the summary says so.

**Reported**: per bulk cell, the steady rate, request p50 and p99, CPU
seconds per GiB at each end, the sockets' drops and the bottleneck's
drops, beside kernel TCP. Per VPN cell, the figures of section 11, and
each connection's bytes per second (`per-second.csv`). Per row, the
bottleneck's drops and netem's losses in each direction and the drops
outside the shaping; per VPN row both nodes' IP reassembly (datagrams
put together, reassemblies that failed other than by time-out, and those
that timed out); and the packet sizes: the share of each sender's
packets that left its stack in batches (over 1514, 3000 and 10000
bytes), and the router's count, which must be 0. Per VPN row with Linux
as the VM, its kernel: the congestion control, how many connections
agreed on SACK, and per run the namespace's counters of retransmitted
segments, timeouts (and the most of one connection), tail loss probes,
recoveries with SACK and without, spurious timeouts, SACK reneging and
SACK blocks discarded (a receiver that takes back or garbles what it
acknowledged), D-SACKs, segments queued out of order and dropped on
receipt, the device's drops and the agent's busiest thread; every run
keeps the agent's whole record. For a download whose sender is Linux,
the timeouts of the cost table are the kernel's. Every run keeps its
processes' standard error, its command lines and the network's counters
before and after it, as read and as tc printed them; every job keeps the
addresses, routes, qdiscs and offloads as `up` left them and at the end,
the shaping check with the counters around it and iperf3's own records,
and the runner's CPU model, core count, kernel, socket buffer limits,
reassembly limits and kernel TCP's window limits.

**Workflow**: started by hand (`workflow_dispatch`) with `preset`
(`smoke`, `first`, `second`, `third`, `fourth-smoke`, `fourth` or `none`),
`cells` and `socket_buffers`. A plan job lists the jobs; a build job
builds `ya-relay-measure` with the toolchain its `rust-toolchain.toml`
pins and `smoltcp-experiments` with golem-p2p's, all with the `kernel`
feature: as `Cargo.lock` pins it, for the shipped row, the bulk cells and
the VM's agent; the same with smoltcp's 32 ranges, for `shipped-014`; with
`build-measurement.sh`, builds `smol` and `stock`, for the proposed row
and `proposed-stock`; with cargo's cache; one measuring job per network; a
merge job puts every job's results into one table (the job summary and an
artifact, with the raw `results.jsonl`).

**Cost**: the first full run's 512 runs took 292 runner minutes in 11 jobs
(estimated: 290), its longest job (100 Mbit/s, 36 ms, 99 runs) 55 minutes
of runs. The second's 523 runs (31 of them added by rule 5) took 328
minutes of runs in 10 jobs (estimated: 322 runner minutes), its longest
job (100 Mbit/s, 36 ms, 125 runs) 70. `first` is estimated at about 316
runner minutes, at most about 410 if rule 5 adds a run to every row, plus
the build (8.5 minutes without cargo's cache); a download with 20
connections under loss may take up to three minutes more per run. With the
wait after each `old-frag` run (up to 32 s, above), `second` is estimated
at about 348 runner minutes (at most 454), its longest job at 90. `third`
is estimated at about 300 runner minutes (at most 393), its longest job
(100 Mbit/s, 36 ms, 144 runs) at 88 (at most 116); `smoke` at 28 (at most
41). The estimates take a run of Linux as the VM to last as long as the
stand-in's (inferred). The third run's 493 runs (25 of them added by rule
5) took 286 minutes of runs in 7 jobs, its longest job (100 Mbit/s, 36 ms,
148 runs) 81 (measured). `fourth` is estimated at about 135 runner minutes
(at most 177 with rule 5), each of its three jobs at 45 (at most 59): in
the third run the rows `shipped` and `proposed` took 19 to 22 minutes of
runs for three repetitions on those networks (measured), and the two stock
rows are taken to last as long (inferred); the longest runs are downloads
under loss, which wait for the VM's data (up to 80 s in the third run).
`fourth-smoke` is estimated at 5 (at most 7), `smoke` now at 29 (at most
43). The build job builds two binaries more than before. Standard
GitHub-hosted runners are not billed for a public repository.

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

**The kernel's TCP as the VM** (the third run, 10.5). In `first` and
`second` the VM of the VPN cells was a stand-in, smoltcp 0.14 with Cubic
in the listener's process (section 11.2), not Linux, and in downloads its
sender decides much of the result (10.2). Now rows `old`, `old-tx`,
`old-udp`, `old-log`, `shipped` and `proposed` have Linux as the VM; the
stand-in stays as rows `old-standin`, `shipped-standin` and
`proposed-standin`, and in `old-frag`, whose VM has the requestor's MTU
(1386), which the VM's device (1220) cannot carry. The tables of 10.1 to
10.4 are the stand-in's (the second run): the rows they call old,
shipped and proposed are now named `old-standin`, `shipped-standin` and
`proposed-standin`, and presets `first` and `second` run them under those
names. The tables of 10.5 and of the summary are Linux's (the third run).
As built (source, unless marked):

* *The VM.* `netns.sh up` makes a fifth namespace, `rc-v`, with no link
  to the others and a TAP device, `vm0`, owned by the runner's user: IP
  MTU 1220, a queue (`txqueuelen`) of as many frames as the runner's
  kernel takes, up to 100 000 (`up` prints the figure; 10 000 up to the
  third run, in which no row filled it), the VM's address in
  both tools (192.168.8.2/24 for `ya-relay-measure`, 10.99.0.2/16 for
  node 1 of `smoltcp-experiments`' router scenario), every offload off
  (`up` fails if GSO, TSO or GRO stays on) and IPv6 off. Its TCP keeps
  Linux's defaults (Cubic, SACK, RACK, tail loss probes, buffer
  autotuning, Nagle on) but one: it keeps no metrics between connections
  (`net.ipv4.tcp_no_metrics_save = 1`), so that a run does not start with
  the slow-start threshold and round trip that the run before left for
  the same address. The job's environment records the namespace's
  settings, and every run the agent's reading of them. Address
  resolution goes through the VPN, as for a real VM: in the old rows the
  requestor's stack answers (its Ethernet address follows from its IP
  address, as in yagna), in golem-p2p's rows the listener does.
* *Who holds the device.* The agent of `smoltcp-experiments`' kernel
  node (`docs/kernel-tcp-over-quic.md`, section 2), from the shipped
  build (the build job now gives both builds the `kernel` feature).
  `relay_compare.py` starts it in `rc-v` for each job that has such a
  row, as the runner's user through the helper of `netns.sh`, and stops
  it by its PID. For each run the listener, which stays in `rc-l` with
  its UDP or QUIC socket, hands the agent the run's plan over a Unix
  socket; the agent opens the run's listening sockets and the device and
  passes the device's descriptor (`SCM_RIGHTS`). The listener writes into
  the device what reaches the VM through the VPN and sends what it reads
  from it, the 14-byte Ethernet header included. The agent's sockets do
  what the stand-in's application did: the same amounts each way, each
  connection's bytes every 10 ms (the per-second figures and the gaps),
  and at the end each connection's `TCP_INFO` (SACK agreed,
  retransmissions, timeouts, round trip, window). With them the agent
  reports the run's change of the namespace's counters (what `nstat`
  shows), of the device's (`tx_dropped`, `rx_dropped`) and of its queue
  discipline's, the namespace's TCP settings and its own threads' CPU.
  The helper joins the network namespace only, so the agent keeps the
  root namespace's sysfs, which does not list `vm0` (below): it finds the
  device through netlink (`ip -d -j link show`) and reads its counters
  from `/proc/net/dev`, both of which show its own namespace.
* *Before any measuring.* `netns.sh up` fails unless the runner's user,
  through the helper, finds `vm0` in `rc-v` and opens it as a TAP device.
  The agent, at its start, logs its user, capabilities and namespaces,
  the device as netlink and as sysfs show it, and opens the device once;
  if it cannot, it exits. `relay_compare.py` starts it before the job's
  check and then asks it for the device as a row's listener does, once
  for each of the two addresses (a plan without connections; the answers
  are kept as `vm-agent-probe.json`). If the agent exits or refuses, the
  job stops there, with the agent's log, and measures nothing.
* *`ya-relay-measure`*: `dial --vm kernel`, `listen --vm-agent SOCKET`
  (`src/vmkernel.rs`). The requestor's stack picks its own client ports,
  so each of the agent's connections takes the next connection on its
  port (`accept_any`) and reports the client's port. The sniffer counts
  the VM's packets as before but, for Linux, classifies no
  retransmission as fast or as a timeout; the kernel's own counters say
  that.
* *`smoltcp-experiments`*: `listen --kernel-agent SOCKET` and
  `node.1.tcp.stack = "kernel"` in the router scenario (node 0, the
  requestor, cannot be a kernel); the kernel node has a TAP mode, in
  which it puts on and takes off the Ethernet header and answers the
  VM's address resolution. Both ends draw the client ports from the
  run's seed, so the agent knows them. The proposed row's interfaces have
  the datagram's MTU, 1161 bytes, below the device's: the agent clamps
  its sockets' MSS to 1121 (`TCP_MAXSEG` on the listening socket, which
  the accepted connections inherit and their SYN-ACK advertises), what
  yagna's branch clamps every SYN to (11.2). This replaces the route's
  `advmss` of the proposal and needs no root for each run (inferred:
  the same SYN-ACK).
* *The harness.* A cell's rows choose the VM (`vpn@...@old,old-standin`),
  the summary has a table of the VM's kernel per row (below), and the
  device's drops make a run not count (rule 3, below).

**What the first smoke run with Linux as the VM found** (measured, unless
marked). Every run of a kernel row was refused at its start: the agent
answered "no device vm0 in this namespace". In the old rows the
dialer's error line said the same; the summary showed only the line
before it (it now shows the error line). The stand-in rows and the bulk
rows ran as before: all complete, none marked. The device was there:
`netns.sh show` listed `vm0` in `rc-v`, a persistent TAP device owned by
the runner's user, MTU 1220, queue 10 000, up and without carrier (no
one held it). The agent was in `rc-v`'s network namespace: the job's
environment, read through the same helper, has that namespace's
`net.ipv4.tcp_no_metrics_save = 1`, which only `rc-v` sets. The agent read
the device's MTU, type, address, queue length and counters from
`/sys/class/net/vm0`. sysfs lists the network devices of the namespace
of the process that mounted it (source: Linux, `fs/sysfs/mount.c`, the
mount's namespace tag); `ip netns exec` mounts a new sysfs for that
reason (source: iproute2, `lib/namespace.c`, `netns_switch`), and the
helper, `nsenter --net`, does not. So the agent saw the root namespace's
devices there and no `vm0` (inferred; `kernel-netns.sh`, which starts the
agent through `ip netns exec`, never met it). The fix: the agent no
longer reads sysfs (above), and the checks before any measuring (above)
stop a job whose VM cannot run. The third full run tested it: every run
of every row with Linux as the VM (438 of its 493) completed, the device
dropped no frame either way, and the agent's busiest thread used at most
0.23 of a core (measured).

This machine cannot make the namespaces, so the runners are where the
device, the agent in its namespace and Linux's part run. Here the agent's
start without its device (it exits, naming its namespace), the driver's
stop before measuring and its probe against an agent that refuses have run
(measured). On loopback (`RC_LOOPBACK=1`), `ya-relay-measure
fake-vm-agent` stands in for the agent: it speaks the agent's protocol and
passes one end of a socket pair (a frame per datagram) instead of the
device, with the smoltcp stand-in on the other end instead of Linux. That
runs every row end to end through the real listeners, their framing and
address resolution, the descriptor's passing and the harness (measured:
every row of the cell complete); its figures measure nothing.

Risks (inferred unless marked): Linux handles a frame written into a TAP
device in the writer's thread (source: `drivers/net/tun.c`,
`tun_get_user`), so the VM's TCP receives in the listener's thread, where
the stand-in's smoltcp ran, and much of its sending happens there too,
where an arriving ACK opens its window, and that thread is under rule 4,
as are the agent's. The third run marked 20 runs under it, all at
500 Mbit/s and none for the agent, against the first run's 22 with the
stand-in (measured). A TAP device never stops its queue and frees every
frame from its socket when it takes it, so neither the queue discipline
nor TCP Small Queues hold the VM's TCP back
(`docs/kernel-tcp-over-quic.md`, section 6); a real VM's frames wait in
the VM runtime's queue, which has no limit (that document, section 12),
and the device's queue stands for it (longer than 10 000 frames since
the fourth run: a row without a receive limit can leave more than 10 000 waiting
when its carrier pushes back, which in a real VM is waiting, not loss).
When it is full, as when
golem-p2p's listener stops reading while its carrier is full, the device
drops: a loss a real VM would not have there, so such a run does not
count. The runner's kernel (Linux 7.0) is not the VM's, and recovery
details differ between versions; the path through the VM runtime stays
unmodelled; and the agent's sockets replace an application, as the
stand-in's loop did. What it adds: Linux's SACK, RACK and tail loss probes
as the sender of downloads, which decides whether the old receiver's
defects (10.2) matter for yagna (they do, and Linux's SACK does not help,
because the old receiver sends no SACK block: 10.5), and Linux as the
receiver of uploads.

**Tested so far**: three smoke runs and three full runs of the workflow,
which ran every part (the namespaces, the offloads, the counting filters,
netem with tbf under it in the router, the entering helper, iperf3, every
row and the merge), Linux as the VM in the third; the network script with
shellcheck and a dry run of its commands; the workflow with actionlint and
zizmor; and the driver end to end on loopback (`RC_LOOPBACK=1`, the
network script replaced by a stand-in that prints the counters as tc and
ip print them). The second full run tested the changes made after the
first: the new check (valid on all ten networks), the corrected balance,
the reassembly counters, the VM's interface (no old run made a fragment,
every `old-frag` run did) and `run.grace` (every run complete). The wait
after `old-frag` runs has run only on loopback, where there are no
fragments to wait for, and its waiting and its limit with counters made up
for the test; the next run with the row is its test on a runner (the third
run had no `old-frag` row). Linux as the VM ran first in a smoke run where
the agent could not find its device (above); after the fix, in the third
full run, it carried every run of its rows (above). The rows `shipped-014`
and `proposed-stock` have run only on loopback (every run complete, with 1
and 5 connections both ways); `fourth-smoke` is their first test on a
runner. On loopback `proposed-stock`'s downloads with 5 connections first
stalled for good: the agent's stand-in waited to write into its full
socket pair without reading, while the listener, its carrier full, waited
to write to it; it now reads while it waits (a TAP device makes neither
side wait).

**What it leaves out**: yagna itself above the libraries (GSB, the
websocket of the VPN, the exe unit), relayed paths, NATs and real paths,
more than one pair per network except in the free-form cells, and IPv6.

### 10.1 VPN uploads

Measured: the second run, the check valid on every network, 30 s per
run, medians of 3 runs (4 where rule 5 added one) with the range where
the runs differ by more than 5 %. The VM was the stand-in: the rows
called old, shipped and proposed here and in 10.2 to 10.4 are now named
`old-standin`, `shipped-standin` and `proposed-standin` (section 10). A
line written `100 × 36` is 100 Mbit/s with a round trip of 36 ms and no
loss. The total is what the receiving application got in 30 s; the
slowest connection is its share; the longest gap is the longest time any
one connection got nothing; silent in the second half counts the
connections that got nothing in seconds 15 to 30. Every row's VM has a
real VM's interface (IP MTU 1220) except `old-frag`'s (IP MTU 1386, the
first run's: its full frames are two IP fragments each; 11.8), run at
100 × 36 only. A full frame of the old stack carries 1180 bytes of TCP
payload in 1495 bytes on the wire, so the old row can carry at most
78.9 % of a line: 1.88, 9.41 and 47.0 MiB/s at 20, 100 and 500 Mbit/s;
`old-frag`'s frames 79.4 % (inferred from the frame sizes, section
11.1).

| line | N | row | total MiB/s | slowest connection | longest gap s | silent in 2nd half | runs |
|---|---|---|---|---|---|---|---|
| 20 × 36 | 1 | old | 1.87 | 1.87 | 0.11 | 0 | 3 |
| 20 × 36 | 1 | shipped | 2.17 | 2.17 | 0.073 | 0 | 3 |
| 20 × 36 | 1 | proposed | 2.13 | 2.13 | 0.08 | 0 | 3 |
| 20 × 36 | 5 | old | 1.12 (0.743-1.45) | 0.0751 (0.0418-0.151) | 10 (10-20) | 0 (0-1) | 4 |
| 20 × 36 | 5 | shipped | 2.17 | 0.433 | 0.11 | 0 | 3 |
| 20 × 36 | 5 | proposed | 2.13 | 0.424 | 0.12 (0.097-0.14) | 0 | 3 |
| 20 × 36 | 20 | old | 1.25 | 0.00668 (0.00608-0.00747) | 11 (10-12) | 0 | 3 |
| 20 × 36 | 20 | shipped | 2.17 | 0.108 | 0.13 | 0 | 3 |
| 20 × 36 | 20 | proposed | 2.13 | 0.1 | 0.16 (0.14-0.16) | 0 | 3 |
| 100 × 36 | 1 | old | 3.38 | 3.38 | 0.11 | 0 | 3 |
| 100 × 36 | 1 | old-frag | 3.38 | 3.38 | 0.11 | 0 | 3 |
| 100 × 36 | 1 | shipped | 10.6 | 10.6 | 0.073 | 0 | 3 |
| 100 × 36 | 1 | proposed | 10.6 | 10.6 | 0.08 | 0 | 3 |
| 100 × 36 | 2 | old | 6.84 | 3.41 | 0.12 | 0 | 3 |
| 100 × 36 | 2 | old-frag | 6.84 | 3.41 | 0.12 | 0 | 3 |
| 100 × 36 | 2 | shipped | 10.6 | 5.28 | 0.074 | 0 | 3 |
| 100 × 36 | 2 | proposed | 10.7 | 5.32 | 0.08 (0.08-0.086) | 0 | 3 |
| 100 × 36 | 5 | old | 9.36 | 1.87 | 0.14 | 0 | 3 |
| 100 × 36 | 5 | old-frag | 9.42 | 1.88 | 0.14 | 0 | 3 |
| 100 × 36 | 5 | shipped | 10.6 | 2.11 | 0.082 (0.082-0.09) | 0 | 3 |
| 100 × 36 | 5 | proposed | 10.7 | 2.13 | 0.1 (0.089-0.14) | 0 | 3 |
| 100 × 36 | 10 | old | 5.7 (5.23-6.3) | 0.127 (0.0816-0.131) | 20 (15-20) | 0 (0-1) | 3 |
| 100 × 36 | 10 | old-frag | 0.667 (0.633-0.834) | 0.00575 (0.0027-0.00868) | 29 (28-30) | 10 | 4 |
| 100 × 36 | 10 | shipped | 10.6 | 1.06 | 0.1 (0.1-0.11) | 0 | 3 |
| 100 × 36 | 10 | proposed | 10.7 | 1.06 | 0.1 | 0 | 3 |
| 100 × 36 | 20 | old | 5.72 | 0.0579 (0.0166-0.0709) | 10 (10-13) | 0 | 3 |
| 100 × 36 | 20 | old-frag | 0.574 (0.477-0.623) | 0 (0-0.000642) | 30 | 20 | 3 |
| 100 × 36 | 20 | shipped | 10.6 | 0.528 | 0.13 | 0 | 3 |
| 100 × 36 | 20 | proposed | 10.6 | 0.527 | 0.13 (0.13-0.14) | 0 | 3 |
| 500 × 36 | 1 | old | 3.4 | 3.4 | 0.11 | 0 | 3 |
| 500 × 36 | 1 | shipped | 13.7 | 13.7 | 0.073 | 0 | 3 |
| 500 × 36 | 1 | proposed | 52.4 | 52.4 | 0.075 (0.075-0.081) | 0 | 3, 3 CPU-bound |
| 500 × 36 | 5 | old | 15.1 (14.8-16.8) | 3 (2.13-3.34) | 0.12 (0.12-10) | 0 | 3 |
| 500 × 36 | 5 | shipped | 13.5 | 2.71 | 0.09 | 0 | 3 |
| 500 × 36 | 5 | proposed | 51.8 | 10.2 | 1 (0.087-1) | 0 | 3, 3 CPU-bound |
| 500 × 36 | 20 | old | 27.2 (22.2-30.7) | 1.35 (1.1-1.53) | 0.19 (0.18-0.28) | 0 | 3, 3 CPU-bound |
| 500 × 36 | 20 | shipped | 13.5 | 0.674 | 0.13 (0.12-0.13) | 0 | 3 |
| 500 × 36 | 20 | proposed | 53 | 2.62 | 0.13 (0.12-0.13) | 0 | 3, 3 CPU-bound |
| 100 × 90 | 1 | old | 1.36 | 1.36 | 0.27 | 0 | 3 |
| 100 × 90 | 1 | shipped | 5.43 | 5.43 | 0.18 | 0 | 3 |
| 100 × 90 | 1 | proposed | 10.3 | 10.3 | 0.2 | 0 | 3 |
| 100 × 90 | 5 | old | 6.84 | 1.36 | 0.3 | 0 | 3 |
| 100 × 90 | 5 | shipped | 5.38 | 1.08 | 0.22 | 0 | 3 |
| 100 × 90 | 5 | proposed | 10.4 | 2.08 | 0.21 | 0 | 3 |
| 100 × 90 | 20 | old | 5.68 | 0.0605 (0.0472-0.132) | 10 | 0 | 3 |
| 100 × 90 | 20 | shipped | 5.38 | 0.269 | 0.31 | 0 | 3 |
| 100 × 90 | 20 | proposed | 10.5 | 0.521 | 0.3 | 0 | 3 |
| 100 × 150 | 1 | old | 0.817 | 0.817 | 0.45 | 0 | 3 |
| 100 × 150 | 1 | shipped | 3.22 | 3.22 | 0.3 | 0 | 3 |
| 100 × 150 | 1 | proposed | 9.53 | 9.53 | 1.2 | 0 | 3 |
| 100 × 150 | 5 | old | 4.09 | 0.817 | 0.48 | 0 | 3 |
| 100 × 150 | 5 | shipped | 3.19 | 0.638 | 0.34 (0.34-0.36) | 0 | 3 |
| 100 × 150 | 5 | proposed | 10.1 | 2.02 | 0.34 | 0 | 3 |
| 100 × 150 | 20 | old | 9.23 | 0.46 | 0.58 | 0 | 3 |
| 100 × 150 | 20 | shipped | 3.19 | 0.159 | 0.5 | 0 | 3 |
| 100 × 150 | 20 | proposed | 10.2 | 0.507 | 0.49 | 0 | 3 |

* **old, within the line's room: its window or the line.** One
  connection carries its window, 128 KiB per round trip, on every line
  rate: 3.38 to 3.40 MiB/s at 36 ms, 1.36 at 90 ms and 0.82 at 150 ms,
  the fixed ceiling of one connection of the old stack (source, section
  3); or the line at the frames' share (1.87 at 20 Mbit/s, of 1.88). More
  connections add windows while they fit (11.8): 6.84 with 2 and 9.36
  with 5 at 100 × 36 (the frames' share is 9.41), 6.84 with 5 at 90 ms,
  4.09 and 9.23 with 5 and 20 at 150 ms, evenly and without a drop at the
  bottleneck.
* **old, beyond it: slowdown and stalls.** With 10 and 20 connections at
  100 × 36 the total falls from 9.36 to 5.70 and 5.72 MiB/s, with 5 and 20
  at 20 × 36 to 1.12 and 1.25, with 20 at 100 × 90 to 5.68. The
  bottleneck dropped 41 360 to 109 941 packets per run (medians; 88 586
  with 10 connections at 100 × 36), the senders resent 186 701 segments
  (208 MiB) per run with 10 connections there, and in every connection
  with drops the timeout reached the stack's maximum, 10 s (measured): the
  longest gaps are 10 to 20 s, one or two such timeouts in a row, and the
  slowest connection got 0.13 MiB/s with 10 connections at 100 × 36 and
  0.0067 with 20 at 20 × 36. The connections got data in both halves of
  the run (one connection in one run of three with 10 at 100 × 36 did
  not). No old run made a fragment (measured).
* **old at 500 × 36**: 3.4, 15.1 and 27.2 MiB/s with 1, 5 and 20
  connections, no drop at the bottleneck. With 5 connections the VM's UDP
  socket dropped (1 814 datagrams per run, 48 to 3 292; the requestor's
  busiest thread at 0.78 of a core), and one run of three had a gap of
  10 s. With 20 the requestor's thread was at 0.94 of a core in every
  run: those runs do not count, and 27 MiB/s is about what one core of
  these runners gives the old stack.
* **shipped**: 2.17 and 10.6 MiB/s at 20 and 100 Mbit/s and 36 ms for
  every number of connections, evenly shared, no drop: 91 and 89 % of the
  line. Elsewhere its send budget of 512 KiB per peer and round trip
  (source, the setting of yagna's `golem-p2p` branch, section 11.2) caps
  it: 13.5 to 13.7 MiB/s at 500 × 36 (the budget's 13.9), 5.38 to 5.43 at
  100 × 90 (5.56) and 3.19 to 3.22 at 100 × 150 (3.33), less than the old
  row with 5 connections there. The budget is also a queue: at 20 Mbit/s
  it holds about 210 ms of the line, and the connections' round trips
  were 229 to 234 ms (median) against the path's 36 (measured).
* **proposed**: 2.13 and 10.6 to 10.7 MiB/s at 36 ms, 10.3 to 10.5 at
  90 ms and 9.5 to 10.2 at 150 ms, evenly shared; the connections' round
  trips were 80 ms at 36 ms (its budget, two bandwidth-delay products,
  holds one of them; inferred). At 500 × 36, 51.8 to 53.0 MiB/s with
  both ends' busiest thread at 0.93 to 0.99 of a core: those runs do not
  count, and 52 MiB/s is what one core of these runners carries, near the
  line (kernel TCP: 56.4 in its 30 s).
* **old-frag**, the fragmenting case (100 × 36): as old with 1, 2 and
  5 connections (3.38, 6.84 and 9.42); with 10 and 20, 0.67 and
  0.57 MiB/s, every connection silent from the first seconds to about
  second 30, as in the first run (0.35 and 0.29): the reassembly blackout
  of 11.8. With 10 connections, per run: 27 252 to 28 703 drops at the
  bottleneck, 7 867 to 9 967 fragments refused by the VM's kernel and
  2 645 to 2 710 reassemblies timed out within the run. The same
  connections with real frames (row old) get 5.70: the slowdown and
  stalls are the stack's, the silence of the whole run the fragments'.

### 10.2 VPN downloads

Measured as in 10.1 (the rows now named `-standin`, section 10). The
VM's sender is the stand-in in every row
(smoltcp 0.14 with Cubic, 11.2), so these rows measure each requestor's
stack and carrier behind that sender. golem-p2p's rows:

| line | N | row | total MiB/s | slowest connection | longest gap s | silent in 2nd half | runs |
|---|---|---|---|---|---|---|---|
| 20 × 36 | 1 | shipped | 1.92 | 1.92 | 1.1 (1.1-1.2) | 0 | 3 |
| 20 × 36 | 1 | proposed | 1.5 (1.37-1.67) | 1.5 (1.37-1.67) | 1 | 0 | 3 |
| 20 × 36 | 5 | shipped | 1.85 (1.72-1.92) | 0.122 (0.0883-0.186) | 2.6 (2.1-4.2) | 0 | 3 |
| 20 × 36 | 5 | proposed | 1.99 | 0.373 | 1.1 | 0 | 3 |
| 20 × 36 | 20 | shipped | 1.83 | 0.0205 (0.012-0.0342) | 17 (15-22) | 0 | 3 |
| 20 × 36 | 20 | proposed | 2.11 | 0.097 | 1.1 | 0 | 3 |
| 100 × 36 | 1 | shipped | 8.31 (7.69-8.32) | 8.31 (7.69-8.32) | 1 | 0 | 3 |
| 100 × 36 | 1 | proposed | 3.1 (3-3.24) | 3.1 (3-3.24) | 1 | 0 | 3 |
| 100 × 36 | 2 | shipped | 7.26 (6.86-7.41) | 2.18 (2.14-2.36) | 2 | 0 | 3 |
| 100 × 36 | 2 | proposed | 6.98 (6.78-8.92) | 2.27 (1.72-3.55) | 1.1 (1-1.1) | 0 | 4 |
| 100 × 36 | 5 | shipped | 7.64 (7.44-8.04) | 0.638 (0.621-0.948) | 2.1 (1.2-4.2) | 0 | 3 |
| 100 × 36 | 5 | proposed | 9.31 (8.82-9.41) | 1.57 (1.34-1.59) | 1.1 | 0 | 3 |
| 100 × 36 | 10 | shipped | 8.44 (7.62-8.66) | 0.387 (0.226-0.46) | 4.1 (2.1-8) | 0 | 3 |
| 100 × 36 | 10 | proposed | 9.51 | 0.891 (0.856-0.914) | 1.1 (1-1.1) | 0 | 3 |
| 100 × 36 | 20 | shipped | 9.3 (8.94-9.41) | 0.111 (0.0777-0.163) | 12 (4.1-12) | 0 | 3 |
| 100 × 36 | 20 | proposed | 9.98 | 0.458 | 1.1 | 0 | 3 |
| 500 × 36 | 1 | shipped | 13.2 (12-13.8) | 13.2 (12-13.8) | 1 | 0 | 3 |
| 500 × 36 | 1 | proposed | 17 | 17 | 1 | 0 | 3 |
| 500 × 36 | 5 | shipped | 17.4 (16.4-18.7) | 2.23 (2.1-2.4) | 2 (1.1-2.1) | 0 | 3 |
| 500 × 36 | 5 | proposed | 30.6 (17-41) | 3.09 (2.97-4.97) | 1 | 0 | 4 |
| 500 × 36 | 20 | shipped | 21 (20.6-21.9) | 0.282 (0.228-0.421) | 4 (2.1-6) | 0 | 3 |
| 500 × 36 | 20 | proposed | 45.4 | 1.58 (1.14-1.6) | 1.1 (1-1.1) | 0 | 3 |
| 100 × 90 | 1 | shipped | 5.38 | 5.38 | 1.1 | 0 | 3 |
| 100 × 90 | 1 | proposed | 2.71 | 2.71 | 1.1 | 0 | 3 |
| 100 × 90 | 5 | shipped | 5.52 (5.13-6.44) | 0.462 (0.377-0.873) | 2.1 (1.1-2.1) | 0 | 3 |
| 100 × 90 | 5 | proposed | 4.77 (3.32-6.17) | 0.603 (0.567-0.618) | 1.1 | 0 | 4 |
| 100 × 90 | 20 | shipped | 8.19 (8.04-8.5) | 0.0997 (0.0864-0.123) | 8.1 (4.1-16) | 0 | 3 |
| 100 × 90 | 20 | proposed | 7.91 (7.49-8.02) | 0.276 (0.275-0.289) | 1.2 (1.1-1.2) | 0 | 3 |
| 100 × 150 | 1 | shipped | 3.88 (3.14-4.05) | 3.88 (3.14-4.05) | 1.2 | 0 | 3 |
| 100 × 150 | 1 | proposed | 3.31 (3.08-3.34) | 3.31 (3.08-3.34) | 1.2 | 0 | 3 |
| 100 × 150 | 5 | shipped | 3.49 (2.62-4.07) | 0.292 (0.258-0.414) | 1.7 (1.2-2.2) | 0 | 4 |
| 100 × 150 | 5 | proposed | 3.29 | 0.38 (0.379-0.4) | 1.2 | 0 | 3 |
| 100 × 150 | 20 | shipped | 4.69 (4.66-5.02) | 0.0609 (0.0559-0.0771) | 4.2 | 0 | 3 |
| 100 × 150 | 20 | proposed | 6.62 (5.92-6.7) | 0.14 (0.132-0.153) | 1.2 (1.2-1.3) | 0 | 3 |

* **One connection at 100 × 36: shipped 8.31 MiB/s, proposed 3.1.** Both
  have the stand-in as sender, Cubic without SACK. In the proposed row
  the VM's TCP meets the line's queue: its window grows to the pair's
  budget (the VM's largest flight 900 096 bytes, two bandwidth-delay
  products), the bottleneck drops 101 to 107 packets per run, and the
  sender times out twice per run and starts again from a window of 11 to
  15 KiB, from which Cubic takes about 13 s to grow back (measured per
  second): the run is two slow climbs. In the shipped row the VM's
  segments go into a QUIC stream through the stream-drop queue of 1 024
  packets, whose drops (3 434 to 4 111 per run) are the VM's only losses,
  and QUIC fills the line from that queue: the VM's flight reached 4 MiB,
  its round trip was 43 to 73 ms at the median and up to 1.7 s at the
  99th percentile, and the line was busy in most seconds (measured). The
  queue in front of QUIC hides the line from the VM's sender, at the cost
  of the round trip. With one connection at 90 and 150 ms the same: 5.38
  and 3.88 against 2.71 and 3.31.
* **More connections**: proposed gets 9.3 to 10 MiB/s at 100 × 36 from
  5 connections up, 7.9 with 20 at 90 ms, 45.4 with 20 at 500 × 36,
  evenly shared, with no gap over 1.2 s; shipped 7.6 to 9.3, 8.2 and 21,
  its connections unevenly served and with gaps of up to 12 s at 100 × 36
  and 17 s at 20 × 36 with 20 connections. At 150 ms both stay below the
  line with 1 and 5 connections (3.3 to 3.9), each connection's Cubic
  climbing slowly after its losses.

**The old rows** are not the old stack's download rate behind a real VM
(below; with Linux as the VM: 10.5); what they show:

| line | N | row | total MiB/s | slowest connection | longest gap s | silent in 2nd half | runs |
|---|---|---|---|---|---|---|---|
| 20 × 36 | 1 | old | 0.0102 | 0.0102 | 30 | 1 | 3 |
| 20 × 36 | 5 | old | 0.93 (0.904-1.05) | 0.0821 (0.0473-0.153) | 12 (8-13) | 0 | 3 |
| 20 × 36 | 20 | old | 1.38 (1.37-1.44) | 0.0172 (0.00486-0.0282) | 11 (9.6-16) | 0 (0-1) | 3 |
| 100 × 36 | 1 | old | 0.0524 (0.0522-0.0557) | 0.0524 (0.0522-0.0557) | 29 (13-29) | 1 (0-1) | 3 |
| 100 × 36 | 1 | old-frag | 3.64 | 3.64 | 1 | 0 | 3 |
| 100 × 36 | 2 | old | 0.0546 (0.0545-0.0582) | 0.0265 (0.0249-0.029) | 29 (13-29) | 1 (0-1) | 3 |
| 100 × 36 | 2 | old-frag | 5.24 (4.56-6.26) | 2.16 (1.97-2.23) | 1 (1-8) | 0 | 3 |
| 100 × 36 | 5 | old | 1.01 (0.0541-3.71) | 0.00852 (0.00842-0.00999) | 29 | 3.5 (3-4) | 4 |
| 100 × 36 | 5 | old-frag | 4.39 (4.03-6.38) | 0.0129 (0.0117-0.0137) | 29 | 3.5 (2-4) | 4 |
| 100 × 36 | 10 | old | 0.947 (0.0573-3.49) | 0.00493 | 30 | 6.5 (6-8) | 4 |
| 100 × 36 | 10 | old-frag | 7.38 (7.06-7.69) | 0.295 (0.184-0.459) | 14 (12-25) | 0 (0-1) | 3 |
| 100 × 36 | 20 | old | 6.23 | 0.00465 (0.00461-0.0491) | 18 (13-24) | 1 (0-5) | 3 |
| 100 × 36 | 20 | old-frag | 7.93 | 0.117 (0.0659-0.195) | 8.1 (7.1-18) | 0 (0-1) | 3 |
| 500 × 36 | 1 | old | 11.8 (10.6-16.9) | 11.8 (10.6-16.9) | 0.57 (0.11-1) | 0 | 4 |
| 500 × 36 | 5 | old | 14.8 (11.7-18.9) | 2.17 (1.8-2.83) | 1 (1-1.1) | 0 | 4 |
| 500 × 36 | 20 | old | 19.5 | 0.625 (0.549-0.664) | 2.1 | 0 | 3 |
| 100 × 90 | 1 | old | 0.133 | 0.133 | 10 (10-11) | 0 | 3 |
| 100 × 90 | 5 | old | 0.315 (0.134-0.527) | 0.0247 (0.0237-0.0259) | 29 | 2.5 (2-3) | 4 |
| 100 × 90 | 20 | old | 2.51 (1.94-3.99) | 0.00585 | 29 | 13.5 (11-15) | 4 |
| 100 × 150 | 1 | old | 0.216 | 0.216 | 27 | 1 | 3 |
| 100 × 150 | 5 | old | 0.286 (0.218-2.35) | 0.0416 (0.0384-0.0454) | 28 (8.7-28) | 2 (0-4) | 4 |
| 100 × 150 | 20 | old | 1.82 (1.01-2.05) | 0.0101 (0.00911-0.0103) | 28 | 11 (10-11) | 4 |
| 100 × 36, 0.1 % | 1 | old | 1.2 (0.423-1.34) | 1.2 (0.423-1.34) | 1.1 (0.11-8) | 0 | 4 |
| 100 × 36, 0.1 % | 1 | old-frag | 0.953 (0.947-1.11) | 0.953 (0.947-1.11) | 0.11 (0.11-1) | 0 | 3 |
| 100 × 36, 0.1 % | 5 | old | 1.67 (0.521-2.95) | 0.0128 (0.0101-0.0146) | 29 (14-29) | 2 (0-2) | 4 |
| 100 × 36, 0.1 % | 5 | old-frag | 4.51 (3.83-4.61) | 0.591 (0.0179-0.847) | 4 (1.1-29) | 0 (0-1) | 3 |
| 100 × 36, 0.1 % | 20 | old | 7.03 (7.02-7.52) | 0.00508 (0.00444-0.00629) | 14 (14-25) | 0 (0-1) | 3 |
| 100 × 36, 0.1 % | 20 | old-frag | 8.23 | 0.296 | 4.1 (2.1-4.1) | 0 | 3 |
| 100 × 90, 0.1 % | 1 | old | 0.405 (0.244-1.12) | 0.405 (0.244-1.12) | 2.6 (1.1-8.1) | 0 | 4 |
| 100 × 90, 0.1 % | 5 | old | 1.09 (0.603-2.46) | 0.0316 (0.0252-0.444) | 29 (4.1-29) | 1.5 (0-3) | 4 |
| 100 × 90, 0.1 % | 20 | old | 2.39 (2.12-3.29) | 0.00581 | 29 | 10.5 (9-14) | 4 |

* **What happens** (measured). One connection at 100 × 36 got 1.57 MiB
  in its first second and then nothing, in every run (one run got 50 KiB
  more near the end): 0.0524 MiB/s over 30 s. The bottleneck dropped 516
  of the VM's packets; the VM's sender timed out four times in a row, its
  timeout doubling to 16 s, and resent 9 segments, 6 564 bytes: one of
  1180 bytes, then four times one of 1180 and one of 166 (inferred from
  the counts). Nothing more reached the application. At 20 × 36 the same
  (0.31 MiB in the first second, 0.0102 MiB/s), at 100 × 150 after 6.5 MiB
  in three seconds (0.216), and with 2 to 10 connections at 100 × 36 most
  connections stall the same way (gaps of 29 to 30 s, 1 of 2 to 8 of 10
  connections silent in the second half). At 100 × 90 one connection got
  0.133 MiB/s with gaps of 10 s. At 500 × 36 the bottleneck dropped none
  of the VM's packets and no connection stalled (11.8 to 19.5 MiB/s).
* **Why: three defects in smoltcp 0.8.1's receiving code** (source:
  `ya-smoltcp` 0.1.0, the requestor's TCP, 11.1), each fixed in a later
  smoltcp:
  1. *A full assembler drops the next expected segment.* The receiver
     keeps at most 32 ranges of data that arrived out of order
     (`src/storage/assembler.rs:88-89`). With all 32 in use, a segment
     that needs a range of its own is dropped, unanswered (`:170-174`,
     `src/socket/tcp.rs:1837-1861`), even one that starts at the next
     expected byte, if it ends before the first range. Fixed in smoltcp
     0.9.0 (its changelog: always accept the segment at offset 0 even if
     the assembler is full).
  2. *A segment that starts before the next expected byte is refused
     whole.* The window check wants the segment's first byte in the
     window (`tcp.rs:1429-1475`, the test at `:1460`), so a resent
     segment that overlaps data already taken and carries new data after
     it is answered with a challenge ACK and its new data dropped. Fixed
     in smoltcp 0.10.0 (segments partially overlapping the window are
     acceptable).
  3. *Removing a range from a full assembler corrupts it.* With all 32
     ranges holding data, `remove_contig_at` (`assembler.rs:153-168`)
     shifts the ranges down and then empties the wrong slot: one range is
     lost and the last is counted twice. The assembler was rewritten in
     smoltcp 0.9.0.

  How a download stalls on them (inferred from the source, seen in the
  simulation below): the sender's slow start overruns the line's queue,
  which then drops about every other packet for a while, and more than 32
  holes open in the receive window. The sender times out and resends from
  the first hole; a segment that does not reach the first range is
  dropped by defect 1, the sender doubles its timeout and resends the
  same, and nothing moves again. Defect 2 refuses resends that do not
  line up with what the receiver has; defect 3 ends the runs at 150 ms,
  where data fills the window of 4 MiB to its end.
* **The simulation** (simulated; `vpn-download-sim/`, which anyone can
  build and run: its `README.md`, its sweep `sweep.sh`, the table in its
  `RESULTS.md`). The old requestor's TCP, built from the same `ya-smoltcp`
  0.1.0 source with its settings (11.1; fetched and patched by
  `vendor/fetch.sh`, with each of the three fixes behind a switch, `--fix front,overlap,remove`), and the stand-in
  (smoltcp 0.14 as pinned, Cubic) in one process, on a simulated line
  with the shaped network's rate, delay and tbf queue and the two nodes'
  processing time, jittered; 13 settings of ten seeds each: the five
  lines without loss with one connection, each with the two ends' MSS as
  in CI (1346 and 1180) and with both at 1180, and at 100 × 36 both at
  1346 and 5 connections, at 100 × 90 5 connections. A run *stalled*
  when its seconds 16 to 30 delivered less than 5 % of what its seconds
  1 to 15 did; the stalled runs of the code as it is delivered at most
  0.05 MiB in their second half. With the code as it is, 21 of the 130
  runs stalled at 20 × 36, 100 × 36, 100 × 90 and 100 × 150, and they give
  CI's figures: 0.053 and 0.054 MiB/s at 100 × 36 (CI: 0.052 to 0.056),
  0.010 and 0.013 at 20 × 36 (0.0102), 0.215 at 100 × 150 (0.216). With
  all three fixes applied to the same code none of the 130 stalled, nor
  any of 130 with smoltcp 0.14 as the receiver. Fixes 1 and 2 together
  end the stalls at 36 and 90 ms (fix 2 alone makes them more frequent:
  9 of 10 at 20 × 36); at 150 ms it takes all three (fix 3 alone where
  both ends' MSS are equal). No byte reached the application changed (the
  simulation checks every byte). Not reproduced: one connection at
  100 × 90, slow in all three CI runs (0.133) and stalled in one seed of
  ten in the simulation, with both ends' MSS equal.
* **The sender's part.** The stand-in makes the trigger likelier than a
  Linux VM may. It has no SACK and resends from the first hole, and after
  a timeout it sets its window to the peer's MSS, the requestor's 1346,
  not its own 1180, so it resends a segment of 1180 bytes and one of 166
  (smoltcp 0.14.0 as pinned, `src/socket/tcp.rs:1908-1911`,
  `src/socket/tcp/congestion/cubic.rs:224`; source), and the short one
  ends inside the hole. In the simulation, with both ends' MSS equal, the
  stalls at 36 ms went (100 × 36: none of 10 against 4; 20 × 36: none
  against 2) and those at 90 and 150 ms stayed (1 and 4 of 10). CI agrees
  at 100 × 36: row old-frag, whose VM has the requestor's MSS, got
  3.64 MiB/s with one connection in every run. A Linux VM gets no SACK
  block from the old requestor either: smoltcp 0.8.1 offers SACK in its
  SYN (`tcp.rs:2186-2189`) but, as the side that opens the connection,
  never notes the VM's answer, so it sends none (section 10.5; this text
  said before, wrongly, that it sends one block to a Linux VM). After a
  timeout Linux too resends one segment from the first hole, which defect
  1 drops while the assembler is full (inferred, 10.5). So the defects are
  the old stack's; how they act behind a real VM's sender is measured in
  10.5.
* **The shipped row** runs the same receiving code (`ya-smoltcp` 0.1.0)
  behind the same sender and did not stall in any run. Its losses are
  the stream-drop queue's at the VM's node, before QUIC, not the line's.
  Why their pattern does not fill the assembler is not analysed. The
  queue's depth alone is not the reason: the simulation with a bottleneck
  queue as deep as that one (1 024 packets) stalled in none of 10 runs at
  100 × 36 but in 9 at 100 × 90 and 3 at 20 × 36 (simulated).
* **old-frag** (100 × 36), the VM at the requestor's MSS, gets 3.6 to
  7.9 MiB/s with 1 to 20 connections, but with 5 connections the slowest
  got 0.013 MiB/s and 2 to 4 were silent in the second half, as in the
  first run; its frames are fragmented too, and the requestor's kernel
  refused 23 to 48 fragments per run there (measured). With 20 connections
  and 0.1 % loss it got 8.23 MiB/s against 1.4 for golem-p2p's rows: 20
  Cubic senders, each backing off at its own losses only, against one
  QUIC congestion controller for all (inferred). That is the stand-in's
  behaviour behind the old receiver, not a figure for yagna.

### 10.3 Bulk and requests beside it

No VPN in these cells: the VM's MTU does not touch them. One bulk upload
of 30 s with a request every 100 ms beside it (rows as in section 9:
ya-relay's transfer channel, a golem-p2p stream). The first four lines
and the two with loss are the first run's, with kernel TCP from its
shaping check (10 s, its gate); the five lines below them the second
run's, with kernel TCP from its check (Cubic, 30 s). Medians of 3 runs;
request times in ms, p50 / p99.

| line | transfer MiB/s | stream MiB/s | kernel TCP MiB/s | requests beside transfer | beside stream |
|---|---|---|---|---|---|
| 20 × 36 | 1.37 | 2.26 | 2.25 | 38.0 / 236 | 61.7 / 71.9 |
| 20 × 90 | 0.95 | 2.26 | 2.19 | 147 / 148 | 154 / 179 |
| 100 × 36 | 3.0 | 11.3 | 11.2 | 36.2 / 46.0 | 61.7 / 71.9 |
| 500 × 36 | 3.35 | 30.0 | 55.3 | 36.2 / 37.8 | 36.3 / 38.0 |
| 20 × 150 | 0.69 | 2.26 | 2.22 | 151 / 208 | 257 / 300 |
| 100 × 90 | 1.34 | 11.3 | 11.2 | 90.2 / 99.6 | 92.2 / 105 |
| 100 × 150 | 0.82 | 7.01 | 11.0 | 150 / 159 | 150 / 162 |
| 500 × 90 | 1.37 | 12.2 | 55.5 | 90.3 / 93.1 | 90.3 / 96.5 |
| 500 × 150 | 0.83 | 7.32 | 52.3 | 150 / 153 | 150 / 158 |
| 100 × 36, 0.1 % | 2.88 | 1.29 (0.99-1.39) | 2.7 | 36.3 / 52.7 | 43.4 / 51.0 |
| 100 × 90, 0.1 % | 1.29 | 0.70 | 1.03 | 90.2 / 100 | 96.6 / 111 |

* **The transfer channel is its window**: 128 KiB per round trip, at most
  3.47 MiB/s at 36 ms, 1.39 at 90 ms and 0.83 at 150 ms (source, section
  3); measured 1.34 and 1.37 at 90 ms, 0.82 and 0.83 at 150 ms (0.69 at
  20 × 150). It carries a quarter of the line at 100 Mbit/s and 36 ms, 6 %
  at 500.
* **The stream is golem-p2p's default stream window** where the path
  holds more: 1.25 MB per round trip, about 33 MiB/s at 36 ms, 13.2 at
  90 ms and 7.9 at 150 ms (source, `crates/golem-p2p/src/tuning.rs:15-18`);
  measured 30.0 at 500 × 36, 12.2 at 500 × 90, 7.01 and 7.32 at 100 and
  500 × 150, where kernel TCP gets 11.0 to 55.5; neither end's busiest
  thread above 0.21 of a core at 500 × 36. At 100 × 90 the window is above
  the line, and the stream gets the line (11.3). Raising the window is a
  setting (`TransportTuning`), with the caveat its documentation gives for
  windows above 2.5 MB.
* **Requests wait in the queue the bulk fills.** Beside the transfer a
  request takes one round trip (36.2 ms), because the transfer cannot
  fill the line and no queue builds. Beside the stream it takes
  61.7 ms at 20 and 100 Mbit/s: Cubic fills the bottleneck's queue (one
  more round trip when full; tbf dropped 323 packets per run at
  100 × 36, measured), and the requests wait in it. At 500 × 36, where
  the stream's window keeps it below the line, 36.3 ms; with loss,
  which keeps Cubic's window small, 43.4 (inferred from the drops and
  the round trips). The request is not slower in itself: the old
  channel's requests are faster because its bulk uses less of the line.
  At 20 × 36, where the transfer's window does fill the queue, its p99
  is 236 ms against the stream's 71.9 (inferred from the window and the
  path's bytes). On the second run's lines the same: at 20 × 150 a
  request took 257 ms beside the stream (467 drops at the bottleneck per
  run) and 151 beside the transfer; where the stream's window keeps it
  below the line (90 and 150 ms at 100 and 500 Mbit/s) both take the
  round trip, 90 to 92 and 150 ms at the median.

### 10.4 With 0.1 % loss

The VPN rows as in 10.1 (the second run; `old-frag` at 36 ms only).
Uploads:

| line | N | row | total MiB/s | slowest connection | longest gap s | silent in 2nd half | runs |
|---|---|---|---|---|---|---|---|
| 100 × 36, 0.1 % | 1 | old | 2.05 | 2.05 | 0.11 | 0 | 3 |
| 100 × 36, 0.1 % | 1 | old-frag | 0.628 (0.425-1.58) | 0.628 (0.425-1.58) | 21 (6.4-24) | 1 (0-1) | 4 |
| 100 × 36, 0.1 % | 1 | shipped | 1.4 (1.39-1.57) | 1.4 (1.39-1.57) | 0.073 | 0 | 3 |
| 100 × 36, 0.1 % | 1 | proposed | 1.44 | 1.44 | 1.2 (1-1.4) | 0 | 3 |
| 100 × 36, 0.1 % | 5 | old | 4.34 (3.71-4.5) | 0.432 (0.32-0.692) | 12 (10-18) | 0 (0-1) | 3 |
| 100 × 36, 0.1 % | 5 | old-frag | 0.614 (0.523-0.699) | 0.0349 (0.0155-0.0467) | 29 (28-30) | 5 | 3 |
| 100 × 36, 0.1 % | 5 | shipped | 1.57 (1.53-1.87) | 0.313 (0.304-0.372) | 0.09 (0.088-0.11) | 0 | 3 |
| 100 × 36, 0.1 % | 5 | proposed | 1.22 (1.16-1.63) | 0.234 (0.224-0.324) | 1.5 (1.3-1.7) | 0 | 4 |
| 100 × 36, 0.1 % | 20 | old | 4.66 | 0.0306 (0.0161-0.039) | 20 (15-21) | 0 (0-2) | 3 |
| 100 × 36, 0.1 % | 20 | old-frag | 0.255 (0.174-0.286) | 0.00002 (0-0.00004) | 30 | 20 | 4 |
| 100 × 36, 0.1 % | 20 | shipped | 1.52 (1.49-1.64) | 0.0757 (0.0741-0.0815) | 0.27 (0.19-0.33) | 0 | 3 |
| 100 × 36, 0.1 % | 20 | proposed | 1.32 (1.29-1.4) | 0.0621 (0.0618-0.0673) | 1.6 (1.5-1.7) | 0 | 3 |
| 100 × 90, 0.1 % | 1 | old | 0.94 (0.891-0.978) | 0.94 (0.891-0.978) | 0.27 | 0 | 3 |
| 100 × 90, 0.1 % | 1 | shipped | 0.89 (0.829-0.992) | 0.89 (0.829-0.992) | 0.18 | 0 | 3 |
| 100 × 90, 0.1 % | 1 | proposed | 0.815 (0.551-0.957) | 0.815 (0.551-0.957) | 3.2 (2.1-3.9) | 0 | 4 |
| 100 × 90, 0.1 % | 5 | old | 3.3 (3.16-3.55) | 0.463 (0.24-0.692) | 10 (0.32-10) | 0 | 3 |
| 100 × 90, 0.1 % | 5 | shipped | 0.71 (0.689-0.726) | 0.142 | 0.22 | 0 | 3 |
| 100 × 90, 0.1 % | 5 | proposed | 0.713 (0.476-0.869) | 0.135 (0.08-0.159) | 3.5 (3.3-4) | 0 | 4 |
| 100 × 90, 0.1 % | 20 | old | 4.91 | 0.0715 (0.0407-0.104) | 10 (10-20) | 0 (0-1) | 3 |
| 100 × 90, 0.1 % | 20 | shipped | 0.921 (0.66-0.958) | 0.0458 (0.0328-0.0476) | 0.35 (0.32-0.62) | 0 | 4 |
| 100 × 90, 0.1 % | 20 | proposed | 0.617 (0.596-1.03) | 0.0289 (0.0278-0.0451) | 3.8 (3.6-4) | 0 | 4 |

* **One old connection: no stall.** 2.05 MiB/s at 36 ms with no gap over
  0.11 s, against 0.63 for `old-frag`, silent for 21 s. Its resends are
  as predicted (11.8): 229 464 segments resent per run, at every third
  duplicate ACK and at 8 timeouts, and they overran the queue: 32 333
  drops at the bottleneck against about 300 random losses (measured).
  With real frames each resent window arrives and is answered, so the
  storm costs rate, not the connection. At 90 ms 0.94 MiB/s of its
  window's 1.36.
* **Old with 5 and 20 connections** keeps 4.3 to 4.7 MiB/s at 36 ms and
  3.3 to 4.9 at 90 ms, three to seven times golem-p2p's rows, but stalls:
  gaps of 10 to 20 s, the slowest connection at 0.03 to 0.46 MiB/s.
* **golem-p2p's rows carry all connections in one QUIC connection with one
  Cubic**, which shrinks its window at each random loss: 1.2 to 1.6 MiB/s
  at 36 ms and 0.6 to 0.9 at 90, whatever the number of connections,
  about what one Reno-like flow gets at 0.1 % loss (1.22 segments per
  round trip over the square root of the loss rate: 1.2 MiB/s at 36 ms;
  inferred); kernel TCP (Cubic, 30 s) got 1.57 and 1.47 in the second
  run's checks. The bulk stream got the same in the first run, 1.29 and
  0.70. The connections never stall long (no gap over 4 s), but they
  wait: the send budget fills while QUIC sends slowly, and the
  connections' round trips grow to 0.3 to 0.4 s (shipped) and 0.5 to
  0.7 s (proposed) at 36 ms, 0.4 to 0.8 s and 0.7 to 2.7 s at 90 ms
  (median per run; measured).
* **old-frag**: 0.63, 0.61 and 0.26 MiB/s with 1, 5 and 20 connections,
  silent for 21 to 30 s: the reassembly blackout (1 372 to 4 074
  fragments refused per run with one connection, 24 947 to 33 782 with
  20; measured).

Downloads, golem-p2p's rows (the old rows are in 10.2's second table):

| line | N | row | total MiB/s | slowest connection | longest gap s | silent in 2nd half | runs |
|---|---|---|---|---|---|---|---|
| 100 × 36, 0.1 % | 1 | shipped | 1.48 (1.36-1.75) | 1.48 (1.36-1.75) | 2.3 (2.1-2.7) | 0 | 3 |
| 100 × 36, 0.1 % | 1 | proposed | 0.676 (0.569-0.84) | 0.676 (0.569-0.84) | 0.073 (0.073-0.11) | 0 | 4 |
| 100 × 36, 0.1 % | 5 | shipped | 1.6 (1.39-1.7) | 0.225 (0.168-0.283) | 3 (2.8-3.1) | 0 | 3 |
| 100 × 36, 0.1 % | 5 | proposed | 1.23 (1.21-1.3) | 0.199 (0.175-0.223) | 1.4 (1.1-1.4) | 0 | 3 |
| 100 × 36, 0.1 % | 20 | shipped | 1.4 (1.37-1.46) | 0.0296 (0.025-0.0414) | 6.8 (5.7-7.4) | 0 | 3 |
| 100 × 36, 0.1 % | 20 | proposed | 1.42 (1.29-1.44) | 0.0475 (0.0469-0.0524) | 2.4 (2.4-2.6) | 0 | 3 |
| 100 × 90, 0.1 % | 1 | shipped | 0.697 (0.663-1.06) | 0.697 (0.663-1.06) | 6.2 (3.2-8.4) | 0 | 4 |
| 100 × 90, 0.1 % | 1 | proposed | 0.541 (0.365-0.635) | 0.541 (0.365-0.635) | 0.64 (0.18-1.3) | 0 | 4 |
| 100 × 90, 0.1 % | 5 | shipped | 0.824 | 0.124 (0.111-0.127) | 7.4 (5.8-9.2) | 0 | 3 |
| 100 × 90, 0.1 % | 5 | proposed | 0.578 (0.542-0.713) | 0.0579 (0.0427-0.0672) | 4.4 (3-7.3) | 0 | 4 |
| 100 × 90, 0.1 % | 20 | shipped | 0.681 (0.596-0.735) | 0.0186 (0.0153-0.0211) | 25 (25-28) | 0 | 3 |
| 100 × 90, 0.1 % | 20 | proposed | 0.766 (0.721-0.874) | 0.0236 (0.0229-0.0294) | 5.2 (4.6-5.7) | 0 | 3 |

* **golem-p2p's downloads**: 0.68 to 1.6 MiB/s at 36 ms and 0.54 to 0.82
  at 90 ms, for the same reason as their uploads; the shipped row's
  connections had gaps of up to 6.8 s at 36 ms and 25 s with
  20 connections at 90 ms, the proposed row's up to 5.2 s. The old row
  (10.2) stalls here too, from its receiver (gaps of 14 to 29 s from
  5 connections up), and `old-frag` with 20 connections, 8.23 MiB/s,
  shows 20 Cubic senders backing off each on its own (10.2).
* **The transfer channel holds its window** (2.88 MiB/s at 36 ms, of 3.0
  without loss; 1.29 at 90, of at most 1.39; the first run): with no
  congestion control it does not back off at random loss, which the
  stream (1.29 and 0.70) and kernel TCP (2.7 and 1.03 in the first run's
  checks of 10 s) do.

### 10.5 Linux as the VM: the third run

Measured: preset `third`, 493 runs of 30 s in 7 jobs, one network per
runner (Intel Xeon 6973P-C and 6975P-C, AMD EPYC 9V45, 9V74 and 7763, 4
cores each, Linux 7.0), the check valid on every network, every run
complete. Every VPN row has Linux's TCP as the VM (section 10, as built);
at 100 × 36 the stand-in's three rows ran beside them, on the same runner,
with 1, 5 and 20 connections. Medians of 3 runs (4 where rule 5 added
one). The totals, slowest connections and longest gaps of every row are
the summary's tables (section 1); the runs that do not count, all at
500 × 36 (a thread above 0.9 of a core), are marked there. The stand-in
against Linux on the same runner (100 × 36; MiB/s total / slowest
connection / longest gap s):

| direction | N | old: Linux | old: stand-in | shipped: Linux | shipped: stand-in | proposed: Linux | proposed: stand-in |
|---|---|---|---|---|---|---|---|
| upload | 1 | 3.42 / 3.42 / 0.11 | 3.42 / 3.42 / 0.11 | 10.5 / 10.5 / 0.073 | 10.6 / 10.6 / 0.073 | 10.6 / 10.6 / 0.080 | 10.6 / 10.6 / 0.080 |
| upload | 5 | 9.24 / 1.85 / 0.14 | 9.34 / 1.87 / 0.14 | 10.6 / 2.11 / 0.089 | 10.6 / 2.11 / 0.089 | 10.3 / 2.06 / 1.0 | 10.7 / 2.13 / 0.086 |
| upload | 20 | 5.19 / 0.056 / 20 | 5.80 / 0.026 / 18 | 10.5 / 0.53 / 0.13 | 10.6 / 0.53 / 0.13 | 10.3 / 0.51 / 1.1 | 10.6 / 0.53 / 0.13 |
| download | 1 | 2.04 / 2.04 / 4.6 | 0.855 (0.054-1.89) / 0.855 / 11 | 6.51 / 6.51 / 0.80 | 8.26 / 8.26 / 1.0 | 10.6 / 10.6 / 0.073 | 3.04 / 3.04 / 1.0 |
| download | 5 | 3.05 / 0.019 / 11 | 1.85 / 0.0086 / 30 | 9.49 / 1.00 / 1.5 | 7.82 / 0.88 / 2.1 | 10.7 / 1.94 / 0.15 | 8.36 / 1.29 / 1.1 |
| download | 20 | 6.05 / 0.054 / 9.2 | 6.50 / 0.0049 / 20 | 10.5 / 0.18 / 3.0 | 9.21 / 0.10 / 8.1 | 10.7 / 0.51 / 0.23 | 9.98 / 0.47 / 1.1 |

**Uploads** (Linux receives; measured unless marked):

* **old** and **shipped** as with the stand-in (10.1): the old row carries
  its windows where they fit the line and its queue and stalls where they
  do not, shipped carries the line or its send budget's rate. With 20
  connections at 100 × 36 the old row lost more against Linux: 194 471
  drops at the bottleneck per run against 111 595 with the stand-in on the
  same runner, 5.19 MiB/s against 5.80 (why is not analysed). With one
  connection at 20 × 36 one run of four lost at the bottleneck from its
  third second on (36 795 drops; it sent 78 239 frames against 54 041 in
  each of the others and got 1.39 MiB/s against 1.84); Linux's counters
  show only that it acknowledged less often and coalesced more of what
  arrived, and what set it off is not in the records.
* **proposed: one timeout per connection at the start.** From 5
  connections up at 100 × 36 nearly every connection waited out one
  retransmission timeout of 1 s (smoltcp's minimum) in its first two
  seconds (5, 9 to 10 and 18 to 20 per run with 5, 10 and 20 connections):
  the longest gap is 1.04 to 1.06 s, and with 5 connections a connection
  got 0.3 and 1.3 MiB in seconds 0 and 1 against 2.1 to 2.3 in every later
  one. The trigger is QUIC's start, which overruns the line's queue: 90 to
  95 drops per run with 1 to 5 connections, 28 to 83 with 10 and 20, as
  many as with the stand-in (76 to 87). In this row they are TCP's losses,
  since QUIC datagrams are not resent (RFC 9221). The sender, smoltcp 0.14
  with SACK recovery (11.2), starts its recovery at the third duplicate
  ACK (`smoltcp-experiments/patches/smoltcp-0.14.0-sack-recovery-2.diff`),
  and smoltcp counts an ACK as a duplicate only if it leaves the window as
  it was (smoltcp 0.14.0 `src/socket/tcp.rs:2099-2103`; source). With 5
  connections the stand-in answered each of its 1 380 to 1 543 segments
  that arrived out of order at once, and the sender counted 1 379 to 1 537
  duplicate ACKs per run; Linux answered 948 to 1 127 of its 1 896 to
  2 076 not before the next segment arrived, merging those ACKs
  (`TCPAckCompressed`: 945 to 1 123 per run), and the sender counted 186
  to 221. Why so few count (inferred): the merging, and Linux raising its
  window while a connection's data arrives (to 1.5 MB per connection with
  5), which makes an ACK a window update. Which segment waited for the
  timeout is not in the records, which keep counts, not packets. With 1
  and 2 connections every connection got enough duplicates: no timeout.
  The same blemish at 20 × 36 with one connection (one timeout per run),
  with 20 connections at 90 and 150 ms (26 to 28, and 5 to 25, per run)
  and at 500 × 36 (0 or 1 per run); under 0.1 % loss the random losses add
  their own (up to 18 per run with 20 connections at 36 ms, gaps of 1.1 to
  2.5 s; 3.6 to 7.8 s at 90 ms). What it costs at 100 × 36: 10.3 MiB/s
  against 10.6 to 10.7 (3 %) and a gap of 1 s. A remedy to try (inferred,
  not tested): start the recovery from the selective acknowledgements
  themselves, once three segments' worth is reported above the first hole
  (the rule of RFC 6675), not from counted duplicates.

**Downloads** (Linux sends). The VM's TCP per run (medians; the kernel's
counters of its namespace): for old, its timeouts, tail loss probes,
timeouts it judged spurious and the bottleneck's drops; for shipped, its
timeouts, probes and the drops of the stream-drop queue in front of QUIC
(the line's own drops QUIC resends); for proposed, its recoveries with SACK,
its timeouts and the bottleneck's drops:

| line | N | old: timeouts / probes / spurious / drops | shipped: timeouts / probes / queue drops | proposed: SACK recoveries / timeouts / drops |
|---|---|---|---|---|
| 20 × 36 | 1 | 22 / 16 / 9 / 42 | 4 / 2 / 219 | 7 / 0 / 24 |
| 20 × 36 | 5 | 95 / 73 / 48 / 412 | 20 / 16 / 713 | 16 / 0 / 157 |
| 20 × 36 | 20 | 500 / 362 / 234 / 1812 | 96 / 63 / 2068 | 28 / 0 / 219 |
| 100 × 36 | 1 | 16 / 11 / 6.5 / 151 | 12 / 6 / 639 | 4 / 0 / 45 |
| 100 × 36 | 2 | 21 / 17.5 / 13 / 190 | 26 / 13 / 738 | 7 / 0 / 25 |
| 100 × 36 | 5 | 57 / 50 / 35 / 288 | 62 / 34 / 1245 | 10 / 0 / 292 |
| 100 × 36 | 10 | 165 / 131 / 90 / 775 | 136 / 80 / 2182 | 22 / 0 / 527 |
| 100 × 36 | 20 | 336 / 284 / 204 / 1385 | 274 / 168 / 3024 | 46 / 0 / 1089 |
| 500 × 36 | 1 | 6 / 4 / 1 / 22 | 18 / 9 / 958 | 3 / 0 / 516 |
| 500 × 36 | 5 | 26 / 17 / 2 / 5 | 99 / 53 / 3415 | 13 / 0 / 45 |
| 500 × 36 | 20 | 40 / 26 / 1 / 3108 | 455 / 248 / 7646 | 44 / 0 / 956 |
| 100 × 90 | 1 | 6 / 2 / 1 / 76 | 8 / 4 / 424 | 3 / 0 / 119 |
| 100 × 90 | 5 | 38 / 24.5 / 15.5 / 412 | 52 / 30 / 1583 | 14 / 0 / 305 |
| 100 × 90 | 20 | 216 / 188 / 128 / 981 | 247 / 147 / 3485 | 52 / 1 / 892 |
| 100 × 150 | 1 | 5 / 1 / 0 / 132 | 6 / 3 / 325 | 2 / 0 / 163 |
| 100 × 150 | 5 | 25 / 25.5 / 20 / 264 | 34 / 20 / 1398 | 6 / 0 / 88 |
| 100 × 150 | 20 | 118 / 126 / 102 / 509 | 179 / 110 / 2585 | 51 / 4 / 975 |

* **The old requestor sends no SACK block** (source). smoltcp 0.8.1 offers
  SACK in the SYN it sends (`ya-smoltcp` 0.1.0
  `src/socket/tcp.rs:2186-2189`) and puts a SACK block into an ACK only if
  it has noted that the peer agreed (`:1190`). It notes that when it
  receives a SYN as the listening side (`:1584`), not when it receives the
  SYN-ACK as the side that opens the connection (`:1611-1640`). The
  requestor opens every VPN connection to the VM, so it never sends a SACK
  block, while Linux, which saw SACK offered and answered with it, has SACK
  agreed (`TCP_INFO`, every connection of every run; measured). On a segment
  out of order 0.8.1 answers at once (`tcp.rs:1927-1940`, RFC 5681): to
  Linux a duplicate ACK with no block in it. smoltcp 0.14 sends the same ACK
  with one SACK block, the range that holds the segment (smoltcp 0.14.0
  `src/socket/tcp.rs:1495-1530`), and notes the peer's answer in the SYN-ACK
  too (`:1971`); smoltcp 0.10.0 has the old gap (`src/socket/tcp.rs:1640`
  only). It is a fourth defect next to the three of 10.2: those are in how
  the receiver keeps data, this one is in the handshake, and it acts on
  every connection the requestor opens, before any of the three. shipped's
  requestor runs the same code.
* **What Linux does with it** (measured; the meaning inferred). Against the
  0.8.1 receiver (old and shipped) Linux started no recovery, with SACK or
  without, in 147 of 150 runs (one or two in each of the other three, all
  with 0.1 % loss), and repaired every loss by tail loss probes and
  retransmission timeouts (table). Against smoltcp 0.14 (proposed) it
  recovered with SACK and timed out in no run at 36 ms and no loss. With
  SACK agreed, Linux marks a segment lost from the SACK blocks it gets
  (RACK) and does not count duplicate ACKs as it would without SACK;
  duplicate ACKs without a block start nothing (inferred).
* **One hole per timeout, and the timeouts double** (measured, with
  inferred). After a timeout Linux resends the first unacknowledged
  segment. When that fills the first hole, the receiver's ACK jumps over
  the data it held out of order to the next hole; Linux judged such a
  timeout spurious (6.5 of 16 per run with one connection at 100 × 36, 204
  of 336 with 20), undid its window's reduction and went on with new data,
  and the next hole waited for the next timeout (inferred from the
  counters, `TCPSpuriousRTOs` and `TCPLossUndo`). After the other timeouts
  it resent everything from the first hole: 2 336 segments per run with
  one connection for 151 drops at the bottleneck, of which the receiver
  already had four in five (7 450 duplicates among 8 786 resends in four
  runs). The timeouts of one segment double: between the resends of the
  same segment 0.6, 1.2 to 1.3, 2.2 to 2.5, 4.5 to 5.1 and 8.7 to 9.2 s in
  the slowest connection of every run with 2 to 20 connections at 100 × 36
  (the VM's counters every 100 ms): Linux's timeout of about 0.58 s,
  doubled up to five times. Linux resets the doubling only with a new
  round-trip sample, and an ACK of a resent segment gives none without TCP
  timestamps (RFC 6298), which 0.8.1 does not offer: no connection of any
  row had them (measured; the rule inferred). Hence the longest gaps of
  section 1: 9.2 s, the fifth interval (10 and 20 connections at 100 × 36,
  5 and 20 at 20 × 36); 4.6 s with one connection at 100 × 36, the fourth;
  and 10.6 to 11.7 s with 2 and 5 connections, where a connection's last
  data came with its sixth resend, at 18.3 to 19.5 s, and its seventh was
  due about 18 s later, after the run's end.
* **Defect 1 refuses the resend** (inferred from the per-connection
  records). In one of four runs with 2 connections at 100 × 36 one
  connection got 0.6 MiB in its first second and nothing after: Linux resent
  its first missing segment at 0.9, 1.5, 2.7, 4.9, 9.6 and 18.8 s, and none
  of them delivered a byte or moved the acknowledgement. Nothing was dropped
  at 100 Mbit/s but at the bottleneck (both UDP sockets and the device
  dropped nothing), so the resends arrived, and a segment at the next
  expected byte that arrives and is not taken is what defect 1 does while
  the assembler holds 32 ranges (10.2). At 90 and 150 ms with one connection
  the same in every run: 6 and 5 resends per run, all of them timeouts, 0.45
  and 0.61 MiB/s, 26 to 27 seconds without data. Defect 2 needs a resend
  that straddles the next expected byte; Linux resends with its first
  sending's boundaries (every duplicate the requestor received was 1180
  bytes; measured), so it does not arise here (inferred). Whether defect 3
  acts is not settled by the records.
* **Why the old row gets a third of shipped's rate with the same
  receiver** (measured, with inferred). Both repair every loss by
  timeouts. In the old row Linux's packets meet the line's queue
  themselves: slow start overran it within the first second (its window at
  636 segments, about 950 KB on the wire, against 879 KiB of line and
  queue), and the window that each undone timeout restored overran it
  again (inferred): 16 timeouts per run with one connection, 16 to 20 of
  the 30 seconds below 1 MiB/s, 4.5 to 5.6 MiB/s in the best ten. In the
  shipped row the VM's packets wait in the stream-drop queue of 1 024 in
  front of QUIC, whose congestion control paces the line and resends the
  line's own losses (83 drops per run); the VM's TCP loses only where that
  queue overflows (639 per run), its window grows to 1 546 segments before
  it does, and between its 12 timeouts per run QUIC keeps the line full: 4
  to 6 seconds below 1 MiB/s, 10.6 to 10.8 MiB/s in the best ten.
* **At 500 × 36 the old row does better** (measured, with inferred):
  33.2 MiB/s with one connection (31.4 to 38.1), against 2.04 at 100 × 36.
  The requestor's receive window, 4 MiB (yagna's setting, 11.1), stopped
  Linux's window at 3 676 to 3 713 segments and its flight at 3 542 to
  3 554 (4.0 MiB): about what the line and its queue hold (4 394 KiB on
  the wire, 11.8) and the requestor's own queue of arriving packets (at
  most 484 to 940 per run). So slow start ended at the window, not at a
  drop (inferred): the bottleneck dropped 0, 22 and 231 packets in the
  three runs, and the round trip rose from 36 to 73 to 87 ms (each run's
  median). Losses still came, from the requestor's UDP socket (105 to 744
  datagrams per run, its thread at 0.58 to 0.70 of a core), and were
  repaired as at 100 × 36: 4 to 10 timeouts per run, in one to four
  stretches of 1 to 7 s below 15 MiB/s. In its other seconds the row ran
  at 44 MiB/s (the best ten), 93 % of the 47.0 its frames allow (10.1). At
  100 × 36 the same window is about five times what the line and its queue
  hold, and slow start overran the queue after every restart. The rows
  with 5 and 20 connections (37.8 and 38.8 MiB/s) had a thread at its
  limit in one and in all three runs.
* **shipped** with 5 to 20 connections at 100 × 36 got 9.5 to 10.5 MiB/s:
  while one connection waits out a timeout the others keep QUIC and the
  line busy (inferred), but the slowest connection got 0.18 to 1.00 MiB/s,
  with gaps of up to 3 s. With one connection the line idles during each
  timeout: 6.51 MiB/s at 100 × 36, 3.8 and 2.48 at 90 and 150 ms, 9.37 at
  500 × 36 (958 queue drops and 18 timeouts per run, 18 to 20 MiB/s in its
  best ten seconds).
* **proposed**, smoltcp 0.14 as the receiver, sends SACK blocks: Linux
  recovered with SACK (2 to 52 recoveries per run) and timed out at most 4
  times per run on the lines without loss (none at 36 ms), and the row
  carried 10.3 to 10.7 MiB/s at 100 Mbit/s for every N and round trip but
  one connection at 150 ms (9.76), and 49.8 with one connection at
  500 × 36, with no gap over 0.95 s and shared about evenly (Jain's index
  0.95 to 1; with 5 connections at 90 and 150 ms the slowest got 1.34 and
  1.13 MiB/s against a median of 2.2 and 2.3). Behind the stand-in's
  sender (Cubic without SACK) it got 3.04 with one connection (10.2):
  there the sender sets the rate.
* **Under 0.1 % loss** (measured). With 5 and 20 connections the old row has
  the highest totals in both directions (section 1): in downloads 3.24 and
  6.52 MiB/s at 36 ms, 3.30 and 6.78 at 90 ms, against 0.59 to 1.58 for
  golem-p2p's rows and 1.8 to 2.0 and 0.8 to 1.0 for kernel TCP's one
  connection each way. Each Linux sender backs off at its own losses only,
  while golem-p2p carries all connections under one Cubic (inferred). The
  old row's connections wait 9 to 29 s at a time (135 and 479 timeouts per
  run with 5 and 20 connections at 36 ms), and with one connection it is the
  slowest row (1.19 and 0.42 MiB/s). shipped's downloads wait too (gaps of
  12 to 15 s at 36 ms, 14 to 44 s at 90 ms; a gap counts the run's wait for
  data still on its way after the 30 s, section 10), proposed's up to 3.0 s
  at 36 ms and 20 s with 20 connections at 90 ms.
* **What of it is yagna's and what the harness's** (source, measured,
  inferred). In the old row's downloads yagna's own code, built from the
  revisions yagna pins, is the requestor's TCP and stack (`ya-smoltcp`
  0.1.0 under `ya-relay-stack` 0.5.0, with yagna's settings: the receive
  window of 4 MiB, the 250 ms poll and a poll after every packet in) and
  ya-relay's session, encryption and unreliable channel with both nodes'
  UDP sockets. The harness's are the actor, the queues and tasks around
  the stack, written after yagna's (11.2), the application, which takes
  the data as it comes, the reading of every packet for the figures, and
  the VM: the listener writing into a TAP device in place of the exe unit,
  the runtime and its virtio device, and the runner's Linux 7.0 with its
  defaults in place of the VM's kernel. What decides the downloads is in
  yagna's part: the missing SACK block and timestamps are the handshake's
  code, the refused resends the assembler's, and the answer to them is
  Linux's. At 100 Mbit/s the harness's part neither made nor hid a loss:
  nothing was dropped but at the bottleneck (both UDP sockets, the device
  and the kernel's input queues dropped nothing), the queue before the
  stack held at most 9 to 20 packets, about 2 ms of the line, and the
  busiest thread used at most 0.14 of a core. The 250 ms poll delays only
  the receiver's timers (its delayed ACK), not the ACK it sends at once
  for a segment out of order, which leaves with the poll that follows each
  arriving packet (source, 11.1). At 500 Mbit/s the harness's part
  matters: the requestor's thread let its UDP socket overflow (above), and
  the VM side's (0.67 to 0.82 of a core) dropped 3 654 to 5 246 of the
  requestor's ACKs per run at its socket; real yagna does more work per
  packet (GSB, actix, the websocket) and a real VM's frames take the
  runtime's path, and how that moves the figures at 500 Mbit/s is not
  measured. A capture of the VM's packets would show each resend and its
  answer, and so defect 1 directly; the findings above do not need it, and
  it is not built.

### 10.6 Pending

* **smoltcp 0.14.0 as released** (built, section 10): rows `shipped-014`
  and `proposed-stock` beside `shipped` and `proposed`; preset
  `fourth-smoke` first, then `fourth`.
* **Defect 3 behind Linux**: whether it acts is not settled (10.5); a
  capture of the VM's packets (headers only) on chosen rows would show it.
* **`old-frag` with the wait for its fragments**: the second run's
  `old-frag` rows stand (only the counting of their time-outs moved to
  the next run); the next run with the row tests the wait on a runner.
* **The proposed row's timeout at the start of uploads to Linux**
  (10.5): the remedy to try, SACK recovery started from the selective
  acknowledgements rather than from counted duplicate ACKs.
* **A smaller path MTU** (11.8, proposal): the fragmenting case with
  real frames.
* **The bulk cells under loss**, the raised send buffers and several
  node pairs have run in the first run only, or not at all (`cells`).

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
| the wire | the message is the frame and 168 bytes, its UDP payload 51 more. The stack's largest frame (1400 bytes: an IP packet of 1386 and the Ethernet header) would be a 1568-byte message, 1619 bytes of UDP payload, two IP fragments on a path with an MTU of 1500; but a connection's segments fit the MSS the VM advertises (below), so a full frame to or from a VM is 1234 bytes, a 1402-byte message, 1453 bytes of UDP payload, one IP packet of 1481 bytes: above the library's soft maximum of 1426, which logs a warning for every such packet and sends it, and below 1472 | | `udp_stream.rs:93-97`, `:119-134` |
| the peer's socket | the kernel's default receive buffer (212 992 bytes here); the library sets none | **the kernel drops** | `udp_stream.rs:26-36` |
| arriving | a task per payload puts it into a queue of 8 per peer and transport; each task has its own sender, so none waits for room | grows: a task per packet | `service.rs:769-827` (task: `:818-820`), `:829-842` |
| to the VPN | one loop decodes the queue in order and spawns a task per packet that pushes it to the `Vpn` actor | grows | `service.rs:845-905`, `:907-950` |
| into the stack | the actor gives the frame to the stack and polls it | | `network.rs:612-694` (`:689-690`) |
| stack to the application | an unbounded queue of ingress events; one loop hands them to the actor one at a time and waits for each; the actor puts the payload into the connection's channel of 1 to its websocket | grows; the receive window does not close (inferred) | `network.rs:817-844`, `:697-751` |

yagna logs at `info` unless `RUST_LOG` says otherwise
(`yagna core/serv/src/main.rs:546-550`), so the soft maximum's warning is
written for every full VPN packet.

**The VM's end** (source unless marked). The VM runtime sets the IP MTU
of the VM's VPN interface to 1220 (`ya-runtime-vm
runtime/init-container/src/init.c:67`, `MTU_VPN`, applied at `:598` in
v0.5.3; the same value in every release since v0.2.12 of 2022, whose
first VPN releases, v0.2.9 to v0.2.11, had 65521; v0.6.0 keeps it in
`crates/runtime/src/network_mtu.rs:12`). A VM's TCP therefore advertises
an MSS of 1180. smoltcp 0.8.1 takes the peer's MSS from its SYN or
SYN-ACK and never sends a larger segment, and advertises its own IP MTU
less 40 (`ya-smoltcp 0.1.0 src/socket/tcp.rs:1565-1577`, `:1611-1627`,
`:2221-2227`, `:2297-2302`). So the requestor's segments to a VM are at
most 1180 bytes, its frames 1234, and the VM's own frames are no larger;
measured on loopback with the VM stand-in at that MTU: the largest UDP
payload 1453 bytes each way, none above 1472. Not bounded so (inferred):
the frames of the VPN's raw endpoint, experimental and off unless
`YA_VPN_RAW_SOCKET_ENABLED` is set (`yagna core/vpn/src/requestor.rs:341-351`),
which may be up to 1400 bytes; a VM whose own software raises its
interface's MTU; and the guest's segmentation offload, which v0.5.3's
QEMU socket backend does not offer (`ya-runtime-vm runtime/src/vmrt.rs:302-348`;
inferred from QEMU's behaviour, not read here). With a real VM, frames
are fragmented only on paths with an MTU below 1481 bytes (section 11.8).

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
connections together. As a receiver, on the connections it opens, it
sends no SACK block either (section 10.5).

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
* **shipped**: `smoltcp-experiments listen` and `dial --carrier router` (its
  README): the stacks and carriers of the simulator on a real golem-p2p
  connection, set as yagna's branch `golem-p2p` ships the VPN
  (`docs/smoltcp-versions.md`, section 11): smoltcp 0.8.1, the `stream-drop`
  carrier with a queue of 1024 packets per direction, the requestor's IP MTU
  1386, Nagle off, delayed ACK 40 ms, the 250 ms poll tick, receive buffers
  of 4 MiB and the send budget of 512 KiB per peer shared by the peer's
  connections (`tcp.buffers = "shared-send"`, as `yagna/golem-p2p
  core/vpn/src/budget.rs` shares it). QUIC as golem-p2p ships it, the binary
  built from `Cargo.lock` as it is.
* **proposed**: the same with the configuration that
  `docs/datagram-carrier.md` and `docs/multi-connection.md` (section 7)
  propose: the datagram carrier with back-pressure, smoltcp 0.14.0 with
  SACK recovery and 32 out-of-order ranges (build `smol`), no congestion
  control in TCP (QUIC's Cubic paces it), one budget per pair shared by
  send and receive (`tcp.buffers = "shared"`, 4 MiB here; on a real path,
  the path's bytes), smoltcp's own timers, Nagle off and delayed ACK
  40 ms as yagna sets them. The IP MTU of both ends, the VM's too, is that
  of the largest datagram, 1161 bytes: yagna's branch lowers the MSS in
  every SYN to what fits a datagram (`yagna/golem-p2p
  core/net/src/p2p/router.rs:166`, `clamp_mss`, used at
  `core/net/src/p2p/datagram.rs:504`), so a real VM's segments are no
  larger, whatever its interface's MTU (inferred).

The VM is the same stand-in in every row (`docs/smoltcp-versions.md`,
section 11, explains why not smoltcp without congestion control): smoltcp
0.14.0 with Cubic, buffers of 4 MiB, Nagle off, delayed ACK 40 ms, on its
own timers, and the IP MTU of 1220 that the VM runtime gives a VM's VPN
interface (11.1; in the proposed row the datagram's 1161). It is not
Linux's TCP: no SACK, a minimum timeout of 1 s, and after a timeout a
window of the peer's MSS, not its own (`src/socket/tcp.rs:1908-1911`,
`src/socket/tcp/congestion/cubic.rs:224`; source), so that against the
old requestor (MSS 1346) it resends a segment of 1180 bytes and one of
166 (section 10.2). In the proposed row's build it also has
32 out-of-order ranges instead of 4. Until the figures
below were taken again, the stand-in had the requestor's MTU, 1386
(row old-frag keeps it). The measurements of this section all have the
stand-in (`ya-relay-measure`'s default, `--vm stand-in`); on the shaped
network the VM can be Linux instead (`--vm kernel`, section 10).

Two more rows of the old stack show the cause of what the first shows:
**old-udp**, both nodes' UDP socket buffers raised to 4 MiB
(`--udp-buffer`; the kernel grants 8 MiB, what golem-p2p's sockets get on
this machine, where `net.core.rmem_max` is 4 MiB), and **old-log**
(11.5). The old stack's send buffer is not what is too small on loopback:
raised to 4 MiB (row old-tx) it made one connection overflow the VM's
socket at once and carry 5.9 MiB/s (one trial run of 5 s, measured); it
was not swept here, and section 10's cells have it as a row to ask for.
Row **old-frag** keeps the VM at the requestor's MTU, as the first
measurement of this section had it; on loopback, whose MTU is 65 536,
nothing is fragmented, so there it differs from old only in the size of
the segments (1346 bytes instead of 1180). How the figures changed is
below table V4.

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
run kept, stalled or not. In every run of the old rows the VM's IP MTU
was 1220, the largest UDP payload 1453 bytes with data and 284 with ACKs
only, and no packet was over 1472 bytes.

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
| old | 1 | 148 (146-150) | 1 | 148 / 148 / 148 | 1 | 0.0026 (0.0024-0.0029) | 0 | 0 | 0 |
| old | 2 | 147 (58.4-148) | 1 | 72.2 / 73.6 / 75.1 | 1 | 0.0045 (0.0022-4.8) | 0 | 0 | 0 |
| old | 5 | 47.8 (42.6-48.8) | 0.32 | 8.51 / 9.74 / 9.95 | 1 | 0.024 (0.022-10) | 0 | 0 | 0 |
| old | 10 | 47.5 (47.5-49.3) | 0.32 | 4.59 / 4.77 / 4.78 | 1 | 0.91 (0.045-10) | 0 | 0 | 0 |
| old | 20 | 57.3 (48.8-80.5) | 0.39 | 2.86 / 2.87 / 2.87 | 1 | 0.072 (0.053-10) | 0 | 0 | 0 |
| old-udp | 1 | 149 (149-150) | 1 | 149 / 149 / 149 | 1 | 0.0014 (0.0013-0.0029) | 0 | 0 | 0 |
| old-udp | 2 | 149 (148-150) | 1 | 73 / 74.4 / 75.8 | 1 | 0.0044 (0.0036-0.0048) | 0 | 0 | 0 |
| old-udp | 5 | 153 (153-153) | 1 | 29.8 / 30.5 / 32 | 1 | 0.0061 (0.0054-0.011) | 0 | 0 | 0 |
| old-udp | 10 | 144 (129-144) | 0.96 | 14.2 / 14.2 / 15.2 | 1 | 0.015 (0.013-0.018) | 0 | 0 | 0 |
| old-udp | 20 | 128 (122-133) | 0.86 | 6.37 / 6.38 / 6.42 | 1 | 0.021 (0.019-0.021) | 0 | 0 | 0 |
| shipped | 1 | 843 (839-845) | 1 | 843 / 843 / 843 | 1 | 0.0025 (0.0025-0.003) | 0 | 0 | 0 |
| shipped | 2 | 831 (828-838) | 0.99 | 415 / 415 / 416 | 1 | 0.0025 (0.0025-0.0031) | 0 | 0 | 0 |
| shipped | 5 | 831 (821-835) | 0.98 | 166 / 166 / 167 | 1 | 0.0027 (0.0027-0.0032) | 0 | 0 | 0 |
| shipped | 10 | 811 (811-813) | 0.96 | 80.4 / 81.1 / 81.7 | 1 | 0.028 (0.027-0.028) | 0 | 0 | 0 |
| shipped | 20 | 804 (793-811) | 0.95 | 39.5 / 40.3 / 40.8 | 1 | 0.029 (0.028-0.042) | 0 | 0 | 0 |
| proposed | 1 | 691 (687-692) | 1 | 691 / 691 / 691 | 1 | 0.0032 (0.002-0.0033) | 0 | 0 | 0 |
| proposed | 2 | 691 (688-698) | 1 | 345 / 345 / 346 | 1 | 0.0018 (0.0012-0.002) | 0 | 0 | 0 |
| proposed | 5 | 686 (683-689) | 0.99 | 137 / 137 / 140 | 1 | 0.0019 (0.0018-0.0043) | 0 | 0 | 0 |
| proposed | 10 | 682 (675-685) | 0.99 | 66.4 / 69.4 / 69.4 | 1 | 0.0018 (0.0018-0.0023) | 0 | 0 | 0 |
| proposed | 20 | 675 (674-678) | 0.98 | 32.8 / 32.8 / 35.8 | 1 | 0.0022 (0.0022-0.043) | 0 | 0 | 0 |

**Table V2: download, the VM sends** (measured; columns as in V1).

| row | conns | total MiB/s | vs 1 conn | per conn min / median / max | Jain | longest gap s | zero s | silent | late |
|---|---|---|---|---|---|---|---|---|---|
| old | 1 | 51.1 (29.3-57.2) | 1 | 51.1 / 51.1 / 51.1 | 1 | 1 (1-1) | 0 | 0 | 0 |
| old | 2 | 10.6 (9.75-51.9) | 0.21 | 4.1 / 5.32 / 6.7 | 0.98 | 1 (0.97-1) | 0 | 0 | 0 |
| old | 5 | 8.99 (8.95-35.9) | 0.18 | 0.898 / 2.07 / 3.14 | 0.8 | 8.9 (3.8-10) | 0 | 0 | 0 |
| old | 10 | 13 (9.39-15.1) | 0.25 | 0.382 / 1.31 / 2.03 | 0.75 | 14 (7.9-14) | 0 | 0 | 0 |
| old | 20 | 8.98 (8.78-9.34) | 0.18 | 0.0288 / 0.317 / 0.955 | 0.65 | 12 (12-13) | 0 | 0 | 0 |
| old-udp | 1 | 7.92 (7.84-8.01) | 1 | 7.92 / 7.92 / 7.92 | 1 | 0.0028 (0.0025-0.003) | 0 | 0 | 0 |
| old-udp | 2 | 8.58 (8.57-9.15) | 1.1 | 1.58 / 4.29 / 7.35 | 0.7 | 0.1 (0.087-0.3) | 0 | 0 | 0 |
| old-udp | 5 | 9.16 (8.93-9.96) | 1.2 | 0.649 / 1.91 / 3.02 | 0.78 | 1 (0.77-1.1) | 0 | 0 | 0 |
| old-udp | 10 | 9.35 (9.09-9.36) | 1.2 | 0.169 / 0.887 / 1.68 | 0.83 | 1.9 (1.4-2.8) | 0 | 0 | 0 |
| old-udp | 20 | 9.52 (9.37-9.7) | 1.2 | 0.094 / 0.469 / 0.831 | 0.81 | 4.2 (2.8-4.8) | 0 | 0 | 0 |
| shipped | 1 | 784 (757-816) | 1 | 784 / 784 / 784 | 1 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 2 | 668 (668-719) | 0.85 | 334 / 334 / 334 | 1 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 5 | 427 (424-429) | 0.54 | 85.2 / 85.4 / 85.6 | 1 | 1 (1-1.2) | 0 | 0 | 0 |
| shipped | 10 | 339 (255-504) | 0.43 | 21.6 / 36.2 / 58 | 0.93 | 1 (1-1) | 0 | 0 | 0 |
| shipped | 20 | 456 (213-562) | 0.58 | 14.8 / 22.1 / 37 | 0.93 | 1 (1-1) | 0 | 0 | 0 |
| proposed | 1 | 701 (700-707) | 1 | 701 / 701 / 701 | 1 | 0.0032 (0.0022-0.0037) | 0 | 0 | 0 |
| proposed | 2 | 700 (698-702) | 1 | 350 / 350 / 350 | 1 | 0.0017 (0.0014-0.002) | 0 | 0 | 0 |
| proposed | 5 | 696 (696-699) | 0.99 | 138 / 139 / 142 | 1 | 0.0031 (0.0017-0.0033) | 0 | 0 | 0 |
| proposed | 10 | 694 (694-694) | 0.99 | 67.6 / 70.6 / 70.6 | 1 | 0.0006 (0.00058-0.0017) | 0 | 0 | 0 |
| proposed | 20 | 690 (687-693) | 0.98 | 33.6 / 33.7 / 36.7 | 1 | 0.043 (0.042-1) | 0 | 0 | 0 |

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
| upload | old | 1 | 148 (146-150) | 0 | 0 | 0 / 0 | - / - | 6.35 (6.27-6.42) / 6.92 (6.84-7.03) | 0.86 (0.85-0.87) / 0.94 (0.94-0.94) | 11.2 (11.2-11.3) |
| upload | old | 2 | 147 (58.4-148) | 0 (0-1637976) | 0 (0-3649) | 0 / 0 (0-29366) | - / - | 6.28 (6.28-17) / 6.95 (6.9-17.5) | 0.85 (0.85-0.91) / 0.94 (0.94-0.94) | 11.7 (11.6-29.1) |
| upload | old | 5 | 47.8 (42.7-48.9) | 1734557 (1646379-1767111) | 299 (122-5007) | 0 (0-99) / 4810 (1761-11996) | - / - | 21.4 (20.9-24) / 21.2 (21-23.7) | 0.94 (0.94-0.94) / 0.93 (0.93-0.94) | 17.1 (16.2-17.3) |
| upload | old | 10 | 47.6 (47.6-49.4) | 1569303 (1561359-1723742) | 79 (68-1483) | 0 / 3473 (1769-11307) | - / - | 21.6 (20.7-21.6) / 21.1 (20.7-21.1) | 0.94 (0.94-0.94) / 0.92 (0.92-0.94) | 21.1 (19.9-24) |
| upload | old | 20 | 57.4 (48.9-80.7) | 1379573 (809916-1456024) | 57 (25-89) | 0 / 915 (418-4077) | - / - | 17.9 (12.7-21) / 17.5 (12.5-20.3) | 0.94 (0.94-0.94) / 0.92 (0.91-0.92) | 27.8 (24.4-29.2) |
| upload | old-udp | 1 | 149 (149-150) | 0 | 0 | 0 / 0 | - / - | 6.36 (6.3-6.47) / 6.86 (6.81-6.88) | 0.88 (0.86-0.88) / 0.94 | 11.1 (11-11.2) |
| upload | old-udp | 2 | 149 (148-150) | 0 | 0 | 0 / 0 | - / - | 6.31 (6.27-6.31) / 6.88 (6.82-6.92) | 0.86 (0.85-0.87) / 0.94 (0.94-0.94) | 11.7 (11.6-11.7) |
| upload | old-udp | 5 | 153 (153-153) | 0 | 0 | 0 / 0 | - / - | 6.36 (6.34-6.38) / 6.68 (6.67-6.7) | 0.89 (0.89-0.9) / 0.94 (0.94-0.94) | 13.3 (13.2-13.5) |
| upload | old-udp | 10 | 144 (129-144) | 0 | 0 | 0 / 0 | - / - | 7.11 (7.07-7.93) / 7.13 (7.1-7.95) | 0.94 (0.93-0.94) / 0.94 (0.94-0.94) | 16.1 (16.1-16.1) |
| upload | old-udp | 20 | 128 (122-133) | 0 | 0 | 0 / 0 | - / - | 8.01 (7.68-8.38) / 8.01 (7.7-8.39) | 0.94 (0.94-0.94) / 0.94 | 24 (23.7-24) |
| upload | shipped | 1 | 843 (839-845) | 0 | 0 | 0 / 0 | 0 / 0 | 1.21 (1.21-1.22) / 1.1 (1.1-1.11) | 1 (1-1) / 0.91 (0.91-0.91) | 24.4 (23.8-24.5) |
| upload | shipped | 2 | 831 (828-838) | 0 | 0 | 0 / 0 | 0 / 0 | 1.23 (1.22-1.24) / 1.12 (1.11-1.12) | 1 / 0.91 (0.9-0.91) | 24.7 (24.3-25.3) |
| upload | shipped | 5 | 831 (821-835) | 0 | 0 | 0 / 0 | 0 / 0 | 1.23 (1.23-1.24) / 1.13 (1.13-1.14) | 1 (1-1) / 0.91 (0.91-0.92) | 24.4 (24.2-25.5) |
| upload | shipped | 10 | 811 (811-813) | 0 | 0 | 0 / 0 | 0 / 0 | 1.25 (1.25-1.26) / 1.16 (1.16-1.16) | 0.99 (0.99-0.99) / 0.92 (0.92-0.92) | 24.8 (24.6-25.9) |
| upload | shipped | 20 | 804 (793-811) | 0 | 0 | 0 / 0 | 0 / 0 | 1.26 (1.26-1.27) / 1.2 (1.2-1.21) | 0.99 (0.98-0.99) / 0.94 (0.94-0.95) | 24.9 (24.6-25.3) |
| upload | proposed | 1 | 691 (687-692) | 0 | 0 | 0 / 0 | 0 / 0 | 1.48 (1.48-1.49) / 1.31 (1.3-1.33) | 1 / 0.88 (0.87-0.9) | 27.8 (26.7-28) |
| upload | proposed | 2 | 691 (689-698) | 0 | 0 | 0 / 0 | 0 / 0 | 1.48 (1.47-1.49) / 1.31 (1.31-1.31) | 1 (1-1) / 0.88 (0.88-0.89) | 26.8 (26.3-28) |
| upload | proposed | 5 | 686 (683-689) | 0 | 0 | 0 / 0 | 0 / 0 | 1.49 (1.49-1.5) / 1.34 (1.33-1.34) | 1 / 0.9 (0.9-0.9) | 27 (26.3-28.2) |
| upload | proposed | 10 | 682 (675-685) | 0 | 0 | 0 / 0 | 0 / 0 | 1.5 (1.49-1.52) / 1.34 (1.34-1.35) | 1 (1-1) / 0.9 (0.89-0.9) | 28.3 (28.1-28.4) |
| upload | proposed | 20 | 675 (674-678) | 0 | 0 | 0 / 0 | 0 / 0 | 1.52 (1.51-1.52) / 1.37 (1.37-1.37) | 1 / 0.9 | 28.2 (27.9-28.5) |
| download | old | 1 | 61.6 (57.3-71.8) | 577 (371-2706) | 7 (2-9) | 357 (180-1206) / 0 (0-151) | - / - | 13.9 (13.6-14.8) / 10.5 (10.4-10.5) | 0.79 (0.71-0.97) / 0.59 (0.55-0.68) | 627 (616-2077) |
| download | old | 2 | 61.9 (57.4-64.5) | 389 (126-2640) | 2 (2-12) | 163 (55-1391) / 0 (0-1152) | - / - | 19.8 (15.9-21.1) / 15.3 (12-15.4) | 0.97 (0.83-0.97) / 0.7 (0.63-0.75) | 1785 (820-1833) |
| download | old | 5 | 73.2 (73-75.5) | 1409 (485-5817) | 7 (6-29) | 449 (222-2381) / 280 (0-1315) | - / - | 22.5 (15-23.4) / 17 (10.8-17.5) | 1 (0.99-1) / 0.72 (0.72-0.77) | 2172 (1764-2245) |
| download | old | 10 | 71.9 (69.4-73.4) | 5106 (5072-18934) | 27 (21-44) | 2349 (2208-9148) / 1622 (1034-9624) | - / - | 22.7 (22.2-26.3) / 16.8 (16.6-19.3) | 1 (0.98-1) / 0.73 (0.72-0.74) | 1967 (1905-2097) |
| download | old | 20 | 72.6 (71.1-72.8) | 5982 (643-12437) | 29 (13-48) | 2459 (547-5845) / 2312 (783-5078) | - / - | 32.5 (29.6-33.5) / 23.8 (22.7-24.4) | 1 (1-1) / 0.73 (0.72-0.76) | 2120 (2120-2186) |
| download | old-udp | 1 | 78.2 (75.6-79) | 19 (18-27) | 0 | 0 / 0 | - / - | 20.7 (20.7-21.3) / 15.8 (15.4-15.9) | 1 (1-1) / 0.76 (0.72-0.76) | 2375 (2291-2395) |
| download | old-udp | 2 | 69.1 (68.5-69.5) | 10 (10-12) | 0 | 0 / 0 | - / - | 21.6 (20.9-21.8) / 16.4 (16-16.5) | 1 / 0.76 (0.73-0.78) | 2065 (2008-2077) |
| download | old-udp | 5 | 68.7 (68.2-71) | 5 (4-21) | 0 | 0 / 0 | - / - | 23.8 (23.2-25.7) / 18.7 (17.8-19.1) | 1 / 0.76 (0.74-0.78) | 2045 (2017-2097) |
| download | old-udp | 10 | 70.3 (66.4-72.1) | 20 (12-29) | 0 | 0 / 0 | - / - | 27.7 (27.7-29.8) / 20.8 (20.7-22) | 1 / 0.74 (0.73-0.74) | 2088 (1992-2150) |
| download | old-udp | 20 | 67.3 (67.3-68.1) | 28 (26-35) | 0 | 0 / 0 | - / - | 35.5 (35.3-37.5) / 26.3 (26.3-27.8) | 1 (1-1) / 0.74 (0.73-0.74) | 2046 (2029-2048) |
| download | shipped | 1 | 784 (757-816) | 526 (296-958) | 3 (2-4) | 0 / 0 | 0 / 355 (187-559) | 1.13 (1.1-1.13) / 1.17 (1.17-1.17) | 0.86 (0.82-0.9) / 0.9 (0.86-0.93) | 28.1 (28-28.3) |
| download | shipped | 2 | 668 (668-720) | 1887 (1559-2685) | 14 (10-14) | 0 / 0 | 0 / 1197 (952-1481) | 1.12 (1.11-1.14) / 1.17 (1.17-1.18) | 0.73 (0.72-0.8) / 0.76 (0.76-0.83) | 32.1 (30.1-32.2) |
| download | shipped | 5 | 428 (424-430) | 4147 (3504-4824) | 75 (75-80) | 0 / 0 | 0 / 2383 (1947-3215) | 1.14 (1.14-1.14) / 1.18 (1.18-1.18) | 0.47 (0.46-0.48) / 0.49 (0.48-0.49) | 42.2 (41.3-42.2) |
| download | shipped | 10 | 340 (257-505) | 10331 (8407-10535) | 226 (202-228) | 0 / 0 | 0 / 6002 (4796-6322) | 1.2 (1.19-1.23) / 1.23 (1.22-1.28) | 0.4 (0.29-0.58) / 0.41 (0.3-0.6) | 63.5 (62.8-63.6) |
| download | shipped | 20 | 459 (215-565) | 13926 (11319-15628) | 476 (461-512) | 0 / 0 | 0 / 8498 (7115-9388) | 1.22 (1.21-1.23) / 1.26 (1.25-1.27) | 0.53 (0.26-0.65) / 0.55 (0.26-0.67) | 103 (102-104) |
| download | proposed | 1 | 701 (700-707) | 0 | 0 | 0 / 0 | 0 / 0 | 1.3 (1.3-1.32) / 1.46 (1.45-1.46) | 0.9 (0.89-0.9) / 1 (1-1) | 28 (27.4-29.2) |
| download | proposed | 2 | 700 (699-702) | 0 | 0 | 0 / 0 | 0 / 0 | 1.33 (1.32-1.34) / 1.46 (1.46-1.47) | 0.91 (0.9-0.92) / 1 | 31.5 (31-32.4) |
| download | proposed | 5 | 697 (696-700) | 0 (0-1) | 0 (0-1) | 0 / 0 | 0 / 0 | 1.36 (1.34-1.36) / 1.47 (1.46-1.47) | 0.92 (0.92-0.92) / 1 (0.97-1) | 45.1 (44.1-45.4) |
| download | proposed | 10 | 695 (695-695) | 0 | 0 | 0 / 0 | 0 / 0 | 1.35 (1.35-1.36) / 1.47 (1.47-1.47) | 0.92 (0.92-0.92) / 1 | 63.5 (62.4-64.5) |
| download | proposed | 20 | 692 (690-695) | 1 (0-6) | 1 (0-6) | 0 / 0 | 0 / 0 | 1.36 (1.36-1.37) / 1.48 (1.48-1.49) | 0.92 (0.92-0.92) / 0.97 (0.97-1) | 104 (104-104) |

**Table V4: the old path's queues** (measured, the most at any time in a
run, median (range)): messages that arrived from the peer and had not
reached the stack yet (tasks waiting for the actor), and send tasks not
finished.

| direction | row | conns | waiting to reach the stack, most, req / VM | send tasks not finished, most, req / VM |
|---|---|---|---|---|
| upload | old | 1 | 7 (6-7) / 111 (106-112) | 1 / 2 |
| upload | old | 2 | 11 (10-234) / 194 (168-384) | 1 / 4 (4-211) |
| upload | old | 5 | 153 (141-259) / 384 | 1 / 204 (201-237) |
| upload | old | 10 | 176 (171-212) / 384 | 1 / 224 (196-272) |
| upload | old | 20 | 163 (126-200) / 343 (332-384) | 1 / 189 (167-258) |
| upload | old-udp | 1 | 6 (6-7) / 110 (109-111) | 1 / 2 |
| upload | old-udp | 2 | 11 (6-12) / 224 | 1 / 4 |
| upload | old-udp | 5 | 11 (10-25) / 359 (353-384) | 1 / 10 |
| upload | old-udp | 10 | 10 (10-12) / 384 | 1 / 11 (9-12) |
| upload | old-udp | 20 | 22 (12-22) / 384 | 1 / 13 (12-21) |
| download | old | 1 | 487 (401-898) / 306 (238-343) | 1 / 372 (372-1284) |
| download | old | 2 | 430 (307-436) / 317 (256-384) | 1 / 398 (260-864) |
| download | old | 5 | 414 (382-910) / 273 (232-384) | 1 / 409 (333-1790) |
| download | old | 10 | 1156 (676-4884) / 338 (256-384) | 1 / 2548 (704-11588) |
| download | old | 20 | 952 (411-2623) / 384 (221-384) | 1 / 1571 (540-6193) |
| download | old-udp | 1 | 448 (448-492) / 256 (256-368) | 1 / 312 (270-384) |
| download | old-udp | 2 | 486 (461-609) / 357 (256-384) | 1 / 280 (259-332) |
| download | old-udp | 5 | 528 (412-614) / 384 (256-384) | 1 / 416 (290-466) |
| download | old-udp | 10 | 780 (659-848) / 384 (355-384) | 1 / 639 (616-658) |
| download | old-udp | 20 | 770 (720-915) / 384 | 1 / 516 (448-600) |

**What the VM's MTU changed** (measured: these figures against the same
sweep with the VM at 1386, as row old-frag keeps it; on loopback neither
fragments). The old stack's segments are 1180 bytes instead of 1346,
14 % more packets per byte. One upload connection carries 148 MiB/s
instead of 161, and costs the requestor 6.4 CPU seconds per GiB instead
of 5.7. From 5 connections up uploads collapse as before, by the same
overflow and resends (48 to 57 MiB/s, 53 to 59 before). Downloads were
bimodal in both sweeps, a run near one connection's figure or near
10 MiB/s, and their medians moved within that spread (42, 30, 28, 10
and 11 MiB/s before, 51, 11, 9.0, 13 and 9.0 now). Old-udp's upload
with 20 connections fell from 167 to 128 MiB/s, both ends' threads at
0.94 of a core. Shipped's uploads moved by 1 to 3 %; its downloads vary
as much as before (213 to 562 MiB/s with 20 connections, 243 to 493
before), and its VM's stream-drop queue, 1024 packets that now hold 14 %
fewer bytes, dropped more (355 to 8 498 per run, medians, against 457 to
5 808; inferred cause). Proposed, whose framing did not change, is
within 1 % of before. One finding changed: with 5 connections, row
old-log's upload was within the spread of old's before and is above it
now (11.5); the others stand.

### 11.5 Where the old stack degrades, and why

**Uploads, from 5 connections up** (measured, V1 and V3). With 1 and
2 connections the old stack carries 148 and 147 MiB/s. From 5 connections up
the total falls to about a third of that: 48, 48 and 57 MiB/s with 5, 10 and
20 connections (0.32 to 0.39 of one connection's). The loss is shared evenly
(Jain's index 1), but in one run of three with each of 5, 10 and
20 connections a connection got nothing for 10 s. In every run with 5 or
more connections the VM's socket dropped (418 to 11 996 datagrams per run),
the senders resent 0.8 to 1.8 million segments per run, about as many as
they delivered (at 48 to 57 MiB/s, some 1.3 to 1.5 million segments of
1180 bytes in 30 s), and the CPU per GiB rose threefold at both ends (from
6.3 to 6.9 seconds to 18 to 22, medians). With 2 connections one run of
three dropped too (29 366 datagrams, 58 MiB/s).

Why, step by step:

1. Each connection of the old stack sends what its send buffer holds as soon
   as it holds it: up to 128 KiB, about 111 full segments of 1180 bytes,
   with no congestion control to spread them (source, section 3), each
   segment in a UDP datagram of its own, 1453 bytes. N connections put up to
   N times that on the way at once, and nothing between the stack and the
   socket paces them (source, 11.1). With one connection the most messages
   waiting for the VM's stack at any time was 111 (106 to 112; V4): one
   window arrives at once (measured).
2. On loopback the only queue that can overflow is the VM's UDP socket:
   212 992 bytes, which the kernel charges per datagram with its buffer,
   about 2.3 KiB for a datagram of 1453 bytes as for one of 1619, so
   about 90 datagrams, less than one connection's window of 111
   (inferred). Whether it overflows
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
   dropped, nothing is resent, and the total stays at 128 to 153 MiB/s
   for every N, evenly shared (measured; with 20 connections both ends'
   busiest thread is at 0.94 and the CPU per GiB rises from 6.3 to
   8.0 s: the cost of the connections, without a loss). So the cause is
   the socket's
   overflow and what go-back-N does after it, not the number of
   connections as such; the number matters because it multiplies the
   unpaced windows.

**Downloads** (measured, V2 and V3). In every old and old-udp row the
VM's sender wrote 62 to 78 MiB/s (medians), but the requestor's
application got much less of it within the 30 s: 51 MiB/s with one
connection (29 to 57 in the three runs), 11, 9.0, 13 and 9.0 with 2, 5,
10 and 20 (0.18 to 0.25 of one connection's). A run either gets near one
connection's figure or near 10 MiB/s: with 2 and 5 connections one run
of three got 52 and 36. From 5 connections up the connections are served
unevenly (Jain's index 0.65 to 0.8), and some get nothing for 8 to 14 s.
The rest waits in the requestor: its peak memory is 0.6 to 2.3 GiB, and
the data arrives after the sender has stopped. With the socket buffers
raised (old-udp) nothing is dropped, and the application gets 8 to
10 MiB/s for every N: less than the old row with one connection.

Why:

1. Nothing on the requestor's way in slows the sender down: the stack's
   ingress loop takes the data out of each connection's receive buffer
   into an unbounded queue, so the 4 MiB receive window does not close
   while the application lags (source, 11.1), and the VM sends as fast as
   the requestor's socket and stack take packets (measured: written). What
   the application has not taken waits in the requestor's memory
   (measured: peak memory).
2. The limit is the requestor's one thread: its busiest thread is at 0.79
   with one connection (row old; 0.71 to 0.97) and at 0.97 to 1.0 in every
   other old and old-udp download. Each arriving packet costs it work before
   the application gets any data, and the same actor serves the arriving
   packets and the ingress events, with hundreds of packets queued for it at
   any time (measured, V4). What the application gets is what is left of the
   thread (inferred).
3. How much is left depends on how much arrives, which the VM's sender
   decides: smoltcp 0.14 with Cubic backs off at each loss. With the
   kernel's default socket the requestor drops (55 to 9 148 datagrams
   per run), which slows the sender; with one connection that leaves room
   for the application. More connections, each backing off on its own,
   or no drops at all (old-udp) keep the thread full, and the application
   gets about 10 MiB/s (inferred from the drops, the busiest thread and
   the rates written and received, all measured).
4. The gaps of 8 to 14 s are the VM's timeouts after the requestor's
   socket dropped: smoltcp 0.14 waits at least 1 s and doubles the wait
   at each timeout in a row (`smoltcp 0.14.0 src/socket/tcp.rs:155-159`,
   `:257`; source). Without drops (old-udp) the longest gaps are 0.1 to
   4.2 s with 2 to 20 connections, the uneven service alone.

So in downloads the number of connections changes the total on loopback (51
to 9 MiB/s), but through the sender's back-off on a saturated requestor, not
through anything the stack does per connection. On a real line the
requestor's thread has to keep up only with the line: at 100 Mbit/s, at most
9.4 MiB/s of payload, it needs about 0.13 of a core at the 14 CPU seconds
per GiB measured here (inferred), so this overload needs a faster line or a
busier requestor. What it shows for any line is the missing back-pressure:
when the application or the requestor's thread is slower than the sender,
memory grows instead of the window closing.

**The warning per packet** (row old-log, measured: three runs each of 1
and 5 connections, both directions, after the others). With the soft
maximum's warning logged, as yagna's default level does, the sending
node writes one line per full packet: 3.4 million lines in a 30 s upload
with one connection, 113 000 per second, and 50 000 to 66 000 per second
at the VM in downloads. In the one-connection upload this cost the
requestor 7.9 CPU seconds per GiB instead of 6.3, its thread rose from
0.85 to 0.94 of a core, and the rate fell from 148 to 129 MiB/s (129 to
130 in the three runs), 13 % less. With 5 connections the row with the
warnings carried more: 68 MiB/s (57 to 71) against 48 (43 to 49), with
fewer drops at the VM's socket (64 to 999 against 1 761 to 11 996) and
fewer resent segments (0.9 to 1.4 million against 1.6 to 1.8): the
warnings slow the sending thread, and its slower bursts overflow the
socket less (inferred). In downloads the difference is within the
spread of the runs (45 against 51 MiB/s with 1 connection, 28 against
9.0 with 5, where both rows vary from run to run by a factor of two to
six). The warnings went to a file here; to a terminal or a system
journal they may cost more (inferred).

### 11.6 golem-p2p's rows

**Shipped** (measured). Uploads hold: 843 MiB/s with one connection, 804
with 20 (0.95), no drops, no retransmissions. Downloads degrade with the
number of connections: 784, 668, 427, 339 and 456 MiB/s with 1, 2, 5, 10 and
20 connections (0.43 and 0.58 of one connection's at 10 and 20, with ranges
of 255 to 504 and 213 to 562), shared about evenly (Jain's index 0.93 to 1)
but with a connection stopping for about 1 s in every run, with one
connection too. The VM's stream-drop queue (1024 packets) dropped
355 packets per run with one connection and 8 498 with 20, and the VM's
timeouts rose from 3 to 476 per run. Why (inferred): the VM's Cubic windows,
up to 4 MiB per connection, overrun the queue of 1024 packets, which drops
what does not fit; the VM's smoltcp recovers by timeouts of at least 1 s;
and with one thread serving all connections their timers run together, so
they pause together (the longest gap of a run is 1.002 to 1.2 s, the minimum
timeout; measured). This is the VPN as yagna's `golem-p2p` branch ships it,
and it degrades with the number of connections as plainly as the old stack
does, in the other direction.

**Proposed** (measured): 691 to 675 MiB/s up and 701 to 690 down from 1
to 20 connections (0.98 of one connection's both ways), evenly shared,
no drops, and no retransmission in 27 of its 30 runs (6 segments in one,
1 in two).

On loopback both golem-p2p rows are limited by one thread of a node, not
by the network (busiest thread 0.9 to 1.0 at the sending or the
receiving end), so their totals are the cost of their stacks and
carriers on one core, not what a line would carry; that the proposed row
carries less than the shipped one in uploads (691 against 843 MiB/s) is
that cost. Without losses the old stack costs four to six times as much
CPU per GiB (6.3 to 6.9 s with one connection, against 1.1 to 1.5 s).

### 11.7 Do five windows of 128 KiB overflow the 208 KiB socket?

Yes, on this machine (measured, V3): with 5 connections the VM's socket
dropped in every run (1 761 to 11 996 datagrams in 30 s), with 2 in one
run of three, with 1 in none, and with the buffers at 8 MiB in no run at
any number of connections. Five connections' windows are 640 KiB of TCP
payload, about 555 datagrams, against a socket that holds about 90
(inferred, 11.5). Two did not overflow it in two runs of three because
the VM's thread emptied it about as fast as the requestor's thread could
fill it. Where the receiving thread is slower, or busy with something
else, fewer connections are enough (inferred).

### 11.8 On a real line

What loopback cannot show (11.3) is the line's own queue. Before the
first full run of section 10 this section predicted, from the source:
at 20 Mbit/s and 36 ms the line and a queue of one bandwidth-delay
product hold about 176 KiB; one connection's window of 128 KiB fits,
five do not, and with no congestion control each drop costs a whole
window. That run measured it with the VM stand-in at the requestor's
MTU, with frames a real VM does not send (section 10, the harness's
findings): what it measured is the fragmenting case, row `old-frag`.
This section then predicted the old stack with real frames; the second
run measured it (sections 10.1, 10.2 and 10.4), the third with Linux as
the VM (10.5), and the predictions stand beside the measurements at the
end of this section.

**The frames.** With the VM at an IP MTU of 1386 its MSS was 1346, the
requestor's segments followed it, and every full frame, both ways, was
1619 bytes of UDP payload, which the sending kernel split into two IP
fragments of 1514 and 181 bytes on the wire (measured: at 100 × 36 with
5 connections the requestor's kernel made 436 320 fragments of
218 160 datagrams, and the VM's put together 218 160, in every run). A real
VM's MSS is 1180: a full frame is then 1234 bytes, 1453 bytes of UDP
payload, an IP packet of 1481 bytes, one packet on a path with an MTU of
1500 (source, and measured on loopback; 11.1). Real yagna's frames are split
only where a path's MTU is below 1481 bytes: inside some tunnels (GRE 1476,
IPv4 in IPv6 as DS-Lite uses it 1460, WireGuard 1420, IPsec less) and on
some mobile and DSL lines; PPPoE's 1492 is enough (inferred from the frame
sizes).

**Where the prediction held** (the fragmenting case). One connection at
20 × 36 carried the line at its frames' share (1.88 MiB/s) without a drop at
the bottleneck. Five did not fit: 52 706 to 63 367 drops per run, 288 to 336
rounds of go-back-N, more than half of the segments sent were resends, and
the total fell to 0.99 MiB/s, 0.46 with 20 connections.

**Where it did not.** Two things the prediction missed:

1. *The room is counted on the wire.* A window of 128 KiB is about
   161 KiB on the wire in the fragmenting case (1695 bytes for every
   1346 bytes of payload) and 162 KiB with real frames (1495 for 1180),
   and the line holds its bandwidth-delay product plus the queue, here
   as much again. Where N windows fit, the bottleneck dropped nothing;
   where they did not, it dropped thousands per run, in both runs:

   | line | path and queue | windows that fit | real frames (second run) | fragmenting case (first run) |
   |---|---|---|---|---|
   | 20 × 36 | 176 KiB | 1 | 1: no drop; 5, 20: 41 360 and 76 371 drops, slowdown and stalls | 1: no drop; 5, 20: drops, stalls |
   | 100 × 36 | 879 KiB | 5 | 1, 2, 5: no drop; 10, 20: 88 586 and 109 941 drops, slowdown and stalls | 1, 2, 5: no drop; 10, 20: blackout |
   | 500 × 36 | 4 394 KiB | 27 | 1, 5, 20: no drop (5: the VM's socket dropped) | 1, 5, 20: no drop |
   | 100 × 90 | 2 197 KiB | 13 | 1, 5: no drop; 20: 96 889 drops, slowdown and stalls (5.68 MiB/s) | 1, 5: no drop; 20: blackout (0.51 MiB/s) |
   | 100 × 150 | 3 662 KiB | 22 | 1, 5, 20: no drop (20: 9.23 MiB/s) | 1, 5, 20: no drop (20: 9.31 MiB/s) |

   (The first run's last two lines had the old gate, section 10; the
   second run's check was valid on every line.) The threshold depends on
   the queue as much as on the
   line: a line whose bottleneck keeps a deeper queue takes more
   connections before its first drop, a shallower one fewer, and random
   loss needs no overflow at all (one connection stalls at 0.1 %, 10.4;
   inferred for other lines).
2. *In the fragmenting case, what follows the first drops is not
   go-back-N alone but a blackout of the receiving kernel.* Step by
   step:
   1. Every full frame is two IP fragments (above).
   2. The bottleneck drops packets, not frames. When it drops one
      fragment of a pair, the other one arrives and waits in the
      receiving kernel for its partner, which never comes, for 30 s
      (`ipfrag_time`; source: Linux).
   3. The kernel keeps at most 4 MiB of fragments per namespace
      (`ipfrag_high_thresh`). Above that it refuses every new fragment,
      which is every full frame of every connection, until held ones
      expire (source: Linux, `net/ipv4/inet_fragment.c`). With its
      buffer a full fragment takes about 2.3 KiB of that memory, so
      some 1 800 left-over halves fill it (inferred).
   4. At 100 × 36 with 10 connections, per run (measured): 15 709 to
      17 682 drops at the bottleneck, 11 929 to 12 865 fragments refused
      by the VM's kernel, 2 766 to 2 826 reassemblies timed out within
      the run (those of the first seconds; the later ones time out after
      it), no drop at the VM's UDP socket. Every connection got data in
      the first two seconds and then nothing until about second 30,
      when data arrives again: `ipfrag_time` after the first drops. With
      1 to 5 connections nothing was refused and nothing timed out. With
      20 connections 25 183 to 27 535 fragments were refused. The second
      run's `old-frag` rows repeat it with more drops (27 252 to 28 703
      with 10 connections), 7 867 to 9 967 refused and 2 645 to 2 710
      timed out (10.1).
   5. Meanwhile each sender resends its window from the first
      unacknowledged byte and doubles its timeout up to 10 s (11.5); the
      resends are refused too, and the VM's TCP never sees them.

   So the blackout is the receiving kernel shutting out all fragmented
   traffic for about 30 s, every connection at once (inferred from the
   counters). At 20 × 36 the slower line fills the memory more slowly:
   with 5 connections 23 to 861 refusals per run and stalls of 7 to
   13 s, with 20 connections 4 356 to 5 043 and silence to the end of
   the run in three runs of four.

**What of this is the test's own.** The sender is yagna's VPN stack
itself (`ya-relay-stack` 0.5.0, smoltcp 0.8.1) with the frames yagna's
net service sends (source, 11.1), not a model of it. The receiver is the
VM stand-in (smoltcp 0.14, 11.2). A Linux VM would answer with SACK
blocks, but smoltcp 0.8.1 resends from the first unacknowledged byte
whatever the ACKs say (source, `docs/smoltcp-versions.md`, section 2),
and the refused fragments never reach the VM at all (measured: refused
in the kernel). The fragments are the test's own: they come from the
stand-in's MTU, and a real VM's frames are not split on a path with an
MTU of 1500 (above). In the harness they come from a larger frame on a
path of 1500 (1619 bytes of UDP payload: 1480 + 147 bytes of IP
payload, 1514 + 181 on the wire); on a real path from a frame of normal
size on a smaller MTU (1453 bytes of UDP payload: at an MTU of 1400,
1376 + 85 bytes of IP payload, 1410 + 119 on the wire; at 1460,
1440 + 21). What makes the blackout is the same in both (inferred): two
packets per datagram, the loss of either losing the datagram, the half
left over held for 30 s, and 4 MiB of memory, which counts each held
fragment with its buffer; the first fragment, the one held when the
bottleneck drops the second, is a full packet in both. What differs:
the harness's pair costs 1695 bytes on the wire for 1346 of payload
(79.4 %), the real pair at an MTU of 1400 1529 for 1180 (77.2 %); and on
a real path the sending kernel splits a datagram only once it knows the
path's MTU. Linux sends UDP with "don't fragment" set until then
(`IP_PMTUDISC_WANT`, its default), so the datagrams sent before the
tunnel's ICMP "fragmentation needed" arrives are lost, and where that
ICMP is filtered every full datagram is, a black hole worse than
fragments (inferred from Linux's defaults). In yagna the reassembling
kernel is the one whose UDP socket receives the session, the provider's
host for uploads and the requestor's for downloads, with the same
defaults unless someone raised them (inferred). tbf counts its queue in
bytes; a queue counted in packets drops fragments as well, and what
starts the blackout is the drop of one fragment of a pair (inferred).
The runs last 30 s, about one blackout: whether the connections then
recover or the next drops start another one is not measured.

**A smaller path MTU on the shaped network** (proposal, not built). The
honest form of the fragmenting case is a real frame on a smaller MTU:
the router's two links towards the nodes at, say, 1400 bytes, in a
network of its own (e.g. `100mbit/36ms/0%/1400`). The router then
answers a larger datagram with ICMP, the sender learns the path's MTU
and splits its datagrams itself, as behind a tunnel, and row `old` runs
there with real frames. golem-p2p's rows stay valid on it: QUIC starts
at 1200 bytes and its path MTU discovery stops below 1400, and the
datagram carrier sizes its packets for 1200 (inferred). What it takes:
an MTU in `netns.sh up` and in a cell's network, a shaping check whose
UDP datagrams fit (1400 bytes of payload now), and the count of packets
above a frame as it is; about half a day and a CI run. This change
leaves it out so that the rows with real frames run first.

**Prediction for real frames, and the second run.** Before the second
run this section predicted, from the first (inferred): a window is 111
segments of 1180 bytes, 162 KiB on the wire, about as much as in the
fragmenting case, so the same number of windows fit (the table above).
Where they fit, the old row should repeat `old-frag`'s figures within the
frames' share (78.9 % of the line instead of 79.4 %). Where they do not,
the bottleneck drops, each drop makes the sender resend its window
(go-back-N), and a connection that gets no answer doubles its timeout up
to 10 s (11.5). What goes is the blackout: no fragment is made, so none
is refused, and a window resent after a timeout arrives and is answered.
Downloads: the VM's sender, Cubic without SACK, backs off at each loss
and recovers by timeouts of 1 s and more, in every row alike, and real
frames take away the fragments refused at the requestor. The prediction
against what the second run measured (MiB/s over 30 s, medians with the
range where it matters):

| line | N | upload predicted | upload measured | download predicted | download measured (old) |
|---|---|---|---|---|---|
| 20 × 36 | 1 | 1.87 to 1.88, no drop | 1.87, no drop | 0.1 to 1.9 | 0.0102, stalled after 1 s |
| 20 × 36 | 5 | 0.8 to 1.6, gaps up to about 10 s, not all connections at once | 1.12 (0.74-1.45), gaps of 10 to 20 s | 1.3 to 1.9 | 0.93, gaps of 8 to 13 s |
| 20 × 36 | 20 | 0.3 to 1.2, gaps of 10 s and more | 1.25, gaps of 10 to 12 s | 1.5 to 1.9 | 1.38, gaps of 9.6 to 16 s |
| 100 × 36 | 1 | 3.4 | 3.38 | 3 to 4 | 0.0524, stalled after 1 s |
| 100 × 36 | 2 | 6.9 | 6.84 | 4 to 6 | 0.0546, stalled |
| 100 × 36 | 5 | 9.3 to 9.4 | 9.36 | 7 to 9.4, no gap near 30 s | 1.01 (0.05-3.7), gaps of 29 s |
| 100 × 36 | 10 | 2 to 7, gaps up to about 10 s, data in both halves | 5.70 (5.23-6.3), gaps of 15 to 20 s, data in both halves | 7 to 9.4 | 0.95 (0.06-3.5), gaps of 30 s |
| 100 × 36 | 20 | 1.5 to 6, gaps of 10 s and more | 5.72, gaps of 10 to 13 s | 7 to 9.4 | 6.23, gaps of 13 to 24 s |
| 500 × 36 | 1 | 3.4 | 3.40 | 1 to 45 | 11.8 (10.6-16.9) |
| 500 × 36 | 5 | 16.5 to 17 | 15.1 (14.8-16.8), the VM's socket dropped | 30 to 42, CPU-bound | 14.8 (11.7-18.9) |
| 500 × 36 | 20 | 25 to 35, CPU-bound | 27.2 (22.2-30.7), CPU-bound | 30 to 40, CPU-bound | 19.5 |

* **Uploads: the prediction held.** Where the windows fit the old row
  repeated `old-frag` within the frames' share; where they did not, the
  bottleneck dropped, the senders resent and timed out at up to 10 s, and
  the connections got data in both halves of the run: slowdown and stalls,
  not a blackout, with 10 and 20 connections at 100 × 36 in the upper
  part of the predicted ranges (5.70 and 5.72). Two things it did not
  foresee: gaps of 20 s, two timeouts of 10 s in a row (100 × 36 with 10
  connections, 20 × 36 with 5); and at 500 × 36 with 5 connections the VM's UDP
  socket dropped (1 814 datagrams per run, 48 to 3 292), not the line:
  five unpaced windows arrive faster than the VM's thread empties its
  socket, as on loopback (11.7).
* **Downloads: the prediction failed.** It took the requestor's TCP to
  answer what arrives; smoltcp 0.8.1 does not always, and with one or two
  connections at 36 ms the old row stalled after its first second in
  every run (section 10.2: three defects of its receiving code, shown by
  a simulation). The gap of 29 s with 5 connections at 100 × 36, which
  the first run's refused fragments explained, came back without any
  fragment: it is the receiver's. These rows are not the old stack's
  download rate with a real VM (10.2).

**And with Linux as the VM, the third run** (measured, section 10.5;
MiB/s over 30 s, medians; * a thread above 0.9 of a core in every run,
(*) in one of three):

| line | N | upload predicted | upload, Linux | download predicted | download, Linux (old) |
|---|---|---|---|---|---|
| 20 × 36 | 1 | 1.87 to 1.88, no drop | 1.84 (1.39-1.84), no drop in 3 of 4 runs | 0.1 to 1.9 | 0.563, gaps of 2.2 s |
| 20 × 36 | 5 | 0.8 to 1.6, gaps up to about 10 s, not all connections at once | 1.41, gaps of 10 s | 1.3 to 1.9 | 0.982, gaps of 9.2 s |
| 20 × 36 | 20 | 0.3 to 1.2, gaps of 10 s and more | 1.32, gaps of 10 s | 1.5 to 1.9 | 1.54, gaps of 9.2 s |
| 100 × 36 | 1 | 3.4 | 3.42 | 3 to 4 | 2.04, gaps of 4.6 s |
| 100 × 36 | 2 | 6.9 | 6.84 | 4 to 6 | 1.89, gaps of 11 s |
| 100 × 36 | 5 | 9.3 to 9.4 | 9.24 | 7 to 9.4, no gap near 30 s | 3.05, gaps of 11 s |
| 100 × 36 | 10 | 2 to 7, gaps up to about 10 s, data in both halves | 5.55, gaps of 10 to 20 s, data in both halves | 7 to 9.4 | 5.38, gaps of 9.2 s |
| 100 × 36 | 20 | 1.5 to 6, gaps of 10 s and more | 5.19, gaps of 15 to 20 s | 7 to 9.4 | 6.05, gaps of 9.2 s |
| 500 × 36 | 1 | 3.4 | 3.40 | 1 to 45 | 33.2 |
| 500 × 36 | 5 | 16.5 to 17 | 17.0 (14.1-17.1), the VM's socket dropped in one run of three | 30 to 42, CPU-bound | 37.8(*) |
| 500 × 36 | 20 | 25 to 35, CPU-bound | 23.7* | 30 to 40, CPU-bound | 38.8* |

* **Uploads: the prediction held with Linux as the receiver too**, within
  its ranges or just outside them (1.84 against 1.87 with one connection
  at 20 × 36, 9.24 against 9.3 with 5 at 100 × 36, 1.32 against at most
  1.2 with 20 at 20 × 36; 23.7 with 20 at 500 × 36 does not count), with
  the second run's two exceptions again, gaps of 20 s and, at 500 × 36
  with 5 connections, the VM's UDP socket dropping (in one run of three:
  2 278 datagrams, 14.1 MiB/s), and one new: a run with one connection at
  20 × 36 that lost at the bottleneck (one of four, 1.39 MiB/s; what set
  it off is not in the records, 10.5).
* **Downloads: below the prediction at 100 × 36 and at 20 × 36 with 5
  connections, within it at 500 × 36.** The prediction took the VM's
  sender to back off at each loss and recover by timeouts; Linux did
  exactly that, because the old receiver gave it no SACK block (10.5).
  What it missed: each timeout repairs one hole and the timeouts double
  (to 9.2 s within a run), so that connections wait 9 to 11 s at a time,
  and defect 1 still refuses resends (inferred: one connection at 90 and
  150 ms, silent after its first seconds in every run). At 500 × 36 the
  receive window of 4 MiB holds Linux about at the line and its queue, few
  packets are lost, and one connection gets 33.2 MiB/s.

**One connection under 0.1 % loss** (upload, 100 × 36). Predicted: 1 to
2.5 MiB/s over 30 s (`old-frag`: 0.64 in the first run), the longest gap
at most about 10 s, still more than half the segments resent and
thousands of drops at the bottleneck, no fragment. Why: in the
fragmenting case each lost datagram made the sender resend its window;
the VM answers every segment it already has with an ACK at once
(smoltcp 0.14.0 as pinned, `src/socket/tcp.rs:1821-1828`; Linux does
too), which to the sender is a duplicate, and three duplicates start
another round of go-back-N (`ya-smoltcp 0.1.0 src/socket/tcp.rs:1769-1815`,
`:2081`; source). So one loss starts a storm that the overlapping rounds
carry on and that overruns the queue. The silence that followed in the
fragmenting case came with refused fragments: the resent windows never
reached the VM. Measured in the second run: 2.05 MiB/s (2.02 to 2.09),
no gap over 0.11 s, 229 464 segments resent per run and 32 333 drops at
the bottleneck against about 300 random losses, no fragment; `old-frag`
beside it 0.63, silent for 21 s. The prediction held, near its top: the
storm is the stack's and costs rate, the silence was the fragments'.

For yagna, on paths with an MTU below 1481 bytes, frames that fit would
take a VM interface smaller by the difference (1139 bytes behind an MTU
of 1400; inferred from the frame sizes); it would not change the window
or go-back-N (11.5), which make the old stack fail where the windows do
not fit or the line loses packets, fragments or not.
