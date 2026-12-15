# TCP over QUIC: goal and proposal

Status: proposal, 2026-12-15, fifth version. New since the second: TCP in
datagrams measured with loss recovery that works (section 3.4), the Linux
kernel's TCP on both carriers (section 3.5), and section 6 rewritten around
both. New in the fifth: 1 to 20 TCP connections on one pair of nodes and how
they share one buffer (section 3.6), and a first measurement between two
real machines, which found a defect in the QUIC library that the simulator
could not show (section 3.7). Nothing here changes yagna or the exe
unit. It says what we want to
achieve with TCP carried over golem-p2p, what the measurements showed, what
we still have to learn, and how the network simulator is used to learn it.

**In short.**

* The shipped VPN is slow for two reasons of our own making, and the path
  is neither. The requestor's send budget of 512 KiB limits the upload
  (14 MiB/s at 36 ms). A queue of 1024 frames that drops when it is full
  limits the download (6.5 MiB/s). In a replica with a real Linux kernel as
  the VM, waiting instead of dropping alone brings the download to
  28 MiB/s, and a larger budget and windows bring the upload to the link's
  rate (section 3.5).
* The case to design for is a clean path, where packets are lost only when
  a sender sends faster than the path carries. There one TCP connection
  reaches the rate of a 1 Gbit/s link through either carrier: a QUIC
  stream, or QUIC datagrams once TCP's loss recovery works (sections 3.2
  and 3.4).
* The two carriers differ in which library has to change. The stream needs
  QUIC windows of many MiB, which the QUIC library as shipped cannot hold;
  without them it gives 11 MiB/s at 90 ms. Datagrams need nothing from the
  QUIC library (93 MiB/s at 90 ms as shipped) but a TCP stack with
  SACK-based loss recovery. smoltcp does not have it, and the smoltcp 0.8.1
  the VPN ships fails on datagrams altogether.
* QUIC's default congestion control (Cubic) stays, and the TCP stack on our
  side runs without its own. Random loss is a stress case; there QUIC's
  congestion control decides the rate on either carrier.
* With a real Linux kernel on one end, as in every requestor-to-VM
  connection, datagrams are as fast as the stream. Kernel to kernel, as
  between two VMs, datagrams are about 20 % behind at 90 and 150 ms in
  12 s runs (section 3.5).
* Up to 20 TCP connections on one pair carry together what one carries,
  the link, on either carrier. What they need is one budget per pair of
  the path's size, shared among them, not a buffer of that size each. The
  shared budget controls what is in flight and how long data waits; it
  does not save memory, because smoltcp keeps every used buffer in full
  (section 3.6).
* Between two real machines TCP in a QUIC stream reached only a third to
  a half of the plain stream's rate on paths of 55 ms and more. The cause
  is in the QUIC library: a connection that receives bulk data does not
  get its own packets out, and TCP's acknowledgements wait. With a small
  patch TCP reaches the plain stream's rate, 228 to 376 MiB/s
  (section 3.7; issues #1 and #2).
* Open before a choice of carrier is final: a receiving node that cannot
  keep up, an order of sending in datagrams that is fair to all
  connections of a pair, and the datagram carrier on a real network.

## 1. Goal

A TCP connection that crosses the golem network (requestor to a VM, or VM to
VM through the VPN) should be limited by the link between the two machines,
not by our own software. In numbers: on a 1 Gbit/s path with a round trip of
100 ms or more, one TCP connection should come close to the link's rate, with
memory use that the operator can predict and choose.

Constraints that shape the solution:

* One golem-p2p connection per pair of nodes. Opening several connections or
  several streams to get more speed is not the way we want to go.
* A requestor holds many connections (to many providers). An exe unit holds
  one, or a few when it is part of a VPN. Memory per connection matters on
  the requestor and hardly at all on the exe unit.
* Not every application needs high throughput. For some, low memory is worth
  more.
* Two kinds of traffic exist between the same nodes: control traffic to
  yagna, which is small and must be reliable and prompt, and data traffic to
  the exe unit, which is where throughput is wanted.

Out of scope here: discovery, relays, NAT traversal and hole punching. They
are a separate subject and are tested on production-like setups. This work
takes an established connection as given and looks at its mechanics.

## 2. What we know so far

Measured on 2026-12-13 between two servers (33 to 36 ms round trip, about
1 Gbit/s between the data centres) and on one machine.

| What | Result |
|---|---|
| VPN as shipped (frames of smoltcp 0.8.1 through the service bus and one golem-p2p stream) | 14 MiB/s up, 6 to 8 MiB/s down |
| smoltcp 0.14.0 alone, to itself in one process | 25 Gbit/s |
| smoltcp 0.14.0 against the Linux kernel over a tap device | 4 Gbit/s sending, 10 to 11 Gbit/s receiving |
| One golem-p2p stream, no TCP, between the servers | 29.6 to 32.4 MiB/s |
| Eight golem-p2p streams, no TCP, between the servers | 92 to 108 MiB/s (the link) |
| smoltcp 0.14.0 over one golem-p2p stream, 64 KiB TCP buffers | 1.7 MiB/s |
| the same, 512 KiB buffers | 13.5 MiB/s |
| the same, 4 MiB buffers | 28 to 32 MiB/s (equal to the stream alone) |
| One golem-p2p stream on one machine over loopback | 9.3 Gbit/s |
| smoltcp 0.14.0 over that stream | 7.7 Gbit/s |

The tool and the method are in `smoltcp-experiments/`.

What these numbers say:

1. The TCP stack is not the limit. It runs 30 to 200 times faster than the
   VPN delivers.
2. Windows are the limit. A sender can have at most one window of data in
   flight per round trip, so throughput is at most window divided by round
   trip time. Every measured value above matches that rule:
   * a 64 KiB TCP buffer over 36 ms gives 1.7 MiB/s;
   * a 512 KiB buffer gives 13.5 MiB/s. The requestor's send buffer in the
     shipped VPN is 512 KiB and its upload measured 14 MiB/s, which fits,
     though the cause has not been confirmed in yagna itself;
   * with 4 MiB the TCP window no longer limits, and the QUIC stream window
     does: golem-p2p uses the QUIC library's default of 1.25 MB per stream,
     which is 33 MiB/s at 36 ms.
3. The same rule gets worse with distance. The default stream window gives
   13 MiB/s at 90 ms and 8 MiB/s at 150 ms, whatever the link can carry.
   Filling 1 Gbit/s needs a window of about 4.5 MB at 36 ms, 11 MB at 90 ms
   and 19 MB at 150 ms, in the QUIC stream and in both TCP buffers.
4. Packet size does not change throughput on such a path, but it changes CPU
   use: with 4 MiB buffers the sender spent 6.0 CPU seconds per GiB with
   1220-byte packets and 4.7 with 65535-byte packets.
5. With nothing dropped between the two TCP stacks, TCP's own congestion
   control has nothing to react to: Reno, Cubic and none gave the same
   result. Several TCP connections over one stream share that stream's rate.

## 3. Results on the simulator

### 3.1 golem-p2p streams without TCP

Measured on 2026-12-14 with golem-p2p nodes on the simulator in one process
(section 5). The full tables, commands and limits are in
`docs/simulated-network.md`. Rates are steady-state, in MiB/s; 114 MiB/s is a
full 1 Gbit/s link.

**The simulator reproduces the real path.** At 36 ms round trip one stream
carried 32.5 MiB/s (real: 29.6 to 32.4) and eight streams through a 1 Gbit/s
link 114.3 MiB/s (real: 92 to 108, on a link that also carried other
traffic). With no delay one connection carried about 10.5 Gbit/s, more than
over loopback UDP, so the tool is not the limit below that.

**One stream, by window size** (the same value for the stream, connection
and send windows on both ends):

| Round trip | Link | Default (1.25 MB) | 16 MiB | 64 MiB |
|---|---|---|---|---|
| 36 ms | unlimited | 32.4 | 396.5 | 1049 |
| 36 ms | 1 Gbit/s | 29.2 | 114.3 | 114.3 |
| 90 ms | unlimited | 13.1 | 159.2 | 622.1 |
| 90 ms | 1 Gbit/s | 11.8 | 114.3 | 113.9 |
| 150 ms | unlimited | 7.7 | 97.1 | 372.9 |
| 150 ms | 1 Gbit/s | 7.2 | 93.4 | 100.3 |

So one stream of one connection fills a 1 Gbit/s link at 36 and 90 ms once
its windows are large enough, and nearly at 150 ms. Without a link limit the
window still decides, at 87 to 90 % of the window per round trip. Full speed
is reached after 0.8 s at 36 ms and after 2 to 3 s at 90 and 150 ms.

**A blocker in the QUIC library.** The large-window columns were measured
with a patched QUIC library. With the version golem-p2p ships (noq-proto
1.4.0), a stream window above about 2.8 MB closes the connection with "too
many gaps in stream buffer" as soon as the reader falls behind or packets
are lost. The current release (1.6.0) fixes the first cause but not the
second. Until this is fixed upstream, or we carry a patch, the largest safe
stream window is about 2 MiB, which gives 22 MiB/s at 90 ms. This decides
whether "one connection, one stream, full speed" is possible at all.

**Loss.** With the default congestion control (Cubic), loss decides and the
windows do not: at 36 ms, 0.1 % loss gives 1.8 MiB/s and 1 % gives
0.5 MiB/s, as the standard estimate predicts. With BBR and large windows the
same path carries 95 to 101 MiB/s at 36 ms and 63 to 79 MiB/s at 90 ms.

**Sharing.** Four clients and four servers through one 1 Gbit/s link with
90 ms round trip: 46.6 MiB/s in total with default windows, 114.3 MiB/s with
large ones, shared equally (28 to 29.5 MiB/s per flow) whether the flows are
one to one, one client to four servers or four clients to one server.

**Windows on one side only** (90 ms). The receiving side's windows limit
first. Large windows on one end only give 106 MiB/s, because the other end's
default send window of 10 MB then limits. Both ends large: 622 MiB/s, or the
link.

**Memory.** A receive window is a ceiling, used only while the application
does not read. The send window is used whenever a bulk transfer writes
faster than the path carries. An idle connection costs about 200 KiB for
both ends together, the same with 64 MiB windows as with the defaults; one
node with 500 idle connections used 341 MiB.

**Control messages next to a bulk transfer** (90 ms, 1 Gbit/s, same
connection). With all windows at 64 MiB, a small request and response took
155 to 351 ms at the median and about 960 ms at the 99th percentile, against
90 ms on an idle path: the control message waits for room in the send
window behind the bulk data. With the send window at twice the stream
window the median is 91 to 92 ms. A second connection gives 90.4 ms. The
QUIC library has no per-stream window, and a setting per connection can only
be chosen by the dialing side.

### 3.2 TCP (smoltcp 0.14.0) on top

Measured on 2026-12-14 in 693 runs. The full tables, commands and limits are
in `docs/tcp-over-quic-results.md`. Every node has a golem-p2p endpoint and a
smoltcp interface. IP packets travel over the connection of each pair in one
of three ways:

* *stream*: in a QUIC stream that makes TCP wait when it is full;
* *dropping queue*: in a QUIC stream behind a queue that drops packets when
  it is full, which is what the shipped VPN does;
* *datagrams*: as unreliable QUIC datagrams, so that only TCP repairs loss.

Large windows below are measured with the patched QUIC library (section
3.1).

**Without loss, TCP in a stream is as fast as the stream alone.** It reaches
96.5 to 97.5 % of the plain stream in every case, and the difference is the
TCP and IP headers. One TCP connection behind a 1 Gbit/s link, 32 MiB QUIC
windows and TCP buffers:

| Round trip | Plain stream | TCP in a stream | TCP in datagrams, steady | TCP in datagrams, average over 12 s |
|---|---|---|---|---|
| 36 ms | 114 | 111 | 109 | 77 |
| 90 ms | 114 | 111 | 108 | 67 |
| 150 ms | 114 | 88 | 108 | 66 |

At 150 ms QUIC's Cubic overshoots at the start and had not recovered after
12 s; one of the three plain-stream runs did the same (89 MiB/s). With
default windows TCP in a stream gives 28.3, 11.4 and 6.8 MiB/s at 36, 90 and
150 ms, which is the QUIC stream window again. Datagrams start slowly: the
packets QUIC loses while it finds the link's rate are TCP segments, and
smoltcp as it is repairs such a burst only by timeouts of a second or more.
Section 3.4 measures datagrams again with that repaired.

**Random loss: a stress case.** A path normally loses packets because a
sender sends faster than the path carries, and congestion control answers
that by slowing down. Loss at a fixed random rate, whatever the sender does,
is the exception (radio links, faulty equipment). These tables show what
happens when it is there; they are not the case to design for. With QUIC's
default Cubic every carrier is then slow. With BBR in QUIC the stream stays
fast. 1 Gbit/s link, 16 MiB windows, BBR in QUIC, no congestion control in
smoltcp, smoltcp as it is:

| Round trip | Loss | Stream | Dropping queue (1024 packets) | Datagrams |
|---|---|---|---|---|
| 36 ms | 0.1 % | 98.7 | 0.24 | 0.35 |
| 36 ms | 1 % | 89.9 | 0.40 | 0.04 |
| 90 ms | 0.1 % | 64.2 | 0.34 | 3.17 |
| 90 ms | 1 % | 56.5 | 0.38 | 0.10 |

* QUIC's repair of lost packets did not cause a single TCP retransmission
  or timeout in any of the 25 stream cases. TCP sees a delay of about one
  round trip and carries on.
* With Cubic in QUIC every carrier is slow under loss (the stream: 7.3, 1.6
  and 0.4 MiB/s at 36 ms with 0.01, 0.1 and 1 % loss). The QUIC congestion
  control decides; nothing on the TCP side wins it back.
* Congestion control in smoltcp on top of a stream only costs. The stream
  hides every loss, so Reno never has a reason to slow down, but it opens
  slowly: 3.2 MiB/s against 56.5 at 90 ms with 1 % loss.
* TCP in datagrams fails here because of smoltcp's loss recovery, not
  because of datagrams as such: it keeps four out-of-order ranges, resends
  one segment per fast retransmit and otherwise waits a second and resends
  the whole window. Section 3.4 repeats these cases with SACK-based
  recovery added.

**A dropping queue works only while it never drops.** At 90 ms without any
loss on the link, with 16 MiB TCP buffers: 111 MiB/s through the stream that
makes TCP wait, 0.6 MiB/s behind a queue of 1024 packets and 10 MiB/s behind
8192 packets. The queue sits in front of QUIC's send buffer, so its drops
say nothing about the path; they come in one burst when TCP's window is
larger than the queue, and smoltcp recovers from them by timeouts. A small
TCP window never fills the queue: that is the shipped VPN's upload, with
its 512 KiB send budget (section 3.3). Raising the TCP buffers without
replacing the dropping queue by waiting would bring the collapse.

**Several TCP connections on one pair** (90 ms) share fairly, with a
fairness index of 1.000 for 4 and 16 connections, and together they carry
what one connection carries: the link.

**Requests next to a bulk transfer** (90 ms, 1 Gbit/s, a second TCP
connection on the same pair that sends a small request five times a second;
QUIC send window twice the stream window). Answer times, median and 99th
percentile, against 91 ms on an idle path:

| Windows | Both TCP connections in one stream | A stream per TCP connection |
|---|---|---|
| default | 102 / 115 ms | 90 / 91 ms |
| 16 MiB | 133 / 178 ms | 102 / 111 ms |

In one stream the request waits behind the bulk data already handed to
QUIC. With a stream of its own it waits only for the link's queue. The bulk
rate is the same in both cases.

**Several nodes** (a star, 1 Gbit/s access links, 90 ms between any two
nodes, 16 MiB windows). One requestor to four providers and four requestors
to one provider, in both directions: 111 MiB/s in total, 27 to 29 per flow,
fairness 0.999 or better. With default windows each flow stays at 11.3
MiB/s. One case was uneven: two providers exchanging data while a requestor
uploads to both gave 71 to 74 MiB/s to the provider flows and 29 to 39 to
the requestor's, and it did not even out within 12 s.

**What TCP costs on top of the stream.**

* CPU: up to 28 % more per byte than the plain stream at high rates. Larger
  IP packets reduce it: with 65535-byte packets the CPU per byte falls by 11
  to 28 % and comes within 2 to 5 % of the plain stream.
* Memory: smoltcp allocates the send and receive buffer of every socket in
  full when the socket is created. Four connections with 16 MiB buffers
  took about 300 MiB, against 60 MiB with the defaults. Unlike a QUIC
  window, a TCP buffer is paid whether it is used or not.
* Delay: a TCP window above what the path holds does not add speed. The
  excess waits in QUIC's send buffer, and TCP measures a round trip of
  269 ms on a 90 ms path with 32 MiB windows.

**Found in the libraries on the way.** The QUIC library gets slower the more
data is in flight when the application writes many small pieces (169
instead of 734 MiB/s at 36 ms); writing each batch of packets as one piece
avoids it. It also drops queued datagrams of exactly the largest allowed
size when the path's packet size shrinks. smoltcp 0.14 loses a fast
retransmit when the device cannot take a packet at that moment.

### 3.3 smoltcp 0.8.1 against 0.14, and the VPN as shipped

Measured on 2026-12-14. The same cases on the stack the VPN ships (the
package `ya-smoltcp` 0.1.0, which is smoltcp 0.8.1 with one fix), next to
0.14.0, and a replica of the VPN's real settings. Full tables are in
`docs/smoltcp-versions.md`.

**In a stream that never drops, the version makes no difference.** Rate,
fairness, answer times, CPU and memory are the same in every table. QUIC's
repair did not make 0.8.1 retransmit either: nothing was sent twice in 195
stream runs, including runs with default windows, where its timeout is as
short as 114 ms.

**Behind a dropping queue 0.8.1 does better.** It was faster in 16 of 21
cases, by up to 70 times. Its timeout follows the round trip down to 10 ms
and it resends at once, where 0.14 waits at least one second and doubles
the wait. It pays with 1.3 to 14 times as many retransmitted bytes.

**In datagrams 0.8.1 fails where 0.14 works.** With large windows behind a
link its receiver stalls for good after a burst of losses (28 to 178 MiB
delivered in a run against 809 to 943), and under loss its sender can stop
retransmitting altogether. Upstream fixed both, and a third defect in the
retransmission timer, between 0.9 and 0.14.

**The replica explains both rates of the shipped VPN.** With the VPN's real
settings (512 KiB send budget, 4 MiB receive buffer, a queue of 1024 frames
that drops when full, default QUIC windows) at 36 ms:

| Direction | Real VPN | Replica | What sets it |
|---|---|---|---|
| Upload | 14.3 MiB/s | 13.8 | the 512 KiB send budget per round trip |
| Download | 6.5 MiB/s | 6.6 | the sender overflowing the queue of 1024 frames |

The upload is the same on both smoltcp versions to the third digit, and it
falls to 5.6 MiB/s at 90 ms and 3.3 at 150 ms. The download figure needs a
sender with congestion control (smoltcp 0.14 with Cubic stood in for the
VM's Linux kernel), so the close match may be partly chance; the cause is
inferred for the real VPN, not measured there. Section 3.5 repeats the
replica with a real kernel as the VM.

**What the old fork carries.** One fix over upstream 0.8.1, which upstream
has had since 0.13.1. An upgrade touches 38 lines in yagna and 164 in the
relay stack library, where the real work is.

### 3.4 TCP in datagrams, with loss recovery that works

Measured on 2026-12-14 in 645 runs. The full tables, commands and limits
are in `docs/datagram-carrier.md`. Section 3.2 found datagrams slow because
of smoltcp's loss recovery, not because of datagrams. This section measures
them with that repaired. The configuration, called *chosen* below:

* each IP packet travels as one QUIC datagram, at most 1161 bytes, which
  fits the smallest packet QUIC may send on any path;
* when QUIC's datagram buffer is full the carrier waits and makes TCP wait;
  nothing is dropped on our side;
* smoltcp 0.14 without congestion control, with 32 out-of-order ranges in
  its receiver (a build option; the default is 4) and an experimental patch
  to its sender that resends exactly the segments the receiver's SACK
  reports missing;
* QUIC's default congestion control (Cubic) alone sets the rate.

One TCP connection, 1 Gbit/s link, 32 MiB TCP buffers, median of three
runs. *Stream* is the stream carrier with 32 MiB QUIC windows on the patched
QUIC library, the best case of section 3.2:

| | Stream | Datagrams, smoltcp as it is | Datagrams, chosen |
|---|---|---|---|
| Average over 12 s, 36 ms, MiB/s | 107 | 76.7 | 103 |
| Average over 12 s, 90 ms | 98.8 | 66.5 | 91.7 |
| Average over 12 s, 250 ms | 77.6 | 57.9 | 70.8 |
| Average over 60 s, 90 ms | 108 | 95.4 | 105 |
| Steady rate, 90 ms | 111 | 108 | 108 |
| 10 Gbit/s link, 90 ms | 272 | 318 | 317 |
| TCP timeouts per run | 0 | 1 to 3 | 0, in some cells 1 |
| Data sent twice, 90 ms, MiB | 0 | 96 | 65 |
| TCP's round trip on the 90 ms path, median | 269 ms | 110 ms | 108 ms |
| The same on a 100 Mbit/s link | 2.6 s | 449 ms | 458 ms |
| CPU seconds per GiB, 90 ms | 16.6 | 21.4 | 20.4 |
| Peak memory of the process, MiB | 141 | 87 | 84 |

**On a clean path the chosen configuration reaches the link's rate**, at
every round trip from 5 to 250 ms, and holds it over 60 s. Over the first
12 s it is 4 to 7 % behind the stream at 36 and 90 ms. The difference is
the start: without congestion control TCP sends its whole window at once,
the link's queue drops what it cannot hold, and TCP sends that part again.
With a TCP buffer of about the path's size (bandwidth times round trip,
plus the link's queue: 16 MiB at 90 ms) the resent data falls from 65 to
18 MiB and the average rises to 95 MiB/s. smoltcp as it is has one to three
timeouts in every run, each a second of silence.

**It needs no change in the QUIC library.** Datagrams are not subject to a
stream window, so the limit of section 3.1 does not apply. On the library
as shipped, with QUIC's default settings and a 16 MiB TCP buffer, the
chosen configuration carried 102 and 103 MiB/s at 36 ms and 93 and 94 at
90 ms (two runs each, a probe outside the tables), where TCP in a stream
gives 28.3 and 11.4.

**TCP's own delay stays near the path's.** In a stream, TCP's whole window
waits inside QUIC, and TCP measures that as its round trip: 269 ms on a
90 ms path, 2.6 s on a 100 Mbit/s link. In datagrams the only queue of ours
is QUIC's datagram buffer. TCP keeps it full, so its size is a delay: on a
20 Mbit/s path the default of 1 MiB adds 430 ms to every round trip.
256 KiB adds 107 ms there and costs no rate on the fast path.

**Packet size.** A fixed size of 1161 bytes is the only safe choice with
the QUIC library as it is. When the link's packet size fell from 1500 to
1400 bytes during a transfer, the datagram carrier did not notice (91.6
MiB/s against 91.8), while the stream carrier ran at a quarter of its rate
for the rest of the run. Letting the datagram size follow the path (1413
bytes) closed the connection in 5 of 6 runs: the library takes the losses
of the starting burst for a path that no longer carries large packets.
Sending the packets that do not fit on a stream instead works (105 MiB/s
at 36 ms).

**What did not matter**: the minimum retransmission timeout (one second,
the default, is right; lower values add needless resends under loss), the
delayed ACK, the direction of the transfer, and the size of the small
queue in front of QUIC.

**Where it is weaker than the stream.**

* *A receiver that cannot keep up.* When the receiving node reads
  datagrams slower than they arrive, QUIC drops them after having
  acknowledged them, so QUIC's congestion control never sees it, and TCP
  without congestion control resends at full speed: 0.9 to 23 MiB/s where
  the reader could take 24 or 60. With Cubic in smoltcp the same reader is
  followed (21.9 of 23.8 MiB/s), but Cubic in smoltcp costs two thirds of
  the rate on a clean path (30 MiB/s on average at 90 ms, against 92). A
  stream only slows the sender in this case.
* *Random loss* (the stress case). With QUIC's Cubic both carriers carry
  what Cubic allows: 1.95 and 1.62 MiB/s (stream, chosen) at 36 ms with
  0.1 % loss, 1.07 and 0.82 at 90 ms. With BBR the stream stays fast and
  datagrams do not: 70.0 against 15.9 at 90 ms with 0.1 %, 86.0 against
  3.1 at 36 ms with 1 %.
* *The ACK direction.* TCP's ACKs travel as datagrams under the other
  direction's QUIC congestion control. With 0.01 % loss, in 7 of 12 runs
  that direction's window stayed small after an early loss, and in 3 of
  them ACKs waited more than a second.
* *CPU*: 17 to 21 against 16 to 17 seconds per GiB.
* *The patch is an experiment.* A review of its first version found eight
  defects; the corrected one has 13 tests and gives the same rates. A
  version fit for production is estimated at 1500 to 2500 lines, and
  smoltcp's receiver would also have to report more than one missing
  range per ACK.

**Faults in our own datagram code**, found on the way:

* The QUIC library reports more free room in its datagram buffer than it
  has (32 bytes per queued datagram). A carrier that trusts the figure
  makes the library drop the oldest datagrams without a word: a 4 MiB
  buffer carried 15.7 MiB/s with 127 000 to 182 000 dropped datagrams per
  run. The tool's carrier now corrects for it.
* The measuring tool itself slowed down with the length of a run. A first
  version of the tables showed the datagram carrier losing half its rate
  after 10 to 30 s; that was the tool, and every datagram cell was measured
  again after the fix.
* The experimental datagram path for VPN frames in the yagna fork (off by
  default) drops a frame when more than 128 KiB wait in QUIC's buffer, and
  it runs under smoltcp 0.8.1. Sections 3.3 and 3.5 show that neither
  works: a drop in front of TCP is repaired by timeouts, and 0.8.1 stalls
  on lost datagrams and sends no SACK on the connections it opens. This is
  read from the source and from those measurements; that path itself was
  not measured here.

**Not measured for datagrams**: more than one TCP connection on a pair of
nodes, a request next to a bulk transfer, reordered datagrams (a path that
changes from the relay to a direct one), connections with idle periods, a
real network, and the Linux kernel's TCP (section 3.5).

### 3.5 The Linux kernel's TCP

Measured on 2026-12-14 and 15. Every VPN connection ends in a Linux
kernel, the VM's, and VM-to-VM traffic is kernel to kernel. A node of the
simulated network can now be the real kernel (a TUN device in its own
network namespace). 122 cells on the stream carriers, and 135 cells (405
runs) that compare the datagram carrier with the stream. The full tables
are in `docs/kernel-tcp-over-quic.md`.

**The VPN as shipped, with a real kernel as the VM.** The requestor on
smoltcp 0.8.1 with the VPN's settings, then the changes of section 6 one
after another, each on top of the one before; MiB/s:

| Direction | Round trip | Real VPN | As shipped | Waiting instead of dropping | 16 MiB send budget and windows |
|---|---|---|---|---|---|
| Upload | 36 ms | 14.3 | 12.8 | 12.7 | 110 |
| Upload | 90 ms | | 5.00 | 5.05 | 110 |
| Upload | 150 ms | | 3.33 | 3.32 | 90.3 |
| Download | 36 ms | 6.5 | 7.50 | 28.2 | 73.5 |
| Download | 90 ms | | 2.18 | 11.3 | 32.7 |
| Download | 150 ms | | 4.99 | 5.56 | 7.74 |

* The upload is the send budget of 512 KiB per round trip. Nothing is
  dropped or resent.
* The download is limited by the queue of 1024 frames. It dropped 111 to
  1 758 packets per run, and the kernel repaired every burst by a timeout:
  2 to 8 timeouts in each 12 s run, with gaps of 0.6 to 1.1 s.
* The kernel has to use timeouts because of a defect in smoltcp 0.8.1:
  when it opens a connection it offers SACK and then never sends a SACK
  block. The kernel has agreed to SACK and waits for it, so it makes no
  fast retransmission at all (cause read from the source, the missing SACK
  blocks and fast retransmissions measured).
* Waiting instead of dropping, with nothing else changed, gives 28.2 and
  11.3 MiB/s at 36 and 90 ms without one retransmission. That is the
  default QUIC stream window per round trip.
* With a 16 MiB send budget and 16 MiB windows the upload reaches the
  link. The download stops at 73.5 and 32.7 MiB/s: the VM's own send
  buffer, which the kernel grows to 4 MiB at most with its default
  settings. With that limit raised to 64 MiB in the VM the download reaches
  110 MiB/s at 36 and 90 ms. At 150 ms it does not; there the kernel's
  slow start ends too early (below).
* smoltcp 0.14 at the requestor on top of all this changes nothing.
* BBR in QUIC on top lowers the upload on this clean path, from 110, 110
  and 90 to 98, 59 and 48 MiB/s: it overfills the link's queue.

**QUIC's repair does not disturb the kernel either.** In 96 runs with
random loss on a stream the kernel had one timeout, which it recognised
itself as needless and undid, and nine probes for a lost last packet.
Every segment it resent repaired a drop at its own device.

**The datagram carrier against the stream, with a kernel.** One TCP
connection on a clean path, QUIC's Cubic, TCP buffers of the path's size.
*Chosen* is the smoltcp configuration of section 3.4. Steady rate in
MiB/s, the average over 12 s in brackets:

| Sender to receiver | Carrier | 36 ms | 90 ms | 150 ms |
|---|---|---|---|---|
| smoltcp (chosen) to kernel | datagrams | 109 (104) | 106 (94) | 93 (79) |
| kernel to smoltcp (chosen) | datagrams | 108 (90) | 108 (79) | 91 (61) |
| smoltcp to kernel | stream | 111 (107) | 110 (98) | 100 (86) |
| kernel to smoltcp | stream | 110 (91) | 109 (98) | 89 (59) |
| kernel to kernel | datagrams | 107 (85) | 81 (55) | 72 (45) |
| kernel to kernel | stream | 110 (81) | 101 (61) | 88 (55) |
| kernel to kernel, the kernel's default buffers | either | 73 | 32 | 26 to 29 |

* With smoltcp on one end, which is every connection between a requestor
  and a VM, datagrams are as fast as the stream in both directions.
* Kernel to kernel, datagrams are about 20 % behind at 90 and 150 ms. The
  link's queue overflows once in each run. On the stream QUIC repairs that
  and the kernel never sees it. In datagrams the kernel sees the loss,
  its Cubic cuts its window twice, and Cubic needs about 20 s to grow
  back, longer than these runs (the growth time is read from the source;
  a longer transfer was not measured).
* The kernel's loss recovery is exact: kernel to kernel it resent just
  what the link dropped, all by SACK, without one timeout in 24 runs.
* On the clean path every loss was in the link's queue. Nothing was
  dropped at the kernel's device (with a queue of 10 000 packets), in the
  carrier or in QUIC's buffers.
* The kernel's own careful start keeps the starting burst small: kernel
  to kernel resent 0.4 to 2.4 MiB per run, where smoltcp without
  congestion control resent 8 to 31 MiB to the same receiver. The price
  is a slow and uneven start: at 90 ms the average over 12 s varied from
  25 to 70 MiB/s between runs.
* TCP's round trip stays near the path's in datagrams (100 ms on the
  90 ms path) and grows on the stream (170 ms) with a kernel sender too.
* The experimental loss recovery resends data that a kernel receiver
  already holds, 7 to 30 MiB per run, because it remembers only 32
  reported ranges. A version for production has to remember more.
* The kernel's default send buffer limits a kernel sender on either
  carrier: 73 and 32 MiB/s at 36 and 90 ms.

**A kernel cannot be made to wait.** smoltcp waits when the carrier is
full. A kernel does not know about the carrier: when we stop taking
packets, they collect in the queue of its network device, and when that is
full they are dropped. The kernel repairs such drops well, by SACK, but
its Cubic slows down for each. Kernel to kernel at 90 ms, with a device
queue of 500, 1000 and 10 000 packets: 4.9, 9.2 and 81 MiB/s in datagrams,
6.3, 12 and 101 on the stream. Dropping in the carrier instead of waiting
is worse still: 17.9 MiB/s where waiting gives 81. With 10 000 packets no
device dropped anything in datagrams up to 150 ms; on the stream, kernel
to smoltcp at 150 ms, two runs of three still lost 4 100 and 5 400
packets there.

**A kernel sender starts slowly on top of QUIC.** Its slow start ends
early, because the first bursts wait behind QUIC's own slow start and the
kernel reads that delay as a full path. Kernel to kernel on the stream
with 32 MiB windows the average over 12 s was 81, 80 and 56 MiB/s against
steady rates of 110, 110 and 90, and it varies from run to run with the
point where slow start ended (50 to 82 MiB/s in six runs at 90 ms).

**A slow receiver, with a kernel.** An application that reads slowly is
handled by TCP's own flow control on both carriers (23.4 to 23.8 MiB/s
for a reader of 200 Mbit/s, nothing lost). A receiving node that takes
datagrams slowly is followed by a kernel sender, whose Cubic slows down
(22.8 MiB/s), and collapses a smoltcp sender without congestion control
(1.4 MiB/s, 7 timeouts), as in section 3.4.

**Random loss and BBR.** With QUIC's Cubic the two carriers are alike
with a kernel as well (0.72 and 0.75 MiB/s at 90 ms with 0.1 % loss).
With BBR in QUIC on a clean 90 ms path, the datagram carrier nearly
stalled in two runs of three: the direction that carries TCP's ACKs is
held back by its own BBR.

### 3.6 Several TCP connections on one pair

One pair of nodes, one QUIC connection, 1 to 20 TCP connections inside it,
on the stream carrier (a QUIC stream per TCP connection) and on the
datagram carrier of section 3.4. These measurements ran on GitHub's
runners, which follow a simulated link of 500 Mbit/s but not one of
1 Gbit/s: the main rate is 500 Mbit/s, the slow one 100 Mbit/s, with
round trips of 36 and 90 ms, three runs per cell. A calibration table
gave the same rates on the runners as on the local machine, every group
of runs is enclosed by reference runs, and runs in which the runner and
not the simulated path was the limit are marked and left out (19 of
612). Details and all tables are in `docs/multi-connection.md`.

Four ways of giving the connections their buffers were compared. *P* is
the path's size, the link's rate times the round trip plus the link's
queue: 7.5 MiB at 500 Mbit/s and 90 ms. *Own*: every connection has
buffers of P. *Split*: a budget of P per pair, divided by the number of
connections. *Shared*: every connection could use P, but all connections
of the pair together may have only P in flight, divided among those that
are active; this is the direction "one buffer shared across multiple
connections". 20 connections that start together, 90 ms, stream /
datagrams:

| | 1 connection, own | 20, own | 20, split | 20, shared |
|---|---|---|---|---|
| MiB/s, steady, all together | 55.4 / 54.6 | 55.4 / 54.6 | 55.4 / 54.6 | 55.4 / 54.6 |
| Fairness (Jain's index) at 500 Mbit/s | | 1.00 / 0.99 | 1.00 / 0.99 | 1.00 / 0.99 |
| The same at 100 Mbit/s | | 1.00 / 0.90 | 1.00 / 0.98 | 1.00 / 0.97 |
| TCP timeouts per run | 0 / 0 | 0 / 20 | 0 / 0 | 0 / 0 |
| MiB sent twice | 0 / 7.9 | 0 / 23.9 | 0 / 0.78 | 0 / 0.76 |
| TCP's round trip, median, ms | 137 / 115 | 2372 / 119 | 137 / 115 | 137 / 115 |
| One busy connection beside 19 idle ones, MiB/s | | 55.4 / 54.6 | 4.16 / 4.15 | 55.4 / 54.6 |
| Socket buffers resident in memory, MiB | 15 | 300 | 16.6 | 300 |

* **The connections together carry the link's rate**, from 1 to 20, on
  both carriers, at both rates and round trips. The CPU per byte does not
  grow with their number.
* **The size needed is one path per pair, whatever the number of
  connections.** Half a path gives 75 % of the rate at 90 ms for 1 and for
  20 connections alike. Twice the path adds nothing.
* **A path-sized buffer for each connection is wrong as soon as there are
  several.** In datagrams every connection then times out once at the
  start, because together they send 20 paths into one (20 timeouts and
  24 MiB sent twice per run). On the stream nothing is lost, but the data
  waits in QUIC's buffers and TCP's round trip grows to 2.4 s. One budget
  per pair removes both. Connections that join one after another do not
  time out either, and a newcomer has its share within 1.0 to 1.3 s.
* **A fixed split is no answer.** It starves a connection that is busy
  alone: 4.2 MiB/s of 55 beside 19 idle ones.
* **Sharing the budget does not save memory.** A buffer that was never
  used costs nothing (19 idle connections: 0.3 MiB). A buffer that has
  carried more than its size is resident in full for as long as the socket
  lives, because smoltcp's buffers are rings that pass through all their
  pages. 20 busy connections under a shared budget of 7.5 MiB keep 300 MiB
  resident, as own buffers do. Only smaller buffers per connection save
  memory, and they limit a connection that is busy alone.
* **Datagrams do not share evenly on a slow link.** At 500 Mbit/s the
  index is 0.99 to 1.00. At 100 Mbit/s with 20 connections it is 0.89 to
  0.90: the first 9 connections get twice what the other 11 get, the same
  in every run. smoltcp serves its sockets in a fixed order until the
  carrier refuses a packet (read from source; that this causes the split
  is inferred). The stream shares evenly in every cell.
* **A request beside bulk transfers** is answered in 103 to 115 ms at the
  median on a 90 ms path, beside 1, 4 or 19 bulk connections and on both
  carriers: it waits for the link's queue, not for the other connections.
  The rule that divides the budget counts such a small connection as a
  full share and takes a quarter of the rate from a bulk connection beside
  it (41 instead of 55 MiB/s); it has to count by demand.
* **A reader that is slow or has stopped** does not slow the other
  connections (53.3 to 55.4 MiB/s). With own buffers the sending node
  holds a path for each connection, with a shared budget one path.
* **Both directions at once** carry the link both ways (99 to 107 MiB/s
  in total). In datagrams, with a buffer of one path for each direction,
  every run at 90 ms loses one direction for about a second to a timeout
  at the start, and 2 of 13 runs at 36 ms were slower, 63.7 and
  76.5 MiB/s instead of about 106: a stall of some seconds in the middle
  of the transfer, with timeouts in a row. Both were runs that had
  started without a loss. In such runs TCP is the limit and QUIC's
  congestion window grows unused, to 34 and 52 MiB on a path of about
  4 MiB (issue #8), while the link's queue stands nearly full. One
  overflow of the queue is then not contained: thousands of packets are
  dropped within a second, QUIC's window falls to 3 to 5 MiB, and TCP
  times out. What sets off the first drops is not in the records; a
  short pause of the runner would be enough (inferred). Runs that lose
  data at the start do not show it, because QUIC's window is cut early
  and limits from then on; all 30 runs on the local machine started that
  way. Both directions under one budget per pair are not measured.
* **With a kernel at one end**: one kernel sender at 90 ms is held to 30
  to 35 MiB/s by its 4 MiB send buffer, 4 or 20 reach the link. 20 kernel
  senders overflow the device queue of 10 000 packets: about 24 000
  packets dropped per run on the stream at 90 ms, 650 to 1 600 in
  datagrams. In datagrams 20 kernel senders also share less evenly (0.82
  to 0.93). A shared budget on the smoltcp end, which then also limits
  the window it offers, removes this (three runs per cell): no drops at
  the device in any run, nothing resent on the stream, TCP's round trip
  that of one connection, and 20 kernel senders in datagrams share at
  0.99 to 1.00. What it does not hold is the first burst of 20 kernel
  senders in datagrams at 90 ms: about 9 800 packets (10.5 MiB) are
  still resent in the first 3 s, because the tool counts a receiving
  connection only once its data arrives (inferred; counting from the
  handshake is not measured). The limit needs a small change to smoltcp
  (a limit on the window a socket advertises; a patch of that kind was
  used for the measurement).

### 3.7 Two real machines

A workflow (`.github/workflows/relay-test.yml`) starts pairs of GitHub's
runners, connects each pair through the public relay, waits for the direct
path and measures an upload of 15 s: a plain QUIC stream, then TCP
(smoltcp 0.14) in a QUIC stream, with 32 MiB windows and the QUIC library
of the large-window measurements (noq 1.6.0, patched). Each pair gets its
own added delay from the kernel (netem), half on each runner. One run per
pair, and the runners of a pair differ from run to run, so these are first
figures, not a table of medians.

**The plain stream** carries 285 to 402 MiB/s at round trips of 37 to
95 ms, 2.4 to 3.4 Gbit/s, with the sending thread at 0.83 to 0.97 of a
core: the CPU is the limit, not the path.

**UDP socket buffers.** The QUIC stack asks the kernel for 7 MiB per
socket, and the runners allow 1 MiB (`net.core.rmem_max`). With that
limit one pair lost 1 487 of its 1 636 lost packets in the receiver's
socket buffer and fell to 21 MiB/s. With the limit raised to 8 MiB the
loss was 6 and 7 packets of about 3 and 4 million in two of three pairs.
One pair still lost 34 000 there in a later run. A node that is to carry
more than some hundred Mbit/s needs the kernel's limits raised.

**TCP in the stream was held to a third to a half**, and not by the path
or the CPU:

| Build | Round trip | Plain stream, MiB/s | TCP in the stream | Sending thread, TCP run |
|---|---|---|---|---|
| as measured so far | 55 ms | 317 | 111 | 0.26 |
| as measured so far | 56 ms | 342 | 146 | 0.36 |
| as measured so far | 95 ms | 285 | 100 | 0.23 |
| with the patch below | 63 ms | 355 | 376 | 0.93 |
| with the patch below | 68 ms | 224 | 252 | 0.93 |
| with the patch below | 101 ms | 234 | 228 | 0.88 |

The cause is in the libraries. The task that runs a QUIC connection
handles every packet that has arrived before it sends anything. The
runtime (tokio) allows a task 128 operations per turn; under bulk receive
they are spent on arrived packets, and the socket then answers "not
ready" to the task's own packets although it has room. iroh drops such a
packet and reports it as sent; the QUIC library later counts it as lost
and cuts its congestion window to the minimum. The receiving end
therefore sends one packet per about 220 received (at 55 and 79 ms)
instead of one per 12 to 24, TCP's acknowledgements arrive late, and TCP
sees a round trip of two to five times the path's.

A patch that makes the task handle at most 64 arrived packets per turn
and then send (`smoltcp-experiments/patches/noq-1.6.0-driver-budget.diff`)
removes it: TCP then carries what the plain stream carries, and the CPU
is the limit again. The code is the same in the version golem-p2p ships
(noq 1.4.0) and in the newest release (1.7.0).

The simulator did not show this because its socket never answers "not
ready". Made to answer as tokio's does, it reproduces the collapse (276
to 57 MiB/s at 90 ms and 4 Gbit/s) and the patch restores it (276). The
mechanism is measured on loopback and in the simulator; that the runners
go through the same one is inferred from their counters, and the effect
of the patch on them is measured. The simulator's socket should get this
behaviour as an option, so that the earlier stream tables can be checked
against it (section 4).

Pairs with a runner hosted at a second cloud provider never got a direct
path (7 pairs in three runs); they are not throughput measurements.

## 4. What we do not know yet

* How much of the stream carrier's earlier results on the simulator change
  when its socket refuses packets as a real one does (section 3.7). The
  rates at 1 Gbit/s and below were reached with few packets waiting per
  turn and are probably unaffected; that is not measured. The same
  question for the datagram carrier and for the kernel's TCP on a real
  path: neither has run between two machines yet.

* Whether kernel to kernel in datagrams closes its gap to the stream in a
  transfer longer than 12 s (section 3.5), and how requests next to a
  bulk transfer fare with a kernel on either carrier.
* Where the VM's packets wait for the carrier in the product, and how
  long that queue is. The simulator has a TUN device there; the product
  has the VM runtime's network path. Its length decided the rate of a
  kernel sender in every table (section 3.5).
* Datagrams with reordering, which a change from the relay to a direct
  path can cause; the experimental loss recovery does not tolerate it.
  Connections that last longer than 60 s or stay idle in between.
* How to make the datagram carrier fair to the connections of a pair on a
  slow link (section 3.6): a different order of serving the sockets in
  smoltcp, or a queue per connection in the carrier. Neither is built.
* How memory can follow the shared budget. Options, none measured: smaller
  rings per connection under the budget, rings that grow and shrink with
  use, one pool for all connections, returning the pages of idle
  connections. All but the first need changes to smoltcp
  (`docs/multi-connection.md`, section 7.2).
* Several pairs with several connections each; more than 20 connections;
  several connections at rates above 500 Mbit/s.
* Whether smoltcp's authors would take SACK-based loss recovery, or whether
  we would carry it in the fork.
* Whether the QUIC library's limit on large stream windows (section 3.1) can
  be fixed upstream. It decides how far the stream carrier can go.
* Whether the starting burst is worth removing. Without congestion control
  TCP sends its whole window at once and resends what the path drops (65
  MiB at 90 ms with a 32 MiB buffer). The kernel avoids this by leaving
  slow start when the round trip begins to grow; neither smoltcp nor the
  QUIC library does. A budget of the path's size per pair of nodes is the
  remedy measured so far (one connection: section 3.4; several: 3.6).
* What a receiver that cannot keep up needs on the datagram carrier: a way
  for its state to reach the sender, or congestion control in TCP that
  costs less than smoltcp's does today (section 3.4).
* Anything on a real network. Sections 3.1 to 3.5 are the simulator; the
  real path of section 2 was reproduced for streams only.
* BBR. It is not proposed. On a clean path it is slower than Cubic, because
  it overfills the link's queue (section 3.5), and its behaviour next to
  other traffic is not measured. It keeps a stream fast under random loss,
  and nothing else does.
* Why the exchange between two providers next to a requestor's uploads was
  uneven, and whether it evens out over a longer time.
* TCP with jitter; requests next to a bulk transfer under loss; windows set
  differently on the two ends with TCP on top; many idle TCP connections on
  one node.
* Most runs were 12 s long, three per case. With BBR under loss, runs of
  the same case differ by up to 30 %, so smaller differences are not
  findings.

## 5. Method

Real machines give one path (36 ms, 1 Gbit/s). The questions above need many:
fast links with long round trips, shared bottlenecks, lossy links, several
nodes at once. For that there is now a network simulator in user space,
[global-net-simulator](https://github.com/scx1332/global-net-simulator)
(`gns`). It models hosts, routers and links with bandwidth, queue, delay,
jitter and loss, carries real UDP datagrams in real time, and needs neither
root nor the kernel's network configuration.

golem-p2p nodes run on it in one process: their QUIC packets go to the
simulator's sockets instead of UDP sockets, through a switch in the library
that is off by default (`docs/simulated-network.md`).

The steps, each ending in a table of results. Steps 1 to 4 are done for
plain streams (section 3.1), steps 5 and 6 for smoltcp 0.14.0 (section
3.2), step 7 for the old smoltcp (section 3.3), step 8 for the kernel
(section 3.5), step 9 for datagrams (section 3.4) and step 10 for several
connections (section 3.6):

1. golem-p2p streams alone on simulated paths of 36, 90 and 150 ms at
   1 Gbit/s, 10 Gbit/s and unlimited rate, with default and with large QUIC
   windows; the same with 0.01 %, 0.1 % and 1 % loss.
2. Windows set differently on the two ends, in both directions, and the
   memory each setting uses, including one node with hundreds of idle
   connections.
3. Several nodes sharing a link: four clients and four servers through one
   1 Gbit/s link, one to one, one to many and many to one, with a fairness
   figure.
4. Small request and response exchanges next to a bulk transfer on the same
   connection.
5. TCP (smoltcp 0.14.0) on top: one connection per pair of nodes, the cases
   of steps 1 to 4 again, with TCP buffers sized to match the QUIC windows.
   First in a stream, then in datagrams.
6. The queue between TCP and the carrier: back-pressure against dropping,
   under loss.
7. Steps 5 and 6 again with the smoltcp 0.8.1 fork that the VPN ships, for
   the comparison of the two versions.
8. The Linux kernel's TCP on one end and on both ends, which is what the
   VPN path carries: a node of the simulated network that is the real
   kernel, behind a TUN device in its own network namespace: the stream
   carriers, the VPN's settings as shipped, and the datagram carrier
   against the stream.
9. TCP in datagrams with loss recovery that works: one connection over
   round trips of 5 to 250 ms, TCP buffer sizes, packet size policies, the
   buffers TCP waits on, link rates, transfers of 60 s, random loss.
10. Several TCP connections on one pair, 1 to 20, on both carriers: buffer
    arrangements and their size, memory, requests beside bulk transfers, a
    slow reader, both directions, a kernel at one end. These run as a
    workflow on GitHub's runners (`.github/workflows/measure.yml`), many
    cells in parallel, at link rates the runners follow (up to
    500 Mbit/s), with reference runs that show how fast each runner was.
11. Two real machines (section 3.7): pairs of GitHub's runners connected
    through the public relay, each pair with its own added delay
    (`.github/workflows/relay-test.yml`). One run at a time; the report
    says where packets were lost (QUIC's counters against the kernel's on
    both runners) and how much the receiving end sent itself.

## 6. Proposal

These are directions that follow from the measurements. Each says what it
rests on. The open points of section 4 can still change them. The case they
are sized for is a clean path under QUIC's default congestion control.
Items 1 to 3 do not depend on the carrier and come first. Item 4 is the
choice of carrier. Items 5 to 9 follow from it.

1. **Never drop between TCP and the carrier; wait.** A drop there says
   nothing about the path, it comes in bursts, and TCP repairs it by
   timeouts. Measured without and with loss on the link, with smoltcp and
   with a real kernel: a dropping queue never helped. With smoltcp and TCP
   buffers larger than the queue it reduced 111 MiB/s to less than 1
   (section 3.2). With the VPN's settings and a kernel as the VM, waiting
   alone raised the download from 7.5 to 28.2 MiB/s at 36 ms and from 2.2
   to 11.3 at 90 ms (section 3.5). This holds for both carriers: on a
   stream the layer above waits for the stream, in datagrams it waits for
   room in QUIC's datagram buffer. Larger TCP buffers and a dropping queue
   cannot be combined, so this comes before item 2.

   A kernel cannot be made to wait. Its packets collect wherever the VM's
   traffic waits for us, and are dropped when that place is full. That
   place has to wait in its turn, or hold the kernel's bursts: in the
   simulator a device queue of 500 or 1000 packets cost a kernel sender
   88 to 94 % of its rate at 90 ms on either carrier, and one of 10 000
   packets dropped nothing in datagrams (section 3.5). That was one
   connection. 20 kernel senders overflow 10 000 packets as well, heavily
   on the stream; what holds them is a limit on the window our end offers
   to all of them together (item 2 and section 3.6). With it the device
   dropped nothing with 4 or 20 kernel senders.

2. **Size windows by role.** The exe unit gets large windows by default,
   because it has one or a few connections. The requestor gets them
   configurable per application, from a small set of presets chosen by
   target throughput, each with a stated worst-case memory per connection.
   `docs/simulated-network.md`, section 8, has a first table of presets: 50
   Mbit/s (4 MB each way), 500 Mbit/s (24 MiB each way) and as fast as
   possible (64 MiB each way).

   Which windows these are depends on the carrier. On a stream: the QUIC
   stream, connection and send windows and the TCP buffers, all together.
   In datagrams: the TCP buffers only, since no QUIC window limits
   datagrams. In both cases the requestor's send budget of 512 KiB is one
   of them; it is what limits the upload today.

   A receive window limits what the other side may send. A large window on
   the exe unit therefore speeds up uploads to it, up to what the requestor
   may send. Downloads to the requestor are limited by the requestor's own
   receive window, so a requestor that wants fast downloads has to raise
   its own setting.

   The size to aim for is the path's: bandwidth times round trip, plus the
   queue of the slowest link, which is 9 MiB at 36 ms and 16 MiB at 90 ms
   on 1 Gbit/s. Less limits the rate. More adds delay on a stream, and in
   datagrams it adds resent data at the start.

   **One budget per pair of nodes, shared by its TCP connections.** The
   path's size is needed once per pair, not once per connection: 1 to 20
   connections reach the link's rate with one path between them. Each
   connection may use the whole budget when it is alone, and the active
   ones divide it. A path-sized buffer for each connection instead costs
   every datagram connection a timeout at the start and multiplies TCP's
   delay on a stream; a fixed split starves a connection that is busy
   alone (section 3.6). The send side of this needs no change to smoltcp.
   The receive side, which is what limits kernel senders in the VM, needs
   a limit on the window a socket offers. The rule that divides the budget
   has to count connections by their demand, so that a connection with a
   few requests does not take half from a bulk transfer, and a receiving
   connection from its handshake, so that the first windows offered do
   not add up to more than the budget.

   **Memory is set per connection, not by the budget.** QUIC windows are
   ceilings and cost nothing while unused, and a TCP buffer that was never
   used costs nothing either. But smoltcp keeps every buffer that has been
   used in full while the connection lives: 20 busy connections with
   buffers of 7.5 MiB keep 300 MiB resident, with or without a shared
   budget. A preset therefore has to state its memory per TCP connection
   that carries bulk data, and a requestor that needs low memory gets it
   from smaller buffers per connection, at the price of the rate of a
   connection that is busy alone. Making memory follow the budget needs
   changes in smoltcp (section 4).

3. **Keep the windows consistent.** The TCP send buffer, the TCP receive
   buffer and, on a stream, the QUIC stream window and the QUIC send
   window each cap the same transfer. Raising one without the others buys
   nothing. Whatever sets them should set them together. Measured with TCP
   on top: a TCP buffer of half the stream window gives 58 % of the rate,
   and one of twice the stream window adds nothing. The VM's end belongs
   to the same chain: by default the kernel's send buffer grows to 4 MiB,
   and with everything else raised that is what stops a download from the
   VM at 74 MiB/s at 36 ms and 33 at 90 ms, on either carrier. With the
   limit at 64 MiB the download reached 110 MiB/s at both (section 3.5).
   That is a setting of the VM image, which this proposal does not
   change; it is named here because it is the next limit.

4. **The carrier: build both ways, and make datagrams the default only
   when the conditions below are met.** On a clean path neither carrier is
   faster (section 3.4). They differ in what they need and in how they
   fail:

   | | Stream | Datagrams |
   |---|---|---|
   | Clean path, 1 Gbit/s, 90 ms, over 60 s | 108 MiB/s | 105 MiB/s |
   | On the QUIC library as shipped, 90 ms | 11 MiB/s | 93 MiB/s |
   | Needs from the QUIC library | stream windows of many MiB, which close the connection today (section 3.1) | nothing for the clean path |
   | Needs from the TCP stack | nothing; smoltcp 0.8.1 does | smoltcp 0.14 with SACK-based loss recovery, which has to be written |
   | Data sent twice | none | the starting burst (18 to 65 MiB at 90 ms) |
   | TCP's round trip on a 90 ms path | 269 ms | 108 ms |
   | A receiver that cannot keep up | the sender slows down | datagrams are dropped and resent at full speed |
   | Random loss, 0.1 % at 90 ms, QUIC's Cubic | 1.07 MiB/s | 0.82 MiB/s |
   | The path's packet size falls | a quarter of the rate afterwards | no effect at 1161 bytes |
   | CPU per GiB at 90 ms | 16.6 s | 20.4 s |
   | 1 to 20 TCP connections on one pair, budget per pair | the link's rate, shared evenly | the link's rate; shared evenly at 500 Mbit/s, 2:1 between connections at 100 Mbit/s |
   | The same with a buffer of the path's size for each connection | TCP's round trip grows to 2.4 s with 20 | every connection times out once at the start |
   | A kernel on one end (requestor to VM) | as fast as smoltcp on both ends | the same rate as the stream |
   | A kernel on both ends (VM to VM), 90 ms, steady | 101 MiB/s | 81 MiB/s |

   The stream is the carrier that works with what the VPN ships: with item
   1 alone, and nothing else changed, it gives the default QUIC stream
   window per round trip (28 MiB/s at 36 ms, 11 at 90 ms). It goes further
   only with the QUIC library changed. Datagrams go to the link's rate on
   the QUIC library as it is, and keep TCP's delay low, but they put the
   whole work of loss recovery on the TCP stack, and the stack we ship
   cannot do it.

   Proposed: keep the stream as the carrier that always works, and as the
   path for packets that do not fit a datagram, as the experimental
   datagram path in the yagna fork already does. Make datagrams the
   default for VPN traffic when all of this holds:

   * the kernel's TCP is not worse on the datagram carrier than on the
     stream. Measured: met for connections between a requestor and a VM,
     in both directions. Not met for VM to VM on paths of 90 ms and
     more, where datagrams were about 20 % behind in 12 s runs; a longer
     run may close that gap and has to be measured;
   * the requestor runs smoltcp 0.14 (item 5);
   * SACK-based loss recovery exists in a form fit for production (item
     5);
   * the datagram path waits instead of dropping (item 1) and corrects
     for the QUIC library's count of free room (section 3.4);
   * a receiver that cannot keep up no longer collapses the transfer.
     Measured: a kernel sender follows such a receiver; a smoltcp sender
     without congestion control does not (sections 3.4, 3.5 and 4);
   * several TCP connections on one pair are measured. Done for 1 to 20
     connections (section 3.6): datagrams carry the link's rate with a
     budget per pair. Two things remain from it: an order of sending that
     is fair to all connections of a pair on a slow link, and the limit on
     the offered window for kernel senders.

   If the QUIC library's limit on stream windows is fixed first, the
   stream reaches the same rates with less work on our side, and the
   choice is then between its higher delay and the datagram carrier's
   weaker spots.

5. **The TCP stack: move to smoltcp 0.14, then add loss recovery.** In a
   stream that never drops, the version makes no difference, so an upgrade
   alone would not make the VPN faster (section 3.3). It is needed for
   datagrams, and it removes a defect that costs today: 0.8.1 offers SACK
   when it opens a connection and never sends it, so a kernel sender
   behind any drop falls back to timeouts (section 3.5). 0.14 is the
   maintained version, has every fix the old fork carries, and is free of
   three defects that 0.8.1 shows as soon as packets are lost in front of
   it. The cost is in the relay stack library (164 lines), not in yagna
   (38 lines).

   On top of 0.14, datagrams need: SACK-based loss recovery in the sender
   (an experimental patch of 730 lines with 13 tests exists; a version
   fit for production is estimated at 1500 to 2500 lines), 32
   out-of-order ranges in the receiver instead of 4 (a build option), and
   a receiver that reports more than one missing range. The sender has to
   remember more than the 32 reported ranges the patch keeps: against a
   kernel receiver it resent 7 to 30 MiB per run that the kernel already
   held. The minimum retransmission timeout stays at one second.

6. **Congestion control: QUIC's default, and none in our TCP stack.**
   QUIC's congestion control is the only one that sees the path, on either
   carrier. Cubic in QUIC with no congestion control in smoltcp gave the
   link's rate on every clean path measured. Reno or Cubic in smoltcp on
   top costs a third to two thirds of the rate in datagrams (60 and 30
   MiB/s at 90 ms against 92) and only costs on a stream (section 3.2). BBR
   in QUIC is not proposed: on a clean path it is slower (the upload of
   section 3.5 falls from 110 to 59 MiB/s at 90 ms), in datagrams it
   collapses at 1 % loss and nearly stalled a clean 90 ms path with a
   kernel in two runs of three, and its only gain is a stream under
   random loss. The kernel in the VM keeps its own congestion control; we
   do not set it. In datagrams that is a second congestion control on the
   path: it costs VM-to-VM traffic part of its rate after a loss on a
   long path, and it is what lets a kernel sender follow a slow receiver
   (section 3.5).

7. **Packet size.** In datagrams: a fixed size that fits QUIC's smallest
   packet (an IP packet of 1161 bytes), and the stream for what does not
   fit. Do not let the datagram size follow the path until the QUIC
   library stops taking congestion loss for a change of the path (section
   3.4). On a stream larger IP packets save CPU: 65535-byte packets cut
   the CPU per byte by 11 to 28 % (section 3.2). In datagrams, QUIC's
   datagram buffer at 256 KiB instead of 1 MiB: the same rate, and a
   quarter of the delay on slow paths.

8. **Control and data on one connection.** On a stream carrier with a
   send window twice the stream window: that keeps control messages prompt
   next to a bulk transfer (91 ms against 90 ms on an idle path), without
   the second handshake and second congestion control that a separate
   connection costs, and each TCP connection gets its own QUIC stream
   inside the one connection of the pair. That is not for speed: the rate
   and the sharing are the same as with one stream. It keeps a small
   exchange from waiting behind a bulk transfer (102 ms against 133 ms at
   the median, 111 against 178 ms at the 99th percentile). The carrier
   then has to sort packets by TCP connection, and the allowed number of
   streams per connection has to cover the TCP connections of a pair. In
   datagrams the bulk data is in no stream and takes no send window, so
   neither measure should be needed; that is inferred, not measured
   (section 4).

9. **Report what was found to the libraries' authors.** To the QUIC
   library: the limit on large stream windows, which decides the stream
   carrier; the coarse window updates that cost about 10 % on long paths;
   the send buffer that slows down with many small writes; the count of
   free room in the datagram buffer that is too large; the full-size
   datagrams dropped when the path's packet size shrinks, and the queued
   datagrams dropped then without a count; the detection of a shrunken
   path that fires on congestion loss; no slow-start exit on delay in its
   Cubic. To smoltcp: the fast retransmit lost when the device is busy,
   and SACK-based loss recovery. And from the two real machines
   (section 3.7): the connection task that does not send while packets
   keep arriving, and iroh's drop of a packet its socket is not ready for.
   Nothing has been sent yet. The defects are tracked as issues #1 to #8
   of this repository (label `upstream`); the improvements that are not
   defects (loss recovery in smoltcp, slow-start exit on delay, finer
   window updates) are not.

10. **Do not ship a stream carrier for bulk data on the QUIC library as it
    is.** Until issue #1 is fixed in a release or carried as a patch, a
    node that receives a fast transfer delays everything it sends itself
    on that connection, TCP's acknowledgements included. This holds for
    golem-p2p's streams today, not only for the proposed carrier, and it
    grows with the round trip and the rate. And raise the kernel's UDP
    socket buffer limits on nodes meant for fast paths (section 3.7).

**Order of work**, as far as it does not depend on the choice of carrier:

1. Waiting instead of dropping on the VPN's path, and the send budget and
   windows by role (items 1 to 3), the budget per pair of nodes and shared
   by its connections. Gain measured in the replica, with today's TCP
   stack and QUIC library: download from 7.5 to 28 MiB/s at 36 ms.
2. smoltcp 0.14 in the relay stack library (item 5).
3. Then either the QUIC library's window limit, which opens the stream
   carrier to the link's rate, or loss recovery in smoltcp and the
   conditions of item 4, which open the datagram carrier to it.

Not proposed: more connections or more streams per pair of nodes to gain
speed (item 8 is about waiting times and leaves the rate unchanged), BBR
as the congestion control, a datagram size that follows the path, and any
change to yagna or the exe unit before the measurements are in.
