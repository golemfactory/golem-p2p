# Linux's TCP over QUIC: measurements on the simulator

Status: 2026-12-15. Step 8 of the proposal (`tcp-over-quic-proposal.md`,
section 5): the Linux kernel's TCP on one end and on both ends of a
golem-p2p connection, which is what the VPN carries (the requestor runs
smoltcp, the provider's VM runs Linux, and VM-to-VM traffic is Linux on
both ends). The smoltcp figures quoted next to the kernel's are from
`tcp-over-quic-results.md` (smoltcp 0.14), `smoltcp-versions.md` (0.8.1 and
the VPN as shipped) and `datagram-carrier.md` (TCP in datagrams); the tool
is the `sim` mode of `smoltcp-experiments` with its `kernel` node type (its
README). The main case is the one the proposal is sized for: a clean path
under QUIC's Cubic. Random loss is secondary, QUIC's BBR a reference only.

**A defect in the tool, and what was measured again.** The first version
of the datagram ledger (section 5) made the loop of every node on a
datagram carrier summarise all the wait samples taken so far, on every
round of the loop; the cost grew through each run and slowed the datagram
carrier's nodes. It was found after 27 cells of table KD and fixed in
commit d6f4c8d (`PairLink::error`). The same commit made the datagram
carrier correct for noq's count of free room in its datagram send buffer,
which is 32 bytes too large per queued datagram (`send_room` in
`carrier.rs`). Table KD was planned again and measured from the start with
builds of that commit; the 27 cells and what was read from them are
discarded, and the one observation that rested only on them (QUIC's BBR
starving the ACK direction) was checked again (section 8: it holds).
Tables K1, K2 and K5 ran on the stream carriers, where the sampler does
not run, with builds of the commit before. One cell of each, run again
with the new builds (table KS, six runs each), shows the same picture
(section 9.1).

## 1. Summary

One TCP upload of 12 s on a clean path, QUIC's Cubic, large QUIC windows.
*Chosen* is the smoltcp configuration of `datagram-carrier.md` (0.14
without congestion control, 32 out-of-order ranges, the SACK-recovery
patch), *as is* smoltcp 0.14 without changes. TCP buffers sized to the
path (9, 15 and 22 MiB at 1 Gbit/s, 6 MiB at 100 Mbit/s; the kernel's
limits twice and four times that, section 2) unless marked. Steady MiB/s,
average in brackets (measured; section 4):

| pair | carrier | 36 ms | 90 ms | 150 ms | 100 Mbit/s, 90 ms |
|---|---|---|---|---|---|
| kernel to kernel | datagram | 107 (84.9) | 80.7 (54.6) | 72.3 (45.4) | 10.6 (9.28) |
| kernel to kernel | stream | 110 (81.1) | 101 (61.3) | 87.7 (54.8) | 10.8 (10.2) |
| chosen to kernel | datagram | 109 (104) | 106 (94.1) | 93.0 (79.3) | 10.8 (10.2) |
| kernel to chosen | datagram | 108 (90.2) | 108 (78.6) | 90.6 (61.0) | 10.1 (9.81) |
| as is to kernel | stream | 111 (107) | 110 (98.2) | 99.5 (85.5) | 11.1 (10.4) |
| kernel to as is | stream | 110 (90.7) | 109 (97.6) | 89.0 (59.2) | 11.1 (10.3) |
| kernel to kernel, the kernel's default buffers | datagram | 73.3 (60.2) | 31.6 (24.9) | 25.6 (18.9) | 10.6 (9.87) |
| kernel to kernel, the kernel's default buffers | stream | 73.3 (55.9) | 31.5 (28.9) | 28.6 (19.5) | 10.4 (9.95) |
| chosen to chosen (`datagram-carrier.md`, DR) | datagram | 109 (104) | 105 (95.2) | 93.6 (80.8) | |

* **With a smoltcp end the datagram carrier is as fast as the stream;
  kernel to kernel it falls behind at long round trips** (measured). At
  36 ms and at 100 Mbit/s every pair reaches the link on both carriers.
  At 90 and 150 ms kernel to kernel gets 80.7 and 72.3 MiB/s on datagrams
  against 101 and 87.7 on the stream: on datagrams the kernel's Cubic sees
  the one overflow of the link's queue in each run as loss, cuts its
  window twice, and grows back over about 20 s (the growth time from the
  source), longer than the run. On the stream QUIC repairs that overflow
  and the kernel never sees it.
* **The VM's default send buffer is the limit of a download from a VM on
  either carrier** (measured): `tcp_wmem` of 4 MiB gives a kernel sender
  73, 32 and 16 to 29 MiB/s at 36, 90 and 150 ms, datagram or stream.
* **The ledger: every loss on the clean path is in the link's queue**
  (measured; section 5). Nothing was dropped in the TUN device (10 000
  packets), the carrier, QUIC's send or receive buffer, in any clean run.
  A kernel sender hardly waits in QUIC's send buffer (path-sized buffers:
  median 0 ms, 99th percentile 1.3 to 10 ms at 1 Gbit/s); smoltcp without
  a controller keeps it full (median 9 ms).
* **What the kernel resends, and why** (measured). Kernel to kernel it
  resends exactly what the link's queue dropped, all by SACK recovery,
  without a timeout, a tail loss probe or a D-SACK in 24 runs. Towards
  smoltcp it resends 10 to 20 times as much, because smoltcp discards
  out-of-order segments beyond its ranges. New: chosen sending to a kernel
  resends 6.9 to 29.9 MiB per run that the kernel already holds, because
  the patch remembers only 32 reported ranges (cause read from the patch).
* **HyStart keeps the kernel's own start-up burst away** (measured): kernel
  to kernel resent 0.38, 1.91 and 2.40 MiB per run at 36, 90 and 150 ms,
  chosen to kernel 8.05, 17.1 and 31.3. The price is the start: at 90 ms
  HyStart ended slow start at 49 to 2 975 segments, and the average
  varied from 25.5 to 70.4 MiB/s.
* **Back-pressure: the TUN device never pushes back, so the device's queue
  length decides; waiting beats dropping** (measured; section 6). With a
  device queue of 500 or 1000 packets a kernel sender at 1 Gbit/s and
  90 ms got 4.9 to 11.9 MiB/s on either carrier, against 80.7 (datagrams)
  and 101 (stream) with 10 000; with 10 000 no device dropped anything on
  datagrams. Dropping in the carrier instead of waiting (`datagram-drop`)
  cost 91 to 99 % of the rate at a limit of 64 packets, and 78 % at 90 ms
  when only QUIC's full buffer drops (17.9 against 80.7 MiB/s). The place
  where the VM's packets wait for the carrier has to hold the kernel's
  bursts, which grow with its window: 10 000 packets did at 1 Gbit/s up
  to 150 ms on datagrams, 1000 did not (inferred from the replica).
* **TCP's round trip** (measured): on datagrams it stays near QUIC's
  (100 ms at 90 ms, kernel sender); on the stream a kernel sender fills
  QUIC's stream with what its window allows (170 ms at 90 ms, 468 ms at
  100 Mbit/s against 297 on datagrams). Neither TCP Small Queues nor
  autotuning prevents it: TSQ does not see the TUN device's queue, and
  autotuning grows the window to the buffer limits.
* **A slow reading application is TCP's own business on both carriers**
  (measured; section 7): read at 200 Mbit/s, every pair delivered 23.4
  to 23.8 MiB/s, the reader's rate, with no loss and no retransmission. A slow
  *carrier* below TCP is followed by a kernel sender (22.8 MiB/s, 42
  datagrams lost) and collapses chosen to kernel (1.39 MiB/s, 7 timeouts),
  as it does chosen to chosen.
* **Random loss (secondary)**: with QUIC's Cubic datagram and stream are
  alike (0.72 and 0.75 MiB/s at 0.1 % and 90 ms), the kernel repairs by
  SACK alone. With QUIC's BBR (reference) the stream is far ahead, and on
  a clean 90 ms path BBR still nearly stalls the datagram carrier in two
  runs of three through the ACK direction (section 8).

## 2. Method

**A kernel node.** `tcp.stack = "kernel"` (for all nodes, or `tcp-stack`
of one node) replaces a node's smoltcp by the kernel's TCP. The node owns
a TUN device in a network namespace of its own; the run's connections are
ordinary kernel sockets in that namespace, opened by a helper process (the
agent) that runs the same workload as a smoltcp node. `sim` reads the IP
packets the kernel sends out of the TUN device, sends each to the node
owning its destination address over the pair's carrier (on the lane of its
connection), and writes the packets that arrive into the device. The rest
of the tool (simulator, golem-p2p endpoints, carriers, workload, rates) is
the same as for smoltcp nodes, so a kernel node can talk to a smoltcp
node. The README of `smoltcp-experiments` describes it in full; in short:

* *Device.* A plain TUN device (`IFF_TUN`, no packet information, no
  virtio header, no offloads), one queue, made inside the namespace (never
  in the initial one), owned by the calling user. Every packet read from
  it is at most the MTU, and every packet written to it goes up the
  namespace's stack on its own, without GRO.
* *Attach order.* `kernel-netns.sh up` makes the namespace, the device,
  its address and brings it up before any process attaches to it. For each
  run the agent first checks the device's MTU and the address, opens the
  run's listening sockets, then attaches to the device (`TUNSETIFF` on a
  new descriptor) and passes the descriptor to `sim` with `SCM_RIGHTS`,
  closing its own copy. `sim` holds the device's only descriptor during
  the run and closes it at the end, which detaches it; the device stays,
  with its settings, for the next run.
* *Back-pressure.* With the `stream` and `datagram` carriers, a packet
  that finds its carrier queue full (256 KiB) is held, and the device is
  not read until there is room: the back-pressure is per device, not per
  peer as for a smoltcp node (each test here has one peer). The kernel
  sees it as a device whose queue is not drained (section 6 says what that
  does). `stream-drop` drops the packet instead, as for smoltcp, and so
  does the new `datagram-drop` carrier (below).
  Between the packets it writes into the device, `sim` reads the packets
  the kernel sent in answer (every fourth packet), as a network card's
  transmit queue is drained while it receives; without that, a burst of
  ACKs released a burst of data larger than the device's queue.
* *Workload.* The agent runs bulk transfers and request/response exchanges
  with the semantics of a smoltcp node, on tokio sockets, and reports the
  bytes received every 10 ms, from which `sim` computes the rates as for
  smoltcp. A sender stops writing at the end of its transfer, waits until
  its socket has nothing left to send (the kernel's figures are taken
  then), and closes its side.
* *Figures.* What the packets show is read at the device as for smoltcp
  (rates, stalls, RTT of the data, retransmissions counted by sequence).
  The sniffer's rules (`link.rs`) describe smoltcp's recovery, not Linux's
  SACK, RACK and tail loss probes, so for a kernel end it counts
  retransmissions and duplicate ACKs but classifies none as fast or as a
  timeout and emulates no RTO; its count of retransmitted segments agreed
  with the kernel's own in every run checked. The kernel's own figures come
  from TCP_INFO (sock_diag), sampled every 100 ms and at the end:
  retransmitted segments (`tcpi_total_retrans`), retransmission timeouts
  (`tcpi_total_rto`) and the time spent in them, D-SACK duplicates,
  congestion window, RTT, delivery rate; from the namespace's
  `/proc/net/netstat` (e.g. tail loss probes, `TcpExt.TCPLossProbes`;
  spurious timeouts, `TcpExt.TCPSpuriousRTOs`; SACK recoveries) and from
  the device (`tx_dropped`) and the queue discipline (drops, backlog
  sampled every 250 ms).
* *The datagram ledger.* For the datagram cells the report follows the
  data direction's packets from the sending TCP to the receiving one;
  section 5 says for each figure where it comes from and whether it is
  counted or inferred. New for this: the datagram carriers sample their
  counters every millisecond and report how long packets waited in the
  carrier and in QUIC's datagram send buffer (`datagram_wait`), and count
  datagrams read but discarded (`rx_discarded`). The carrier now counts a
  packet as handed to QUIC when it hands it over rather than at the end of
  each batch, which the waits need (no other effect).
* *`datagram-drop`.* A carrier added for this work: the datagram carrier
  without waiting. A packet that finds `carrier.queue` packets handed to
  QUIC and not yet sent, or no room for itself in QUIC's datagram send
  buffer, is dropped, as a device queue drops, and the stack is never
  refused or held. It answers whether the datagram carrier's
  waiting (instead of dropping) costs anything.
* *A slow reading application.* `transfer.N.read-rate` (new) makes the
  receiving application of a bulk transfer into a kernel node read no
  faster than the given rate, from its first byte on, in reads of at most
  a hundredth of a second's worth. Each read is scheduled after the one
  before at the rate; a reader that fell behind (no data to read) may
  catch up by at most 10 ms. The kernel then keeps the unread data
  and closes its receive window; this is TCP's own flow control from end
  to end. `carrier.read-rate` (from `datagram-carrier.md`) is a different
  slow reader: the receiving carrier, below TCP, takes datagrams from QUIC
  no faster than its rate.
* *CPU.* The kernel's TCP runs partly in the agent (the socket calls) and
  partly in `sim` (Linux processes a packet written into a TUN device in
  the writer's thread, so the receive path and the ACKs it sends are
  `sim`'s CPU time). *cores* is `sim`'s CPU time over wall time, as for
  smoltcp; *s/GiB all* adds both agents' CPU time.

**The namespaces.** `smoltcp-experiments/kernel-netns.sh` makes them and
holds every command that needs root; the tool itself never uses sudo. For
node K (0 and 1 here), `kernel-netns.sh up 2 --bin BIN --cpus 0,2,4,6,8,10,12,14`
runs:

    ip netns add gp2pkK
    ip netns exec gp2pkK ip link set lo up
    ip netns exec gp2pkK sysctl -qw net.ipv6.conf.all.disable_ipv6=1 net.ipv6.conf.default.disable_ipv6=1
    ip netns exec gp2pkK sysctl -qw net.ipv4.tcp_no_metrics_save=1
    ip netns exec gp2pkK ip tuntap add dev gp2pkK mode tun user UID group GID
    ip netns exec gp2pkK ip addr add 10.99.0.K+1/16 dev gp2pkK
    ip netns exec gp2pkK ip link set dev gp2pkK up
    ip netns exec gp2pkK sudo -u USER -- taskset -c 0,2,4,6,8,10,12,14 \
        BIN --threads 2 kernel-agent --device gp2pkK --socket DIR/gp2pkK.sock ...

Before each cell `matrix.py` runs `kernel-netns.sh set all defaults
SETTINGS`, which restores MTU 1500, queue length 500, the default queue
discipline (`tc qdisc del dev gp2pkK root`) and the initial namespace's
`tcp_rmem`, `tcp_wmem` and congestion control, then applies the cell's
settings with `ip link set dev gp2pkK mtu M txqueuelen Q`, `tc qdisc
replace dev gp2pkK root KIND` and `sysctl -qw net.ipv4.tcp_rmem=...` (all
inside the namespace). `kernel-netns.sh down` stops the agents and runs
`ip tuntap del` and `ip netns del`. Nothing in the initial namespace is
changed, no module is loaded.

**Kernel settings that differ from the default** (everything else is this
kernel's default; section 3 lists the ones that matter):

| setting | default | here |
|---|---|---|
| IPv6 in the namespaces | on | off (`disable_ipv6`; no effect on IPv4 TCP) |
| `net.ipv4.tcp_no_metrics_save` | 0 | 1: no run inherits ssthresh or RTT from the previous one |
| TUN `txqueuelen` | 500 | 10000 in every cell except those marked `tql500` or `tql1000` and K2's default-window cells; why: section 6 |
| `net.ipv4.tcp_wmem` | 4096 16384 4194304 | KD's `path` cells: maximum four times the path's size (9, 15, 22 and 6 MiB for the four links: 36, 60, 88 and 24 MiB), so that the sender can keep the path in flight (the send buffer holds the data in flight too, counted at its memory size, which is more than the payload); *raised* (`kbig`, 4096 16384 67108864) in K1 where marked and in K2's 16 MiB cells |
| `net.ipv4.tcp_rmem` | 4096 131072 33554432 | KD's `path` cells: maximum twice the path's size (the window is about half the buffer with these segments, section 3); *raised* (`kbig`, 4096 131072 67108864) in K1 where marked and in K2's 16 MiB cells |
| queue discipline | fq_codel | pfifo_fast in K5 (as in the VM) |
| MTU | 1500 | 1386 in K5 (1220 in `ship1220`); the datagram cells clamp the MSS to the run's MTU of 1161 on the sockets (`TCP_MAXSEG`) instead |
| congestion control | cubic | cubic (set on the sockets where `tcp.cc = "cubic"`; the same) |

**Conditions.** As in the results document: one run at a time, 2 tokio
worker threads (`run.threads=2`) plus 2 simulator threads, simulator spin
0, `sim` pinned to `taskset -c 0,2,4,6,8,10,12,14`, and the two agents
(2 worker threads each) pinned to the same CPUs. Each cell is three runs of
12 s (six in table KS), one TCP connection unless stated, each on a fresh
simulated network with fresh endpoints and new sockets. Figures are the
median of the runs, with the lowest and highest in brackets where they
differ. *Steady*,
*average* and *ramp* are defined as in the results document. Delays are
one way: 18, 45 and 75 ms give round trips of 36, 90 and 150 ms. MiB/s
are of TCP payload. Kernel counters are per run (the sender's unless
stated).

**Builds.** *Shipped* and *patched* as in the results document (patched:
noq 1.6.0 with noq-proto's gap limit raised, needed for stream windows
above about 2 MiB), and *smol* as in `datagram-carrier.md` (patched, plus
smoltcp 0.14.0 with the corrected SACK-recovery patch and the feature
`assembler-max-segment-count-32`, made as `smoltcp-experiments/patches/README.md`
says), all built with `--features kernel`. *Default windows*:
QUIC as shipped (stream window 1.25 MB, send window 10 MB), smoltcp
buffers 1.25 MB, shipped build. *16 MiB* and *32 MiB windows*: stream
window 16 (32) MiB, send window 64 (128) MiB, smoltcp buffers 16 (32) MiB,
patched build. The kernel's buffers are not set per socket: autotuning
within `tcp_rmem` and `tcp_wmem` decides them.

**Machine.** 13th Gen Intel Core i9-13900, 24 cores (8 performance cores
with two threads each, 16 efficiency cores), Linux 7.0 (Ubuntu's
generic build, `HZ=1000`), not otherwise loaded. Tables K1, K2 and K5
ran on builds of commit 47a12ec (which added the kernel node); tables KD,
KS and K5X on builds of commit d6f4c8d with the slow reader of this
version added (it acts only in the cells that set it). Rust 1.96.0,
release builds.

**Controls.** The two smoltcp cells of table A run again with the kernel
build give the published figures: `A-stream-def-1g-r90-bm` 11.4 MiB/s
(11.4-11.4) steady against 11.4 (11.3-11.4) published, and
`A-stream-large-1g-r90-bm` 111 (111-111) against 111 (average 99.0
against 98.8, TCP RTT 269 ms in both). Building with the feature changes
nothing for smoltcp nodes. CPU was 0.41 and 1.61 cores against 0.34 and
1.57 published; CPU figures are compared within this document only.

**Repetition.** Every cell is one command line, run with `--repeat 3
--label ID`; `matrix.py cells K1` lists the cells of table K1 with the
namespace settings of each, `matrix.py run K1 ...` applies them and runs
the table (README, "The measurement matrix"). Table KS uses `--repeat 6`.

## 3. The kernel's TCP: what it has and what it is set to

Before the measurements. *Measured* means read on this machine (its
`/proc/sys`, the kernel's build configuration, the namespaces' own values
as the agents report them in every run, the device's settings); *source*
means read from the kernel's or ya-runtime-vm's source or documentation,
not tested here.

| question | answer | how known |
|---|---|---|
| Congestion control without loading a module | `reno` and `cubic` (default `cubic`). BBR is a module (`CONFIG_TCP_CONG_BBR=m`) and not loaded, so only Cubic is measured; `tcp.cc = "reno"` is used once (a test) | measured |
| `tcp_rmem`, `tcp_wmem` per namespace | yes; a new namespace starts with the initial namespace's values, and changing them in a `gp2pk` namespace leaves the initial namespace's unchanged | measured (the agents' reports; the initial namespace read before and after) |
| Their defaults | `tcp_rmem` 4096 131072 33554432 (autotuning up to 32 MiB), `tcp_wmem` 4096 16384 4194304 (4 MiB). `net.core.rmem_max`/`wmem_max` (4 MiB) limit only `SO_RCVBUF`/`SO_SNDBUF`, which the agent does not set. The kernel sets both maxima at boot, the smaller of a fixed value and about 1/128 of the memory | measured; the last two points source |
| The receive window against the buffer | about 0.48 of `tcp_rmem`'s maximum with the datagram carrier's segments (1 109 bytes of payload): 14.4 MiB with 30 MiB; about 0.62 with the stream's (1 448): 18.75 MiB with 30 MiB. The kernel offers the share of its buffer that payload is of the memory a received packet takes | measured (the receivers' largest advertised window in table KD); the reason source |
| SACK, D-SACK | on (`tcp_sack`, `tcp_dsack` 1) | measured |
| RACK | on (`tcp_recovery` 1: loss detection by time, not by three duplicate ACKs) | measured |
| Tail loss probes | on (`tcp_early_retrans` 3) | measured; counted as `TcpExt.TCPLossProbes` |
| F-RTO (detects spurious timeouts) | on (`tcp_frto` 2) | measured |
| Minimum RTO | 200 ms (`tcp_rto_min_us` 200000; maximum 120 s) | measured |
| Delayed ACK | 40 ms at least, adapted to the arrival rate; ACK at once on out-of-order data | source |
| Queue discipline | `fq_codel` (`net.core.default_qdisc`, set by the distribution); `pfifo`, `pfifo_fast` and `noqueue` built in; `fq` is a module (`=m`), not loaded, so not measured | measured |
| Device queue (`txqueuelen`) | 500 for a TUN device | measured |
| TCP Small Queues limit | `tcp_limit_output_bytes` 4 MiB | measured |
| Pacing | none with Cubic: no `fq`, and TCP paces by itself only for a controller that asks for it (BBR) | source |
| ECN | not used between the nodes (`tcp_ecn` 2: accepted, never asked for) | measured (setting) |
| Offloads | none: the TUN device has no virtio header (`vnet_hdr off`), so TCP segments in software before the device and every packet read is at most the MTU; packets written go up the stack one by one, without GRO | measured (device flags, packet sizes); the GRO point source |

**The VM's kernel** (read from ya-runtime-vm at 583af00, not run): Alpine's
`linux-virt` 6.18.60. The guest image ships only the modules it lists
(virtio-net, tun, vsock, file systems): no `tcp_bbr`, `sch_fq` or
`sch_fq_codel`, so the VM runs Cubic and, with no default set, the queue
discipline `pfifo_fast` with `txqueuelen` 1000. The guest init sets only
`net.core.rmem_default`/`wmem_default` (1 MiB) and `rmem_max`/`wmem_max`
(2 MiB), none of which a TCP socket uses unless it sets its buffer itself.
The device is OpenVMM's virtio-net: one queue pair of 256 descriptors, no
checksum or segmentation offload offered (the guest segments in software,
as here), and its transmit side completes every frame at once, copying it
into an unbounded queue in the host process. The VPN interface's MTU is
1220 (`VPN_MTU`); the requestor's smoltcp has 1386, so both ends send
segments of 1180 bytes (the replica of section 9.4 uses 1386, as
`smoltcp-versions.md` did, and 1220 in table K5X).

## 4. KD: the datagram carrier against the stream, one connection

One TCP upload of 12 s on a clean link: 1 Gbit/s with its 4 MiB queue at
36, 90 and 150 ms, and 100 Mbit/s with a 4 MiB queue at 90 ms. Large QUIC
windows (stream window 32 MiB, send window 128 MiB, build *patched*),
QUIC's Cubic. On the datagram carrier five pairs: kernel to kernel; the
kernel with *chosen* at the other end (`datagram-carrier.md`: smoltcp
0.14.0 without congestion control, 32 out-of-order ranges and the
corrected SACK-recovery patch; build *smol*), in both directions; and the
kernel with smoltcp 0.14.0 *as is* at the other end, in both directions,
as the reference. On the stream carrier kernel to kernel and the kernel
with smoltcp 0.14.0 as is (the stream's configuration in
`tcp-over-quic-results.md`) in both directions. The TCP buffers either
*sized to the path* (smoltcp 9, 15, 22 and 6 MiB for the four links, the
rule of `datagram-carrier.md`: bandwidth × round trip plus the link's
queue; the kernel's `tcp_rmem` up to twice that and `tcp_wmem` up to four
times, section 2) or the kernel's *defaults* (`tcp_rmem` up to 32 MiB,
`tcp_wmem` up to 4 MiB) with smoltcp at 32 MiB as in table DR. TUN queues
of 10 000 packets.

One cell (`KD-dgram-k2k-path-1g-r90`; namespaces: `kernel-netns.sh set all
defaults txqueuelen=10000 rmem=4096,131072,31457280
wmem=4096,16384,62914560`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set carrier.kind=datagram --set tcp.buffer=15MiB --set run.series=true \
        --set tcp.stack=kernel --repeat 3

`--set node.1.tcp-stack=kernel` instead of `--set tcp.stack=kernel` makes
the receiver the only kernel node, `node.0` the sender; chosen adds `--set
tcp.sack-recovery=true` and runs the build *smol*; the stream carrier drops
`carrier.kind`; the 100 Mbit/s cells set `network.rate=100mbit`.
`matrix.py cells KD` lists every cell with its namespace settings.

Steady MiB/s; *smoltcp both ends* is table DR of `datagram-carrier.md`
(1 Gbit/s only; its 32 MiB rows beside *default*):

| RTT ms | link | buffers | datagram: kernel to kernel | datagram: chosen to kernel | datagram: kernel to chosen | datagram: as is to kernel | datagram: kernel to as is | stream: kernel to kernel | stream: as is to kernel | stream: kernel to as is | smoltcp both ends: stream | chosen |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 9 MiB | 107 | 109 | 108 | 109 | 108 | 110 | 111 | 110 | 111 | 109 |
| 36 | 1 Gbit/s | default | 73.3 | 109 | 73.5 | 109 (72.4-109) | 73.4 | 73.3 | 111 | 73.5 | 111 | 108 |
| 90 | 1 Gbit/s | 15 MiB | 80.7 (45.2-82.4) | 106 | 108 (102-108) | 97.2 (89.2-107) | 108 | 101 (85.9-110) | 110 | 109 | 109 | 105 |
| 90 | 1 Gbit/s | default | 31.6 | 108 | 31.7 | 108 | 31.2 (29.2-31.3) | 31.5 | 111 | 31.7 | 111 | 108 |
| 150 | 1 Gbit/s | 22 MiB | 72.3 | 93.0 | 90.6 | 81.0 (77.6-107) | 81.2 | 87.7 | 99.5 | 89.0 (78.8-98.8) | 88.4 | 93.6 |
| 150 | 1 Gbit/s | default | 25.6 (24.8-26.8) | 103 | 19.9 (18.7-20.6) | 102 | 16.1 (15.9-19.8) | 28.6 (26.8-29.5) | 96.4 (94.5-111) | 23.7 | 87.5 | 108 |
| 90 | 100 Mbit/s | 6 MiB | 10.6 | 10.8 | 10.1 | 10.8 | 10.8 | 10.8 | 11.1 | 11.1 | - | - |
| 90 | 100 Mbit/s | default | 10.6 | 10.8 | 10.6 | 8.67 (8.41-10.8) | 9.01 (8.52-10.8) | 10.4 | 11.1 | 10.9 | - | - |

Average MiB/s over the 12 s:

| RTT ms | link | buffers | datagram: kernel to kernel | datagram: chosen to kernel | datagram: kernel to chosen | datagram: as is to kernel | datagram: kernel to as is | stream: kernel to kernel | stream: as is to kernel | stream: kernel to as is | smoltcp both ends: stream | chosen |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 9 MiB | 84.9 | 104 | 90.2 | 84.8 | 88.9 | 81.1 | 107 | 90.7 (85.1-98.1) | 107 | 104 |
| 36 | 1 Gbit/s | default | 60.2 (59.6-65.2) | 94.9 | 65.8 | 77.1 (41.4-77.2) | 63.3 | 55.9 | 107 | 65.1 | 107 | 103 |
| 90 | 1 Gbit/s | 15 MiB | 54.6 (25.5-70.4) | 94.1 | 78.6 (69.8-78.7) | 74.6 (66.0-75.6) | 76.1 (75.7-84.4) | 61.3 (49.5-81.9) | 98.2 | 97.6 | 98.1 | 95.2 |
| 90 | 1 Gbit/s | default | 24.9 (22.4-25.9) | 93.8 (88.8-94.2) | 28.6 | 75.9 | 26.4 (25.4-28.3) | 28.9 | 99.9 | 29.0 | 98.8 | 91.7 |
| 150 | 1 Gbit/s | 22 MiB | 45.4 | 79.3 | 61.0 | 64.1 (63.5-70.3) | 57.0 | 54.8 | 85.5 | 59.2 (56.7-68.6) | 73.1 | 80.8 |
| 150 | 1 Gbit/s | default | 18.9 (18.8-21.6) | 86.2 | 18.4 | 86.1 | 16.4 (16.4-18.2) | 19.5 (19.1-20.3) | 84.1 (83.6-90.7) | 20.6 | 73.1 | 82.8 |
| 90 | 100 Mbit/s | 6 MiB | 9.28 | 10.2 | 9.81 | 10.2 (7.42-10.2) | 9.56 | 10.2 | 10.4 | 10.3 | - | - |
| 90 | 100 Mbit/s | default | 9.87 | 10.3 | 9.98 | 8.33 (8.20-10.3) | 9.09 (8.97-9.98) | 9.95 | 10.5 | 10.1 | - | - |

Per cell: the datagrams (stream: QUIC packets) the link's queue dropped,
the sender's retransmitted segments and the bytes resent (counted at the
sender's device), its retransmission timeouts, the kernel sender's SACK
recoveries (`TcpExt.TCPSackRecovery`) and the window at which HyStart ended
its slow start (0 if it did not), TCP's RTT of the data (median and 99th
percentile) and QUIC's own RTT (median):

| cell | steady | average | ramp s | link drops | retx | resent MiB | timeouts | SACK recoveries | HyStart exit, segments | TCP RTT p50 / p99 ms | QUIC RTT p50 ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| dgram-k2k-path-1g-r36 | 107 | 84.9 | 3.40 (3.00-3.50) | 366 (352-382) | 364 (352-381) | 0.38 (0.37-0.40) | 0 | 2 (1-2) | 97 (84-160) | 62.0 / 106 (74.1-106) | 58.2 |
| dgram-k2k-path-1g-r90 | 80.7 (45.2-82.4) | 54.6 (25.5-70.4) | 6.00 (3.00-9.60) | 1809 (1798-1837) | 1808 (1796-1835) | 1.91 | 0 | 2 | 579 (49-2975) | 99.8 (94.0-102) / 216 (216-229) | 90.6 |
| dgram-k2k-path-1g-r150 | 72.3 | 45.4 | 8.00 | 2270 (1939-2758) | 2270 (1936-2755) | 2.40 (2.05-2.91) | 0 | 2 | 1286 (1199-1288) | 151 / 341 | 150 |
| dgram-k2k-path-100m-r90 | 10.6 | 9.28 | 3.20 (2.70-3.40) | 220 (218-220) | 220 (217-220) | 0.23 | 0 | 1 | 328 (296-328) | 297 (285-302) / 814 | 260 (241-264) |
| dgram-c2k-path-1g-r36 | 109 | 104 | 1.20 | 1104 (1078-1110) | 7530 (7435-7654) | 8.05 | 0 | - | - | 64.5 / 80.3 | 54.3 |
| dgram-c2k-path-1g-r90 | 106 | 94.1 | 2.30 | 1066 (1038-1080) | 15994 (12083-16485) | 17.1 (12.9-17.6) | 0 | - | - | 106 (104-115) / 225 | 92.7 (92.1-100) |
| dgram-c2k-path-1g-r150 | 93.0 | 79.3 | 3.40 (3.10-3.50) | 1317 (1282-1494) | 29312 (14946-30617) | 31.3 (16.0-32.7) | 0 | - | - | 174 / 361 (354-496) | 151 |
| dgram-c2k-path-100m-r90 | 10.8 | 10.2 | 1.30 | 0 | 0 | 0.00 | 0 | - | - | 354 / 354 | 349 |
| dgram-k2c-path-1g-r36 | 108 | 90.2 | 2.80 (2.40-2.90) | 367 (361-367) | 5717 (5666-5722) | 6.11 | 0 | 2 | 168 (163-321) | 62.0 / 88.6 (85.2-90.4) | 58.5 |
| dgram-k2c-path-1g-r90 | 108 (102-108) | 78.6 (69.8-78.7) | 4.70 (4.70-5.70) | 632 (626-638) | 11396 (11178-11457) | 12.2 | 0 | 1 | 1260 (645-1291) | 104 / 122 | 97.1 (92.8-97.7) |
| dgram-k2c-path-1g-r150 | 90.6 | 61.0 | 6.70 | 944 (943-950) | 17782 (17614-17890) | 19.0 | 0 | 1 | 2512 (2504-2555) | 151 / 184 | 150 |
| dgram-k2c-path-100m-r90 | 10.1 | 9.81 | 1.20 | 219 | 3808 (3797-3817) | 4.07 | 0 | 1 | 1274 (1254-1285) | 334 / 432 | 327 |
| dgram-a2k-path-1g-r36 | 109 | 84.8 | 2.20 (2.20-3.60) | 1099 (1092-1118) | 16363 (16312-16380) | 17.5 | 2 | - | - | 64.5 / 80.3 | 54.3 |
| dgram-a2k-path-1g-r90 | 97.2 (89.2-107) | 74.6 (66.0-75.6) | 3.20 (3.00-5.60) | 1064 (1063-1218) | 26660 (24046-27000) | 28.5 (25.7-28.9) | 2 | - | - | 104 / 134 | 92.3 |
| dgram-a2k-path-1g-r150 | 81.0 (77.6-107) | 64.1 (63.5-70.3) | 4.00 (2.40-4.50) | 1570 (1359-1605) | 39951 (39918-39991) | 42.7 | 2 | - | - | 181 / 243 (208-243) | 159 (151-164) |
| dgram-a2k-path-100m-r90 | 10.8 | 10.2 (7.42-10.2) | 1.30 (1.20-1.30) | 0 (0-839) | 0 (0-10556) | 0.00 (0.00-11.3) | 0 (0-2) | - | - | 384 (361-441) / 384 (361-527) | 358 (334-380) |
| dgram-k2a-path-1g-r36 | 108 | 88.9 | 2.80 | 365 (360-367) | 8779 (7154-9119) | 9.39 (7.65-9.75) | 0 | 2 | 165 (160-167) | 62.0 / 69.9 | 58.1 |
| dgram-k2a-path-1g-r90 | 108 | 76.1 (75.7-84.4) | 4.70 (3.50-4.70) | 629 (625-631) | 12890 (12889-12892) | 13.8 | 0 | 1 | 1267 (1241-2554) | 104 / 122 | 95.7 (95.6-101) |
| dgram-k2a-path-1g-r150 | 81.2 | 57.0 | 6.40 | 936 (926-945) | 19269 (19160-19326) | 20.6 | 0 | 1 | 2540 (2375-2592) | 151 / 184 | 150 |
| dgram-k2a-path-100m-r90 | 10.8 | 9.56 | 1.30 | 220 (219-221) | 4423 (4416-4458) | 4.73 | 0 | 1 | 2518 (2507-2556) | 369 / 424 | 358 |
| stream-k2k-path-1g-r36 | 110 | 81.1 | 4.10 | 1332 (1156-1644) | 0 | 0.00 | 0 | 0 | 28 | 104 / 127 (124-140) | 48.8 |
| stream-k2k-path-1g-r90 | 101 (85.9-110) | 61.3 (49.5-81.9) | 6.90 (4.50-8.00) | 2193 (2086-3068) | 0 | 0.00 | 0 | 0 | 328 (168-1288) | 170 (160-170) / 302 (291-315) | 93.8 (91.1-98.1) |
| stream-k2k-path-1g-r150 | 87.7 | 54.8 | 7.80 | 2902 (2808-5391) | 0 | 0.00 | 0 | 0 | 1284 (1248-1285) | 167 / 496 | 150 |
| stream-k2k-path-100m-r90 | 10.8 | 10.2 | 1.30 (1.20-2.60) | 207 (205-210) | 0 | 0.00 | 0 | 0 | 1274 (326-1286) | 468 (321-487) / 783 | 354 (290-357) |
| stream-a2k-path-1g-r36 | 111 | 107 | 0.90 | 1119 (1101-1144) | 0 | 0.00 | 0 | - | - | 81.9 / 119 | 54.5 |
| stream-a2k-path-1g-r90 | 110 | 98.2 | 1.90 | 1308 (1240-1347) | 0 | 0.00 | 0 | - | - | 137 / 234 | 92.6 |
| stream-a2k-path-1g-r150 | 99.5 | 85.5 | 2.90 (2.80-3.00) | 1762 (1498-1770) | 0 | 0.00 | 0 | - | - | 200 / 369 | 152 |
| stream-a2k-path-100m-r90 | 11.1 | 10.4 | 1.20 (1.20-1.30) | 377 (247-1212) | 0 | 0.00 | 0 | - | - | 548 / 899 (881-935) | 339 |
| stream-k2a-path-1g-r36 | 110 | 90.7 (85.1-98.1) | 3.10 (2.20-3.70) | 1132 (1124-1135) | 0 | 0.00 | 0 | 0 | 94 (37-339) | 81.9 / 122 | 49.7 (48.8-51.5) |
| stream-k2a-path-1g-r90 | 109 | 97.6 | 1.90 | 1040 (1040-1052) | 0 | 0.00 | 0 | 0 | 0 | 137 / 225 | 93.3 |
| stream-k2a-path-1g-r150 | 89.0 (78.8-98.8) | 59.2 (56.7-68.6) | 6.20 (5.40-7.70) | 2340 (2317-2380) | 5444 (0-15683) | 7.58 (0.00-21.8) | 0 | 1 (0-1) | 2493 (1282-2509) | 157 (154-174) / 477 (458-487) | 150 |
| stream-k2a-path-100m-r90 | 11.1 | 10.3 | 1.30 | 251 (229-252) | 1 | 0.00 | 0 | 0 | 2524 (2432-2544) | 516 / 847 | 361 |
| dgram-k2k-kdef-1g-r36 | 73.3 | 60.2 (59.6-65.2) | 3.10 (2.20-3.20) | 0 | 0 | 0.00 | 0 | 0 | 98 (86-302) | 42.6 / 53.0 | 43.4 |
| dgram-k2k-kdef-1g-r90 | 31.6 | 24.9 (22.4-25.9) | 4.60 (3.80-5.60) | 0 | 0 | 0.00 | 0 | 0 | 502 (287-627) | 99.8 / 119 | 99.0 |
| dgram-k2k-kdef-1g-r150 | 25.6 (24.8-26.8) | 18.9 (18.8-21.6) | 5.60 (3.80-5.80) | 366 (226-595) | 366 (226-595) | 0.39 (0.24-0.63) | 0 | 1 | 1288 (1284-2560) | 164 / 302 (225-302) | 154 (153-166) |
| dgram-k2k-kdef-100m-r90 | 10.6 | 9.87 | 1.30 (1.30-1.60) | 176 (121-210) | 176 (121-210) | 0.19 (0.13-0.22) | 0 | 1 | 1066 (644-1215) | 274 (258-274) / 477 | 260 |
| dgram-c2k-kdef-1g-r36 | 109 | 94.9 | 2.40 | 10882 (10731-10908) | 29035 (28659-32006) | 31.0 (30.6-34.2) | 1 | - | - | 65.8 / 72.7 | 55.1 |
| dgram-c2k-kdef-1g-r90 | 108 | 93.8 (88.8-94.2) | 2.30 (2.30-2.50) | 1973 (1970-2109) | 17998 (13837-18704) | 19.2 (14.8-20.0) | 0 | - | - | 106 / 170 (167-225) | 92.5 |
| dgram-c2k-kdef-1g-r150 | 103 | 86.2 | 2.50 | 0 | 0 | 0.00 | 0 | - | - | 151 / 192 (192-225) | 150 |
| dgram-c2k-kdef-100m-r90 | 10.8 | 10.3 | 1.20 | 0 (0-453) | 0 (0-5213) | 0.00 (0.00-5.57) | 0 | - | - | 407 (369-449) / 407 (369-954) | 368 (342-406) |
| dgram-k2c-kdef-1g-r36 | 73.5 | 65.8 | 2.10 (2.10-2.50) | 0 | 0 | 0.00 | 0 | 0 | 312 (166-332) | 41.8 / 51.9 | 43.0 |
| dgram-k2c-kdef-1g-r90 | 31.7 | 28.6 | 2.40 | 0 | 0 | 0.00 | 0 | 0 | 1250 (1233-1273) | 97.8 / 115 | 99.6 |
| dgram-k2c-kdef-1g-r150 | 19.9 (18.7-20.6) | 18.4 | 2.10 | 642 (461-729) | 6056 (6013-6744) | 6.47 (6.43-7.21) | 0 | 1 | 2534 (2405-2548) | 164 / 184 | 157 |
| dgram-k2c-kdef-100m-r90 | 10.6 | 9.98 | 1.30 | 133 (102-204) | 133 (102-204) | 0.14 (0.11-0.22) | 0 | 1 | 1281 (1233-2570) | 274 (274-302) / 496 | 262 (261-285) |
| dgram-a2k-kdef-1g-r36 | 109 (72.4-109) | 77.1 (41.4-77.2) | 4.40 (4.40-8.30) | 11072 (11047-11436) | 27881 (27856-39565) | 29.8 (29.8-42.3) | 2 (2-3) | - | - | 64.5 (64.5-68.5) / 72.7 | 56.0 (52.5-56.7) |
| dgram-a2k-kdef-1g-r90 | 108 | 75.9 | 3.30 | 1978 (1977-1979) | 29076 (29060-29077) | 31.1 | 2 | - | - | 106 / 134 | 92.7 |
| dgram-a2k-kdef-1g-r150 | 102 | 86.1 | 2.50 | 0 | 0 | 0.00 | 0 | - | - | 151 / 216 (208-225) | 150 |
| dgram-a2k-kdef-100m-r90 | 8.67 (8.41-10.8) | 8.33 (8.20-10.3) | 1.20 (1.10-1.30) | 146 (0-613) | 10934 (0-11914) | 11.7 (0.00-12.7) | 2 (0-2) | - | - | 449 (354-477) / 537 (354-537) | 352 |
| dgram-k2a-kdef-1g-r36 | 73.4 | 63.3 | 2.50 (2.10-2.60) | 0 | 0 | 0.00 | 0 | 0 | 163 (162-321) | 41.8 / 49.9 (49.9-53.0) | 40.9 (40.1-42.6) |
| dgram-k2a-kdef-1g-r90 | 31.2 (29.2-31.3) | 26.4 (25.4-28.3) | 2.40 (2.30-3.50) | 0 (0-52) | 0 (0-4863) | 0.00 (0.00-5.20) | 0 | 0 (0-1) | 1255 (653-1257) | 97.8 / 115 | 99.7 |
| dgram-k2a-kdef-1g-r150 | 16.1 (15.9-19.8) | 16.4 (16.4-18.2) | 2.00 (2.00-2.10) | 532 (432-616) | 6244 (5802-6436) | 6.67 (6.20-6.88) | 0 (0-1) | 1 | 2526 (2513-2547) | 164 / 184 | 154 |
| dgram-k2a-kdef-100m-r90 | 9.01 (8.52-10.8) | 9.09 (8.97-9.98) | 1.30 (1.10-1.30) | 173 (101-193) | 2609 (113-2689) | 2.79 (0.12-2.87) | 0 | 1 | 1282 (634-2559) | 269 (253-302) / 415 (415-506) | 251 (238-273) |
| stream-k2k-kdef-1g-r36 | 73.3 | 55.9 | 3.80 | 0 | 0 | 0.00 | 0 | 0 | 28 | 42.6 / 53.0 | 43.5 |
| stream-k2k-kdef-1g-r90 | 31.5 | 28.9 | 2.20 | 0 | 0 | 0.00 | 0 | 0 | 1285 (1275-1288) | 99.8 / 117 | 100 |
| stream-k2k-kdef-1g-r150 | 28.6 (26.8-29.5) | 19.5 (19.1-20.3) | 7.00 (5.30-7.10) | 379 (364-554) | 0 | 0.00 | 0 | 0 | 648 (647-1288) | 164 / 243 (234-391) | 152 |
| stream-k2k-kdef-100m-r90 | 10.4 | 9.95 | 1.20 | 1546 (1419-1556) | 0 | 0.00 | 0 | 0 | 1273 (1270-1280) | 297 / 798 | 257 |
| stream-a2k-kdef-1g-r36 | 111 | 107 | 1.00 (0.90-1.00) | 8654 (8490-9526) | 0 | 0.00 | 0 | - | - | 184 / 196 (192-204) | 54.8 |
| stream-a2k-kdef-1g-r90 | 111 | 99.9 | 1.90 | 6664 (6054-7236) | 0 | 0.00 | 0 | - | - | 184 / 279 (274-309) | 102 (99.7-109) |
| stream-a2k-kdef-1g-r150 | 96.4 (94.5-111) | 84.1 (83.6-90.7) | 2.60 (2.50-3.10) | 374 (341-576) | 0 | 0.00 | 0 | - | - | 188 (184-208) / 347 | 150 (150-160) |
| stream-a2k-kdef-100m-r90 | 11.1 | 10.5 | 1.20 | 479 (409-630) | 0 | 0.00 | 0 | - | - | 1834 / 2148 (1834-2148) | 342 |
| stream-k2a-kdef-1g-r36 | 73.5 | 65.1 | 2.30 (1.80-2.30) | 0 | 0 | 0.00 | 0 | 0 | 188 (177-342) | 41.8 / 51.9 (48.0-51.9) | 42.8 (37.9-44.2) |
| stream-k2a-kdef-1g-r90 | 31.7 | 29.0 | 1.40 (1.40-2.10) | 0 | 0 | 0.00 | 0 | 0 | 0 (0-1213) | 99.8 / 115 | 100 |
| stream-k2a-kdef-1g-r150 | 23.7 | 20.6 | 2.70 | 596 (461-761) | 0 | 0.00 | 0 | 0 | 2536 (2532-2545) | 160 / 361 (212-361) | 156 |
| stream-k2a-kdef-100m-r90 | 10.9 | 10.1 | 1.30 (1.20-1.30) | 1448 (892-1539) | 0 | 0.00 | 0 | 0 | 2456 (1279-2494) | 376 (297-384) / 864 (830-881) | 278 (258-285) |

No kernel sender had a tail loss probe or a D-SACK in any clean datagram
run; on the stream three runs had one or two loss probes. One run of
`KD-dgram-k2a-kdef-1g-r150` had a timeout.

The median runs kernel to kernel at 90 ms, per second: datagrams the
link's queue dropped, QUIC's congestion events and window (data
direction), the kernel sender's window (segments) and smoothed RTT, the
rate:

| cell |  | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| dgram-k2k-path-1g-r90 | link drops | 0 | 0 | 0 | 0 | 1837 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
|  | QUIC congestion events | 0 | 0 | 0 | 0 | 393 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
|  | QUIC cwnd MiB | 1.78 | 6.58 | 19.8 | 28.7 | 14.6 | 14.6 | 14.6 | 14.6 | 14.9 | 15.3 | 15.6 | 15.8 |
|  | kernel cwnd | 109 | 3641 | 6231 | 9983 | 6714 | 6732 | 6958 | 7151 | 7315 | 7453 | 7566 | 7657 |
|  | kernel sRTT ms | 97 | 90 | 91 | 103 | 91 | 91 | 93 | 100 | 91 | 101 | 99 | 91 |
|  | MiB/s | 2.45 | 40.2 | 65.8 | 98.9 | 76.0 | 76.8 | 76.0 | 76.4 | 81.3 | 78.8 | 83.7 | 88.2 |
| stream-k2k-path-1g-r90 | link drops | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 2112 | 81 | 0 | 0 | 0 |
|  | QUIC congestion events | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 205 | 248 | 0 | 0 | 0 |
|  | QUIC cwnd MiB | 0.85 | 3.96 | 6.82 | 12.3 | 18.8 | 26.4 | 37.3 | 17.1 | 12.0 | 12.0 | 12.0 | 12.3 |
|  | kernel cwnd | 98 | 494 | 805 | 1312 | 2137 | 3481 | 5670 | 9397 | 12369 | 14256 | 14256 | 14256 |
|  | kernel sRTT ms | 98 | 100 | 95 | 99 | 91 | 92 | 90 | 113 | 148 | 170 | 170 | 170 |
|  | MiB/s | 2.08 | 6.73 | 11.0 | 17.8 | 29.1 | 47.4 | 85.0 | 95.6 | 96.0 | 110 | 110 | 110 |

* **The kernel's default send buffer caps a kernel sender on either carrier**
  (measured): 73.3 to 73.5, 31.2 to 31.7 and 16.1 to 28.6 MiB/s steady at 36,
  90 and 150 ms, the same on the datagram carrier as on the stream and against
  either receiver, without a single loss at 36 and 90 ms. Autotuning stopped
  at `tcp_wmem`'s maximum of 4 MiB in every run; in the second half of the
  runs the kernel then had 2 100 to 2 900 segments in flight at 36 and 90 ms
  and about 4 000 at 150 ms (2.3 to 4.4 MB). The VM image leaves `tcp_wmem` at
  that value (section 3), so this is the limit of a download from a VM
  whichever carrier carries it (inferred). On the 100 Mbit/s link 4 MiB is
  more than the path and every pair reaches the link (10.4 to 10.6). At 150 ms
  the link's queue overflowed once in every run with a kernel sender (226 to
  761 datagrams or packets; in the ninth to eleventh second in the median
  runs), with a third of the path in flight at most: in the median run kernel
  to kernel the queue held 1.7 to 3.2 MB in the seconds before, at an average
  of 27 MiB/s (measured). Nothing paces Cubic here (section 3), so the kernel
  sends what each burst of ACKs allows at once, and QUIC, whose window had
  grown to 45 MiB with nothing lost, passes it on faster than the link drains
  (inferred).
* **Sized to the path, a kernel sender reaches the link at 36 ms on both
  carriers; at 90 and 150 ms kernel to kernel falls behind on datagrams**
  (measured): steady 107 to 108 MiB/s on datagrams and 110 on the stream
  at 36 ms; at 90 ms kernel to kernel 80.7 (45.2-82.4) on datagrams
  against 101 (85.9-110) on the stream, at 150 ms 72.3 against 87.7. The
  kernel sending to smoltcp has no such gap (108 and 90.6 on datagrams,
  109 and 89.0 on the stream). The cause is the one loss burst of each run
  (next point): the kernel's Cubic cuts its window for it, by 30 % per SACK
  recovery, and kernel to kernel every run at 90 and 150 ms had two
  recoveries where kernel to smoltcp had one (measured; why, not
  investigated). After a cut Cubic grows back to its earlier window in
  about ∛(W·0.3/0.4) seconds, 20 s for the 10 000 to 13 000 segments
  here, and a second cut before that also lowers the window it aims for
  (fast convergence) (source). In the median run at 90 ms the window
  peaked at about 13 000 segments in the fifth second, was cut to 6 714
  and grew to 7 657 in the remaining 7 s, at 76 to 88 MiB/s (table above).
  At 36 ms the reduced window still covers the path (a round trip of 36 ms
  holds about 3 600 segments at 108 MiB/s), so the cut costs nothing
  there.
* **The average: a kernel sender starts slowly on both carriers**
  (measured): at 90 ms with path-sized buffers kernel to kernel averaged
  54.6 (25.5-70.4) MiB/s on datagrams and 61.3 (49.5-81.9) on the stream,
  chosen to kernel 94.1, and smoltcp as is to kernel on the stream 98.2.
  HyStart ended the kernel's slow start at 49 to 2 975 segments, after
  which Cubic's growth took 3 to 10 s to reach the link (in the slowest
  run 0 to 2 MiB/s for four seconds). This is K1's finding again; the
  carrier does not change it.
* **Every loss on the clean path is in the link's queue, in one burst**
  (measured; the ledger, section 5). Nothing was dropped in the TUN device (10
  000 packets), the carrier, QUIC's send buffer or the receiver's QUIC. With a
  kernel sender and path-sized buffers the burst comes when the kernel's
  window, which after slow start grows until something is lost, reaches the
  path and the link's 4 MiB queue: 7 200, 13 000 and 19 000 segments at 36, 90
  and 150 ms, close to the receive window. The queue then drops 220 to 2 270
  datagrams within one or two seconds (second 4 at 36 ms, 5 at 90 ms, 10 and
  11 at 150 ms in the median runs). QUIC's own window was larger (20 to 29
  MiB, noq's Cubic has no exit on delay) and did not hold the data back; QUIC
  took the same drops as the end of its slow start. On the stream carrier the
  same overflow drops 1 332 to 2 902 packets (medians), which QUIC repairs;
  the kernel sees only a longer round trip and its window stays at the receive
  window. With the default buffers the kernel's window stays below the path
  and nothing is lost at 36 and 90 ms. With a smoltcp sender (no congestion
  control) the burst is its window at the start, in the second second, as in
  `datagram-carrier.md`.
* **What the kernel resends, and why** (measured). Kernel to kernel it
  resent exactly what the link dropped (364 against 366 dropped at 36 ms,
  1 808 against 1 809 at 90, 2 270 against 2 270 at 150, 220 against 220
  at 100 Mbit/s; medians), all by SACK recovery (`TCPFastRetrans` equals
  `RetransSegs`), with no timeout, no tail loss probe and no D-SACK in any
  of the 24 runs. The kernel's recovery on datagrams is exact. Sending to
  smoltcp it resent 10 to 20 times what the link dropped (5 717 for 367 at
  36 ms, 11 396 for 632 at 90, 17 782 for 944 at 150, to chosen): smoltcp
  drops out-of-order segments beyond its ranges (32 for chosen, 4 as is),
  and the kernel has to send them again (the sniffer's count of
  out-of-order segments smoltcp did not take, 5 355, 10 770 and 16 842,
  makes up the difference).
* **Chosen sending to a kernel resends data the kernel has** (measured, cause
  read from the patch). Chosen to kernel resent 8.05, 17.1 and 31.3 MiB at 36,
  90 and 150 ms for 1 104, 1 066 and 1 317 datagrams lost, and 6.88, 15.9 and
  29.9 MiB of it arrived twice. The kernel kept every out-of-order segment (no
  `TCPOFODrop` or pruning in any run). The patch's scoreboard holds 32
  reported ranges and forgets the highest when it is full
  (`SACK_SCOREBOARD_LEN`), so after a burst of more than 32 holes it resends
  what the receiver reported beyond them. Against a smoltcp receiver, which
  itself keeps only 32 ranges, that costs nothing extra; against a kernel it
  is the whole surplus. It costs no rate here (109, 106 and 93.0 MiB/s steady,
  chosen to chosen 109, 105 and 93.6). As is to kernel resent 17.5 to 42.7 MiB
  with two timeouts per run, as smoltcp to smoltcp does.
* **HyStart keeps the kernel's own burst away; QUIC's overshoot remains**
  (measured). Resent bytes with path-sized buffers, kernel to kernel
  against chosen to kernel: 0.38 against 8.05 MiB at 36 ms, 1.91 against
  17.1 at 90, 2.40 against 31.3 at 150 (chosen to chosen, table DR of
  `datagram-carrier.md`: 8.73, 18.2 and 34.6). The datagrams lost are of
  the same order (366, 1 809, 2 270 against 1 104, 1 066, 1 317): the
  kernel's start-up drops nothing, its window overfills the link's queue
  later in the run, and it resends only what was lost. The price is not
  resent data but the cut window of the second point.
* **TCP's round trip: on datagrams it stays close to QUIC's; on the stream
  a kernel sender queues what its buffers allow** (measured). Kernel
  sender, path-sized buffers, TCP's RTT at the median, at 36, 90 and 150
  ms: on datagrams 62.0, 99.8 to 104 and 151 ms (QUIC's own 58, 91 to 97
  and 150); on the stream kernel to kernel 104, 170 and 167 ms, kernel to
  smoltcp 81.9, 137 and 157. At 100 Mbit/s 297 to 369 ms on datagrams
  and 468 to 516 on the stream (the link's 4 MiB queue alone is 335 ms
  there). smoltcp sending with its 32 MiB buffer to a kernel on the
  stream: 184 ms at 36 and 90 ms and 1 834 ms at 100 Mbit/s (smoltcp to
  smoltcp: 269 ms, `datagram-carrier.md`). Neither TCP Small Queues nor
  autotuning keeps a kernel's window out of QUIC's stream: TSQ never
  sees the TUN device's queue (section 6), and on the stream the kernel
  sees no loss, so Cubic grows its window to the receive window (14 256
  segments at 90 ms, about the path plus the link's queue), and whatever
  exceeds the path waits in QUIC. It queues less than smoltcp with 32 MiB
  only because its window is smaller. With the default buffers nothing
  waits (99.8 ms at 90 ms), at 31.5 MiB/s.

## 5. Where each segment went: the datagram ledger

For each datagram cell, the run with the median rate (so that a row adds
up), the data direction: from the sending TCP through its device or
smoltcp interface, the carrier's queue, QUIC's datagram send buffer, the
simulated link, the peer's QUIC receive buffer and carrier, to the
receiving TCP. Packet counts are per run of 12 s. The runs are those of
section 4 (its command); the columns are the matrix tool's ledger columns
(`seg_out`, `pre_drops`, `refused`, `handed`, `send_drops`, `unsent`,
`lost`, `sim_qfull`, `rcv_drops`, `seg_in`, `wait_c_p99`, `wait_q_p50`,
`wait_q_p99`, `wait_q_max`, `ack_wait_q_p99`, `ack_wait_q_max`).

| column | what it counts | source |
|---|---|---|
| TCP sent | segments with data the sending TCP emitted, retransmissions included | kernel: `tcpi_data_segs_out` (TCP_INFO); smoltcp: the sniffer's segments less those without data. Counted |
| dropped before the carrier | kernel: dropped by the TUN device's queue (`tx_dropped`) or the queue discipline; smoltcp: dropped by the lane's queue (only `datagram-drop` can) | counted |
| refused or held | smoltcp: transmit tokens refused because the carrier's queue (256 KiB) was full; kernel: times the device was held (not read) for the same reason | counted |
| handed to QUIC | packets the carrier handed to `send_many_datagrams` or `send_datagram_wait` | counted |
| dropped at QUIC | too large for a datagram (`too_large`), or over `datagram-drop`'s limit (`send_dropped`, new) | counted |
| unsent | handed to QUIC but never sent in a DATAGRAM frame: dropped from QUIC's send buffer, or still in it at the end | inferred: handed less frames sent |
| lost on the path (link queue) | DATAGRAM frames QUIC sent (noq's frame counters) less frames the peer's QUIC received; in brackets the simulator's drops in the data direction because the link's queue was full (no random loss in these cells) | the first inferred: the difference, which includes datagrams still on the way when the counters are read (one in most runs); the second counted, in UDP packets (a full-size datagram fills one) |
| receive buffer | frames the peer's QUIC received less datagrams its carrier read: dropped from QUIC's full receive buffer (1.25 MB, oldest first), or still in it at the end | inferred: the difference. Datagrams read but discarded (empty, or larger than the MTU) are counted (`rx_discarded`, new): none in any run |
| TCP received | segments with data the receiving TCP took in, duplicates included | kernel: `tcpi_data_segs_in`; smoltcp: the sniffer. Counted |
| carrier wait | from the stack until handed to QUIC: in the carrier's queue and in the writer, which waits for room in QUIC's send buffer; 99th percentile | new: sampled every millisecond (below) |
| QUIC wait | from handed to QUIC until QUIC sent it in a DATAGRAM frame: in QUIC's send buffer, behind its congestion window and pacing; median, 99th percentile, largest | new: sampled every millisecond |
| ACKs: QUIC wait | the same in the other direction, which carries the receiving TCP's ACKs | new: sampled every millisecond |

**How the waits are measured.** Every millisecond each datagram link
records four counters: packets queued by the stack, taken off the queue,
handed to QUIC, and sent by QUIC in DATAGRAM frames (noq's frame counter;
one DATAGRAM frame per packet). Each queue is first in, first out, so the
packet that arrived by one sample left at the first sample whose departures
reach its number; every packet that arrived between two samples gets the
wait of the last of them. The waits are therefore exact to about one
millisecond, weighted by packets, and reported as median, 99th percentile
and maximum (unit test `fifo_waits_match_packets`). The sampling costs one
timer and one read of QUIC's statistics per millisecond and link.

The clean cells of section 4:

| cell (median run) | MiB/s | TCP sent | dropped before the carrier | held | handed to QUIC | dropped at QUIC | unsent | lost on the path (link queue) | receive buffer | TCP received | carrier wait p99 ms | QUIC wait p50 / p99 / max ms | ACKs: QUIC wait p99 / max ms |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| dgram-k2k-path-1g-r36 | 107 | 989725 | 0 | 32 | 989729 | 0 | 0 | 382 (382) | 0 | 989344 | 0.98 | 0.00 / 4.99 / 35.0 | 1.00 / 15.0 |
| dgram-k2k-path-1g-r90 | 80.7 | 847900 | 0 | 249 | 847904 | 0 | 0 | 1836 (1837) | 0 | 846065 | 1.00 | 0.00 / 6.01 / 73.4 | 8.21 / 30.4 |
| dgram-k2k-path-1g-r150 | 72.3 | 573855 | 0 | 94 | 573859 | 0 | 0 | 2271 (2270) | 0 | 571585 | 1.88 | 0.00 / 9.94 / 150 | 1.89 / 10.1 |
| dgram-k2k-path-100m-r90 | 10.6 | 115236 | 0 | 17 | 115240 | 0 | 0 | 221 (220) | 0 | 115016 | 8.22 | 0.00 / 43.0 / 127 | 1.07 / 5.08 |
| dgram-c2k-path-1g-r36 | 109 | 1183359 | 0 | 1084433 | 1183360 | 0 | 0 | 1078 (1078) | 0 | 1182281 | 3.01 | 9.00 / 10.00 / 101 | 18.0 / 27.1 |
| dgram-c2k-path-1g-r90 | 106 | 1071300 | 0 | 956372 | 1071302 | 0 | 0 | 1067 (1066) | 0 | 1070234 | 4.00 | 9.00 / 16.8 / 260 | 63.1 / 66.1 |
| dgram-c2k-path-1g-r150 | 93.0 | 933604 | 0 | 778333 | 933606 | 0 | 0 | 1283 (1282) | 0 | 932322 | 12.0 | 9.00 / 33.0 / 428 | 110 / 121 |
| dgram-c2k-path-100m-r90 | 10.8 | 119533 | 0 | 726 | 119535 | 0 | 0 | 1 (0) | 0 | 119533 | 9.04 | 0.00 / 58.5 / 259 | 1.07 / 4.99 |
| dgram-k2c-path-1g-r36 | 108 | 1042871 | 0 | 28 | 1042875 | 0 | 0 | 368 (367) | 0 | 1042504 | 0.98 | 0.00 / 2.00 / 36.1 | 1.00 / 3.04 |
| dgram-k2c-path-1g-r90 | 108 | 940964 | 0 | 9 | 940968 | 0 | 0 | 632 (632) | 0 | 940333 | 1.00 | 0.00 / 1.30 / 71.3 | 1.01 / 4.06 |
| dgram-k2c-path-1g-r150 | 90.6 | 750820 | 0 | 62 | 750824 | 0 | 0 | 941 (943) | 0 | 749880 | 1.97 | 0.00 / 9.00 / 150 | 1.30 / 9.00 |
| dgram-k2c-path-100m-r90 | 10.1 | 126930 | 0 | 0 | 126934 | 0 | 0 | 220 (219) | 0 | 126711 | 1.01 | 0.00 / 13.6 / 128 | 4.00 / 15.0 |
| dgram-a2k-path-1g-r36 | 109 | 975054 | 0 | 883094 | 975055 | 0 | 0 | 1092 (1092) | 0 | 973962 | 3.01 | 9.00 / 9.08 / 98.6 | 16.0 / 22.0 |
| dgram-a2k-path-1g-r90 | 97.2 | 873079 | 0 | 736185 | 873081 | 0 | 0 | 1065 (1064) | 0 | 872015 | 4.79 | 9.00 / 21.0 / 259 | 63.0 / 65.2 |
| dgram-a2k-path-1g-r150 | 81.0 | 772736 | 0 | 614679 | 772738 | 0 | 0 | 1360 (1359) | 0 | 771377 | 8.06 | 9.00 / 36.3 / 429 | 72.9 / 83.0 |
| dgram-a2k-path-100m-r90 | 10.8 | 119690 | 0 | 283 | 119692 | 0 | 0 | 1 (0) | 0 | 119690 | 5.09 | 0.00 / 56.0 / 245 | 1.26 / 8.03 |
| dgram-k2a-path-1g-r36 | 108 | 1032938 | 0 | 21 | 1032942 | 0 | 0 | 365 (367) | 0 | 1032574 | 0.99 | 0.00 / 1.45 / 36.1 | 1.00 / 2.27 |
| dgram-k2a-path-1g-r90 | 108 | 906020 | 0 | 6 | 906024 | 0 | 0 | 626 (625) | 0 | 905395 | 1.00 | 0.00 / 2.11 / 72.5 | 1.00 / 3.34 |
| dgram-k2a-path-1g-r150 | 81.2 | 708010 | 0 | 12 | 708014 | 0 | 0 | 926 (926) | 0 | 707085 | 1.00 | 0.00 / 7.01 / 149 | 1.05 / 8.92 |
| dgram-k2a-path-100m-r90 | 10.8 | 129111 | 0 | 0 | 129115 | 0 | 0 | 220 (220) | 0 | 128892 | 1.01 | 0.00 / 10.3 / 127 | 1.08 / 8.95 |
| dgram-k2k-kdef-1g-r36 | 73.3 | 687832 | 0 | 2366 | 687836 | 0 | 0 | 1 (0) | 0 | 687832 | 1.59 | 0.85 / 4.97 / 35.1 | 1.01 / 11.6 |
| dgram-k2k-kdef-1g-r90 | 31.6 | 296586 | 0 | 920 | 296590 | 0 | 0 | 1 (0) | 0 | 296586 | 3.76 | 1.10 / 11.0 / 71.8 | 24.1 / 48.1 |
| dgram-k2k-kdef-1g-r150 | 25.6 | 222346 | 0 | 858 | 222350 | 0 | 0 | 596 (595) | 0 | 221751 | 3.71 | 3.91 / 19.4 / 150 | 14.0 / 34.1 |
| dgram-k2k-kdef-100m-r90 | 10.6 | 115729 | 0 | 304 | 115733 | 0 | 0 | 177 (176) | 0 | 115553 | 6.12 | 11.0 / 29.0 / 73.5 | 5.06 / 19.0 |
| dgram-c2k-kdef-1g-r36 | 109 | 1122474 | 0 | 1007064 | 1122476 | 0 | 0 | 10909 (10908) | 0 | 1111566 | 3.01 | 9.00 / 9.21 / 97.5 | 13.1 / 24.2 |
| dgram-c2k-kdef-1g-r90 | 108 | 1100820 | 0 | 978004 | 1100822 | 0 | 0 | 1974 (1973) | 0 | 1098847 | 4.01 | 9.00 / 19.0 / 260 | 65.1 / 68.4 |
| dgram-c2k-kdef-1g-r150 | 103 | 992011 | 0 | 1241 | 992013 | 0 | 0 | 1 (0) | 0 | 992011 | 5.29 | 0.00 / 26.8 / 427 | 34.4 / 71.2 |
| dgram-c2k-kdef-100m-r90 | 10.8 | 143959 | 0 | 1053 | 143961 | 0 | 0 | 1 (0) | 0 | 143959 | 11.0 | 0.00 / 51.7 / 257 | 1.06 / 5.02 |
| dgram-k2c-kdef-1g-r36 | 73.5 | 746662 | 0 | 2580 | 746666 | 0 | 0 | 1 (0) | 0 | 746662 | 1.40 | 0.78 / 2.90 / 35.0 | 0.00 / 3.11 |
| dgram-k2c-kdef-1g-r90 | 31.7 | 324758 | 0 | 1010 | 324762 | 0 | 0 | 1 (0) | 0 | 324758 | 2.76 | 1.01 / 11.9 / 74.1 | 2.00 / 9.16 |
| dgram-k2c-kdef-1g-r150 | 19.9 | 217991 | 0 | 962 | 217995 | 0 | 0 | 643 (642) | 0 | 217349 | 4.31 | 3.99 / 22.6 / 150 | 7.18 / 13.1 |
| dgram-k2c-kdef-100m-r90 | 10.6 | 115511 | 0 | 331 | 115515 | 0 | 0 | 205 (204) | 0 | 115307 | 6.98 | 13.0 / 33.4 / 72.4 | 65.3 / 97.0 |
| dgram-a2k-kdef-1g-r36 | 109 | 915292 | 0 | 812958 | 915294 | 0 | 0 | 11048 (11047) | 0 | 904245 | 3.01 | 9.00 / 9.96 / 99.1 | 14.0 / 23.2 |
| dgram-a2k-kdef-1g-r90 | 108 | 909247 | 0 | 795292 | 909249 | 0 | 0 | 1978 (1977) | 0 | 907270 | 4.02 | 9.00 / 20.4 / 259 | 61.2 / 63.2 |
| dgram-a2k-kdef-1g-r150 | 102 | 993313 | 0 | 256 | 993315 | 0 | 0 | 1 (0) | 0 | 993313 | 1.01 | 0.00 / 15.4 / 428 | 49.2 / 85.0 |
| dgram-a2k-kdef-100m-r90 | 8.67 | 127442 | 0 | 88392 | 127444 | 0 | 0 | 147 (146) | 0 | 127296 | 25.5 | 85.0 / 98.0 / 260 | 116 / 122 |
| dgram-k2a-kdef-1g-r36 | 73.4 | 716322 | 0 | 2429 | 716326 | 0 | 0 | 1 (0) | 0 | 716322 | 1.35 | 0.72 / 3.00 / 36.0 | 0.00 / 3.95 |
| dgram-k2a-kdef-1g-r90 | 31.2 | 321188 | 0 | 1028 | 321192 | 0 | 0 | 1 (0) | 0 | 321188 | 2.12 | 1.01 / 10.7 / 73.9 | 1.85 / 10.1 |
| dgram-k2a-kdef-1g-r150 | 16.1 | 194221 | 0 | 831 | 194225 | 0 | 0 | 433 (432) | 0 | 193789 | 4.04 | 4.00 / 23.1 / 149 | 8.61 / 14.7 |
| dgram-k2a-kdef-100m-r90 | 9.01 | 107920 | 0 | 218 | 107924 | 0 | 0 | 194 (193) | 0 | 107727 | 5.96 | 4.96 / 24.0 / 73.4 | 1.99 / 10.0 |

* **Where the packets wait** (measured). A kernel sender hardly waits in
  QUIC's datagram send buffer: with path-sized buffers median 0 ms, 99th
  percentile 1.3 to 10 ms at 1 Gbit/s and 10 to 43 ms at 100 Mbit/s; with the
  default buffers median 1 to 13 ms and 99th percentile up to 23 ms (the full
  4 MiB send buffer releases data in bursts as ACKs free it; inferred). The
  largest waits (35 to 150 ms at 1 Gbit/s, about one round trip) come at the
  start, behind QUIC's initial window. ACK clocking keeps its window from
  running ahead of what QUIC sends. A smoltcp sender without congestion
  control keeps QUIC's buffer full: median 9 ms (1 MiB at 1 Gbit/s), up to 429
  ms at the start. The carrier's own queue adds 1 to 12 ms at 1 Gbit/s and up
  to 26 ms at 100 Mbit/s (99th percentile).
* **Where they are lost** (measured). On the clean path only in the
  link's queue (the burst of section 4). Elsewhere in table KD: in the
  device when its queue is shorter than the kernel's bursts and in the
  carrier with `datagram-drop` (section 6), on the link with random loss
  (section 8), and in the receiving QUIC behind a slow carrier (section
  7). Nowhere else: in all 405 runs of table KD no datagram was dropped
  from QUIC's send buffer, none was too large, none was discarded by the
  receiving carrier, the queue discipline never held or dropped a packet,
  and nothing was left unsent except data still waiting in QUIC at the end
  of the chosen-to-kernel runs with random loss.
* **The ACK direction** (measured). With a kernel sender the ACKs wait at
  most 1 to 24 ms in QUIC's buffer (99th percentile; 65 ms kernel to
  chosen at 100 Mbit/s with the default buffers). A kernel receiver
  acknowledging smoltcp's starting burst sends an ACK for every
  out-of-order segment at once, and these wait up to 18, 63 and 110 ms at
  36, 90 and 150 ms (99th percentile, chosen to kernel) behind the ACK
  direction's still small QUIC window; nothing was lost there.

## 6. Back-pressure towards a kernel sender

**The path of a packet** (source: `tcp_output.c`, `sch_generic.c`,
`tun.c`, `virtio_net.c`). TCP sends while its congestion window and the
peer's window allow; TCP Small Queues (TSQ) stop a socket while more than
about 1 ms of its data at its pacing rate (at least two packets, at most
`tcp_limit_output_bytes`, 4 MiB) has left the socket but not yet been freed
by the device. The packet goes to the queue discipline, which hands it to
the device while the device's queue is not stopped. A device that cannot
take more stops its queue; the queue discipline then holds packets up to
its limit and drops the ones beyond it. A drop there is reported to TCP at
once (`NET_XMIT_DROP`): TCP keeps the segment as not yet sent, sends it
later and reduces its window as for congestion (the *local congestion
signal*); nothing is lost on the way and nothing is retransmitted.

**The TUN device never stops its queue** (source, and measured): it
detaches every packet from its socket when it takes it, keeps up to
`txqueuelen` packets for the reader, and drops the rest (`tx_dropped`). So
TSQ sees every packet as gone as soon as the device has it, the queue
discipline never holds a packet, the local congestion signal never comes,
and a packet the device drops is lost to TCP: the kernel learns it from
the receiver's SACKs, retransmits it and reduces its window as for a loss
in the network. Measured: the queue discipline's backlog was 0 in every
sample of every run and it dropped nothing; every device drop of K1, K2
and KD was retransmitted. A probe of one run each (stream carrier, default
windows, 90 ms, queue of 500 packets, on the efficiency cores, so not
comparable with the tables): `fq_codel` 11.4 MiB/s, `pfifo_fast` 11.4,
no queue discipline 8.05. With a TUN device the queue discipline does not
matter; only the device's queue length does. `fq`, which would pace Cubic's
packets and spread its bursts (source), is a module not loaded here.

**Table KD, back-pressure.** Kernel to kernel with path-sized buffers, as
in section 4, with the TUN devices' queue at 500, 1000 or 10 000 packets;
on the datagram carrier also with QUIC's datagram send buffer at 256 KiB
(`quic.datagram-send-buffer`), and with `datagram-drop`, which never
holds the device: it drops a packet when `carrier.queue` packets (64, 1024
or 8192) wait in QUIC's send buffer, or when that buffer has no room for
it. QUIC's buffer of 1 MiB holds about 880 datagrams of 1 161 bytes, so
at 1024 and 8192 packets the limit is the full buffer and the two settings
are the same; they differ only by chance. Steady and average MiB/s; per
run the packets the sender's device dropped and the carrier dropped, the
time `sim` held the sender's device because the carrier was full, the
datagrams or packets the link's queue dropped, the kernel's
retransmissions, SACK recoveries and timeouts, TCP's RTT and the 99th
percentile of the wait in QUIC's send buffer:

    ... --set carrier.kind=datagram-drop --set carrier.queue=64p ... --label KD-bp-drop64-tql10000-1g-r90

(namespaces: `kernel-netns.sh set all defaults txqueuelen=10000
rmem=4096,131072,31457280 wmem=4096,16384,62914560`).

| link, RTT | carrier | steady | average | device drops | carrier drops | held s | link drops | kernel retx | SACK recoveries | timeouts | TCP RTT p50 / p99 ms | QUIC wait p99 ms |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 Gbit/s, 36 ms | wait, device 500 | 11.5 (11.1-12.2) | 11.8 (11.4-12.4) | 640 (232-707) | 0 | 0.00 (0.00-0.00) | 0 | 640 (232-707) | 4 (3-4) | 0 | 37.1 / 72.7 (64.5-72.7) | 8.41 (5.67-11.8) |
| 1 Gbit/s, 36 ms | wait, device 1000 | 66.3 (41.8-81.2) | 63.8 (37.9-82.9) | 290 (76-1150) | 0 | 0.01 (0.00-0.01) | 0 (0-358) | 648 (76-1150) | 4 (2-4) | 0 | 37.1 / 78.7 (45.2-97.8) | 4.01 |
| 1 Gbit/s, 36 ms | wait, device 10 000 | 107 | 84.9 | 0 | 0 | 0.00 (0.00-0.03) | 366 (352-382) | 364 (352-381) | 2 (1-2) | 0 | 62.0 / 106 (74.1-106) | 4.99 (4.86-5.71) |
| 1 Gbit/s, 36 ms | wait, device 1000, QUIC buffer 256 KiB | 71.6 (28.7-76.1) | 57.8 (33.4-68.0) | 129 (52-194) | 0 | 0.03 (0.02-0.05) | 0 (0-360) | 194 (52-488) | 5 (1-5) | 0 | 37.1 / 59.6 (45.2-99.8) | 2.02 (2.00-3.00) |
| 1 Gbit/s, 36 ms | wait, device 10 000, QUIC buffer 256 KiB | 106 | 85.5 (84.6-92.8) | 0 | 0 | 0.09 (0.07-0.09) | 368 | 366 (366-367) | 2 | 0 | 60.8 (41.8-62.0) / 106 (69.9-106) | 2.02 |
| 1 Gbit/s, 36 ms | drop at 64, device 1000 | 3.24 | 3.23 (3.21-3.44) | 0 | 196 (149-608) | 0.00 | 0 | 196 (149-608) | 7 (7-9) | 0 | 36.4 / 74.1 | 6.99 (6.59-9.96) |
| 1 Gbit/s, 36 ms | drop at 64, device 10 000 | 3.21 (3.07-3.47) | 3.10 (3.03-3.24) | 0 | 99 (91-177) | 0.00 | 0 | 99 (91-177) | 6 (5-8) | 0 | 36.4 / 69.9 (63.3-74.1) | 8.72 (8.49-9.14) |
| 1 Gbit/s, 36 ms | drop at 1024, device 1000 | 57.4 (44.5-81.9) | 52.3 (44.7-76.7) | 103 (80-113) | 0 (0-244) | 0.00 | 0 (0-360) | 462 (113-747) | 4 | 0 | 37.1 / 80.3 (60.8-95.9) | 3.46 (2.93-3.99) |
| 1 Gbit/s, 36 ms | drop at 1024, device 10 000 | 90.3 (62.7-107) | 76.5 (49.2-92.7) | 0 | 51 (23-81) | 0.00 | 359 (0-372) | 381 (51-458) | 2 (1-3) | 0 | 37.1 (37.1-42.6) / 74.1 (45.2-94.0) | 2.09 (2.01-2.74) |
| 1 Gbit/s, 36 ms | drop at 8192, device 10 000 | 97.9 (91.8-105) | 83.2 (80.4-95.2) | 0 | 179 (85-2320) | 0.00 | 333 (321-359) | 1507 (1083-2653) | 3 | 0 | 38.6 (37.1-60.8) / 102 (92.2-106) | 3.33 (2.67-3.79) |
| 1 Gbit/s, 36 ms | stream, device 500 | 40.4 (16.5-52.0) | 41.1 (14.3-47.0) | 2993 (49-4797) | 0 | 0.01 (0.00-0.01) | 313 (0-1122) | 2993 (49-4797) | 9 (3-10) | 0 | 37.1 / 110 (55.1-143) | - |
| 1 Gbit/s, 36 ms | stream, device 1000 | 110 | 81.2 | 0 | 0 | 0.00 (0.00-0.00) | 1138 (1136-1148) | 0 | 0 | 0 | 104 / 137 | - |
| 1 Gbit/s, 36 ms | stream, device 10 000 | 110 | 81.1 | 0 | 0 | 0.01 (0.00-0.01) | 1332 (1156-1644) | 0 | 0 | 0 | 104 / 127 (124-140) | - |
| 1 Gbit/s, 90 ms | wait, device 500 | 4.88 (4.52-5.20) | 5.29 (5.22-6.61) | 461 (430-497) | 0 | 0.00 (0.00-0.00) | 0 | 461 (430-497) | 4 (3-5) | 0 | 95.9 (92.2-97.8) / 188 (184-196) | 18.4 (15.9-19.4) |
| 1 Gbit/s, 90 ms | wait, device 1000 | 9.23 | 10.9 (9.72-11.9) | 844 (769-1305) | 0 | 0.01 (0.01-0.01) | 0 | 844 (769-1305) | 4 (3-5) | 0 | 95.9 / 188 (184-196) | 17.1 (12.7-17.3) |
| 1 Gbit/s, 90 ms | wait, device 10 000 | 80.7 (45.2-82.4) | 54.6 (25.5-70.4) | 0 | 0 | 0.02 (0.02-0.02) | 1809 (1798-1837) | 1808 (1796-1835) | 2 | 0 | 99.8 (94.0-102) / 216 (216-229) | 8.72 (6.01-11.5) |
| 1 Gbit/s, 90 ms | wait, device 1000, QUIC buffer 256 KiB | 9.93 (9.79-10.5) | 9.56 (7.13-10.4) | 168 (112-317) | 0 | 0.10 (0.07-0.11) | 0 | 168 (112-317) | 3 (2-3) | 0 | 97.8 / 174 (164-181) | 14.6 (12.9-14.7) |
| 1 Gbit/s, 90 ms | wait, device 10 000, QUIC buffer 256 KiB | 79.1 | 54.2 (47.7-58.5) | 0 | 0 | 0.21 (0.19-0.29) | 1820 (1798-1829) | 1818 (1795-1829) | 2 | 0 | 99.8 / 216 | 5.33 (4.78-6.11) |
| 1 Gbit/s, 90 ms | drop at 64, device 1000 | 0.85 (0.83-1.13) | 1.01 (0.83-1.76) | 0 | 105 (22-461) | 0.00 | 0 | 105 (22-461) | 6 (4-8) | 0 | 99.8 (90.4-99.8) / 196 (181-204) | 17.0 (14.7-20.3) |
| 1 Gbit/s, 90 ms | drop at 64, device 10 000 | 1.07 (0.95-1.15) | 1.69 (1.50-1.70) | 0 | 327 (224-574) | 0.00 | 0 | 327 (224-574) | 8 (7-9) | 0 | 90.4 (90.4-97.8) / 204 (196-216) | 19.2 (14.0-19.4) |
| 1 Gbit/s, 90 ms | drop at 1024, device 1000 | 9.08 (9.07-9.76) | 9.28 (8.65-9.63) | 135 (113-813) | 0 | 0.00 | 0 | 135 (113-813) | 2 (2-3) | 0 | 97.8 / 181 (181-192) | 14.8 (13.7-16.3) |
| 1 Gbit/s, 90 ms | drop at 1024, device 10 000 | 17.9 (14.8-19.7) | 16.6 (13.7-19.8) | 0 | 98 (54-128) | 0.00 | 0 | 98 (54-374) | 2 (1-3) | 0 | 97.8 / 154 (112-177) | 15.2 (13.0-18.1) |
| 1 Gbit/s, 90 ms | drop at 8192, device 10 000 | 17.3 (14.2-18.4) | 13.0 (12.3-17.2) | 0 | 321 (223-573) | 0.00 | 0 | 437 (321-2118) | 3 (2-3) | 0 | 97.8 / 184 (170-200) | 12.3 (12.1-18.8) |
| 1 Gbit/s, 90 ms | stream, device 500 | 6.29 (6.12-6.66) | 8.02 (7.72-8.64) | 1031 (905-1088) | 0 | 0.01 (0.01-0.01) | 0 | 1031 (905-1088) | 5 | 0 | 94.0 / 192 | - |
| 1 Gbit/s, 90 ms | stream, device 1000 | 11.9 (11.4-12.6) | 13.3 (12.1-13.7) | 224 (216-365) | 0 | 0.04 (0.04-0.05) | 0 | 224 (216-365) | 3 (3-4) | 0 | 97.8 / 184 (181-192) | - |
| 1 Gbit/s, 90 ms | stream, device 10 000 | 101 (85.9-110) | 61.3 (49.5-81.9) | 0 | 0 | 0.03 (0.01-0.04) | 2193 (2086-3068) | 0 | 0 | 0 | 170 (160-170) / 302 (291-315) | - |
| 100 Mbit/s, 90 ms | wait, device 500 | 10.7 | 7.85 (6.99-9.97) | 1459 (0-1492) | 0 | 0.03 (0.00-0.03) | 214 (30-222) | 1680 (30-1706) | 2 (1-2) | 0 | 229 (220-253) / 814 (432-814) | 43.2 (12.0-72.0) |
| 100 Mbit/s, 90 ms | wait, device 1000 | 10.6 | 9.79 | 962 (942-1076) | 0 | 0.04 (0.04-0.05) | 219 (219-224) | 1186 (1160-1295) | 2 | 0 | 243 (238-263) / 814 | 42.1 (38.0-43.1) |
| 100 Mbit/s, 90 ms | wait, device 10 000 | 10.6 | 9.28 | 0 | 0 | 0.08 | 220 (218-220) | 220 (217-220) | 1 | 0 | 297 (285-302) / 814 | 45.0 |
| 100 Mbit/s, 90 ms | wait, device 1000, QUIC buffer 256 KiB | 10.6 | 9.35 (9.29-9.87) | 1619 (1580-1682) | 0 | 0.18 (0.15-0.19) | 220 (216-220) | 1835 (1799-1902) | 2 | 0 | 238 / 814 | 21.0 (20.0-23.9) |
| 100 Mbit/s, 90 ms | wait, device 10 000, QUIC buffer 256 KiB | 10.6 | 9.42 (7.72-9.99) | 0 | 0 | 0.23 (0.22-0.23) | 218 (214-220) | 218 (214-220) | 1 | 0 | 297 (229-347) / 814 | 22.0 (14.0-22.5) |
| 100 Mbit/s, 90 ms | drop at 64, device 1000 | 0.97 (0.93-1.21) | 1.37 (1.19-1.67) | 0 | 279 (91-444) | 0.00 | 0 | 279 (91-444) | 8 (5-8) | 0 | 92.2 / 208 (204-269) | 13.3 (13.1-19.8) |
| 100 Mbit/s, 90 ms | drop at 64, device 10 000 | 0.90 (0.87-1.03) | 1.02 (0.86-1.33) | 0 | 70 (30-266) | 0.00 | 0 | 70 (30-266) | 5 (3-8) | 0 | 94.0 (92.2-99.8) / 184 (184-238) | 17.5 (11.2-18.4) |
| 100 Mbit/s, 90 ms | drop at 1024, device 1000 | 10.4 | 9.77 | 1084 (124-1085) | 115 (94-960) | 0.00 | 219 (218-221) | 1397 (1302-1419) | 3 | 0 | 181 / 847 | 34.2 (27.6-40.1) |
| 100 Mbit/s, 90 ms | drop at 1024, device 10 000 | 10.4 | 9.65 (6.86-9.91) | 0 | 1046 (0-1059) | 0.00 | 217 (0-219) | 1264 (0-1276) | 3 (0-3) | 0 | 184 (177-208) / 847 (407-847) | 31.7 (11.5-42.0) |
| 100 Mbit/s, 90 ms | drop at 8192, device 10 000 | 10.3 | 9.75 (8.53-9.85) | 0 | 1130 (1054-2052) | 0.00 | 220 (220-225) | 1350 (1272-2277) | 3 (2-3) | 0 | 184 (181-229) / 847 | 30.3 (26.4-34.7) |
| 100 Mbit/s, 90 ms | stream, device 500 | 10.8 | 9.78 | 0 (0-3864) | 0 | 0.00 | 209 (204-227) | 0 (0-3865) | 0 (0-2) | 0 | 327 (315-570) / 783 (783-1096) | - |
| 100 Mbit/s, 90 ms | stream, device 1000 | 10.8 | 10.2 | 0 | 0 | 0.00 (0.00-0.00) | 238 (209-262) | 0 | 0 | 0 | 468 (424-581) / 917 (783-1012) | - |
| 100 Mbit/s, 90 ms | stream, device 10 000 | 10.8 | 10.2 | 0 | 0 | 0.00 | 207 (205-210) | 0 | 0 | 0 | 468 (321-487) / 783 | - |

* **The device's queue length decides, on both carriers** (measured). At 1
  Gbit/s a queue of 500 or 1000 packets cost kernel to kernel most of its
  rate, except on the stream with 1000 packets at 36 ms: on datagrams 11.5 and
  66.3 MiB/s at 36 ms and 4.88 and 9.23 at 90 ms, on the stream 40.4 and 110
  at 36 ms and 6.29 and 11.9 at 90 ms, against 107 and 80.7 (datagrams) and
  110 and 101 (stream) with 10 000. The devices dropped 129 to 2 993 packets
  per run (medians) while `sim` held them for 0.1 s per run at most: the
  kernel's bursts reach the device faster than `sim` reads it even while the
  carrier has room. Each drop is a loss to the kernel, repaired by SACK (3 to
  9 recoveries per run), and each recovery cuts Cubic's window, which at 90 ms
  grows back over many seconds (section 4). With 10 000 packets no device
  dropped anything on datagrams. At 100 Mbit/s the short queues cost nothing
  (10.6 to 10.8 MiB/s with 962 to 1 619 device drops per run): there the
  link's 4 MiB queue is three times the path, so a window cut by 30 % still
  keeps the link busy (inferred).
* **Dropping in the carrier is worse than waiting** (measured). With
  `datagram-drop` at 64 packets kernel to kernel got 3.21 to 3.24, 0.85 to
  1.07 and 0.90 to 0.97 MiB/s at 36 ms, 90 ms and 100 Mbit/s, whatever the
  device's queue, with 5 to 8 SACK recoveries per run. When only QUIC's
  full buffer drops (1024 and 8192 packets, device 10 000) it got 90.3 and
  97.9 at 36 ms against 107 waiting, 17.9 and 17.3 at 90 ms against 80.7,
  and the link at 100 Mbit/s (10.4 and 10.3). Each drop in front of QUIC
  is a loss to the kernel; it says nothing about the path, only that QUIC's
  window or pacing was behind the kernel's burst for a moment, and it comes
  in bursts, which the kernel answers with a smaller window as for
  congestion (inferred). Waiting holds the burst in the carrier and QUIC's
  buffer instead, for a few milliseconds (section 5).
* **What dropping buys: a shorter round trip, at 100 Mbit/s without a
  cost** (measured). The drops keep the kernel's window small: TCP's RTT at
  the median 181 to 184 ms at 100 Mbit/s against 297 waiting, at the same
  rate, and 37.1 against 62.0 ms at 36 ms. At 1 Gbit/s that costs 8 to
  16 % of the rate at 36 ms and 78 % at 90 ms.
* **QUIC's datagram send buffer at 256 KiB changes the wait in QUIC, not
  the rate** (measured): 106, 79.1 and 10.6 MiB/s with the device at
  10 000, against 107, 80.7 and 10.6 with 1 MiB; the 99th percentile of
  the wait in QUIC falls from 4.99, 8.72 and 45.0 ms to 2.02, 5.33 and
  22.0, but TCP's RTT stays (99.8 and 297 ms at 90 ms and 100 Mbit/s), as
  the link's queue holds the rest. `sim` held the device longer (0.09 to
  0.23 s per run against 0.00 to 0.08) without a device drop. With the
  device at 1000 packets the smaller buffer does not help (71.6 and 9.93).
* **The stream needs the same depth** (measured). On the stream the
  kernel's window above what QUIC carries waits in the device when the
  carrier is full: at 36 ms 1000 packets were enough (110 MiB/s, no drop),
  at 90 ms not (11.9, 224 drops per run). With 10 000 the stream dropped
  nothing at 36 and 90 ms, but kernel to smoltcp at 150 ms lost 4 131 and
  5 444 packets in the device in two runs of three (section 4), when
  QUIC's window was cut after the link's queue overflowed (inferred).
* **Which is better, and how long the VM's queue should be** (inferred
  from the above). Waiting, with a queue in front of the carrier long
  enough for the kernel's bursts: 10 000 packets were enough on datagrams
  up to 150 ms at 1 Gbit/s, 1000 were not at 90 ms. A queue that drops is
  a loss to the VM's kernel wherever it is, so whatever holds the VM's
  frames until the carrier takes them should wait rather than drop, and
  if it must be bounded, hold at least the kernel's window less what is in
  flight; 10 000 packets of 1 121 to 1 448 bytes (11 to 15 MB) did that at
  1 Gbit/s and 90 ms in the replica. A shorter QUIC datagram buffer
  (256 KiB) can go with it.

**The VM's device** (source, not measured). virtio-net keeps each packet
charged to its socket until the host has taken it, and stops its queue
when its 256 descriptors are in use; then `pfifo_fast` holds up to 1000
packets and TSQ limits each socket. That is back-pressure without loss,
with the local congestion signal when the queue discipline is full. But
OpenVMM takes every frame at once into an unbounded queue (ya-runtime-vm),
so the VM's ring does not fill and its TCP is held back by nothing below
it: whatever pushes back above the exe unit cannot reach the VM's kernel.
The frames wait in the host's queues instead, or are dropped there (the
queue of 1024 frames as shipped, the UDP socket). The replica's TUN queue
of 10 000 packets stands for that wait; its queue of 500 or 1000 packets
for a host-side queue that drops.

## 7. Slow readers

**At the receiving application** (`transfer.0.read-rate`, section 2): the
application on the receiving kernel reads at most 200 Mbit/s (23.8 MiB/s
of payload), so the kernel keeps what it has not read and closes its
receive window: TCP's own flow control, end to end. Kernel to kernel and
chosen to kernel on datagrams, kernel to kernel and smoltcp as is to
kernel on the stream; path-sized buffers, 36 and 90 ms. Steady and
average MiB/s; the receiver's largest advertised window, the time the
kernel sender was limited by it (`tcpi_rwnd_limited`), the receiver's
unread data at the most, the sender's retransmitted segments and
timeouts, TCP's RTT, the longest gap without data:

    ... --set network.delay=45ms ... --set carrier.kind=datagram --set tcp.buffer=15MiB ... --set tcp.stack=kernel --set transfer.0.read-rate=200mbit --repeat 3 --label KD-read-dgram-k2k-1g-r90

| RTT ms | carrier | pair | steady | average | receiver's window at the most, MiB | sender limited by it, s | unread at the receiver at the most, MiB | retx | timeouts | TCP RTT p50 / p99 ms | longest gap ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 36 | datagram | kernel to kernel | 23.8 | 21.9 | 2.24 (2.16-2.53) | 10.2 (9.86-10.4) | 3.76 (3.50-4.33) | 0 | 0 | 40.1 / 50.9 | 29.6 (28.2-30.3) |
| 36 | datagram | chosen to kernel | 23.8 | 23.3 | 4.57 (3.62-5.16) | - | 8.28 (6.99-16.0) | 0 | 0 | 40.1 / 65.8 (57.3-65.8) | 25.9 (20.7-32.5) |
| 36 | stream | kernel to kernel | 23.4 | 19.6 | 2.38 (2.01-2.61) | 9.20 | 2.92 (2.68-4.08) | 0 | 0 | 40.1 / 59.6 (49.9-60.8) | 31.6 (30.6-32.5) |
| 36 | stream | as is to kernel | 23.8 | 23.2 | 4.58 (2.67-6.17) | - | 7.89 (4.42-9.38) | 0 | 0 | 40.1 / 63.3 | 29.8 (28.4-30.9) |
| 90 | datagram | kernel to kernel | 23.8 | 19.7 (19.4-20.8) | 8.03 (5.12-9.49) | 8.19 (8.13-9.02) | 12.3 (6.68-15.8) | 0 | 0 | 99.8 / 115 (108-119) | 79.9 (61.1-85.8) |
| 90 | datagram | chosen to kernel | 23.8 (22.5-23.8) | 22.2 (20.8-22.3) | 8.04 (6.07-11.0) | - | 14.8 (9.65-21.2) | 0 | 0 | 99.8 / 151 (143-154) | 30.1 (25.0-33.1) |
| 90 | stream | kernel to kernel | 23.8 | 22.2 (20.9-22.2) | 10.2 (9.67-11.5) | 10.3 (8.79-10.4) | 13.7 (12.8-15.7) | 0 | 0 | 99.8 / 108 (106-115) | 30.8 (30.1-61.4) |
| 90 | stream | as is to kernel | 23.8 | 22.0 | 9.73 (7.63-12.3) | - | 14.5 (9.99-19.5) | 0 | 0 | 99.8 / 151 (148-170) | 33.2 |

* **TCP's flow control carries a slow application on both carriers**
  (measured). Every pair delivered the reader's rate, 23.8 MiB/s steady (23.4
  kernel to kernel on the stream at 36 ms), with no retransmission and no
  timeout; in the 24 runs nothing was lost on the link or in the receiving
  QUIC. The receiving kernel held up to 3 to 15 MiB unread (medians) and
  advertised a window of at most 2.2 to 4.6 MiB at 36 ms and 8 to 10 MiB at 90
  ms (8.6 and 14.4 MiB on datagrams with a fast reader); a kernel sender was
  limited by that window for 8 to 10 s of each 12 s run. TCP's RTT stayed at
  the path's (40.1 and 99.8 ms at the median) on both carriers: with the
  window closed nothing waits in QUIC. smoltcp without a controller (chosen,
  as is) is held back by the same window.
* **So a slow application needs nothing from the carrier** (inferred from
  the above). The case that matters for the datagram carrier is a
  receiver that is slow below TCP, where TCP's window does not see it
  (next).

**Below TCP** (`carrier.read-rate`, as table DB of `datagram-carrier.md`):
the receiving carrier takes datagrams from QUIC at most 200 or 500 Mbit/s,
QUIC's datagram receive buffer (1.25 MB) fills and QUIC drops the oldest
datagram for each new one. 36 ms, path-sized buffers; steady and average
MiB/s, per run the datagrams dropped at the receiver, the bytes and
segments the sender resent, its timeouts and SACK recoveries, TCP's RTT,
the longest gap without data:

    ... --set network.delay=18ms ... --set carrier.kind=datagram --set tcp.buffer=9MiB ... --set tcp.stack=kernel --set carrier.read-rate=200mbit --repeat 3 --label KD-cread200-dgram-k2k-1g-r36

| carrier reads at most | pair | steady | average | dropped at the receiver | resent MiB | retx | timeouts | SACK recoveries | TCP RTT p50 / p99 ms | longest gap ms |
|---|---|---|---|---|---|---|---|---|---|---|
| 200 Mbit/s | kernel to kernel | 22.8 | 21.1 (21.0-22.0) | 42 (25-53) | 0.04 (0.03-0.06) | 42 (25-53) | 0 | 2 | 69.9 / 122 (119-127) | 86.4 (82.8-89.0) |
| 200 Mbit/s | kernel to chosen | 23.0 | 21.4 | 43 (42-46) | 0.05 (0.04-0.05) | 43 (42-46) | 0 | 2 | 69.9 / 134 | 86.1 |
| 200 Mbit/s | chosen to kernel | 1.39 (0.27-1.42) | 1.41 (1.06-1.46) | 50968 (24948-52523) | 61.8 (30.0-63.8) | 57802 (28047-59652) | 7 (4-7) | - | 71.3 / 7285 (7251-14246) | 4053 (4048-8043) |
| 500 Mbit/s | kernel to kernel | 56.9 | 49.5 | 122 (88-128) | 0.13 (0.09-0.14) | 122 (88-128) | 0 | 2 | 46.1 / 68.5 (67.2-81.9) | 56.2 |

The reader's capacity is 23.8 MiB/s of datagrams at 200 Mbit/s, about
23.0 of TCP payload once the headers are taken off (inferred).

* **A kernel sender follows a slow carrier; smoltcp without a controller
  does not** (measured). Kernel to kernel and kernel to chosen delivered
  22.8 and 23.0 MiB/s steady at 200 Mbit/s, with 42 and 43 datagrams
  dropped in the receiving QUIC per run, each resent in one of two SACK
  recoveries per run, and no timeout; at 500 Mbit/s kernel to kernel
  56.9 MiB/s with 122 drops. Chosen to kernel collapsed: 1.39 MiB/s,
  50 968 datagrams dropped and 61.8 MiB resent per run, 7 timeouts and
  gaps of 4 s, as chosen to chosen does in `datagram-carrier.md` (table
  DB: 0.77 MiB/s). The drops come after QUIC has acknowledged the
  datagrams, so only TCP's own controller can answer them: the kernel's
  Cubic does, as smoltcp's Cubic did in table DB (inferred, as there).
* **For the VPN** (inferred): downloads from a VM and VM-to-VM traffic
  (kernel senders) slow down for a receiver that falls behind below TCP;
  uploads from the requestor (smoltcp without a controller) still collapse
  (section 11).

## 8. Random loss (secondary), and QUIC's BBR (reference)

Random loss of 0.1 and 1 % on the link in both directions, 36 and 90 ms,
1 Gbit/s, QUIC's Cubic; 0.1 % also with QUIC's BBR. Path-sized buffers as
in section 4. Kernel to kernel and the kernel with chosen at either end on
the datagram carrier, kernel to kernel on the stream (K2's question with
the buffers of section 4). Then four cells of section 4 again with QUIC's
BBR on the clean path: the reference for the observation the tool's defect
invalidated (the note at the top).

    ... --set network.loss=0.1% ... --set quic.cc=bbr ... --label KD-loss-dgram-k2k-qbbr-1g-r90-l0.1

Average and steady MiB/s, and per run the bytes resent, the sender's
retransmitted segments, timeouts, tail loss probes, SACK recoveries and
D-SACKs (kernel senders), TCP's RTT, the kernel sender's largest smoothed
RTT, the longest gap without data, and the runs that were *complete*:
everything sent had arrived 5 s after the end of the transfer. Data that
waits in QUIC's stream (the stream with QUIC's Cubic) or in front of QUIC
(chosen, which has no controller) under loss had not, nor had one run of
kernel to chosen; the rates are measured during the 12 s and are not
affected:

| cell | average | steady | resent MiB | retx | timeouts | loss probes | SACK recoveries | D-SACK | TCP RTT p50 / p99 ms | kernel sRTT at the most, ms | longest gap ms | complete |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| loss-dgram-k2k-qcubic-1g-r36-l0.1 | 1.21 (1.03-1.24) | 1.07 (0.92-1.10) | 0.01 (0.01-0.01) | 14 (13-14) | 0 | 0 | 14 (13-14) | 0 | 36.4 / 72.7 (72.7-77.1) | 37.1 | 61.7 (60.8-64.6) | 3/3 |
| loss-dgram-c2k-qcubic-1g-r36-l0.1 | 1.68 (1.59-1.68) | 1.29 | 0.03 (0.03-1.04) | 28 (27-975) | 0 | - | - | - | 830 (798-881) / 2419 (2372-2517) | - | 1130 (1110-1244) | 0/3 |
| loss-dgram-k2c-qcubic-1g-r36-l0.1 | 1.31 (1.28-1.40) | 1.22 | 0.02 | 16 | 0 | 0 | 15 | 0 | 36.4 / 75.6 (74.1-78.7) | 37.3 (36.3-38.5) | 55.0 (52.1-55.2) | 3/3 |
| loss-stream-k2k-qcubic-1g-r36-l0.1 | 1.28 | 1.21 | 0.00 | 0 | 0 | 0 | 0 | 0 | 347 (327-361) / 899 | 741 (620-776) | 60.5 | 3/3 |
| loss-dgram-k2k-qcubic-1g-r36-l1 | 0.27 (0.27-0.29) | 0.25 (0.24-0.27) | 0.04 (0.04-0.04) | 38 (37-39) | 0 | 0 | 33 (33-35) | 0 | 36.4 / 88.6 (83.5-92.2) | 39.3 (37.7-42.0) | 101 (72.3-118) | 3/3 |
| loss-dgram-c2k-qcubic-1g-r36-l1 | 0.23 (0.22-0.25) | 0.28 (0.26-0.30) | 1.63 (1.51-1.64) | 1524 (1410-1535) | 3 | - | - | - | 4935 (4212-5237) / 6038 | - | 3127 (3003-3248) | 0/3 |
| loss-dgram-k2c-qcubic-1g-r36-l1 | 0.29 | 0.28 | 0.04 (0.04-0.04) | 37 (36-38) | 0 | 0 | 32 (32-35) | 0 | 36.4 / 94.0 | 38.8 (36.9-40.0) | 90.0 (83.9-94.7) | 3/3 |
| loss-stream-k2k-qcubic-1g-r36-l1 | 0.41 | 0.39 | 0.00 | 0 | 0 | 0 (0-1) | 0 | 0 | 570 (570-605) / 2725 | 2784 | 118 (100-140) | 0/3 |
| loss-dgram-k2k-qbbr-1g-r36-l0.1 | 1.75 (1.56-1.77) | 1.07 (0.99-1.09) | 0.02 (0.02-0.02) | 21 (19-23) | 0 | 0 | 17 (16-19) | 0 | 38.6 / 74.1 (72.7-81.9) | 38.8 | 56.2 (51.5-60.5) | 3/3 |
| loss-dgram-c2k-qbbr-1g-r36-l0.1 | 39.1 (22.8-43.0) | 52.9 (23.1-61.6) | 16.4 (15.3-21.6) | 15361 (14357-20229) | 5 (4-8) | - | - | - | 90.4 (90.4-97.8) / 1186 | - | 1082 (1060-1134) | 3/3 |
| loss-stream-k2k-qbbr-1g-r36-l0.1 | 81.4 (79.9-87.8) | 99.4 | 0.00 | 0 | 0 | 0 | 0 | 0 | 106 / 216 (200-220) | 110 (109-135) | 73.9 (70.2-79.5) | 3/3 |
| loss-dgram-k2k-qcubic-1g-r90-l0.1 | 0.72 (0.41-0.78) | 0.38 (0.35-0.50) | 0.01 (0.01-0.01) | 12 (7-13) | 0 | 0 | 11 (7-11) | 0 | 102 (99.8-127) / 354 (200-384) | 99.9 | 186 (111-196) | 3/3 |
| loss-dgram-c2k-qcubic-1g-r90-l0.1 | 0.74 | 0.46 | 2.28 | 2129 (2115-2148) | 2 (2-3) | - | - | - | 1834 / 4382 | - | 3432 | 0/3 |
| loss-dgram-k2c-qcubic-1g-r90-l0.1 | 0.80 | 0.38 | 0.01 | 14 | 0 | 0 | 12 | 0 | 143 (119-145) / 468 (432-477) | 91.9 (90.6-108) | 205 (193-222) | 2/3 |
| loss-stream-k2k-qcubic-1g-r90-l0.1 | 0.75 (0.68-1.06) | 0.57 (0.45-0.66) | 0.00 | 0 | 0 | 0 | 0 | 0 | 1074 (881-1096) / 3667 (2725-5330) | 3195 (2815-3690) | 134 (133-149) | 0/3 |
| loss-dgram-k2k-qcubic-1g-r90-l1 | 0.12 | 0.12 (0.11-0.12) | 0.02 (0.01-0.02) | 15 (14-16) | 0 | 0 | 13 (13-14) | 0 | 99.8 / 216 | 103 (95.7-104) | 154 (147-177) | 3/3 |
| loss-dgram-c2k-qcubic-1g-r90-l1 | 0.09 | 0.10 (0.10-0.13) | 1.08 | 1008 (1007-1011) | 3 (3-5) | - | - | - | 4296 / 7425 | - | 4052 | 0/3 |
| loss-dgram-k2c-qcubic-1g-r90-l1 | 0.12 (0.11-0.13) | 0.12 (0.11-0.13) | 0.02 (0.02-0.02) | 15 (15-18) | 0 | 0 | 14 | 0 | 97.8 / 243 (216-347) | 92.2 (91.4-98.8) | 206 (166-277) | 3/3 |
| loss-stream-k2k-qcubic-1g-r90-l1 | 0.16 | 0.17 (0.17-0.18) | 0.00 | 0 | 0 | 0 (0-1) | 0 | 0 | 1475 (1336-1504) / 3815 (3815-4049) | 3871 (3791-4024) | 207 (168-341) | 0/3 |
| loss-dgram-k2k-qbbr-1g-r90-l0.1 | 0.51 (0.48-0.55) | 0.44 (0.42-0.51) | 0.01 (0.01-0.01) | 7 (7-8) | 0 (0-1) | 0 (0-1) | 7 | 0 (0-1) | 97.8 / 188 (181-309) | 103 (101-106) | 119 (109-775) | 3/3 |
| loss-dgram-c2k-qbbr-1g-r90-l0.1 | 26.7 (18.0-29.4) | 34.7 (12.7-42.5) | 31.5 (14.5-57.3) | 29474 (13555-53579) | 4 (4-6) | - | - | - | 208 (204-238) / 1504 (1390-1504) | - | 1110 (1108-1218) | 3/3 |
| loss-stream-k2k-qbbr-1g-r90-l0.1 | 17.9 (17.3-31.4) | 27.3 (26.6-47.0) | 0.00 | 0 | 0 | 0 | 0 | 0 | 181 (181-204) / 309 (274-391) | 199 (194-232) | 124 (120-151) | 3/3 |

The clean cells with QUIC's BBR (columns as in section 4):

| cell | steady | average | ramp s | link drops | retx | resent MiB | timeouts | SACK recoveries | HyStart exit, segments | TCP RTT p50 / p99 ms | QUIC RTT p50 ms |
|---|---|---|---|---|---|---|---|---|---|---|---|
| bbr-dgram-k2k-path-1g-r36 | 103 | 100 | 0.90 (0.90-1.00) | 506 (387-1135) | 506 (387-1135) | 0.54 (0.41-1.20) | 0 | 2 (1-2) | 4195 (3315-6734) | 51.9 (43.4-51.9) / 108 (80.3-110) | 40.0 |
| bbr-dgram-k2k-path-1g-r90 | 9.47 (4.11-52.9) | 5.77 (2.47-44.8) | 8.30 (2.80-10.1) | 0 (0-1003) | 2 (0-1198) | 0.00 (0.00-1.27) | 0 (0-1) | 0 (0-2) | 847 (167-3366) | 102 (97.8-164) / 243 (174-1284) | 90.3 |
| bbr-dgram-k2k-kdef-1g-r90 | 23.7 (11.3-27.7) | 12.5 (6.31-15.1) | 9.00 (8.30-10.5) | 0 | 0 | 0.00 | 0 | 0 | 368 (333-591) | 104 (102-117) / 248 (208-548) | 90.3 |
| bbr-stream-k2k-path-1g-r90 | 56.5 (53.1-60.3) | 34.6 (31.0-53.7) | 8.10 (1.60-8.20) | 25580 (21016-168312) | 0 | 0.00 | 0 | 0 | 209 (0-346) | 119 (115-291) / 384 (376-477) | 90.4 (90.3-99.7) |

* **With QUIC's Cubic a kernel sender gets on datagrams what it gets on the
  stream** (measured): 1.21 and 1.28 MiB/s on average (datagrams, stream) at
  0.1 % and 36 ms, 0.72 and 0.75 at 90 ms; at 1 % 0.27 and 0.41, 0.12 and
  0.16. Both are of the order of the bound of a TCP that halves on loss, about
  1.2·MSS/(RTT·√p) (1.13 MiB/s at 36 ms and 0.45 at 90 ms for 0.1 % and
  segments of 1 121 bytes; inferred from the model). On the stream that is
  QUIC's Cubic, which sees the loss; on datagrams the kernel's Cubic sees it
  too, and the slower of the two sets the rate. Kernel to chosen got 1.31 and
  0.80 at 0.1 % and 36 and 90 ms, chosen to kernel 1.68 and 0.74. As with
  smoltcp (`datagram-carrier.md`, section 10), QUIC's controller decides; the
  carrier does not.
* **The kernel repairs random loss on datagrams by SACK alone** (measured):
  about one SACK recovery per lost segment (14 recoveries for 14
  retransmitted segments per run at 0.1 % and 36 ms), one timeout and one
  D-SACK in the 30 runs of a kernel sender on datagrams. Its window waits
  nowhere: TCP's RTT at the median 36.4 ms at 36 ms and 98 to 143 ms at
  90 ms, against 347 to 1 475 ms on the stream, where the kernel never
  sees the loss and its window waits in QUIC's stream (as in K2, section 9.3).
* **Chosen sending to a kernel times out under loss** (measured): 2 to 3
  timeouts per run at 90 ms and at 1 %, TCP's RTT 0.8 to 4.9 s at the
  median: without a controller its window waits in QUIC's datagram send
  buffer while QUIC's Cubic crawls, as smoltcp to smoltcp does
  (`datagram-carrier.md`, section 10).
* **With QUIC's BBR the stream is far ahead under loss** (measured,
  reference only): 81.4 against 1.75 MiB/s on average at 0.1 % and
  36 ms, 17.9 against 0.51 at 90 ms. BBR keeps QUIC fast under random
  loss, but on datagrams the kernel's Cubic sees every loss and stays at
  its bound whatever QUIC runs. Chosen to kernel lies between (39.1 and
  26.7, 4 to 5 timeouts per run).
* **QUIC's BBR on the clean path at 90 ms, re-checked** (measured,
  reference only). Kernel to kernel on datagrams averaged 5.77 (2.47-44.8)
  MiB/s, steady 9.47 (4.11-52.9), against 34.6 and 56.5 on the stream; at
  36 ms 100 MiB/s on average. In two of the three runs at 90 ms the ACK
  direction's QUIC window (BBR) fell to 6 to 8 KiB in the second second
  and stayed there for about five seconds, the ACK datagrams waited up to
  1.4 s in QUIC's send buffer, and the kernel sender sat at a window of
  134 to 146 segments (1 MiB/s) for four to six seconds, limited by its
  peer's receive window (1.3 to 5.4 s per run), which grows only as data
  arrives and reaches the sender only in ACKs (inferred); in the third run
  the ACK direction's window grew to 543 KiB and the rate reached 50 to 56
  MiB/s within three seconds. The observation of the discarded cells (two
  runs out of three nearly stalled at 90 ms) holds with the fixed tool.
  BBR's estimate of the ACK direction's bandwidth starts from a trickle
  of ACKs and does not grow while the ACKs it lets through keep the data
  direction slow (inferred, not investigated).
  With the kernel's default buffers the same cell gave 23.7 (11.3-27.7)
  MiB/s steady against 31.6 with QUIC's Cubic, and at 36 ms BBR on
  datagrams was close to Cubic (103 against 107).

## 9. The stream carriers: tables K1, K2 and K5

Tables K1, K2 and K5 were measured first, before the change of scope to
one connection and the datagram carrier, on the stream carriers only and
with builds of commit 47a12ec. Their sections follow unchanged in
substance; the references in them point to the sections of this version.

### 9.1 A spot check with the builds of table KD (KS)

One cell of each table, six runs with the builds of table KD (the same
command lines and namespace settings as in the tables; `matrix.py cells
KS` lists them), against the three published runs:

    ... --label K1-k2k-large-kbig-1g-r90 --repeat 6

| cell | table | runs | steady | average | HyStart exit, segments | kernel retx | timeouts | TCP RTT p50 ms |
|---|---|---|---|---|---|---|---|---|
| K1-k2k-large-kbig-1g-r90 | K1 | 3 | 110 | 80.5 (71.6-81.5) | 1280 (649-1288) | 0 | 0 | 243 (216-248) |
| K1-k2k-large-kbig-1g-r90 | KS | 6 | 103 (85.8-110) | 66.6 (49.5-82.1) | 490 (174-1280) | 0 | 0 | 204 (157-248) |
| K2-k2k-large-qbbr-r36-l0.1 | K2 | 3 | 98.7 (97.5-103) | 80.0 (77.1-81.4) | 465 (448-779) | 1101 (493-1106) | 0 | 148 (137-148) |
| K2-k2k-large-qbbr-r36-l0.1 | KS | 6 | 102 | 81.1 (73.6-88.3) | 787 (240-1282) | 1364 (809-3778) | 0 | 141 (137-145) |
| K5-ship-down-r36 | K5 | 3 | 7.50 (7.25-10.6) | 9.35 (9.30-9.95) | 325 (278-329) | 580 (399-799) | 6 (6-8) | 37.1 |
| K5-ship-down-r36 | KS | 6 | 8.23 (7.65-11.8) | 9.75 (9.46-10.5) | 178 (168-591) | 544 (261-1132) | 6 (6-8) | 37.1 |

* **The same picture** (measured). The BBR cell of K2 and the download as
  shipped of K5 agree within the spread: 102 against 98.7 and 8.23 against
  7.50 MiB/s steady, the same retransmissions (500 to 3 800 per run in
  K2, all repairing drops at the sender's device) and 6 to 8 timeouts per
  run in K5.
* **K1's average depends on where HyStart ends slow start** (measured).
  Kernel to kernel at 90 ms the six runs averaged 49.5 to 82.1 MiB/s
  against 71.6 to 81.5 published. In every run the average follows the
  window at which HyStart ended slow start: 82 MiB/s at 1 280 segments,
  71 to 73 at about 645, 60 to 62 at about 335, 49.5 at 174; the three
  published runs ended at 1 280, 649 and 1 288, the new ones mostly lower.
  The steady rate of the run that ended at 174 segments (85.8) was still
  growing in the second half. The finding of K1 (a kernel sender's slow
  start, ended early by HyStart, slows the ramp-up) holds; how much it
  costs varies more than three runs showed.

### 9.2 K1: one connection without loss

One TCP upload between two nodes over the `stream` carrier, 12 s, no loss,
in three directions: smoltcp 0.14 sending to the kernel (`s2k`), the kernel
sending to smoltcp (`k2s`), and kernel to kernel (`k2k`). smoltcp runs
without congestion control, as in table A of the results document.
*Default windows*: QUIC as shipped, smoltcp buffers of 1.25 MB, shipped
build; *32 MiB windows*: stream window 32 MiB, send window 128 MiB, smoltcp
buffers 32 MiB, patched build. The kernel's buffers are either as this
kernel sets them (`tcp_rmem` up to 32 MiB, `tcp_wmem` up to 4 MiB) or
*raised* to 64 MiB both. The TUN devices have a queue of 10 000 packets;
the last table has the device's default of 500.

One cell (`K1-k2k-large-kbig-1g-r90`; namespaces: `kernel-netns.sh set all
defaults txqueuelen=10000 rmem=4096,131072,67108864
wmem=4096,16384,67108864`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set tcp.buffer=32MiB --set tcp.stack=kernel --repeat 3

`--set node.1.tcp-stack=kernel` instead of `--set tcp.stack=kernel` makes
the receiver the only kernel node (`s2k`), `node.0` the sender (`k2s`).
*smoltcp both ends* is table A of the results document.

Default windows (shipped build), steady MiB/s, kernel buffers as they are
/ raised:

| RTT ms | link | smoltcp both ends | smoltcp to kernel | kernel to smoltcp | kernel to kernel |
|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 28.3 | 27.1 / 27.2 | 28.2 / 28.2 | 28.0 / 28.0 |
| 90 | 1 Gbit/s | 11.4 | 11.3 / 11.3 | 11.4 / 11.4 | 11.3 / 11.3 |
| 150 | 1 Gbit/s | 6.83 | 6.83 / 6.83 | 6.84 / 6.85 | 6.78 / 6.78 |
| 90 | unlimited | 12.7 | 11.6 / 11.8 | 12.6 / 12.6 | 12.4 / 12.5 |

32 MiB windows (patched build), steady MiB/s, kernel buffers as they are /
raised:

| RTT ms | link | smoltcp both ends | smoltcp to kernel | kernel to smoltcp | kernel to kernel |
|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 111 | 111 / 111 | 73.5 / 111 | 73.4 / 110 |
| 90 | 1 Gbit/s | 111 | 111 / 111 | 31.6 / 111 | 31.6 / 110 |
| 150 | 1 Gbit/s | 87.9 | 94.8 (94.3-107) / 93.2 (86.3-102) | 23.4 (22.9-27.1) / 68.8 (65.7-78.8) | 27.5 / 90.0 |
| 90 | unlimited | 303 | 210 / 302 | 37.7 / 302 (287-303) | 35.3 (34.8-37.4) / 232 (212-238) |

Details with the kernel's buffers raised: average MiB/s, ramp-up, the
congestion window at which HyStart ended the kernel sender's slow start
(segments; 0 if it did not), the kernel sender's retransmissions and
timeouts per run, its smoothed RTT at the end, CPU seconds per GiB (`sim`
alone / with both agents), peak memory (`sim` / the agents) and the
kernel's socket memory in use at the most (the sender's queued data / the
receiver's unread data). smoltcp on both ends, same build and day
(`KC`): 16.6 s/GiB and 140 MiB with 32 MiB windows at 90 ms, 39.8 s/GiB
and 30 MiB with default windows.

| cell | average | ramp s | HyStart exit, segments | retx / timeouts | kernel sRTT ms | s/GiB sim / all | peak RSS MiB sim / agents | socket memory MiB snd / rcv |
|---|---|---|---|---|---|---|---|---|
| K1-s2k-def-kbig-1g-r36 | 26.5 | 0.80 | - | - / - | - | 32.6 / 44.3 | 30.3 (27.4-32.6) / 12.7 | - / 1.20 (0.87-1.40) |
| K1-s2k-def-kbig-1g-r90 | 10.6 | 1.30 (1.20-1.30) | - | - / - | - | 37.3 / 61.6 | 30.1 (26.8-31.2) / 12.7 | - / 0.36 (0.24-0.69) |
| K1-s2k-def-kbig-1g-r150 | 6.14 | 1.80 (1.70-1.80) | - | - / - | - | 38.0 (35.6-38.5) / 75.5 | 28.5 (25.7-30.4) / 12.7 | - / 0.25 |
| K1-s2k-def-kbig-unl-r90 | 10.9 | 1.30 | - | - / - | - | 15.5 / 36.3 | 30.5 (25.5-32.0) / 12.7 | - / 1.71 (1.36-1.83) |
| K1-k2s-def-kbig-1g-r36 | 26.9 (24.8-26.9) | 1.20 (1.20-2.40) | 301 (57-309) | 0 / 0 | 45.7 | 37.4 / 44.9 | 30.4 (26.9-30.8) / 12.8 | 7.26 / - |
| K1-k2s-def-kbig-1g-r90 | 10.5 | 1.30 | 1714 (1274-1717) | 0 / 0 | 104 | 39.3 / 59.1 | 28.7 (26.0-30.3) / 12.6 | 14.1 (10.6-14.1) / - |
| K1-k2s-def-kbig-1g-r150 | 6.14 | 1.80 | 1714 (1270-1715) | 0 / 0 | 175 (170-180) | 39.6 / 72.6 | 28.2 (25.7-28.9) / 12.6 | 13.7 (10.6-14.2) / - |
| K1-k2s-def-kbig-unl-r90 | 11.6 | 1.30 (1.30-1.40) | 1260 (0-1284) | 0 / 0 | 95.5 | 15.8 / 33.7 | 26.9 (25.6-28.6) / 12.6 | 10.9 (10.7-14.4) / - |
| K1-k2k-def-kbig-1g-r36 | 23.6 | 3.10 | 28 | 376 (345-521) / 0 | 38.0 (36.0-144) | 37.5 / 55.9 | 28.2 / 25.3 | 63.4 / 13.6 (12.9-23.0) |
| K1-k2k-def-kbig-1g-r90 | 10.6 | 1.30 (1.30-2.60) | 1280 (328-1284) | 0 / 0 | 844 (652-851) | 39.7 / 78.7 | 28.0 (26.9-28.4) / 25.0 | 46.2 (36.3-46.8) / 0.28 (0.26-0.47) |
| K1-k2k-def-kbig-1g-r150 | 6.21 | 1.80 | 1283 (1258-1286) | 0 / 0 | 948 | 40.3 / 103 | 27.8 (26.2-28.3) / 25.3 | 30.6 / 0.26 (0.25-0.47) |
| K1-k2k-def-kbig-unl-r90 | 11.7 | 1.30 (1.30-1.50) | 1244 (648-1262) | 0 / 0 | 794 (714-833) | 21.0 / 55.8 | 27.6 (26.0-28.1) / 24.9 | 47.9 (42.3-49.5) / 0.56 (0.50-0.74) |
| K1-s2k-large-kbig-1g-r36 | 107 | 1.00 | - | - / - | - | 17.5 / 20.3 | 102 (97.1-104) / 12.7 | - / 1.94 (0.91-2.29) |
| K1-s2k-large-kbig-1g-r90 | 98.0 | 2.00 (1.90-2.00) | - | - / - | - | 17.5 / 20.5 | 111 (106-117) / 12.7 | - / 1.54 (1.26-1.61) |
| K1-s2k-large-kbig-1g-r150 | 77.2 (72.2-83.6) | 2.70 (2.60-3.00) | - | - / - | - | 18.2 / 21.6 | 118 / 12.7 | - / 0.45 (0.40-1.59) |
| K1-s2k-large-kbig-unl-r90 | 271 | 1.80 | - | - / - | - | 4.60 / 6.03 | 108 (100-109) / 12.7 | - / 6.19 (6.16-8.04) |
| K1-k2s-large-kbig-1g-r36 | 94.3 | 2.70 (2.30-2.70) | 171 (161-297) | 0 / 0 | 290 (258-290) | 17.7 / 19.0 | 119 / 12.9 | 59.1 (57.9-63.7) / - |
| K1-k2s-large-kbig-1g-r90 | 82.9 (74.9-98.2) | 4.40 (1.80-5.40) | 631 (0-1158) | 0 (0-288) / 0 | 267 (135-290) | 18.5 (17.5-19.4) / 20.1 (18.8-21.3) | 124 (98.3-134) / 12.6 | 62.5 / - |
| K1-k2s-large-kbig-1g-r150 | 53.6 (43.7-58.3) | 5.40 (5.00-6.90) | 2557 (1243-2603) | 17644 (17612-19024) / 0 | 174 (159-234) | 21.3 (20.5-23.3) / 24.0 (22.9-26.9) | 117 / 12.7 | 64.0 / - |
| K1-k2s-large-kbig-unl-r90 | 192 (167-194) | 6.10 (6.10-7.20) | 1248 (653-1325) | 0 / 0 | 107 | 5.92 (5.88-6.27) / 6.77 (6.73-7.28) | 135 (129-141) / 12.7 | 64.0 / - |
| K1-k2k-large-kbig-1g-r36 | 81.3 | 4.10 | 28 | 0 / 0 | 324 (320-344) | 19.2 / 24.2 | 85.0 / 25.0 | 60.9 (56.0-63.1) / 0.59 (0.31-0.71) |
| K1-k2k-large-kbig-1g-r90 | 80.5 (71.6-81.5) | 4.70 (4.50-5.90) | 1280 (649-1288) | 0 / 0 | 365 (330-365) | 19.3 / 24.4 | 101 (97.2-103) / 25.0 | 63.9 / 3.53 (2.06-8.12) |
| K1-k2k-large-kbig-1g-r150 | 55.6 | 7.80 | 1284 (1278-1288) | 0 / 0 | 317 | 21.9 / 29.1 | 108 (106-112) / 25.3 | 63.4 / 0.60 (0.50-0.79) |
| K1-k2k-large-kbig-unl-r90 | 151 (141-154) | 6.20 | 1280 (1280-1281) | 1190 (1047-2405) / 0 | 91.6 (90.5-96.5) | 6.85 (6.75-7.36) / 9.82 (9.75-10.6) | 130 (119-136) / 25.0 | 64.1 / 46.7 (12.6-54.1) |

The TUN device's own queue of 500 packets instead of 10 000 (kernel
buffers raised): steady MiB/s, against the same cell with 10 000;
retransmissions and packets the device dropped per run; the time `sim`
held the device because the carrier was full:

| cell | steady | with queue 10000 | retx | device drops | held s |
|---|---|---|---|---|---|
| K1-k2s-def-kbig-tql500-1g-r36 | 28.2 | 28.2 | 0 | 0 | 4.16 |
| K1-k2s-def-kbig-tql500-1g-r90 | 11.4 | 11.4 | 0 | 0 | 5.43 |
| K1-k2s-def-kbig-tql500-1g-r150 | 6.84 | 6.85 | 0 | 0 | 5.54 (5.45-5.76) |
| K1-k2k-def-kbig-tql500-1g-r36 | 16.3 (14.9-16.3) | 28.0 | 331 (54-442) | 331 (54-442) | 0.32 (0.00-1.50) |
| K1-k2k-def-kbig-tql500-1g-r90 | 11.3 | 11.3 | 69 (68-73) | 69 (68-73) | 11.2 (10.5-11.3) |
| K1-k2k-def-kbig-tql500-1g-r150 | 6.79 | 6.78 | 75 (74-109) | 75 (74-109) | 11.2 (10.3-11.4) |
| K1-k2s-large-kbig-tql500-1g-r36 | 109 | 111 | 5133 (4700-7032) | 4288 (2334-4700) | 0.00 (0.00-0.00) |
| K1-k2s-large-kbig-tql500-1g-r90 | 108 (91.6-111) | 111 | 7863 (2083-14613) | 3792 (2083-4582) | 0.00 (0.00-0.01) |
| K1-k2s-large-kbig-tql500-1g-r150 | 73.8 (61.8-79.1) | 68.8 (65.7-78.8) | 15746 (3728-15936) | 6652 (3728-10057) | 0.01 (0.00-0.01) |
| K1-k2k-large-kbig-tql500-1g-r36 | 15.0 (14.7-16.6) | 110 | 122 (50-421) | 122 (50-421) | 0.00 (0.00-0.01) |
| K1-k2k-large-kbig-tql500-1g-r90 | 6.08 (6.08-6.69) | 110 | 608 (221-806) | 608 (221-806) | 0.01 (0.00-0.01) |
| K1-k2k-large-kbig-tql500-1g-r150 | 40.7 (37.7-42.7) | 90.0 | 384 (360-432) | 384 (360-432) | 0.00 (0.00-0.00) |

* **Default windows: the kernel changes nothing in the rate** (measured).
  Every direction gives the QUIC stream window per round trip: 28.0 to
  28.2, 11.3 to 11.4 and 6.78 to 6.85 MiB/s at 36, 90 and 150 ms, against
  28.3, 11.4 and 6.83 with smoltcp on both ends. The kernel as receiver is
  slightly behind at 36 ms and without a link limit (27.1 and 11.6).
* **A kernel sender fills the device and its own RTT** (measured). With
  nothing lost, Cubic's window grows until the peer's window or the send
  buffer stops it. Against a kernel receiver, whose window autotunes to
  tens of MiB, the excess waits in the TUN device's queue: `sim` held the
  device for 9 to 14 s of each 12 s run, and the sender's smoothed RTT
  reached 0.55 to 0.95 s on paths of 90 and 150 ms (smoltcp's TCP RTT: 104
  and 174 ms), with up to 64 MiB of the sender's socket memory in use.
  Against smoltcp's fixed 1.25 MB window it stays at the path's RTT. The
  rate is the same; the queue costs memory and delays anything else on the
  device (requests beside a bulk transfer were not measured; section 13).
* **The kernel's default send buffer caps a kernel sender at about 3.5 MiB
  per round trip** (measured). With 32 MiB windows and `tcp_wmem` as this
  kernel has it, autotuning stopped at 4 MiB in every run: 73.5, 31.6 and
  23 to 28 MiB/s at 36, 90 and 150 ms, 35 to 38 without a link limit,
  where smoltcp gives 111, 111, 87.9 and 303. With 64 MiB allowed the
  kernel sender reaches 110 to 111 at 36 and 90 ms; at 150 ms 90 (kernel
  to kernel) and 69 (to smoltcp, which lost packets in the TUN queue once
  the kernel's window outgrew the QUIC windows, 17 600 retransmissions per
  run). On the receiving side the default `tcp_rmem` (32 MiB) caps smoltcp
  to the kernel without a link limit at 210 MiB/s, against 302 with
  64 MiB.
* **The kernel's slow start, cut short by HyStart, slows the ramp-up**
  (measured). smoltcp has no congestion control here, so only QUIC's slow
  start ramps (0.8 to 2.7 s). A kernel sender runs its own: kernel to kernel, HyStart
  ended it at 28 segments in every run at 36 ms and at 330 to 1 290 at 90
  and 150 ms, after which Cubic grows slowly. Kernel to kernel the ramp took
  3.1 s with default windows at 36 ms (0.8 for smoltcp), and 4.1 to 7.8 s
  with 32 MiB windows, the average falling to 81, 80 and 56 MiB/s against
  steady rates of 110, 110 and 90. HyStart ends slow start when the round
  trip grows by more than an eighth of the lowest (4 to 16 ms); the
  kernel's first bursts wait in QUIC's send buffer behind QUIC's own slow
  start, which grows the round trip (inferred).
* **The TUN device's default queue of 500 packets drops a kernel sender's
  bursts** (measured). Kernel to kernel with 32 MiB windows: 15.0, 6.08
  and 40.7 MiB/s instead of 110, 110 and 90, with 50 to 810 packets
  dropped by the device per run while `sim` held nothing (0.00 s): the
  bursts alone overflow it. TCP Small Queues would let a socket put about
  1 ms of data at its pacing rate below it (about 100 packets at
  110 MiB/s); a TUN device
  frees each packet from its socket as it takes it, so TSQ does not limit
  its queue (source; the drops agree). Each drop is a loss to TCP: SACK
  recovery, Cubic reduces its window. Kernel to smoltcp lost thousands of
  packets per run and still kept 108 to 109 MiB/s at 36 and 90 ms (the
  difference not explained). With default windows the queue of 500 costs
  only at 36 ms (16.3 against 28.0). Every other cell here uses 10 000;
  section 6 has the datagram carrier.
* **CPU** (measured). Counting both agents, the kernel costs more per byte
  than smoltcp: kernel to kernel 24 to 29 s/GiB with 32 MiB windows at
  1 Gbit/s against 16.6 for smoltcp on both ends (90 ms, the same day),
  and 56 to 103 s/GiB with default windows against 39.8. `sim` alone is
  close to smoltcp (19 to 22 with 32 MiB windows), as the kernel's receive
  path runs in it (packets written into a TUN device are processed in the
  writer's thread). The receiving kernel acknowledges about every second
  segment and processes every segment on its own (no GRO); a VM's
  virtio-net receiver merges segments (GRO) and would cost less per byte
  (source, not measured).
* **Memory** (measured). `sim`'s peak RSS with two kernel nodes is 85 to
  108 MiB with 32 MiB windows (140 with smoltcp, which allocates its 32
  MiB buffers in the process), each agent 12.7 MiB; the kernel's socket
  memory is outside both: up to 64 MiB queued at the sender.

### 9.3 K2: random loss on the stream carrier

One upload over the `stream` carrier with random loss on the link in both
directions, 1 Gbit/s, 36 and 90 ms, QUIC's Cubic and BBR, a kernel sender:
kernel to kernel and kernel to smoltcp with 16 MiB windows (stream window
16 MiB, send window 64 MiB, smoltcp buffers 16 MiB, patched build, the
kernel's buffers raised), and kernel to kernel with default windows
(shipped build, the kernel's buffers as they are and the TUN device's own
queue of 500 packets). *smoltcp both ends* is
the `stream / none` column of table B of the results document (16 MiB) and
table VBW of `smoltcp-versions.md` (default windows, 0.14).

One cell (`K2-k2k-large-qbbr-r90-l0.1`; namespaces: `kernel-netns.sh set
all defaults txqueuelen=10000 rmem=4096,131072,67108864
wmem=4096,16384,67108864`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set tcp.stack=kernel --repeat 3

Steady MiB/s:

| QUIC | RTT ms | loss % | smoltcp both ends, 16 MiB | kernel to kernel, 16 MiB | kernel to smoltcp, 16 MiB | smoltcp both ends, default | kernel to kernel, default |
|---|---|---|---|---|---|---|---|
| cubic | 36 | 0.01 | 7.25 | 4.41 (4.18-4.61) | 4.21 (3.88-5.58) | - | - |
| cubic | 36 | 0.1 | 1.62 | 1.21 | 1.33 (1.32-1.63) | 1.62 | 1.21 |
| cubic | 36 | 1 | 0.39 | 0.39 | 0.39 | 0.39 | 0.39 |
| cubic | 90 | 0.01 | 6.18 | 4.99 (4.76-5.08) | 4.83 (4.56-6.18) | - | - |
| cubic | 90 | 0.1 | 0.46 | 0.66 (0.46-0.66) | 0.66 (0.45-0.66) | 0.46 | 0.45 (0.45-0.66) |
| cubic | 90 | 1 | 0.18 | 0.17 | 0.17 | 0.18 | 0.17 |
| bbr | 36 | 0.01 | 96.3 | 102 | 103 | - | - |
| bbr | 36 | 0.1 | 98.7 | 98.7 (97.5-103) | 100 (96.2-103) | 20.2 | 12.1 (11.9-12.9) |
| bbr | 36 | 1 | 89.9 | 87.8 (72.7-94.3) | 87.5 (58.2-96.9) | 14.1 | 9.07 (8.57-10.3) |
| bbr | 90 | 0.01 | 62.9 | 51.1 (15.5-60.3) | 60.4 (57.2-61.8) | - | - |
| bbr | 90 | 0.1 | 64.2 | 32.6 (25.7-46.3) | 71.4 (61.0-73.4) | 8.75 | 6.26 (5.55-8.85) |
| bbr | 90 | 1 | 56.5 | 17.9 (2.74-19.4) | 51.8 (50.1-53.5) | 6.12 | 5.67 (4.69-5.95) |

Per run: packets QUIC declared lost (both directions), the kernel sender's
retransmitted segments, retransmission timeouts and tail loss probes,
D-SACK reports (a retransmission the receiver already had), SACK
recoveries, packets the TUN devices dropped, the longest gap without data,
the sender's smoothed RTT at the end:

| cell | steady (average) | QUIC lost | kernel retx | timeouts | loss probes | D-SACK | SACK recoveries | device drops | longest stall ms | kernel sRTT ms |
|---|---|---|---|---|---|---|---|---|---|---|
| K2-k2k-large-qcubic-r36-l0.01 | 4.41 (4.18-4.61) (6.23) | 16 | 0 | 0 | 0 | 0 | 0 | 0 | 52.2 (49.9-57.1) | 960 (912-986) |
| K2-k2k-large-qcubic-r36-l0.1 | 1.21 (1.29) | 30 (29-30) | 0 | 0 | 0 | 0 | 0 | 0 | 59.9 (56.8-61.8) | 654 (624-746) |
| K2-k2k-large-qcubic-r36-l1 | 0.39 (0.40) | 95 (95-96) | 0 | 0 | 0 (0-1) | 0 | 0 | 0 | 112 (99.7-148) | 2727 |
| K2-k2s-large-qcubic-r36-l0.01 | 4.21 (3.88-5.58) (6.21) | 16 (15-23) | 0 | 0 | 0 | 0 | 0 | 0 | 49.3 (48.8-51.7) | 958 (827-1222) |
| K2-k2s-large-qcubic-r36-l0.1 | 1.33 (1.32-1.63) (1.52) | 34 (34-43) | 0 | 0 | 0 | 0 | 0 | 0 | 58.5 | 1284 (1262-1465) |
| K2-k2s-large-qcubic-r36-l1 | 0.39 (0.41) | 93 (89-94) | 0 | 0 | 0 | 0 | 0 | 0 | 72.4 (72.3-115) | 2825 |
| K2-k2k-def-qcubic-r36-l0.1 | 1.21 (1.26) | 29 | 0 | 0 | 0 | 0 | 0 | 0 | 59.2 (56.4-61.0) | 616 (600-637) |
| K2-k2k-def-qcubic-r36-l1 | 0.39 (0.40) | 93 (93-94) | 0 | 0 | 0 (0-1) | 0 | 0 | 0 | 114 (110-155) | 2706 |
| K2-k2k-large-qcubic-r90-l0.01 | 4.99 (4.76-5.08) (6.65) | 17 (17-18) | 0 | 0 | 0 | 0 | 0 | 0 | 128 (120-144) | 2188 (1905-2370) |
| K2-k2k-large-qcubic-r90-l0.1 | 0.66 (0.46-0.66) (0.75) | 25 (25-27) | 0 | 0 | 0 | 0 | 0 | 0 | 132 (127-150) | 3657 (2440-3661) |
| K2-k2k-large-qcubic-r90-l1 | 0.17 (0.16) | 38 (38-39) | 0 | 0 | 1 (0-1) | 0 | 0 | 0 | 181 (154-240) | 3893 |
| K2-k2s-large-qcubic-r90-l0.01 | 4.83 (4.56-6.18) (6.51) | 17 (17-23) | 0 | 0 | 0 | 0 | 0 | 0 | 124 (120-127) | 2054 (1750-3939) |
| K2-k2s-large-qcubic-r90-l0.1 | 0.66 (0.45-0.66) (0.76) | 25 (25-29) | 0 | 0 | 0 | 0 | 0 | 0 | 137 | 5604 (4319-5988) |
| K2-k2s-large-qcubic-r90-l1 | 0.17 (0.16) | 38 (37-38) | 0 | 0 | 0 (0-1) | 0 | 0 | 0 | 162 (154-192) | 4039 (3786-4072) |
| K2-k2k-def-qcubic-r90-l0.1 | 0.45 (0.45-0.66) (1.01) | 27 (25-29) | 0 (0-20) | 0 | 0 | 0 | 0 (0-1) | 3 (0-20) | 139 (132-245) | 2334 (418-3641) |
| K2-k2k-def-qcubic-r90-l1 | 0.17 (0.16) | 38 | 0 | 0 | 0 (0-1) | 0 | 0 | 0 | 200 (164-217) | 3883 |
| K2-k2k-large-qbbr-r36-l0.01 | 102 (93.9) | 11453 (8946-12421) | 305 (125-1036) | 0 | 0 | 0 | 1 | 305 (125-1036) | 269 (239-278) | 252 (230-270) |
| K2-k2k-large-qbbr-r36-l0.1 | 98.7 (97.5-103) (80.0) | 10407 (5928-18148) | 1101 (493-1106) | 0 | 0 | 0 | 1 (1-2) | 1101 (493-1106) | 298 (265-349) | 212 (148-227) |
| K2-k2k-large-qbbr-r36-l1 | 87.8 (72.7-94.3) (61.8) | 14373 (12843-18017) | 1937 (1252-3449) | 0 | 0 | 0 | 2 (1-2) | 1937 (1252-3449) | 294 (267-359) | 192 (154-236) |
| K2-k2s-large-qbbr-r36-l0.01 | 103 (94.3) | 13052 (9093-39687) | 0 | 0 | 0 | 0 | 0 | 0 | 76.7 (69.6-90.6) | 160 (153-180) |
| K2-k2s-large-qbbr-r36-l0.1 | 100 (96.2-103) (97.4) | 4380 (2470-9074) | 0 | 0 | 0 | 0 | 0 | 0 | 67.8 (58.7-93.6) | 169 (154-187) |
| K2-k2s-large-qbbr-r36-l1 | 87.5 (58.2-96.9) (64.3) | 17708 (9861-25803) | 0 | 0 | 0 | 0 | 0 | 0 | 103 (75.2-138) | 218 (191-1132) |
| K2-k2k-def-qbbr-r36-l0.1 | 12.1 (11.9-12.9) (12.4) | 196 (185-199) | 561 (342-679) | 0 | 0 | 0 | 4 (3-4) | 561 (342-679) | 72.7 (70.1-107) | 63.0 (54.6-67.9) |
| K2-k2k-def-qbbr-r36-l1 | 9.07 (8.57-10.3) (9.88) | 1495 (1249-1555) | 245 (190-415) | 0 | 0 | 0 | 5 (4-5) | 245 (190-415) | 130 (115-140) | 58.8 (48.9-87.2) |
| K2-k2k-large-qbbr-r90-l0.01 | 51.1 (15.5-60.3) (30.8) | 20947 (16-70095) | 2 (0-252) | 0 (0-1) | 0 (0-1) | 0 (0-2) | 0 (0-2) | 0 (0-252) | 540 (150-977) | 265 (94.9-323) |
| K2-k2k-large-qbbr-r90-l0.1 | 32.6 (25.7-46.3) (22.7) | 4485 (192-11292) | 0 | 0 | 0 | 0 | 0 | 0 | 121 (109-124) | 256 (221-351) |
| K2-k2k-large-qbbr-r90-l1 | 17.9 (2.74-19.4) (13.6) | 2284 (269-2288) | 0 | 0 | 0 (0-1) | 0 | 0 | 0 | 181 (164-217) | 221 (123-362) |
| K2-k2s-large-qbbr-r90-l0.01 | 60.4 (57.2-61.8) (53.4) | 80664 (75181-88208) | 0 (0-271) | 0 | 0 | 0 | 0 (0-1) | 0 (0-271) | 262 (124-341) | 209 (132-439) |
| K2-k2s-large-qbbr-r90-l0.1 | 71.4 (61.0-73.4) (61.8) | 25490 (2479-57281) | 0 | 0 | 0 | 0 | 0 | 0 | 137 (107-150) | 218 (203-224) |
| K2-k2s-large-qbbr-r90-l1 | 51.8 (50.1-53.5) (37.0) | 16838 (6259-18726) | 0 | 0 | 0 | 0 | 0 | 0 | 181 (137-203) | 250 (214-295) |
| K2-k2k-def-qbbr-r90-l0.1 | 6.26 (5.55-8.85) (6.27) | 101 (88-102) | 780 (377-1340) | 0 | 0 | 0 | 4 (2-6) | 780 (377-1340) | 190 (134-356) | 129 (106-135) |
| K2-k2k-def-qbbr-r90-l1 | 5.67 (4.69-5.95) (4.23) | 670 (552-835) | 143 (9-236) | 0 | 0 (0-1) | 0 | 2 (1-2) | 143 (9-236) | 228 (201-368) | 198 (173-271) |

* **QUIC's repair does not make the kernel retransmit** (measured). Over
  the 96 runs the kernel senders retransmitted 16 666 segments, and the TUN
  devices dropped 16 667 packets: every retransmission repaired a drop at
  the sender's own device (its queue, 10 000 packets with 16 MiB windows
  and 500 with default windows, overflowing under
  back-pressure, section 6), none a delay of QUIC's. QUIC repaired 10 to 80 000
  packets per run underneath without a trace in the kernel's counters.
* **Timeouts and spurious retransmissions: one timeout, nine tail loss
  probes and two D-SACKs in 96 runs** (measured). The timeout came in a run
  of `K2-k2k-large-qbbr-r90-l0.01` with a gap of 977 ms (QUIC repaired 11
  packets in that run), above the kernel's RTO of about 300 ms then; it cost
  434 ms in recovery and two retransmitted segments, and the kernel itself
  undid it as spurious (`TCPLossUndo`). The tail loss probes (at most one
  per run) and the two D-SACKs are the only other trace of QUIC's repair.
  The kernel's RTO is its smoothed RTT plus four deviations, at least
  200 ms; QUIC repairs a loss in about one round trip plus its loss
  detection, so only a repair that takes several round trips, or comes
  when the kernel's RTT is still low, can fire it (inferred).
* **Under QUIC's Cubic the rate is QUIC's, as with smoltcp** (measured):
  1.2 to 1.6, 0.39, 0.45 to 0.66 and 0.17 MiB/s at 0.1 and 1 %, the same as
  smoltcp within the spread; at 0.01 % 4.2 to 5.0 against 6.2 to 7.3. The
  kernel's window, which sees no loss, fills QUIC's send buffer and the
  device, and its RTT grows to 0.6 to 5.6 s; its RTO grows with it, so it
  never fires.
* **Under BBR a kernel sender matches smoltcp at 36 ms and falls behind
  kernel to kernel at 90 ms** (measured): 98.7 and 87.8 MiB/s at 0.1 and
  1 % at 36 ms (smoltcp 98.7, 89.9); at 90 ms kernel to smoltcp 71.4 and
  51.8 (64.2, 56.5) but kernel to kernel 32.6 and 17.9. Nothing was lost
  there (no retransmission, no device drop): HyStart ended the sender's
  slow start at 270 to 640 segments, and Cubic's window then grew through
  the whole run (ramp 8.0 to 8.6 s; 0.7 MiB/s in the first second, 62 in
  the eleventh, in one run). Against smoltcp HyStart ended it at 2 200 to
  5 500 segments and smoltcp's 16 MiB window was reached in 2.4 s. The two
  congestion controls in series cost the kernel its start-up, not its
  steady state; a 12 s run shows the start-up (inferred: a longer transfer
  would reach the window).
* **With default windows a kernel sender loses at its own device under
  BBR** (measured): 12.1 and 9.07 MiB/s at 36 ms against 20.2 and 14.1 for
  smoltcp, 6.26 and 5.67 at 90 ms against 8.75 and 6.12. The default
  stream window (1.25 MB) holds the transfer back, the kernel's window
  grows anyway (it sees no loss), the excess fills the TUN device's queue
  (500 packets in these cells) and overflows it: 140 to 780 drops per
  run, each
  repaired by SACK recovery, and each recovery reduces Cubic's window
  (2 to 5 per run). smoltcp has no congestion control and its window is
  its 1.25 MB buffer, so it cannot overfill anything.

### 9.4 K5: the VPN as shipped, with Linux as the VM

The replica of `smoltcp-versions.md` section 11 with the provider's VM as
the kernel: node a (the requestor) on smoltcp 0.8.1, polled every 250 ms,
send buffer 512 KiB (the send budget), receive buffer 4 MiB, Nagle off,
delayed ACK 40 ms; node b (the VM) the kernel with its default buffers,
`pfifo_fast` and MTU 1386; the `stream-drop` carrier with the queue of
1024 frames; QUIC as shipped (shipped build). Upload: the requestor sends;
download: the VM sends. Then the proposal's changes one at a time, each on
top of the one before:

* `bp`: back-pressure instead of the dropping queue (`stream` carrier,
  queue 256 KiB);
* `win`: and a 16 MiB send budget and receive buffer at the requestor,
  QUIC stream window 16 MiB, send window 64 MiB (patched build);
* `bbr`: and BBR in QUIC;
* `0.14`: and smoltcp 0.14 on the requestor.

Two variants beside the chain were measured later (table K5X, at the end
of this section): as shipped with the VM's VPN MTU of 1220, and `win`
with the VM's send buffer allowed to grow to 64 MiB. As shipped with the
requestor on 0.14 was not run.

One cell (`K5-ship-down-r36`; namespaces: `kernel-netns.sh set all
defaults txqueuelen=10000 qdisc=pfifo_fast mtu=1386`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=18ms --set network.rate=1gbit --set network.queue=4MiB \
        --set carrier.kind=stream-drop --set carrier.queue=1024p --set tcp.mtu=1386 \
        --set tcp.rx-buffer=4MiB --set tcp.tx-buffer=512KiB --set tcp.nagle=false \
        --set tcp.ack-delay=40ms --set tcp.poll-tick=250ms \
        --set node.0.tcp-stack=0.8.1 --set node.1.tcp-stack=kernel \
        --set transfer.0.direction=download --repeat 3

Steady MiB/s, median (range where it matters). *Real*: yagna's
measurements (36 ms, one connection). *smoltcp VM*: the same replica with
the VM on smoltcp 0.14 with Cubic and 4 MiB buffers (`VS-mix`,
`smoltcp-versions.md` section 11). The kernel columns are cumulative from
left to right:

| direction | RTT ms | real | smoltcp VM | kernel VM, as shipped | + back-pressure | + 16 MiB budget and windows | + BBR in QUIC | + smoltcp 0.14 |
|---|---|---|---|---|---|---|---|---|
| up | 36 | 14.3 | 13.8 | 12.8 (12.7-12.8) | 12.7 | 110 | 97.8 (97.5-99.1) | 97.3 (97.2-99.0) |
| up | 90 | - | 5.55 | 5.00 (5.00-5.08) | 5.05 | 110 | 59.0 (58.4-59.2) | 58.7 (57.5-79.0) |
| up | 150 | - | 3.33 | 3.33 | 3.32 | 90.3 | 47.8 (46.7-58.6) | 46.8 (44.7-48.7) |
| down | 36 | 6.5 | 6.60 (6.57-13.4) | 7.50 (7.25-10.6) | 28.2 | 73.5 | 72.4 | 72.2 |
| down | 90 | - | 3.38 | 2.18 (1.85-5.35) | 11.3 | 32.7 | 32.1 | 31.8 |
| down | 150 | - | 3.13 | 4.99 (4.97-5.07) | 5.56 | 7.74 | 20.0 | 19.7 |

The downloads as shipped in detail (per run: packets the queue of 1024
dropped, the kernel's retransmitted segments, its retransmission timeouts
(`tcpi_total_rto`), tail loss probes, the time it spent recovering from
timeouts, the longest gap without data):

| RTT ms | steady (average) | queue drops | retransmitted | timeouts | loss probes | in timeout recovery, ms | longest stall ms |
|---|---|---|---|---|---|---|---|
| 36 | 7.50 (7.25-10.6) (9.35) | 386 (252-454) | 580 (399-799) | 6 (6-8) | 3 (3-4) | 1790 (1715-2153) | 608 |
| 90 | 2.18 (1.85-5.35) (1.94) | 1758 (178-1821) | 2793 (283-2802) | 3 (3-4) | 2 | 5142 (2716-5478) | 983 |
| 150 | 4.99 (4.97-5.07) (2.36) | 111 (70-115) | 183 (78-209) | 2 | 1 | 2258 | 1120 |

* **Upload as shipped: the send budget, as with smoltcp as the VM**
  (measured): 12.8, 5.00 and 3.33 MiB/s at 36, 90 and 150 ms, against
  13.8, 5.55 and 3.33 with smoltcp as the VM and 14.3 real at 36 ms. 512 KiB
  were in flight throughout every run, nothing was dropped or
  retransmitted, and back-pressure changes nothing (12.7, 5.05, 3.32). The
  kernel receiver costs 7 to 10 % at 36 and 90 ms against smoltcp's: part
  of its ACKs come later (TCP's round trip at the requestor: median 36.4
  and 102 ms, 90th percentile 51 and 110 ms); the cause was not found.
* **Download as shipped: the drops in the queue of 1024 limit it, and the
  kernel recovers from them by timeouts** (measured). 7.50 MiB/s at 36 ms
  (6.5 real, 6.60 with smoltcp as the VM), 2.18 at 90 ms, 4.99 at 150 ms
  (2.36 on average: its slow start ended early, below). The queue dropped
  111 to 1 758 packets per run, and every burst of drops cost the kernel a
  tail loss probe and then a timeout: 2 to 8 timeouts per run, 1.7 to 5.5 s
  of each 12 s run in timeout recovery, gaps of 0.6 to 1.1 s without data.
  Back-pressure instead of the queue, nothing else changed, gives 28.2,
  11.3 and 5.56 MiB/s, 3.8 and 5.2 times as much at 36 and 90 ms, without
  a single retransmission. 28.2 and 11.3 are the default QUIC stream
  window per round trip: smoltcp on both ends gives the same (table A of
  the results document: 28.3 and 11.4).
* **Why timeouts and not SACK recovery** (cause read from source,
  consequences measured). smoltcp 0.8.1 offers SACK in its SYN when it
  connects, but records whether the peer agreed only when it listens
  (`ya-smoltcp` 0.1.0, `socket/tcp.rs`, the `SynSent` branch). So the
  kernel has agreed to SACK and the requestor never sends a SACK block:
  every ACK it sent was 40 bytes, without options, and no SACK counter of
  the kernel moved. The requestor sent one ACK per out-of-order segment
  (1 400 to 5 600 per run); a sender that has agreed to SACK does not
  count such ACKs as duplicates without SACK blocks (inferred from Linux's
  recovery, which counts SACKed segments), so the kernel made no fast
  retransmission at all: every retransmission came in the slow start after
  a timeout (`TCPSlowStartRetrans`). In the VPN the requestor's side opens
  the connections (inferred), so the real download is in the same
  position.
* **A 16 MiB budget and 16 MiB QUIC windows** (with back-pressure): the
  upload reaches 110, 110 and 90.3 MiB/s, as smoltcp on both ends with 32
  MiB windows (111, 111, 87.9). The download stops at 73.5, 32.7 and 7.74:
  the VM's send buffer. Autotuning stopped at `tcp_wmem`'s maximum, 4 MiB,
  in every run (measured), which holds about 3.5 MiB of data in flight, so
  the download gets 3.5 MiB per round trip (including the queueing the
  kernel's own window adds: its RTT was 48 and 110 ms on paths of 36 and
  90). A larger `tcp_wmem` in the VM lifts this (table K5X, below: 110
  MiB/s at 36 and 90 ms with 64 MiB). At 150 ms Cubic's slow start ended
  at 56 or 57 segments in every
  run (HyStart saw the round trip grow: `TCPHystartDelayDetect`), and the
  window then grew by about a third per second for the rest of the run
  (ramp 9.5 s; measured). The round trip grew because QUIC's own slow start
  (Cubic) had not yet opened its window, so the kernel's burst waited in
  QUIC's send buffer (inferred).
* **BBR in QUIC**: the upload falls to 97.8, 59.0 and 47.8 MiB/s. On this
  clean link QUIC's BBR overfills the link's queue and loses packets
  (150 000 per run at 90 ms; QUIC repairs them, TCP sees none), as in the
  results document. The download is unchanged at 36 and 90 ms (the VM's
  send buffer still limits it) and grows from 7.74 to 20.0 MiB/s at 150 ms:
  with BBR below, HyStart never ended the kernel's slow start early
  (measured), BBR's start-up opening its window faster than the kernel's
  (inferred).
* **smoltcp 0.14 at the requestor** on top: no change (72.2 against 72.4
  down at 36 ms, the rest within the spread; measured). With nothing
  dropped in front of TCP, the version does not matter, as with smoltcp on
  both ends (`smoltcp-versions.md`).
**Beside the chain (table K5X).** Two variants measured later, with the
builds of table KD: as shipped with the VM's VPN MTU of 1220 instead of
the requestor's 1386 (`ship1220`: both the TUN device and smoltcp at
1220), and `win` with the VM's `tcp_wmem` allowed to grow to 64 MiB
(`winwmem`, download only). One cell (`K5-winwmem-down-r90`; namespaces:
`kernel-netns.sh set all defaults txqueuelen=10000 qdisc=pfifo_fast
mtu=1386 wmem=4096,16384,67108864`):

    ... --set network.delay=45ms ... --set carrier.kind=stream --set carrier.queue=256KiB \
        --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.tx-buffer=16MiB --set tcp.rx-buffer=16MiB --set transfer.0.direction=download \
        --repeat 3 --label K5-winwmem-down-r90

Steady MiB/s; the first and third columns are from the table above:

| direction | RTT ms | as shipped | as shipped, MTU 1220 | `win` | `win`, VM's `tcp_wmem` 64 MiB |
|---|---|---|---|---|---|
| up | 36 | 12.8 (12.7-12.8) | 12.6 (12.6-12.7) | 110 | - |
| up | 90 | 5.00 (5.00-5.08) | 5.08 (5.00-5.12) | 110 | - |
| up | 150 | 3.33 | 3.33 | 90.3 | - |
| down | 36 | 7.50 (7.25-10.6) | 8.52 (7.41-10.2) | 73.5 | 110 |
| down | 90 | 2.18 (1.85-5.35) | 5.10 (5.06-5.14) | 32.7 | 110 (105-110) |
| down | 150 | 4.99 (4.97-5.07) | 3.36 (1.71-4.51) | 7.74 | 7.85 (7.66-7.86) |

* **The VM's MTU of 1220 changes nothing in kind** (measured). The upload
  is the send budget (12.6, 5.08 and 3.33 MiB/s); the download is limited
  by the queue's drops and the kernel's timeouts (6, 4 and 3 per run at
  the median, 249 to 964 segments retransmitted). The medians of the
  downloads differ (5.10 against 2.18 at 90 ms, 3.36 against 4.99 at
  150 ms) within the spread that downloads repaired by timeouts have.
* **The VM's send buffer raised lets the download reach the link at 36
  and 90 ms** (measured): 110 MiB/s against 73.5 and 32.7, without a
  retransmission; the kernel then kept up to 56 MiB in its send buffer and
  filled QUIC's 16 MiB stream window (TCP's RTT 132 ms at the median at
  36 and 90 ms). At 150 ms nothing changes (7.85 against 7.74): HyStart
  ended the slow start at 56 or 57 segments again, and the window was
  still growing at the end of the run (ramp 9.4 s).

## 10. Answers to step 8's questions

**Before measuring.**

* *What the kernel in the namespace uses* (measured; section 3): Cubic
  (Reno the only other controller without loading a module; BBR is a
  module, not loaded, so not measured), `tcp_rmem` and `tcp_wmem` per
  namespace (defaults 32 and 4 MiB), SACK, D-SACK, RACK, tail loss
  probes, F-RTO, a minimum RTO of 200 ms, `fq_codel`, a TUN queue of 500
  packets.
* *What back-pressure means for a kernel sender* (section 6): the TUN device
  never pushes back. It takes every packet, detaches it from its socket and
  drops what exceeds its queue, so TCP Small Queues and the local congestion
  signal never act and the queue discipline never holds a packet (source;
  measured: backlog 0, no qdisc drop); a device drop is a loss that TCP
  repairs by SACK and answers with a smaller window (measured: every device
  drop was retransmitted). The device's queue length decides: 10 000 packets
  dropped nothing in any clean datagram cell, 500 and 1000 cost a kernel
  sender 88 to 94 % of its rate at 90 ms on either carrier (measured). The
  queue discipline does not matter (one run each).
* *How far the TUN device stands in for the VM's device* (sections 6, 12):
  the VM's virtio-net would push back without loss, but OpenVMM takes every
  frame at once, so the VM's kernel is not held back either and its frames
  wait or are dropped in the host (source). The replica's deep TUN queue
  stands for that wait.

**The measurements.**

1. *One connection, no loss, stream carrier* (K1, KD; measured). With
   default QUIC windows the kernel changes nothing. With large windows a
   kernel sender is capped by its own send buffer (`tcp_wmem`, 4 MiB: 73,
   32 and 16 to 29 MiB/s at 36, 90 and 150 ms) and reaches the link only
   with a larger one; its slow start, ended early by HyStart, costs a
   quarter to a third of the average at 90 ms, and how much varies from
   run to run (section 9.1); seeing no loss, it fills QUIC's stream
   with whatever its buffers allow (TCP RTT 170 ms at 90 ms). CPU per GiB
   with both agents 24 to 29 s/GiB against 16.6 for smoltcp.
2. *Loss on the stream* (K2, KD; measured). QUIC's repair does not make
   the kernel retransmit: in 96 runs one timeout (spurious, undone by the
   kernel), nine tail loss probes and two D-SACKs; every retransmission
   repaired a drop at the sender's own device. Under QUIC's Cubic the rate
   is QUIC's.
3. *The datagram carrier with the kernel's TCP* (KD; measured). The kernel's
   recovery is exact: on the clean path it resent exactly what the link
   dropped, with no timeout, no loss probe and no D-SACK in 24
   kernel-to-kernel runs; under random loss one timeout in 30 runs. It needs
   none of what smoltcp needs on datagrams (no patch, no larger out-of-order
   store). Its own Cubic on top of QUIC's costs in two ways: it takes the one
   overflow of the link's queue in each run as congestion, and at 90 and 150
   ms it does not grow back within a 12 s run (kernel to kernel 80.7 and 72.3
   MiB/s steady against 101 and 87.7 on the stream); and under random loss it
   is held to its own loss bound, which with QUIC's Cubic is the same as the
   stream's (0.72 against 0.75 MiB/s at 0.1 % and 90 ms) and with QUIC's BBR
   far below it (0.51 against 17.9). With chosen at either end the pair is as
   fast as on the stream when steady (106 and 108 MiB/s at 90 ms); the 32
   out-of-order ranges of smoltcp cost resent data, not rate. So the kernel's
   SACK does not change the carrier decision: the datagram carrier is about as
   good for VM-to-VM traffic as for the requestor's, a little worse at long
   round trips in 12 s runs, and the stream remains the carrier that never
   shows the kernel a loss.
4. *Dropping against waiting* (KD, K5; measured). Waiting wins wherever
   measured: on datagrams `datagram-drop` at 64 packets gave 3.2, 0.85 and
   0.97 MiB/s at 36 ms, 90 ms and 100 Mbit/s, where waiting gave 107, 80.7
   and 10.6; dropping only when QUIC's buffer is full gave 90.3 to 97.9 at
   36 ms and 17.3 to 17.9 at 90 ms. A short device queue in front of the
   carrier is a dropping queue too (section 6). In the VPN as shipped the
   queue of 1024 frames limits the download (below).
5. *The VPN as shipped with a real kernel as the VM* (K5, K5X; measured).
   Confirmed: the download is limited by the queue of 1024 frames dropping
   (7.5 MiB/s at 36 ms, 6.5 real), and the kernel recovers from the drops
   by timeouts because smoltcp 0.8.1 never sends the SACK blocks it
   offered. Waiting instead raises it to the default stream window per
   round trip (28.2 at 36 ms); larger windows then stop at the VM's send
   buffer (73.5), and the VM's `tcp_wmem` raised to 64 MiB gives the link
   at 36 and 90 ms (110). The VM's VPN MTU of 1220 changes nothing in
   kind.
6. to 8. *Parallel connections, requests beside a bulk transfer, the TUN
   device's MTU*: not measured (cut with the change of scope, section 13).
   Table KD's own questions (the clean path, the ledger, back-pressure,
   the round trip, slow readers, loss) are answered in section 1.

## 11. Consequences for the proposal

Point by point, section 6 of `tcp-over-quic-proposal.md` as it stands,
cited by the headings of its points:

* **"Never drop between TCP and the carrier; wait": confirmed, now also on
  datagrams with a kernel sender** (measured). Dropping in the carrier
  instead of waiting cost a kernel sender 97 to 99 % of its rate with a
  limit of 64 packets (3.2 and 0.85 MiB/s at 36 and 90 ms against 107 and
  80.7), and 78 % at 90 ms when only QUIC's full buffer dropped (17.9
  against 80.7). The point's second paragraph holds on datagrams too:
  wherever the kernel's packets wait for the carrier has to hold its
  bursts. A TUN queue of 500 or 1000 packets cost 88 to 94 % at 90 ms on
  either carrier; 10 000 packets dropped nothing on datagrams up to 150 ms
  at 1 Gbit/s. In the product that place is OpenVMM's queue and the
  provider's path to the carrier (section 12): it should wait, and if it
  must be bounded, hold at least the kernel's window less what is in
  flight (10 000 packets did at 1 Gbit/s and 90 ms; inferred from the
  replica).
* **"Size windows by role": confirmed, with the VM's send buffer as one of
  the windows** (measured). A kernel sender with the default `tcp_wmem`
  (4 MiB) gets 73 and 32 MiB/s at 36 and 90 ms on either carrier. In
  datagrams the TCP buffers are the only windows, so there it is the whole
  limit of a download from a VM. Raising the VM's `tcp_wmem` to 64 MiB
  took the download in the replica from 73.5 and 32.7 to 110 MiB/s at 36
  and 90 ms (table K5X). That is a setting of the VM image
  (ya-runtime-vm), which this work does not change; whether to change it
  is a decision for the proposal.
* **"Keep the windows consistent": confirmed** (measured). On the
  kernel's side the receive window is about half of `tcp_rmem`'s maximum
  with the datagram carrier's segments and 0.62 of it with the stream's
  (section 3), so a kernel receiver needs a buffer of about twice the path;
  the VM's `tcp_rmem` (32 MiB on this kernel, set from the memory at boot,
  so possibly less in a small VM; source) and `tcp_wmem` belong to the
  chain.
* **"The carrier: build both ways, and make datagrams the default only when
  the conditions below are met."** The table's row *A kernel as the TCP
  end* can now be filled: stream, measured, undisturbed; datagrams,
  measured: exact SACK recovery without timeouts, TCP's RTT near QUIC's
  (100 ms at 90 ms against 170 on the stream), the same rate as the stream
  with a smoltcp end, at 36 ms and under random loss with QUIC's Cubic,
  but kernel to kernel about 20 % below the stream when steady at 90 and
  150 ms in 12 s runs (its Cubic answers the one overflow of the link's
  queue and grows back slowly). The condition *the kernel's TCP is
  measured on the datagram carrier and is not worse than on the stream* is
  therefore met for the requestor's connections (smoltcp to kernel and
  back) and not quite for VM-to-VM traffic on long paths; whether a longer
  transfer closes the gap was not measured (Cubic needs about 20 s to grow
  back; source). The condition *a receiver that cannot keep up no longer
  collapses the transfer* is met for kernel senders (a kernel sender
  followed a carrier reading at 200 Mbit/s at 22.8 MiB/s, section 7) and
  not for smoltcp senders without a controller (chosen to kernel 1.39
  MiB/s). The choice stays as proposed: the kernel's SACK neither rescues
  nor sinks the datagram carrier.
* **"The TCP stack: move to smoltcp 0.14, then add loss recovery":
  confirmed, with one addition for the patch** (measured, cause read from
  the patch). Against a kernel receiver, which keeps every out-of-order
  segment, chosen resent 6.9 to 29.9 MiB per run that the kernel already
  held, because the patch's scoreboard keeps 32 reported ranges and
  forgets the rest. A version fit for production should remember as many
  ranges as a burst can make holes (inferred). The other way, smoltcp's
  32 out-of-order ranges make a kernel sender resend 10 to 20 times what
  the link lost; that cost no rate here. The defect of 0.8.1 that forces
  the kernel into timeouts is confirmed again with the VM's MTU of 1220
  (table K5X).
* **"Congestion control: QUIC's default, and none in our TCP stack":
  confirmed.** The kernel in the VM keeps its Cubic and its HyStart, and
  on datagrams that is a second controller on the path: harmless under
  random loss with QUIC's Cubic (both at the same bound), costly after the
  overflow of the link's queue at long round trips (section 4), and useful
  behind a slow receiver below TCP (section 7). BBR stays out: on
  datagrams with a kernel it nearly stalled two of three runs at 90 ms on
  a clean path (the ACK direction's BBR), and under random loss the
  kernel's own Cubic holds the rate at its bound whatever QUIC runs
  (section 8).
* **"Packet size": no change** (measured). The kernel ran at the datagram
  carrier's 1161 bytes (MSS clamped) without trouble. QUIC's datagram
  buffer at 256 KiB gave the same rate with a kernel sender too (106 and
  79.1 against 107 and 80.7 MiB/s) and half the wait in QUIC (section 6).
* **"Control and data on one connection": left open**; requests beside a
  bulk transfer were not measured with a kernel.
* **"Report what was found to the libraries' authors": no new item.** The
  kernel's behaviour adds weight to one listed item: noq's Cubic has no
  exit on delay, so QUIC's window does not stop at the path, the kernel's
  window overfills the link's queue instead of waiting in front of QUIC,
  and on datagrams that overflow reaches the kernel as loss (inferred).

The **order of work** stands. Waiting instead of dropping matters as much
for a kernel sender as for smoltcp, on both carriers.

## 12. The limits of the replica

* **The device, and where a kernel's packets wait.** A TUN device is not
  the VM's virtio-net. The TUN device detaches a packet from its socket
  when it takes it into its queue and drops it when that queue is full, so
  neither the queue discipline nor TCP Small Queues ever holds the sender
  back (section 6). virtio-net keeps a packet charged to its socket until
  the host has taken it and stops its queue when the ring of 256
  descriptors is full, so there the queue discipline and TSQ would hold the
  sender back without a loss (source). But OpenVMM takes every frame at
  once into an unbounded queue in the host process (source), so in the
  real VM neither happens either: the guest's TCP is held back by nothing
  below it, and whatever the carrier does not take waits in OpenVMM's
  queue, in the host's UDP socket, in the exe unit or in the provider's
  network service, each with its own limit, before the carrier. The
  replica puts all of that in one place, the TUN device's queue, whose
  length is a setting (500, 1000 or 10 000 packets here). Which of the
  real queues fills first, and whether it drops or waits, was not
  measured.
* **No GRO, no offloads.** Every packet written into the TUN device goes up
  the stack on its own; virtio-net in the guest passes received frames
  through GRO, which merges consecutive segments and lets the receiver ACK
  less often (source). So the replica's kernel receiver sends more ACKs and
  spends more CPU per byte than the VM's would. Neither has segmentation
  offload (OpenVMM offers none).
* **One host kernel.** Both namespaces share this machine's kernel (7.0),
  its CPU and its timers; the VM runs 6.18. The TCP features measured here
  (Cubic with HyStart, SACK, RACK, tail loss probes, F-RTO, autotuning) are
  in both (source). The maxima of `tcp_rmem` and `tcp_wmem` are set at
  boot from the machine's memory, the smaller of a fixed value (32 and
  4 MiB here) and about 1/128 of the memory (source), so a VM with less
  than about 4 GiB gets a smaller receive buffer than this machine; the
  VM kernel's fixed values were not checked.
* **The path to the carrier.** The replica's kernel writes into the carrier
  queue directly. The real frames go from virtio-net through OpenVMM, a UDP
  socket on the host, the exe unit and the provider's network service, each
  with its own queue; drops at the UDP socket are not modelled. The VPN
  carries Ethernet frames, 14 bytes more per packet.
* **The requestor.** As in `smoltcp-versions.md` section 11: the send
  budget is the socket's send buffer, not shared between connections, and
  the 250 ms tick is the requestor's only.
* **Back-pressure per device.** A kernel node holds its whole device when
  one carrier queue is full. With one peer per node, as in every table here,
  that is the same as per peer.
* **The workload.** The agent writes 256 KiB at a time on tokio sockets;
  the slow reader reads in pieces of a hundredth of its rate, paced to
  that rate. Applications
  in a VM write and read as they do.
* **Runs of 12 s, three per cell.** Cubic's window grows back after a
  reduction over a time that depends on the window before it, not on the
  round trip (about 12 s for a window of 2 500 segments, source), and a
  kernel sender's slow start ends at a point that varies from run to run
  (section 4), so a 12 s run shows the start-up as much as the steady
  state; the *steady* column is the second half of each run.

## 13. Not measured

* **Cut when the scope narrowed to one connection** (planned in the first
  brief, tables K3 to K4 and K6 to K8 of `matrix.py`): the datagram
  carrier with several connections, parallel connections (1, 4 and 16)
  on either carrier, requests beside a bulk transfer, the dropping queue
  of 64, 1024 and 8192 packets on the stream carrier with a kernel
  sender, the TUN device's MTU (1400 to 65535), and the 150 ms rows of
  the loss tables. Their cells are still in `matrix.py`; none was run.
* In table KD: loss at 150 ms and at 100 Mbit/s, 0.01 % loss, smoltcp as
  it is under loss, the kernel's Reno, transfers longer than 12 s (whether
  kernel to kernel on datagrams closes the gap to the stream at 90 and
  150 ms), device queues between 1000 and 10 000 packets, a slow
  application reader at 150 ms or 100 Mbit/s, and the slow reader below
  TCP (`carrier.read-rate`) at 90 ms.
* In table K5: the requestor on smoltcp 0.14 with everything else as
  shipped (`ship014`).
* BBR in the kernel and the `fq` queue discipline: both are modules this
  machine has not loaded, and loading modules was ruled out. The VM does
  not ship them either.
* Segmentation offload (TSO/GSO through the device) and GRO: the TUN
  device here has none, nor has OpenVMM's virtio-net.
* The real path (virtio-net, OpenVMM, the exe unit, the provider's network
  service), jitter, reordering, 10 Gbit/s links, bursty loss.
* Kernels other than this one (the VM runs 6.18).
