# Linux's TCP over QUIC: measurements on the simulator

Status: in progress, 2026-12-14. Step 8 of the proposal
(`tcp-over-quic-proposal.md`, section 5): the Linux kernel's TCP on one end
and on both ends of a golem-p2p connection, which is what the VPN carries
(the requestor runs smoltcp, the provider's VM runs Linux, and VM-to-VM
traffic is Linux on both ends). The smoltcp figures quoted next to the
kernel's are from `tcp-over-quic-results.md` (smoltcp 0.14) and
`smoltcp-versions.md` (0.8.1 and the VPN as shipped); the tool is the `sim`
mode of `smoltcp-experiments` with its new `kernel` node type (its README).

*In progress.* Measured so far: tables K1 and K2 and the 30 cells of K5
(below), and 27 of the 264 cells of table KD (the datagram carrier against
the stream, one connection), which will come first when it is complete;
the sections on the datagram ledger, on back-pressure, the answers, the
consequences and the limits follow with it.

## 1. Method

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
  sees it as a device whose queue is not drained (the section on
  back-pressure, to follow, says what
  that does). `stream-drop` drops the packet instead, as for smoltcp, and
  so does the new `datagram-drop` carrier (below).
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
  the ledger section (to follow) says for each figure where it comes from and whether it is
  counted or inferred. New for this: the datagram carriers sample their
  counters every millisecond and report how long packets waited in the
  carrier and in QUIC's datagram send buffer (`datagram_wait`), and count
  datagrams read but discarded (`rx_discarded`). The carrier now counts a
  packet as handed to QUIC when it hands it over rather than at the end of
  each batch, which the waits need (no other effect).
* *`datagram-drop`.* A carrier added for this work: the datagram carrier
  without waiting. A packet that finds `carrier.queue` packets handed to
  QUIC and not yet sent is dropped, as a device queue drops, and the stack
  is never refused or held. It answers whether the datagram carrier's
  waiting (instead of dropping) costs anything.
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
kernel's default; section 2 lists the ones that matter):

| setting | default | here |
|---|---|---|
| IPv6 in the namespaces | on | off (`disable_ipv6`; no effect on IPv4 TCP) |
| `net.ipv4.tcp_no_metrics_save` | 0 | 1: no run inherits ssthresh or RTT from the previous one |
| TUN `txqueuelen` | 500 | 10000 in every cell except those marked `tql500` (K1) and K2's default-window cells; why: the section on back-pressure (to follow) |
| `net.ipv4.tcp_wmem` | 4096 16384 4194304 | 4096 16384 67108864 in KD's 16 MiB cells, so that the sender can have 16 MiB in flight; *raised* (`kbig`) in K1 where marked and in K2's 16 MiB cells |
| `net.ipv4.tcp_rmem` | 4096 131072 33554432 | as by default in KD (the receive window then grows to at most 15.4 MiB on the datagram carrier, measured); *raised* (`kbig`, 4096 131072 67108864) in K1 where marked and in K2's 16 MiB cells |
| queue discipline | fq_codel | pfifo_fast in K5 (as in the VM) |
| MTU | 1500 | 1386 in K5; the datagram cells (and KD's `mtu1161` cells) clamp the MSS to the run's MTU of 1161 on the sockets (`TCP_MAXSEG`) instead |
| congestion control | cubic | cubic (set on the sockets where `tcp.cc = "cubic"`; the same) |

**Conditions.** As in the results document: one run at a time, 2 tokio
worker threads (`run.threads=2`) plus 2 simulator threads, simulator spin
0, `sim` pinned to `taskset -c 0,2,4,6,8,10,12,14`, and the two agents
(2 worker threads each) pinned to the same CPUs. Each cell is three runs of
12 s, one TCP connection unless stated, each on a fresh simulated network
with fresh endpoints and new sockets. Figures are the median of the three,
with the lowest and highest in brackets where they differ. *Steady*,
*average* and *ramp* are defined as in the results document. Delays are
one way: 18, 45 and 75 ms give round trips of 36, 90 and 150 ms. MiB/s
are of TCP payload. Kernel counters are per run (the sender's unless
stated).

**Builds.** *Shipped* and *patched* as in the results document (patched:
noq 1.6.0 with noq-proto's gap limit raised, needed for stream windows
above about 2 MiB), both built with `--features kernel`. *Default windows*:
QUIC as shipped (stream window 1.25 MB, send window 10 MB), smoltcp
buffers 1.25 MB, shipped build. *16 MiB* and *32 MiB windows*: stream
window 16 (32) MiB, send window 64 (128) MiB, smoltcp buffers 16 (32) MiB,
patched build. The kernel's buffers are not set per socket: autotuning
within `tcp_rmem` and `tcp_wmem` decides them.

**Machine.** 13th Gen Intel Core i9-13900, 24 cores (8 performance cores
with two threads each, 16 efficiency cores), Linux 7.0 (Ubuntu's
generic build, `HZ=1000`), not otherwise loaded. golem-p2p at commit
ef0c56d plus this work, Rust 1.96.0, release builds.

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
the table (README, "The measurement matrix").

## 2. The kernel's TCP: what it has and what it is set to

Before the measurements. *Measured* means read on this machine (its
`/proc/sys`, the kernel's build configuration, the namespaces' own values
as the agents report them in every run, the device's settings); *source*
means read from the kernel's or ya-runtime-vm's source or documentation,
not tested here.

| question | answer | how known |
|---|---|---|
| Congestion control without loading a module | `reno` and `cubic` (default `cubic`). BBR is a module (`CONFIG_TCP_CONG_BBR=m`) and not loaded, so only Cubic is measured; `tcp.cc = "reno"` is used once (a test) | measured |
| `tcp_rmem`, `tcp_wmem` per namespace | yes; a new namespace starts with the initial namespace's values, and changing them in a `gp2pk` namespace leaves the initial namespace's unchanged | measured (the agents' reports; the initial namespace read before and after) |
| Their defaults | `tcp_rmem` 4096 131072 33554432 (autotuning up to 32 MiB), `tcp_wmem` 4096 16384 4194304 (4 MiB). `net.core.rmem_max`/`wmem_max` (4 MiB) limit only `SO_RCVBUF`/`SO_SNDBUF`, which the agent does not set | measured; the last point source |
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
segments of 1180 bytes (the replica of section 5 uses 1386, as
`smoltcp-versions.md` did; the cells with 1220 were not run).

## 3. K1: one connection without loss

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
  device (table K7).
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
  only at 36 ms (16.3 against 28.0). Every other cell here uses 10 000.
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

## 4. K2: random loss on the stream carrier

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
  back-pressure, below), none a delay of QUIC's. QUIC repaired 10 to 80 000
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

## 5. K5: the VPN as shipped, with Linux as the VM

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

These 30 cells were measured before the change of scope to table KD; the
cells planned beside the chain (as shipped with the VM's VPN MTU of 1220,
as shipped with the requestor on 0.14, `win` with the VM's send buffer
allowed to grow to 64 MiB) were not run.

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
  90). A larger `tcp_wmem` in the VM would lift this (inferred; the
  `win+wmem` cells were not run). At 150 ms Cubic's slow start ended at 56 or 57 segments in every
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
