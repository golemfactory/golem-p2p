# TCP over QUIC: goal and proposal

Status: proposal, 2026-12-14. Nothing here changes yagna or the exe unit. It
says what we want to achieve with TCP carried over golem-p2p, what the
measurements showed, what we still have to learn, and how the network
simulator is used to learn it.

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
smoltcp repairs such a burst only by timeouts of a second or more.

**With loss, only the stream with BBR is usable.** 1 Gbit/s link, 16 MiB
windows, BBR in QUIC, no congestion control in smoltcp:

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
* TCP in datagrams fails because of smoltcp's loss recovery, not because of
  datagrams as such: it keeps four out-of-order ranges, resends one segment
  per fast retransmit and otherwise waits a second and resends the whole
  window. An experimental patch with SACK-based recovery brought datagrams
  to the stream's rate at 0.1 % loss (100 MiB/s at 36 ms, 63 at 90 ms) but
  only to 3.2 and 1.2 MiB/s at 1 %, where the stream gives 90 and 57.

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
inferred for the real VPN, not measured there.

**What the old fork carries.** One fix over upstream 0.8.1, which upstream
has had since 0.13.1. An upgrade touches 38 lines in yagna and 164 in the
relay stack library, where the real work is.

## 4. What we do not know yet

* Whether the QUIC library's limit on large stream windows (section 3.1) can
  be fixed upstream, and what we do until then.
* Whether BBR is safe as the congestion control. It is what makes lossy
  paths usable, but its behaviour next to other traffic (other BBR flows,
  Cubic flows, control messages) is not measured, and at 90 ms it lost 3 to
  17 % of its own packets by overfilling the link's queue.
* How the Linux kernel's TCP behaves over the stream. On the VPN path only
  the requestor runs smoltcp; the other end is the kernel in the VM, and
  VM-to-VM traffic is kernel to kernel. Every run so far had smoltcp on
  both ends.
* Why the exchange between two providers next to a requestor's uploads was
  uneven, and whether it evens out over a longer time.
* TCP with jitter, reordering and 10 Gbit/s links; requests next to a bulk
  transfer under loss; windows set differently on the two ends with TCP on
  top; many idle TCP connections on one node.
* Runs were 12 s long, three per case. With BBR under loss, runs of the
  same case differ by up to 30 %, so smaller differences are not findings.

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
3.2), and step 7 for the old smoltcp (section 3.3):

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
8. Open: the Linux kernel's TCP on one end and on both ends of the stream,
   which is what the VPN path carries.

## 6. Proposal

These are directions that follow from the measurements. Each says what it
rests on. The open points of section 4 can still change them.

1. **Size windows by role.** The exe unit gets large windows by default
   (QUIC stream, connection and send windows, and the TCP buffers of its
   VPN stack), because it has one or a few connections. The requestor gets
   them configurable per application, from a small set of presets chosen by
   target throughput, each with a stated worst-case memory per connection.
   `docs/simulated-network.md`, section 8, has a first table of presets: 50
   Mbit/s (4 MB each way), 500 Mbit/s (24 MiB each way) and as fast as
   possible (64 MiB each way).

   A receive window limits what the other side may send. A large window on
   the exe unit therefore speeds up uploads to it, up to the requestor's
   send window: with a default requestor that is 106 MiB/s at 90 ms.
   Downloads to the requestor are limited by the requestor's own receive
   window, so a requestor that wants fast downloads has to raise its own
   setting.

   This needs the QUIC library fixed first (section 3.1). Without the fix
   the stream window has to stay at about 2 MiB.

   QUIC windows are ceilings and cost nothing while unused. The buffers of
   the user-space TCP stack are different: smoltcp allocates them in full
   per TCP connection. A preset therefore has to state its memory per TCP
   connection, and should be no larger than the path needs (11 MB fills
   1 Gbit/s at 90 ms); more only adds delay (section 3.2).

2. **Keep the windows consistent.** The TCP send buffer, the TCP receive
   buffer, the QUIC stream window and the QUIC send window each cap the
   same transfer. Raising one without the others buys nothing. Whatever
   sets them should set them together. Measured with TCP on top: a TCP
   buffer of half the stream window gives 58 % of the rate, and one of
   twice the stream window adds nothing.

3. **Carry control and data on one connection, with a send window twice the
   stream window.** That keeps control messages prompt next to a bulk
   transfer (91 ms against 90 ms on an idle path), without the second
   handshake and second congestion control that a separate connection
   costs. Measured for plain streams, and with TCP as the bulk traffic
   (section 3.2), where it also needs item 8.

4. **Do not drop between the TCP stack and a reliable carrier.** Where the
   carrier is a stream, the layer above should wait instead of dropping,
   because every drop there is repaired by TCP's retransmission timer.
   Measured with and without loss on the link (section 3.2): a dropping
   queue never helped, and with TCP buffers larger than the queue it
   reduced 111 MiB/s to less than 1. Larger TCP buffers and a dropping
   queue cannot be combined.

5. **Carry TCP in streams, not in datagrams.** With smoltcp the stream is
   as fast as plain QUIC on clean paths and the only usable carrier under
   loss (section 3.2). Datagrams would need a TCP stack with much better
   loss recovery than smoltcp has, and would still be behind at 1 % loss.

6. **Stop dropping first, then move the VPN to current smoltcp.** The
   comparison is done (section 3.3). The smoltcp version does not limit
   the VPN today, so an upgrade alone would not make it faster. The two
   versions differ only where packets are lost in front of TCP, and there
   0.14's one-second minimum timeout makes a dropping queue worse than it
   is with 0.8.1. So the order is: replace the dropping queue by waiting
   (item 4), which is independent of the version; then move to 0.14 when
   the relay stack library is reworked. 0.14 is the maintained version,
   has every fix the old fork carries, and is free of three defects that
   0.8.1 shows as soon as packets are lost in front of it. The cost is in
   the relay stack library, not in yagna.

7. **Report the stream window limit to the QUIC library's authors**, and
   the coarse window updates that cost about 10 % on long paths. Both are
   small changes there, and the first decides item 1. Two smaller findings
   belong in the same report (the slow send buffer with many small writes,
   and the dropped full-size datagrams), and one goes to smoltcp (the lost
   fast retransmit).

8. **Give each TCP connection its own QUIC stream** inside the one
   connection of the pair. This is not for speed: the rate and the sharing
   are the same as with one stream. It keeps a small exchange from waiting
   behind a bulk transfer (102 ms against 133 ms at the median, 111 against
   178 ms at the 99th percentile), and it halves the longest stall of a
   connection when many share a lossy path. The carrier then has to sort
   packets by TCP connection, and the allowed number of streams per
   connection has to cover the TCP connections of a pair.

9. **Run the TCP stack without its own congestion control when it rides on
   a stream.** QUIC's congestion control is the only one that sees the
   path. Which one QUIC should use is open: BBR is the only one that keeps
   a lossy path usable (10 to 300 times Cubic's rate), and it is not yet
   measured next to other traffic.

Not proposed: more connections or more streams per pair of nodes to gain
speed (item 8 is about waiting times and leaves the rate unchanged), a
change of the congestion control before BBR is measured next to
other traffic, and any change to yagna or the exe unit before the
measurements are in.
