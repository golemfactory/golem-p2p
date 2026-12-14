# TCP on the datagram carrier: smoltcp without congestion control, with SACK recovery

Status: measurements, 2026-12-14. How TCP of smoltcp 0.14.0 behaves when
each of its IP packets travels as one unreliable QUIC datagram of a
golem-p2p connection, with no congestion control in TCP, the carrier's
back-pressure, 32 out-of-order ranges in smoltcp's receiver and a
SACK-recovery patch in its sender, so that QUIC's Cubic alone sets the
rate. It is measured against the stream carrier of
`tcp-over-quic-results.md` (the baseline) and against the datagram carrier
with smoltcp as it is. The tool is the `sim` mode of `smoltcp-experiments`
(its README), the simulator is described in `simulated-network.md`. Every
figure is from the simulator; nothing here ran on a real network.

## 1. Summary

*Chosen* is the configuration under test: the datagram carrier with
back-pressure (smoltcp's device refuses transmit tokens while the
carrier's queue is full; the carrier waits for room in QUIC's datagram
send buffer), smoltcp 0.14.0 with `cc = none`, the feature
`assembler-max-segment-count-32` and the corrected SACK-recovery patch
(section 9). *As is* is the same carrier with smoltcp 0.14.0 unchanged (4
out-of-order ranges, no SACK recovery). *Stream* is the stream carrier with
large QUIC windows, the best configuration of `tcp-over-quic-results.md`.
One TCP upload, 1 Gbit/s, 4 MiB drop-tail queue, TCP buffer 32 MiB, QUIC's
Cubic, 12 s; median of three runs (measured unless marked):

| | stream | as is | chosen |
|---|---|---|---|
| MiB/s, 36 ms | 107 | 85.4 | 104 |
| MiB/s, 90 ms | 98.8 | 66.0 | 90.5 |
| MiB/s, 90 ms, TCP buffer 16 MiB (≈ the path) | 98.3 | 76.3 | 93.8 |
| MiB/s, 250 ms | 77.6 | 45.7 | 50.7 |
| steady MiB/s (second half), 90 ms | 111 | 108 | 107 |
| timeouts per run, 36 to 250 ms | 0 | 2 to 3 | 0 |
| MiB resent, 90 ms (32 / 15 MiB buffer) | 0 / 0 | 96 / 30 | 63 / 15 |
| TCP RTT p50 / p99, 90 ms, ms | 269 / 1074 | 106 / 164 | 108 / 441 |
| TCP RTT p50, 100 Mbit/s, 90 ms, ms | 2619 | 458 | 458 |
| MiB/s over 60 s, 90 ms | 108 | 68.9 | 73.9 |
| link MTU 1500 → 1400 during the run, 90 ms: MiB/s after it | 28 | | 107 (unaffected) |
| 0.1 % loss, 90 ms, QUIC's Cubic / BBR | 1.07 / 70.0 | | 0.82 / 52.8 |
| CPU s/GiB, 90 ms | 16.6 | 22.9 | 21.2 |
| peak memory of the process, MiB, 90 ms | 141 | 89.8 | 86.0 |

**What the measurements say:**

* **On a clean path chosen nearly matches the stream carrier** (measured):
  the same steady rate up to 90 ms (107 to 110 against 111 MiB/s), 3 to 8 %
  less on average at 36 and 90 ms, no timeouts. The difference is the
  starting burst: smoltcp without a controller sends its whole window,
  the path drops what does not fit, the receiver drops what its 32
  out-of-order ranges cannot hold, and the patch resends exactly the
  missing segments (section 2). A path-sized TCP buffer cuts the resent
  bytes by four (sections 4, 5).
* **As is, the datagram carrier times out in every run** (1 to 3
  timeouts from 5 to 250 ms, each a second of silence and a go-back-N resend of the
  window). The patch and the 32 ranges remove that; the patch is an
  experiment, not production code (section 9).
* **TCP's round trip stays close to QUIC's** on the datagram carrier,
  where the stream carrier's TCP sees its whole window queued in QUIC's
  stream (269 ms median at every round trip, 2.6 s at 100 Mbit/s).
* **QUIC's datagram send buffer is a queue TCP keeps full**: on a 20
  Mbit/s path 1 MiB adds 430 ms to every round trip; 256 KiB costs no rate
  on the fast path and adds 107 ms on the slow one (section 8).
* **MTU**: the default (1161, fits QUIC's minimum) is the only safe
  policy and survives an MTU fall unharmed; the path policy (1413) dies
  of QUIC's black-hole detection in the starting burst (section 6).
* **Weak spots**: over 60 s chosen falls to about half its rate after 10
  to 30 s, for a reason not yet found (section 11, DX); a slow receiver
  makes QUIC drop datagrams that TCP without a controller resends at full
  speed (section 8); at 250 ms the ACK direction's QUIC slow start limits
  the rate (section 13); under random loss QUIC's controller decides, and
  with BBR the stream carrier stays well ahead (section 10).

**Recommended settings** for this configuration (each from the section
named; *inferred* where it goes beyond what was measured):

* *TCP (smoltcp)*: `cc = none`, `assembler-max-segment-count-32`, SACK
  recovery (the corrected patch for experiments; a proper RFC 6675
  version for production, section 9), minimum RTO 1 s (the default;
  lower bounds only add spurious timeouts under loss, section 7), delayed
  ACK as it is (it changes nothing, section 11).
* *TCP buffer*: the path's size, bandwidth × round trip plus the
  bottleneck's queue: 9 MiB at 36 ms, 16 MiB at 90 ms on 1 Gbit/s with a
  4 MiB queue. Never below bandwidth × round trip (TCP is then
  window-limited exactly as on the stream carrier). Larger only costs
  resent bytes with the patch; without the patch it costs timeouts
  (sections 4, 5). Where the path is unknown, about twice the largest
  expected bandwidth × round trip (inferred).
* *Carrier*: back-pressure (refuse the stack's transmit tokens while the
  carrier queue is full, wait for room in QUIC's datagram send buffer
  and correct for noq's bookkeeping), carrier queue 256 KiB, not 16 KiB
  (section 8).
* *QUIC's datagram send buffer*: 256 KiB instead of 1 MiB (the same rate
  on the fast path, a quarter of the queueing delay on slow paths,
  section 8); a time limit would be better (section 14, inferred).
* *MTU*: the initial policy (1161, `carrier.mtu = "initial"`); the path
  policy only once black-hole detection cannot fire on congestion
  (section 6).
* *QUIC's controller*: Cubic on the clean path (BBR is slower there,
  section 13; under loss BBR is faster on both carriers but the stream
  carrier stays ahead, section 10).
* *QUIC's initial window*: larger than 12 kB for long round trips helps
  the ACK direction (section 13; one measurement at 250 ms, 1 MB).

## 2. Where the packets go: the ledger

The data direction's packets from the sending TCP to the receiving one,
and where each count comes from:

| step | what | source |
|---|---|---|
| emitted | data segments the sending smoltcp put on its device | packets at the device |
| refused | transmit tokens the device refused while the carrier queue was full: no segment is built, TCP keeps the data and sends it later. Not a loss | node counters |
| handed to QUIC | datagrams the carrier passed to QUIC's datagram send buffer | carrier counters |
| unsent in QUIC | datagrams QUIC's send buffer dropped (it drops the oldest when full, which the carrier prevents, and every queued datagram that no longer fits after an MTU fall) or still held at the end | handed less DATAGRAM frames sent |
| lost on the path | DATAGRAM frames sent and not received by the peer's QUIC (frames in flight at the end included), by reason from the simulator's drop counters: the link's queue full, random loss, MTU | QUIC frame counters, simulator |
| dropped at the receiver | datagrams the receiving QUIC dropped from its full receive buffer or the carrier discarded | QUIC frames received less datagrams read |
| dropped by the receiving TCP | out-of-order segments smoltcp could not hold (its out-of-order ranges all in use), dropped without an ACK | *inferred*: data segments that arrived while an earlier out-of-order segment was still unanswered (`ooo_unans`), an upper bound |
| delivered | data segments that reached the receiving smoltcp | packets at the receiver's device |

Everything but the TCP drops is counted. One run of each configuration,
90 ms, 1 Gbit/s, 32 MiB buffer, no loss (table DR, the first of the three
runs):

| | stream | as is | chosen | chosen, 15 MiB buffer | chosen, 0.1 % loss (DT, 1 s) |
|---|---|---|---|---|---|
| emitted | 875 090 | 837 697 | 1 087 638 | 1 068 093 | 15 426 |
| refused tokens | 798 195 | 29 581 | 33 235 | 32 014 | 6 300 |
| handed to QUIC | 875 092 | 837 699 | 1 087 640 | 1 068 095 | 15 428 |
| unsent in QUIC | n/a | 0 | 0 | 0 | 878 |
| lost on the path | n/a (QUIC: 16 642 packets) | 17 677 | 16 063 | 1 458 | 48 (15 random) |
| dropped at the receiver | n/a | 0 | 0 | 0 | 0 |
| dropped by the receiving TCP, at most | 0 | 71 995 | 30 444 | 12 325 | 0 |
| delivered | 875 090 | 820 021 | 1 071 576 | 1 066 636 | 14 350 |
| segments resent | 0 | 89 799 | 46 506 (46 502 holes) | 13 782 | 928 |
| timeouts | 0 | 3 | 0 | 0 | 1 |
| duplicates at the receiver | 0 | 128 | 0 | 0 | 913 |

*handed to QUIC* is *emitted* plus the connection's two handshake
segments in every run. On the stream carrier a segment is a write to the
QUIC stream; nothing is lost or dropped between the two TCPs.

* **With the stream carrier nothing is lost between the two TCPs**: QUIC
  lost 16 642 of its own packets in the link's queue and repaired them.
  The device refused 798 195 transmit tokens: the stream's queue holds
  TCP back all the time.
* **Without random loss the datagram carrier loses only in the starting
  burst, and only in the link's queue** (measured: 16 063 datagrams, all
  but one `queue_full`; nothing unsent in QUIC, nothing dropped by the
  receiving QUIC). The carrier's back-pressure works: it never hands QUIC
  more than its datagram send buffer has room for, so QUIC never drops a
  datagram to make room (by construction).
* **Most of what is resent was dropped by the receiving TCP, not by the
  network** (inferred from `ooo_unans`): 30 444 segments against 16 063
  lost on the link, with 32 out-of-order ranges; 71 995 with smoltcp's default of 4.
  Each hole on the link splits the receiver's out-of-order data into
  another range; when the ranges are used up every further segment above
  the first hole is dropped, silently.
* **The patch resends exactly what is missing**: 46 502 hole
  retransmissions against 16 063 + 30 444 = 46 507 missing, no duplicate at
  the receiver, no timeout. Without the patch the same burst costs three
  timeouts, go-back-N resends of the whole window (89 799 segments) and
  about 1.1 s of silence each time. A path-sized buffer (15 MiB) cuts
  both kinds of loss by a factor of ten and three.
* **Under loss with QUIC's Cubic the ledger is different** (table DT, 0.1 %
  at 90 ms, last column): 15 datagrams lost at random (the other 33 of the
  48 were in flight at the end, inferred), nothing lost in a queue, but 878
  datagrams still waiting in QUIC's send buffer at the end and 913
  duplicate segments at the receiver: QUIC's Cubic holds the rate at 0.8
  MiB/s, TCP's window waits in QUIC's send buffer for seconds, and a
  timeout resends data that was never lost (section 7).
* **An MTU fall empties QUIC's queue** (measured, path policy with
  oversized packets on a stream, section 6): 724 to 725 datagrams unsent at
  the end of a completed transfer, the whole 1 MiB send buffer of
  full-size datagrams at the moment the MTU fell. noq drops them without
  telling the application; TCP sees a loss of a buffer's worth.

## 3. Method

**Setup.** As in `tcp-over-quic-results.md` (section 1): all nodes in one
process on global-net-simulator, in real time; one TCP upload between two
nodes on one link (`scenarios/pair.toml`), 12 s unless stated. The
carriers are those of the README of `smoltcp-experiments`.

**Configurations.** Every table compares up to three:

* *stream*: the stream carrier, smoltcp 0.14.0 as pinned, no congestion
  control in TCP, large QUIC windows (stream window 32 MiB, send window
  128 MiB; 64 and 256 MiB for TCP buffers above 32 MiB) in the patched
  build (noq-proto's gap limit raised, `simulated-network.md` section 5).
  The baseline.
* *as is*: the datagram carrier with the same smoltcp (4 out-of-order
  ranges, smoltcp's default; no SACK recovery), patched build.
* *chosen*: the datagram carrier with smoltcp 0.14.0 plus
  `assembler-max-segment-count-32` and the corrected SACK-recovery patch
  (`patches/smoltcp-0.14.0-sack-recovery-2.diff`, `tcp.sack-recovery =
  true`), built the same way (build `smol` of `matrix.py`); *chosen 200*
  etc. adds `tcp.min-rto`.

All three: `tcp.cc = none`, carrier back-pressure (the device refuses
transmit tokens while the carrier queue, 256 KiB, is full; the datagram
carrier waits for room in QUIC's datagram send buffer, 1 MiB), QUIC's
Cubic, TCP buffer 32 MiB, 1 Gbit/s link with a 4 MiB drop-tail queue,
unless a table says otherwise. The datagram carriers use an IP MTU of
1161 (`carrier.mtu = "initial"`) unless stated.

**Conditions.** One run at a time on an otherwise idle machine, the process
pinned to 8 cores without their hyperthread siblings (`taskset -c
0,2,4,6,8,10,12,14`), 2 tokio worker threads (`run.threads=2`), 2
simulator threads, simulator spin 0. Three runs per cell, each on a fresh
network with fresh endpoints. Figures are the median of three with the
lowest and highest in brackets where they differ. Rates are MiB/s of TCP
payload; *steady* over the second half of the transfer, *average* from the
connect, *ramp* the time until a 0.5 s window reaches 90 % of the steady
rate (as in `tcp-over-quic-results.md`).

**What each cell records.** Rates; the ledger of section 2; bytes resent
(`retx MiB`), timeouts (`RTO`), fast retransmits and hole retransmissions,
the longest gap without data at the receiver (`stall ms`); TCP's RTT
samples (median and 99th percentile, from the packets) against QUIC's
(sampled every 100 ms); CPU seconds per GiB delivered and the process's
peak resident memory. New for this document (all in the tool):

* the tool counts a retransmission of the first unacknowledged segment
  that comes too soon after the last progress to be a timeout as a fast
  retransmit even without three duplicate ACKs (the patch sends them on a
  lost retransmission), retransmissions of holes above it, and data
  segments that reached the receiver while an earlier out-of-order segment
  was still unanswered (`ooo_unans`, the drops of a full assembler);
* QUIC's RTT percentiles and the path MTU over the run;
* the datagram carrier's MTU policy (`carrier.mtu`), what it does with
  packets that no longer fit (`carrier.oversized`), a slow reader
  (`carrier.read-rate`), a link MTU and an MTU change during the run
  (`network.mtu`, `network.mtu-step`);
* QUIC settings in golem-p2p's `TransportTuning` (section 12): datagram
  send and receive buffers, initial and minimum MTU, MTU discovery's upper
  bound.

**Versions.** golem-p2p at 47a12ec plus the changes of this work, iroh
1.5.0 (golemfactory fork at 4ad24ac), noq 1.6.0 with the raised gap
limit, global-net-simulator 13ffdcd, smoltcp 0.14.0 (the fork pinned in
`smoltcp-experiments/Cargo.toml`, cbfe05f) with the variants above, Rust
1.96.0, release build.

**Machine.** As in `tcp-over-quic-results.md`.

**Re-runs.** A bug of the tool's datagram carrier was found during the
measurements and fixed (section 8); every cell it could have affected
(more than 2 048 datagrams queued in QUIC in either direction with the
buffer nearly full) was measured again with the fix, and the tables give
the new runs. The cells that ran before the fix had fewer queued
datagrams, for which the fix changes nothing. In all 642 runs of the
tables the simulator kept up (no overload drops) and no connection
failed; where the receiving simulated host dropped packets (at 10 Gbit/s, in 60 s runs and in a few
BBR runs) the tables say so.

**Repetition.** Each cell is one `smoltcp-experiments sim` command line;
`smoltcp-experiments/matrix.py` holds them (tables `DR` to `DY`, `matrix.py
cells DR`), runs them and summarises the results (`matrix.py summary
RESULTS steady avg ...`). Each table below gives the command of one cell.

## 4. DR: round trip

One upload, 1 Gbit/s, 4 MiB queue, round trips of 5 to 250 ms; TCP buffer
32 MiB, and sized to the path (1 Gbit/s × round trip + the 4 MiB queue,
rounded up: 5, 7, 9, 15, 22 and 34 MiB). MiB/s, steady and average:

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set carrier.kind=datagram --set tcp.sack-recovery=true \
        --set tcp.buffer=32MiB --repeat 3 --label DR-chosen-r90-b32

(build `smol`; the stream carrier drops `carrier.kind` and
`tcp.sack-recovery`, *as is* drops `tcp.sack-recovery`, both run the
build `patched`. In the other sections `...` stands for the parts of this
command that stay the same.)

TCP buffer 32 MiB:

| RTT, ms | stream: steady | avg | as is: steady | avg | chosen: steady | avg |
|---|---|---|---|---|---|---|
| 5 | 111 | 110 (110-110) | 110 | 99.3 (89.5-99.4) | 110 | 101 (101-101) |
| 20 | 111 | 109 (109-109) | 110 | 97.6 (78.8-97.8) | 110 | 106 (99.2-107) |
| 36 | 111 | 107 (107-107) | 110 | 85.4 (85.4-85.5) | 110 | 104 (104-104) |
| 90 | 111 | 98.8 (98.4-99.1) | 108 (107-108) | 66.0 (65.1-66.0) | 107 (101-108) | 90.5 (90.2-90.9) |
| 150 | 87.5 (87.3-111) | 73.1 (72.8-91.0) | 104 (102-106) | 65.6 (64.3-67.1) | 106 (105-107) | 80.9 (80.0-81.1) |
| 250 | 109 | 77.6 (77.5-78.0) | 71.6 (65.1-76.6) | 45.7 (42.0-48.0) | 77.4 (76.8-78.2) | 50.7 (50.4-51.1) |

TCP buffer sized to the path:

| RTT, ms (buffer) | stream: steady | avg | as is: steady | avg | chosen: steady | avg |
|---|---|---|---|---|---|---|
| 5 (5 MiB) | 111 | 110 (110-110) | 110 (98.5-110) | 90.3 (90.0-90.9) | 109 | 109 (109-109) |
| 20 (7 MiB) | 111 | 109 (109-109) | 110 (109-110) | 88.7 (88.4-88.9) | 109 (109-110) | 106 (106-107) |
| 36 (9 MiB) | 111 | 107 (107-107) | 110 (106-110) | 86.6 (86.2-86.7) | 110 (109-110) | 105 (105-105) |
| 90 (15 MiB) | 109 | 98.1 (98.0-98.1) | 105 (82.9-106) | 75.3 (74.5-75.7) | 103 (102-103) | 92.3 (91.5-92.9) |
| 150 (22 MiB) | 88.4 (87.8-89.2) | 73.1 (72.6-73.6) | 79.6 (79.2-100) | 66.1 (62.1-66.4) | 98.6 (93.0-103) | 80.0 (76.9-81.6) |
| 250 (34 MiB) | 80.0 (79.3-81.3) | 58.4 (58.1-59.0) | 63.1 (60.7-67.5) | 41.3 (38.0-43.3) | 82.5 (79.5-83.8) | 53.6 (52.1-54.2) |

The stream carrier's 250 ms cell with 34 MiB ran with QUIC windows of 64
and 256 MiB (the table's rule for buffers above 32 MiB) and is slower than
with 32 MiB (58.4 against 77.6): a larger QUIC window lets QUIC's own
starting burst lose more (inferred, not investigated).

Bytes resent, timeouts:

| RTT, ms | as is, 32 MiB: resent MiB | timeouts | longest stall ms | chosen, 32 MiB: resent MiB | timeouts | longest stall ms | as is, path: resent | timeouts | chosen, path: resent | timeouts |
|---|---|---|---|---|---|---|---|---|---|---|
| 5 | 32.0 (32.0-63.0) | 1 (1-2) | 1026 | 25.3 (20.6-26.3) | 1 | 1024 | 9.82 | 2 | 0.12 | 0 |
| 20 | 32.0 (32.0-64.0) | 1 (1-2) | 1060 (1042-2045) | 24.3 (20.8-25.3) | 0 (0-1) | 67.9 (63.7-1030) | 14.0 | 2 | 6.72 (6.67-13.3) | 0 |
| 36 | 64.0 | 2 | 1066 | 32.6 (32.2-33.5) | 0 | 84.4 | 18.0 | 2 | 8.29 (0.12-8.69) | 0 |
| 90 | 96.0 | 3 | 1142 | 63.4 (49.7-65.1) | 0 | 172 | 30.0 | 2 | 14.7 | 0 |
| 150 | 64.0 | 2 | 1204 | 54.1 (53.2-55.0) | 0 | 322 | 44.0 | 2 | 43.1 (0.42-43.4) | 0 |
| 250 | 64.0 | 2 | 1260 (1260-1335) | 61.4 (60.8-61.9) | 0 | 340 (335-497) | 68.0 | 2 | 63.6 (33.7-66.2) | 0 |

The stream carrier resends nothing and has no timeouts in any cell.

Round-trip times, ms, at 32 MiB (TCP's from the packets, QUIC's sampled):

| RTT, ms | stream: TCP p50 | TCP p99 | QUIC p50 | chosen: TCP p50 | TCP p99 | QUIC p50 |
|---|---|---|---|---|---|---|
| 5 | 263 | 285 | 31.4 | 42.6 (41.8-43.4) | 917 (899-992) | 31.4 |
| 20 | 269 | 327 (327-384) | 43.0 | 55.1 (54.0-55.1) | 110 (104-1012) | 42.8 |
| 36 | 269 | 537 (527-537) | 56.8 | 68.5 (67.2-68.5) | 229 (196-238) | 55.6 |
| 90 | 269 | 1074 (1053-1074) | 93.5 | 108 (106-112) | 441 (441-458) | 93.3 |
| 150 | 341 (269-341) | 1834 (1798-1834) | 150 | 167 | 605 | 152 |
| 250 | 274 | 3130 (3068-3130) | 259 | 269 | 629 (559-642) | 251 |

QUIC's RTT includes the 4 MiB link queue (34 ms at 1 Gbit/s) when it is
full. TCP's RTT values are histogram buckets, hence the repeated values.

The chosen configuration's starting burst, by buffer: hole
retransmissions, segments the receiving TCP dropped (`ooo_unans`, an upper
bound), datagrams lost in the link's queue, the longest gap without data,
the ramp-up:

| RTT, ms | 32 MiB: hole retx | ooo_unans | link drops | ramp-up s | path: hole retx | ooo_unans | link drops | ramp-up s |
|---|---|---|---|---|---|---|---|---|
| 5 | 16 689 | 17 722 | 5 967 | 1.6 | 108 | 0 | 110 | 0.5 |
| 20 | 20 096 | 14 584 | 7 400 | 1.0 | 6 285 | 5 180 | 1 109 | 1.0 |
| 36 | 30 451 | 19 125 | 11 869 | 1.5 | 7 752 | 6 786 | 742 | 1.1 |
| 90 | 59 327 | 40 916 | 18 065 | 3.3 | 13 780 | 12 325 | 1 453 | 2.3 |
| 150 | 50 617 | 37 930 | 12 386 | 4.1 | 40 356 | 36 645 | 3 092 | 2.4 |
| 250 | 57 460 | 54 221 | 3 242 | 3.8 | 59 520 | 55 191 | 4 332 | 3.8 |

Medians of three runs.

CPU and memory at 32 MiB:

| RTT, ms | stream: CPU s/GiB | peak MiB | as is: CPU | peak | chosen: CPU | peak |
|---|---|---|---|---|---|---|
| 5 | 16.2 | 116 | 20.1 | 73.2 | 20.0 | 71.8 |
| 20 | 16.1 | 123 | 20.2 | 74.2 | 19.8 | 75.7 |
| 36 | 16.4 | 127 | 21.1 | 79.6 | 19.9 | 80.0 |
| 90 | 16.6 | 141 | 22.9 | 89.8 | 21.2 | 86.0 |
| 150 | 17.1 | 143 | 22.9 | 88.4 | 21.6 | 92.6 |
| 250 | 16.3 | 145 | 25.8 | 104 | 27.7 | 97.8 |

CPU of the whole process (both nodes, simulator included) per GiB
delivered; peak resident memory of the process. Medians of three runs.

* **Without loss the chosen configuration matches the stream carrier's
  steady rate up to 90 ms** (measured: 107 to 110 against 111 MiB/s) **and
  times out only where the 32 MiB buffer is many times the path** (measured:
  one timeout in each run at 5 ms and in one of three at 20 ms, none in the
  other 32 runs; a lost retransmission the patch does not track, inferred:
  it remembers 32 retransmissions per recovery). The average is lower because
  of the starting burst: 104 against 107 MiB/s at 36 ms, 90.5 against 98.8
  at 90 ms with a 32 MiB buffer, 92.3 against 98.1 with a path-sized one.
* **As it is, the datagram carrier loses a second or more to timeouts in
  every run** (measured: 1 to 3 timeouts per run, a gap of 1.0 to 1.3 s)
  and resends whole windows: the resent bytes are multiples of the buffer
  (32, 64, 96 MiB at 32 MiB; 30 at 15 MiB), go-back-N after each timeout,
  data the receiver had dropped because its 4 out-of-order ranges were
  used up (inferred from `ooo_unans` and the few duplicates the receiver
  saw). 66.0 MiB/s on average at 90 ms against 90.5 for the chosen
  configuration.
* **Where the bytes go** (section 2): the chosen configuration's resent
  segments are the datagrams the link's queue dropped plus the segments
  the receiving TCP could not hold, within 1 % (measured: at 90 ms, 59 327
  hole retransmissions against 18 065 + 40 916). No segment arrived twice
  (`dup_in` 0 in every chosen run): nothing was resent that the receiver
  had.
* **A path-sized buffer cuts the burst by four or more** at 5 to 90 ms
  (measured: resent 14.7 instead of 63 MiB at 90 ms, link drops 1 453
  instead of 18 065; 0.12 instead of 25 MiB and no timeout at 5 ms) and
  raises the average slightly (92.3 against 90.5 at 90 ms). At 150 ms it
  did so in one run of three (0.42 MiB resent, against 43 in the others);
  at 250 ms it does not help (34 MiB is about the same as 32).
* **TCP's round trip stays near QUIC's on the datagram carrier** (measured:
  median 108 against 93 ms at 90 ms) where the stream carrier's TCP sees
  269 ms and a 99th percentile of 1.07 s: the stream carrier buffers TCP's
  whole window in QUIC's stream, which the datagram carrier cannot (inferred).
  The chosen configuration's 99th percentile (441 ms at 90 ms) is the
  recovery of the starting burst: segments sent after a hole are
  acknowledged when the hole is filled.
* **250 ms**: both datagram configurations fall behind the stream (50.7
  and 45.7 against 77.6 MiB/s). The ACK direction is part of it (section
  13): in the starting burst the receiver sends an ACK for every
  out-of-order segment, faster than the ACK direction's QUIC, still in slow
  start from 12 KB at this round trip, can send them; QUIC's datagram send
  buffer fills with 12 500 ACKs (its whole 1 MiB), ACKs wait up to 0.37 s
  there (99th percentile) and the receiver's device is refused 750 to 1 430
  transmit tokens for ACKs (measured, chosen configuration, all six runs).
  The first measurement showed waits of 3.6 s: QUIC was dropping ACKs then
  (the carrier bug of section 8); these cells were measured again.
* **150 ms with a 32 MiB buffer**: the stream carrier is the slow one (73.1
  against 80.9): QUIC's Cubic recovers slowly from the starting burst's
  losses at this round trip (one run of three reached 91.0).
* **CPU**: the datagram carrier costs 20 to 30 % more CPU per GiB than the
  stream carrier (measured: 21.2 against 16.6 s/GiB at 90 ms), one QUIC
  datagram and one smoltcp segment per 1121 bytes of payload against
  stream writes in chunks; it uses less memory (86 against 141 MiB peak).

## 5. DW: the TCP buffer against the path

The chosen configuration at 36 and 90 ms with TCP buffers of 1.25 MB, 4,
8, 16 and 64 MiB (32 MiB and the path-sized 9 and 15 MiB: table DR). The
path holds BDP + queue: 4.5 + 4.2 = 8.7 MB at 36 ms, 11.3 + 4.2 = 15.4 MB at
90 ms.

    ... --set network.delay=45ms ... --set tcp.buffer=16MiB --repeat 3 --label DW-chosen-r90-b16MiB

36 ms (path: 8.7 MB):

| TCP buffer | stream avg | as is avg | timeouts | chosen avg | timeouts | resent MiB | ramp-up s |
|---|---|---|---|---|---|---|---|
| 1.25 MB | 32.1 (32.1-32.1) | 31.3 (31.3-31.4) | 0 | 31.3 (31.3-31.4) | 0 | 0 | 0.8 |
| 4 MiB | 104 (104-104) | 96.9 (96.7-97.1) | 0 | 96.0 (95.5-96.2) | 0 | 0 | 0.8 |
| 8 MiB | 107 (106-107) | 84.6 (83.5-84.8) | 2 | 105 (104-105) | 0 | 7.68 (0.19-7.96) | 1.2 (0.9-1.2) |
| 9 MiB (DR) | 107 (107-107) | 86.6 (86.2-86.7) | 2 | 105 (105-105) | 0 | 8.29 (0.12-8.69) | 1.1 (1.0-1.2) |
| 16 MiB | 107 (107-107) | 76.8 (67.3-76.8) | 3 | 104 (103-104) | 0 | 26.5 (25.8-36.7) | 1.4 (1.4-1.5) |
| 32 MiB (DR) | 107 (107-107) | 85.4 (85.4-85.5) | 2 | 104 (104-104) | 0 | 32.6 (32.2-33.5) | 1.5 |
| 64 MiB | 107 (107-107) | 91.7 (91.6-91.7) | 1 | 104 (104-104) | 0 | 31.3 (31.2-35.3) | 1.3 (1.3-1.5) |

90 ms (path: 15.4 MB):

| TCP buffer | stream avg | as is avg | timeouts | chosen avg | timeouts | resent MiB | ramp-up s |
|---|---|---|---|---|---|---|---|
| 1.25 MB | 12.4 (12.4-12.4) | 12.3 (12.3-12.3) | 0 | 12.3 (12.3-12.3) | 0 | 0 | 1.3 |
| 4 MiB | 40.9 (40.9-40.9) | 40.4 (40.4-40.4) | 0 | 40.4 (40.3-40.4) | 0 | 0 | 1.5 |
| 8 MiB | 81.1 (80.9-81.1) | 78.4 (78.3-78.6) | 0 | 78.4 (78.2-78.7) | 0 | 0 | 1.6 |
| 15 MiB (DR) | 98.1 (98.0-98.1) | 75.3 (74.5-75.7) | 2 | 92.3 (91.5-92.9) | 0 | 14.7 (14.6-14.8) | 2.3 (2.2-2.3) |
| 16 MiB | 98.3 (98.3-98.4) | 76.3 (74.7-77.1) | 2 | 93.8 (92.6-94.1) | 0 | 0.40 (0.05-17.6) | 1.9 (1.9-2.3) |
| 32 MiB (DR) | 98.8 (98.4-99.1) | 66.0 (65.1-66.0) | 3 | 90.5 (90.2-90.9) | 0 | 63.4 (49.7-65.1) | 3.3 (2.7-3.3) |
| 64 MiB | 99.4 (99.3-99.6) | 67.3 (67.3-67.5) | 2 | 92.2 (92.1-93.0) | 0 | 65.0 (45.1-68.0) | 3.3 (2.8-3.4) |

* **The starting burst appears once the buffer exceeds what the path
  holds** (measured): nothing lost up to 4 MiB at 36 ms and 8 MiB at 90
  ms; at 8 MiB (36 ms) and 16 MiB (90 ms), about the path, losses in some
  runs (7.7 MiB resent in two of three at 36 ms, 0.4 MiB median, 17.6 in
  one run, at 90 ms); above it, in every run, growing with the buffer (65
  MiB resent at 64 MiB, 90 ms).
* **What it costs**: with the patch, little rate (measured: 93.8 at 16
  MiB, 92.3 at 15, 90.5 at 32, 92.2 MiB/s at 64 MiB, 90 ms), the resent
  bytes (CPU and the path's capacity), a longer ramp-up (1.9 s at 16 MiB,
  3.3 s at 64 MiB) and memory. Without the patch, timeouts: 2 to 3 per run
  above the path's size (`as is`: 76.3 at 16 MiB, 67.3 at 64 MiB, 90 ms).
* **Below the path's size TCP is window-limited** exactly as on the stream
  carrier (measured: 40.4 against 40.9 MiB/s at 4 MiB, 90 ms; 78.4 against
  81.1 at 8 MiB).
* **Best size** (measured): the path's size, BDP + queue rounded up: 8 to
  9 MiB at 36 ms (105 MiB/s), 15 to 16 MiB at 90 ms (92 to 94 MiB/s). As
  golem-p2p does not know the bottleneck's queue, the practical rule is
  inferred: 2 × the largest expected BDP; above that, the patch keeps the
  cost to resent bytes.

## 6. DM: the datagram carrier's MTU

A datagram must fit into one QUIC packet. QUIC starts at 1200 bytes of UDP
payload, raises it by MTU discovery (up to 1452 by default, within 0.2 to
0.8 s here) and lowers it to its minimum (1200) when black-hole detection
decides that large packets are being lost. smoltcp's MTU cannot change on a
live interface, so the carrier has to choose one when the pair connects.
Two policies are now a setting (`carrier.mtu`):

* *initial* (the default, as before): the largest datagram at QUIC's
  minimum MTU, less one byte: 1161 (MSS 1121). It always fits.
* *path*: wait after the handshake until MTU discovery settles (unchanged
  for 1 s or ten round trips: 1.0 to 1.3 s here), then the largest
  datagram less one byte: 1413 at 1452 (MSS 1373).

and two answers to a packet that no longer fits (`carrier.oversized`):
*drop* (counted as `too_large`; TCP sees a loss) or *stream* (sent on a
QUIC stream of the same connection, length-prefixed). Fixed MTUs of 576
and 1000 set the interface below the initial policy (`tcp.mtu`). Chosen
configuration, clean link, 32 MiB:

    ... --set network.delay=45ms ... --set carrier.mtu=path --set quic.min-mtu=1452 --repeat 3 --label DM-chosen-mtupath-minmtu-r90

| MTU policy | IP MTU | MiB/s avg, 36 ms | MiB/s avg, 90 ms | overhead %, 36 / 90 | CPU s/GiB, 36 / 90 | complete |
|---|---|---|---|---|---|---|
| fixed 576 (`tcp.mtu=576`) | 576 | 93.0 (91.7-94.0) | 80.1 (68.8-81.8) | 15.4 / 15.7 | 21.8 / 22.9 | 6/6 |
| fixed 1000 | 1000 | 101 (101-102) | 86.6 (84.4-87.1) | 12.5 / 14.9 | 20.7 / 22.2 | 6/6 |
| *initial* (1161, default) | 1161 | 104 (104-104) | 90.5 (90.0-91.2) | 10.5 / 13.0 | 20.0 / 21.2 | 6/6 |
| *path*, drop | 1413 | 0.95 (0.95-0.96) | 1.69 (1.68-1.70) | n/a | 129 / 89.7 | 0/6 |
| *path*, drop, `quic.min-mtu=1452` | 1413 | 106 (98.8-106) | 94.3 (92.8-94.5) | 8.75 / 11.2 | 19.2 / 20.1 | 6/6 |
| *path*, stream | 1413 | 71.1 (69.6-72.2) | 64.6 (64.3-65.0) | 51.6 / 48.2 | 27.8 / 28.1 | 6/6 |
| stream carrier (DR) | 1500 | 107 (107-107) | 98.8 (98.4-99.1) | 7.70 / 7.68 | 16.4 / 16.6 | 6/6 |
| jumbo link (9000), *path*, `quic.min-mtu=1452` | 1433 | | 1.70 (1.69-1.71) | n/a | 87.6 | 0/3 |
| jumbo link (9000), stream carrier | 9000 | | 101 (101-102) | 4.85 | 12.8 | 3/3 |

One run of 576 at 90 ms (68.8) lost 2 s to a recovery in the starting
burst; the run was valid (the simulator's timing and the CPU were
undisturbed) and is kept.

*overhead* is the data direction's bytes on the link over the payload
delivered, less one, resends included (measured). Per full-size segment
the headers alone are 40 bytes of TCP/IP, about 38 of QUIC (short header,
DATAGRAM frame, AEAD tag: 1452 − 1414, noq's own figure) and 28 of UDP/IP:
9.5 % at 1161, 7.7 % at 1413, 11.0 % at 1000; at 576 QUIC packs two
datagrams into one packet (measured: 1210 bytes per packet on the link),
about 14 % (inferred). The stream carrier: about 7.5 % at TCP's 1500 bytes
(inferred), 4.9 % measured with 9000-byte TCP packets.

**What happens with the path policy** (measured, 6 of 6 runs at 36 and 90
ms): QUIC's black-hole detection lowers the data direction's MTU to 1200
in the starting burst's losses (0.6 s into the transfer at 36 ms, 1.4 s at
90 ms; sampled every 100 ms). Every full-size segment (1413) is then too
large and dropped; TCP resends the same segment, which is dropped again,
while its timeouts back off: the connection delivers nothing more (0.95
and 1.69 MiB/s average, none of the six complete). With the initial
policy the same detector fired in 4 of the 156 initial-policy runs of DR,
DW and DM (in the starting burst, at 5 to 36 ms) and did no harm: its
datagrams still fit at 1200.

Why the detector fires (inferred from noq-proto 1.6.0, `mtud.rs`): it
counts a burst of consecutively lost packets as suspicious unless its
smallest packet is no larger than the minimum MTU, or a packet sent later
that is at least as large was acknowledged; more than three suspicious
bursts among recent losses mean a black hole. The starting burst loses
thousands of packets in hundreds of bursts in a drop-tail queue; packets
differ by a few bytes (an ACK frame or none), and the bookkeeping keeps
only the largest acknowledged size, so a few bursts of the larger packets
pass as suspicious. With the initial policy almost every packet is at most
1200 bytes and never suspicious.

**Remedies** (measured):

* *Black-hole detection off* through QUIC's minimum MTU
  (`quic.min-mtu=1452`, the path's MTU): the fastest configuration of the
  table, 106 MiB/s at 36 ms and 94.3 at 90 ms (initial policy: 104 and
  90.5), less overhead (8.75 against 10.5 %) and CPU (19.2 against 20.0
  s/GiB). But QUIC's minimum MTU is also the size of its first packets and
  a promise about the path: a path that cannot carry 1452 bytes fails
  completely (below). And it must equal the MTU the carrier uses: with a
  higher bound discovery reached 1472, black-hole detection fell back to
  1452 and the carrier's 1433-byte packets no longer fitted
  (`DM-chosen-jumbo-r90`: 0 of 3 complete).
* *Oversized packets on a stream*: the connection survives (71.1 and 64.6
  MiB/s at 36 and 90 ms) but after the fall every full-size segment goes
  on the stream, behind every other: TCP sees holes that are only late and
  resends them (measured: 237 000 hole retransmissions and 194 000 to 250 000
  duplicate segments at the receiver, 311 to 359 MiB resent; TCP's RTT 309
  ms at 90 ms). It is a fallback, not a mode to run in.
* *One byte under the maximum* is already part of both policies (noq drops
  a queued datagram that is not strictly smaller than a lowered limit); it
  does not prevent the fall.

**When the link's MTU falls mid-transfer** (1500 to 1400 bytes 8 s after
the simulator starts: about 7.6 s into the transfer at 90 ms, 6.3 s with
the path policy's wait):

| policy | MiB/s avg | MiB/s in the last 3 s (runs) | QUIC MTU after | timeouts | complete |
|---|---|---|---|---|---|
| *initial* (1161) | 90.0 (89.1-90.4) | 107.0, 107.3, 107.6 | 1420 (no fall) | 0 | 3/3 |
| *path*, drop | 1.69 (1.68-1.72) | 0 (dead before the fall) | 1200 | 4 | 0/3 |
| *path*, drop, `quic.min-mtu=1452` | 32.5 (32.4-35.3) | 0 | 1452 | 2 | 0/3 |
| *path*, stream | 64.5 (63.3-64.9) | 69.4, 71.9, 74.4 | 1200 | 0 | 3/3 |
| stream carrier | 63.9 (63.8-64.1) | 27.8, 27.9, 28.0 | 1200 | 0 | 3/3 |

The same cells without the fall: 90.5 (initial) and 98.8 (stream carrier),
107 to 110 MiB/s per second before it.

* *initial policy*: unaffected (measured: 90.0 against 90.5 MiB/s): its
  1200-byte QUIC packets fit the new link.
* *path policy with the minimum MTU at 1452*: QUIC cannot go below 1452;
  every packet of the data direction is dropped by the link from then on
  (26 000 to 30 000 `mtu_exceeded`), the connection stops (0 of 3 complete).
* *path policy, drop or stream*: as without the fall (the MTU had already
  fallen at the start).
* *the stream carrier*: QUIC's black-hole detection lowers the MTU to 1200
  about 1.4 s after the link's change (measured, 3 of 3), after a gap
  without data of 1.33 s; the average falls from 98.8 to 63.9 MiB/s, and
  for the rest of the run it carries 28 MiB/s, a quarter of the rate
  before (3 of 3 runs). Inferred: everything in flight was lost, QUIC
  declared persistent congestion and Cubic grows again from its minimum
  window, slowly at 90 ms. The datagram carrier with the initial policy
  is the only configuration here that does not notice the fall.

**Larger MTUs**: a link MTU of 9000 with MTU discovery's bound raised to
8952 reaches only 1472 (measured): noq's endpoint caps UDP payloads at
`max_udp_payload_size`, 1472 by default, which iroh does not expose
(inferred from the source). Above 1500 bytes nothing can be gained
without an iroh change.

**Under loss**: at 1 % random loss (90 ms) nothing is carried in any
policy (0.08 MiB/s, section 10 explains why), so whether black-hole
detection fires there is not measured; at 0.1 %: black-hole detection did not fire in
any of 9 runs (measured; the losses are single packets, and a larger
packet sent after each was acknowledged), and the rate is QUIC Cubic's
under loss in every policy:

| policy | MiB/s avg | timeouts | duplicates at the receiver | overhead % | CPU s/GiB |
|---|---|---|---|---|---|
| *initial* (1161) | 0.82 (0.71-0.82) | 1 (0-2) | 908 | 20.6 | 407 |
| *path*, drop | 1.14 (0.99-1.16) | 1 (0-1) | 764 | 14.5 | 354 |
| *path*, drop, `quic.min-mtu=1452` | 0.99 (0.99-1.07) | 1 | 754 | 14.0 | 338 |

Larger packets carry more per QUIC congestion window (about 20 % here),
but at these rates it does not matter. The CPU per GiB is high because
the simulator and the runtime idle at a fixed cost per second.

## 7. DT: the minimum RTO

The chosen configuration with smoltcp's minimum RTO at 1 s (its default,
RFC 6298), 500, 200 and 100 ms (`tcp.min-rto`), clean and with 0.1 %
random loss, QUIC's Cubic:

    ... --set network.delay=45ms ... --set tcp.min-rto=200ms --set network.loss=0.1% --repeat 3 --label DT-rto200-r90-l0.1

At 36 ms:

| min RTO | clean: MiB/s avg | timeouts | resent MiB | TCP RTT p99 ms | 0.1 %: MiB/s avg | timeouts | resent MiB | duplicates | TCP RTT p50 / p99 ms | wait in QUIC p99 ms |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 s | 104 (94.5-104) | 0 (0-1) | 34.8 (32.3-46.4) | 248 (192-1163) | 1.62 (1.59-1.62) | 1 | 1.01 | 916 | 709 / 2235 | 1285 |
| 500 ms | 104 (104-104) | 0 | 31.8 (27.3-35.4) | 157 (148-229) | 1.62 (1.59-1.62) | 1 | 0.99 | 902 | 723 / 1985 | 1266 |
| 200 ms | 104 (104-104) | 0 | 30.7 (25.9-33.2) | 151 (148-234) | 1.62 (1.53-1.62) | 5 (3-6) | 0.99 (0.99-2.62) | 903 (900-2422) | 723 / 1985 | 1280 |
| 100 ms | 104 (104-105) | 0 | 28.3 (20.7-32.5) | 148 (137-157) | 1.50 (1.50-1.52) | 12 (11-12) | 3.03 (2.70-3.04) | 2811 (2503-2816) | 709 / 1976 | 1268 |

At 90 ms:

| min RTO | clean: MiB/s avg | timeouts | resent MiB | TCP RTT p99 ms | 0.1 %: MiB/s avg | timeouts | resent MiB | duplicates | TCP RTT p50 / p99 ms | wait in QUIC p99 ms |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 s | 90.3 (87.3-91.4) | 0 | 64.0 (63.2-65.2) | 458 (441-458) | 0.82 | 1 (0-1) | 0.99 | 912 | 1096 / 5135 | 2949 |
| 500 ms | 90.8 (88.6-91.0) | 0 | 63.3 (62.5-65.6) | 458 (441-468) | 0.82 (0.72-0.82) | 2 | 0.99 (0.99-2.68) | 912 (912-2488) | 1118 / 5237 | 2957 |
| 200 ms | 88.6 (87.8-89.4) | 0 | 64.5 (62.6-64.5) | 449 (441-458) | 0.74 (0.57-0.74) | 8 | 2.31 (2.31-3.39) | 2145 (2144-3158) | 1096 / 3256 | 2957 |
| 100 ms | 91.6 (89.1-91.7) | 0 | 65.0 (62.9-65.4) | 441 (441-468) | 0.75 (0.74-0.75) | 8 (7-10) | 2.07 (2.07-2.31) | 1922 (1918-2145) | 1096 / 3256 | 2954 |

*duplicates*: segments the receiver already had. The 0.1 % cells do not
finish their transfer in 12 s (0 of 3, by design).

* **Without loss the minimum RTO changes nothing** (measured): one timeout
  in the 24 clean runs (1 s, 36 ms, a gap of 1.09 s), the same rates and
  resent bytes. The patch
  repairs the starting burst without timeouts at these round trips, so the
  bound never comes into play (at 5 and 20 ms it did, table DR; see DY).
* **With 0.1 % loss and QUIC's Cubic every timeout is spurious**
  (measured): TCP's round trip is 0.7 s (36 ms) and 1.1 s (90 ms) in the
  median, 2 to 5 s at the 99th percentile, because QUIC's Cubic holds the
  rate at 1.6 and 0.8 MiB/s and TCP's window waits in QUIC's datagram send
  buffer (up to 1.3 and 3.0 s there, 99th percentile). Each timeout
  resends data that is still waiting, and it arrives twice: at 90 ms 1
  timeout and 912 duplicate segments at 1 s, 8 timeouts and 1 922 to 2 145
  duplicates at 200 and 100 ms. The rate, QUIC's, falls by 7 to 10 % with
  the lower bounds (1.50 against 1.62 MiB/s at 100 ms and 36 ms; 0.74 to
  0.75 against 0.82 at 90 ms): the duplicates take QUIC's window.
* **So the default of 1 s stays** (inferred): nothing to win on the clean
  path, spurious resends to lose when QUIC is the bottleneck. A lower bound
  would need TCP's window to stay out of QUIC's send buffer (a smaller
  buffer, section 8) or an RTT that is QUIC's, not QUIC's plus the wait.

## 8. DB: the buffers TCP waits on

Between smoltcp and the link a datagram waits in two places: the carrier's
queue (`carrier.queue`, 256 KiB; while it is full the device refuses
transmit tokens) and QUIC's datagram send buffer (1 MiB by default; the
carrier waits for room in it). The chosen configuration at 90 ms, on the
fast path (1 Gbit/s, 4 MiB queue) and on a slow one (20 Mbit/s, 256 KiB
queue):

    ... --set network.delay=45ms --set network.rate=20mbit --set network.queue=256KiB ... --set quic.datagram-send-buffer=64KiB --repeat 3 --label DB-chosen-sb64KiB-slow

QUIC's datagram send buffer (`quic.datagram-send-buffer`, both nodes):

| send buffer | path | MiB/s avg | steady | timeouts | wait in QUIC p50 / p99, ms | TCP RTT p50 / p99, ms | unsent at end |
|---|---|---|---|---|---|---|---|
| 64 KiB | fast | 90.4 (86.2-91.5) | 106 (102-108) | 0 (0-1) | 1.5 / 8.9 | 100 / 424 | 0 |
| 256 KiB | fast | 91.3 (89.6-91.9) | 107 (106-108) | 0 | 3.0 / 12.0 | 102 / 424 | 0 |
| 1 MiB (default) | fast | 90.3 (89.8-91.3) | 107 (106-108) | 0 | 9.6 / 25.2 | 106 / 441 | 0 |
| 4 MiB | fast | 88.6 (83.5-89.9) | 107 (103-107) | 0 (0-1) | 36.8 / 73.8 | 134 / 458 | 0 |
| 64 KiB | 20 Mbit/s | 1.97 (1.97-1.98) | 2.18 | 1 | 27 / 67 | 258 / 1390 | 54 |
| 256 KiB | 20 Mbit/s | 1.90 (1.88-1.93) | 2.19 | 1 | 107 / 173 | 341 / 1798 | 219 |
| 1 MiB (default) | 20 Mbit/s | 2.05 (2.02-2.05) | 2.18 | 0 | 429 / 535 | 668 / 2024 | 878 |
| 4 MiB | 20 Mbit/s | 1.55 (1.50-1.60) | 2.11 | 1 | 1718 / 1770 | 1985 / 7049 | 3515 |

*unsent at end*: datagrams still in QUIC's send buffer when the run
stopped (the slow cells do not finish their 12 s transfer, 0 of 3 complete
by design: the amount is larger than 20 Mbit/s carries).

The carrier queue:

| carrier queue | fast: MiB/s avg | TCP RTT p50, ms | wait in carrier p99, ms | 20 Mbit/s: MiB/s avg | TCP RTT p50, ms |
|---|---|---|---|---|---|
| 16 KiB | 31.7 (31.4-36.3) | 94 | 4.9 | 2.03 (2.01-2.05) | 605 |
| 64 KiB | 85.7 (85.0-87.4) | 106 | 11.6 | 2.01 (2.00-2.05) | 617 |
| 256 KiB (default) | 90.3 (89.8-91.3) | 106 | 10.6 | 2.05 (2.02-2.05) | 668 |

The 256 KiB row is the send-buffer table's 1 MiB row (the same settings).
The carrier-queue cells ran before the fix described below; with the
default 1 MiB send buffer QUIC's buffer was never nearly full with more
than 2 048 datagrams in it, and the fix changes nothing there (measured on the default cell: 90.7 MiB/s
before, 90.3 after).

*wait in QUIC* is how long datagrams waited in QUIC's send buffer (median
and 99th percentile of the run), from the carrier's counters sampled every
millisecond; *TCP RTT* what TCP saw.

**A bug found here, fixed** (measured, then fixed and re-run): noq reports
the room in its datagram send buffer without the 32 bytes of bookkeeping
it counts for each queued datagram, and the carrier relied on a 64 KiB
margin for them, enough for 2048 queued datagrams. A buffer of 4 MiB
holds 3500 full-size datagrams, and many small ones (TCP's ACKs) exceed
2048 in any buffer: QUIC then dropped the oldest datagrams to make room.
With 4 MiB the first measurement collapsed to 15.7 MiB/s (6.9 to 16.1)
with 127 000 to 182 000 datagrams dropped in QUIC, 5 timeouts per run and
TCP round trips of seconds; on the ACK direction it dropped ACKs where more than about 11 000 were queued (250 ms, table
DR). The carrier now subtracts the bookkeeping of the datagrams still
queued (`send_room` in `carrier.rs`); the cells concerned were measured
again with it (DB: QUIC's send buffer; DR: 150 ms with a path-sized
buffer and 250 ms; DM: 576 bytes). The same applies to any integration:
the room noq reports is not all usable.

* **On the fast path the size of QUIC's send buffer does not change the
  rate** (measured: 88.6 to 91.3 MiB/s average, 106 to 107 steady, from
  64 KiB to 4 MiB), but it sets how long TCP's segments wait in it: a
  median of 1.5, 3.0, 9.6 and 37 ms. TCP's RTT grows with it (100 to 134
  ms on a 90 ms path). The buffer fills because TCP without a controller
  offers its whole window and QUIC's Cubic paces it (inferred).
* **On the 20 Mbit/s path every size is full all the time** (measured):
  QUIC's controller is the limit and TCP keeps the buffer full, so a
  datagram waits the buffer's size over the rate: 27, 107, 429 and 1718
  ms. TCP's RTT p50 is 258, 341, 668 and 1985 ms. The steady rate is the
  link's in all four (2.11 to 2.19 MiB/s of payload on 2.38 MiB/s).
  Each run but those at 1 MiB has one timeout, 2.6 to 2.9 s into the
  transfer (the starting burst's losses in the link's 256 KiB queue; 671
  to 4419 duplicate segments at the receiver, so the timeout was at least
  partly spurious). 4 MiB costs a quarter of the rate: its timeout came
  after a 1.9 s gap.
* **A carrier queue of 16 KiB is too small on the fast path** (measured:
  31.7 MiB/s); 64 KiB loses 5 %, 256 KiB is enough. Inferred: the queue
  drains in 0.13 ms at 1 Gbit/s, shorter than the time the stack needs to
  be woken and to emit more. On the slow path its size makes no
  difference: QUIC's buffer is in front of the link.
* **What to use** (inferred from the above): 256 KiB for QUIC's datagram
  send buffer and the carrier queue. A fixed byte size cannot be right for
  both a 1 Gbit/s and a 20 Mbit/s path; what TCP needs is a limit on the
  *time* a datagram may wait in QUIC (about 10 to 20 ms), which noq does
  not offer (section 14).

**A slow reader** (36 ms, 1 Gbit/s): the receiving carrier reads datagrams
no faster than 200 or 500 Mbit/s (`carrier.read-rate`), so QUIC's
datagram receive buffer (`quic.datagram-receive-buffer`, 1.25 MB by
default, or 8 MiB) fills; QUIC then drops the oldest datagram for each new
one:

    ... --set network.delay=18ms ... --set carrier.read-rate=200mbit --set quic.datagram-receive-buffer=1250000 --repeat 3 --label DB-chosen-read200m-rb1250000

| reader | receive buffer | TCP cc | MiB/s avg | steady | timeouts | longest stall, ms | dropped at the receiver | resent, MiB |
|---|---|---|---|---|---|---|---|---|
| 200 Mbit/s | 1.25 MB | none | 0.91 (0.90-0.93) | 0.78 | 4 | 8050 | 107 682 (103 649-116 179) | 138 |
| 200 Mbit/s | 8 MiB | none | 2.00 (1.98-2.05) | 1.21 | 4 | 8050 | 104 738 (94 625-105 090) | 155 |
| 500 Mbit/s | 1.25 MB | none | 3.64 (3.49-3.80) | 2.22 | 4 | 8103 | 71 197 (69 599-75 409) | 152 |
| 500 Mbit/s | 8 MiB | none | 23.1 (22.6-24.1) | 25.7 | 8 | 1051 | 114 537 (112 743-117 221) | 298 |
| 200 Mbit/s | 1.25 MB | Cubic | 21.9 (21.9-21.9) | 23.0 | 0 | 86 | 13 | 0.01 |

The reader's capacity is 23.8 MiB/s at 200 Mbit/s and 59.6 at 500 Mbit/s.

* **Datagrams are dropped at the receiver as soon as the reader is slower
  than the sender** (measured): 69 600 to 117 200 datagrams per run, at
  either buffer size; a larger buffer only delays it.
* **Without congestion control TCP does not slow down for it** (measured):
  the drops happen after QUIC acknowledged the datagrams, so QUIC's
  controller never sees them, and smoltcp without a controller sends its
  window again: 4 to 8 timeouts per run, gaps of 1 to 8 s, 0.9 to 23 MiB/s
  where the reader could take 23.8 or 59.6.
* **With smoltcp's Cubic the same reader is followed** (measured: 21.9
  MiB/s against the reader's 23.8, 13 datagrams dropped, no timeout). The
  stream carrier has no such case: QUIC's stream flow control stops the
  sender (inferred; not measured, the slow reader exists for the datagram
  carriers only).
* **So a datagram carrier needs either a receiver that always keeps up, or
  a controller in TCP** (inferred). The VM's or the provider's side being
  slow for a while (CPU, a full tap device) is ordinary; on the stream
  carrier it only slows the sender.

## 9. The SACK-recovery patch

`smoltcp-experiments/patches/smoltcp-0.14.0-sack-recovery.diff` (the first
version, 353 added lines, 4 tests) adds to smoltcp 0.14.0's `tcp.rs`:
a settable minimum RTO; a scoreboard of up to 32 ranges the receiver
reported in SACK options (RFC 2018); after a fast retransmit, a recovery
that resends every hole below the highest reported range once, until the
data outstanding at the fast retransmit is acknowledged ("in the spirit
of" RFC 6675, without its pipe estimate); after a timeout, reported
ranges are skipped when the data is sent again; and a fast retransmit
the device refused is kept pending instead of dropped.

**Review against RFC 2018 and RFC 6675.** Each point below has a test in
the corrected patch (`smoltcp-0.14.0-sack-recovery-2.diff`); *measured*
means the test fails on the first version and passes on the second.

| # | Finding | RFC | Evidence |
|---|---|---|---|
| 1 | **Reneging stalls the connection.** The scoreboard is kept across a timeout and never checked against the cumulative ACK. If the receiver drops data it reported (RFC 2018 allows it; smoltcp does not do it, other stacks may), the sender after the timeout skips that data as "reported", the first unacknowledged byte is never resent, and with the timer left idle nothing is sent again: the test sees no retransmission for 28 s. Fixed: an ACK that stops at or inside a reported range clears the scoreboard; the first unacknowledged byte is always resent after a timeout. | 2018 §8, 6675 §5.1 | measured (test) |
| 2 | **A refused fast retransmit resends acknowledged data.** Kept pending, it is sent after the ACK has moved past it. And after a refused retransmission the timer stays idle while data is outstanding (smoltcp 0.14 behaviour the patch inherits). Fixed: the pending flag is dropped when the ACK advances; the timer is re-armed per RFC 6298 (5.3). | 6298 (5.3) | measured (test) |
| 3 | **The fast retransmit resends reported data.** It sends a full MSS from the first unacknowledged byte even when the receiver reported the second half of that MSS. Fixed: a retransmitted segment stops where reported data starts. | 6675 §4 (NextSeg) | measured (test) |
| 4 | **Go-back-N after a timeout resends reported data inside segments.** Skipping works at range starts only; a segment that begins before a reported range runs into it. Fixed as 3. | 6675 §5.1 | measured (test) |
| 5 | **Retransmitted holes give RTT samples** (Karn's rule): the estimator is told of the fast retransmit only. A hole resent and then acknowledged yields an RTT far too short. Fixed: every retransmission is reported to the estimator. | 6298 §3 | measured (test) |
| 6 | **Ranges beyond the data move the send pointer past the end of the data.** A reported range that ends beyond what was sent (a broken peer, or a FIN counted) is trusted. Fixed: ranges are cut at the end of the data. | 2018 §8 (robustness) | measured (test) |
| 7 | **A hole is resent twice in one recovery.** The third duplicate ACK for a hole already resent in this recovery starts another fast retransmit: under spread loss, one duplicate per hole. Fixed: no fast retransmit below the recovery's resend point. | 6675 §5 (one retransmission per hole) | measured (test) |
| 8 | **A lost retransmission waits for the timeout.** Allowed by RFC 6675, but with a 1 s minimum RTO it costs a second each time. Added: a retransmission of the first missing segment counts as lost when data sent more than three segments after it is reported received (the in-order check RACK makes by time); it is then resent at once. | 6675 §5 (not required) | measured (test: improvement) |
| 9 | The scoreboard sorts and merges ranges and keeps the lowest when full. | 2018 §4 | test (was correct) |

**The two versions in the tables' cells** (table DO, build `smolorig`:
the first version, in three cells of DR, DT and DZ):

    ... --set network.delay=45ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --repeat 3 --label DO-DR-chosen-r90-b32

| cell | first: MiB/s avg | timeouts | resent MiB | duplicates | corrected: MiB/s avg | timeouts | resent MiB | duplicates |
|---|---|---|---|---|---|---|---|---|
| clean, 90 ms, 32 MiB | 90.8 (90.6-91.3) | 0 | 64.2 (62.6-64.2) | 4 (3-4) | 90.5 (90.2-90.9) | 0 | 63.4 (49.7-65.1) | 0 |
| 0.1 %, 90 ms, minimum RTO 1 s | 0.82 (0.71-0.82) | 0 (0-1) | 1.00 | 914 (829-916) | 0.82 | 1 (0-1) | 0.99 | 912 (909-913) |
| 1 %, 90 ms | 0.08 | 3 | 0.98 | 892 | 0.08 | 4 | 1.45 | 800 |

The corrections change no rate here (measured): the clean path never
reaches the cases of findings 1, 2, 6 and 7, and under loss QUIC's Cubic
sets the rate. What shows is findings 3 and 4: the first version sends 3
to 4 segments the receiver already had in each clean run, the corrected
one none. The findings are corrections of behaviour the tests provoke,
not of a measured loss of rate.

Interaction with the window and with device back-pressure (inferred from
the code, confirmed by the tests above): hole retransmissions, like
smoltcp's fast retransmit, are not limited by the congestion window (there
is none with `cc = none`) but are limited by the device: a refused hole
retransmission is simply tried again at the next poll, since the hole
stays below the resend point until a segment is actually sent. The
receive window bounds only new data. With the carrier's back-pressure
this means: recovery never sends more than the carrier takes; it also
means that recovery competes with new data for the carrier, with holes
first.

**What is still missing for production** (inferred, none of it measured
as a failure here):

* *The receiver.* smoltcp reports one SACK block per ACK (the one holding
  the segment just received) where RFC 2018 asks for up to three or four,
  the most recent first. The sender's scoreboard therefore learns each
  range once; a lost ACK loses that information until the range grows.
  And smoltcp sends no ACK at all for an out-of-order segment it cannot
  hold (assembler full): the sender learns nothing about that loss, which
  is the 32-segment limit's cost (`ooo_unans` in the tables).
* *The sender.* No IsLost() with DupThresh (a hole is resent as soon as
  any data above it is reported, so reordering of one packet causes a
  spurious retransmission; QUIC datagrams are not reordered on one path,
  but multipath or a relay switch could), no pipe estimate (holes are
  sent as fast as the device takes them; harmless with `cc = none`, wrong
  with a congestion controller), no D-SACK (spurious retransmissions are
  not detected and not undone), no RACK-TLP (a lost tail still waits for
  the RTO), the recovery ends only at the recovery point, and the
  scoreboard keeps only 32 ranges (the highest are forgotten).
* *The settings.* `set_min_rto` changes the RTO at the next sample, not at
  once; it is per socket and not exposed by any socket option of the VM.
* *Tests.* Unit tests of single events only; no randomised test against a
  model receiver, no test with a congestion controller on.

**Size of a proper version** (inferred): an RFC 6675 sender (scoreboard,
IsLost, pipe, NextSeg, recovery with cwnd), D-SACK, three SACK blocks on
the receiver, an ACK for every out-of-order segment, and RACK-TLP would be
about 1500 to 2500 lines of smoltcp including tests, in
`socket/tcp.rs` and the assembler, and would need upstream review; the
corrected patch is 730 added lines, about 400 of them tests (13 tests, 9 new).

## 10. DZ: random loss (secondary)

0.01, 0.1 and 1 % random loss on the link, 36 and 90 ms, QUIC's Cubic and
BBR; stream, chosen, chosen with a 200 ms minimum RTO. Average MiB/s,
timeouts per run, MiB resent:

    ... --set network.delay=45ms ... --set network.loss=0.1% --set quic.cc=bbr --repeat 3 --label DZ-chosen-qbbr-r90-l0.1

| QUIC | RTT | loss | stream: MiB/s | timeouts | chosen: MiB/s | timeouts | chosen 200: MiB/s | timeouts |
|---|---|---|---|---|---|---|---|---|
| Cubic | 36 ms | 0.01 % | 15.0 (13.4-15.0) | 0 | 12.2 (12.2-12.3) | 0 | 12.0 (9.74-12.0) | 0 (0-3) |
| Cubic | 36 ms | 0.1 % | 1.95 (1.95-1.95) | 0 | 1.62 | 1 | 1.53 (1.50-1.54) | 7 (6-8) |
| Cubic | 36 ms | 1 % | 0.41 (0.41-0.41) | 0 | 0.22 | 1 | 0.19 | 8 |
| Cubic | 90 ms | 0.01 % | 11.6 (11.6-11.7) | 0 | 9.54 (6.60-9.58) | 0 (0-2) | 9.46 (5.57-9.51) | 0 (0-7) |
| Cubic | 90 ms | 0.1 % | 1.07 (1.07-1.07) | 0 | 0.82 | 1 (0-1) | 0.65 (0.62-0.74) | 9 (7-10) |
| Cubic | 90 ms | 1 % | 0.17 (0.17-0.17) | 0 | 0.08 | 4 | 0.08 (0.08-0.08) | 6 |
| BBR | 36 ms | 0.01 % | 97.4 (96.7-98.7) | 0 | 77.4 (69.5-79.0) | 1 (1-3) | 80.2 (78.0-81.6) | 1 (1-2) |
| BBR | 36 ms | 0.1 % | 92.5 (91.0-93.8) | 0 | 76.0 (71.3-80.5) | 1 (0-2) | 79.4 (79.0-80.8) | 2 |
| BBR | 36 ms | 1 % | 86.0 (85.7-86.9) | 0 | 3.35 (3.04-3.71) | 4 | 5.37 (4.58-6.47) | 6 |
| BBR | 90 ms | 0.01 % | 72.9 (72.1-74.4) | 0 | 48.1 (43.0-62.5) | 2 (2-3) | 59.1 (26.4-62.7) | 4 (2-6) |
| BBR | 90 ms | 0.1 % | 70.0 (69.5-72.5) | 0 | 52.8 (43.5-55.8) | 2 (1-2) | 62.1 (58.8-62.7) | 2 (2-3) |
| BBR | 90 ms | 1 % | 60.9 (58.4-63.4) | 0 | 2.20 (2.00-2.55) | 4 | 2.47 (2.18-2.86) | 6 |

Average MiB/s over 12 s. The stream carrier resends nothing at TCP's
level in any cell (QUIC repairs its losses). The Cubic cells at 0.01 %
of the two datagram configurations were measured again after the carrier
fix of section 8 (their first runs had ACKs dropped in QUIC).

* **With QUIC's Cubic both carriers carry what Cubic allows** (measured):
  1.95 and 1.62 MiB/s (stream, chosen) at 0.1 % and 36 ms, 1.07 and 0.82 at
  90 ms; the stream slightly ahead. As in `tcp-over-quic-results.md`, QUIC's
  controller is the decision. On the datagram carrier TCP's window waits in
  QUIC's datagram send buffer meanwhile (1.3 s at 36 ms, 3.0 s at 90 ms,
  99th percentile, at 0.1 %; 7 s at 1 %), so smoltcp's timeouts fire for
  data still waiting and the receiver gets it twice (800 to 2 300
  duplicate segments per run).
* **With BBR the stream stays ahead** (measured): 92.5 against 76.0 MiB/s
  at 0.1 % and 36 ms, 70.0 against 52.8 at 90 ms. The datagram carrier
  pays for every loss twice: TCP must resend it (QUIC does not) and BBR's
  start-up overfills the link's queue (20 000 datagrams lost in the queue
  at 90 ms, 0.01 %), which with the receiver's 32 out-of-order ranges
  costs 1 to 3 timeouts per run, partly spurious: 2 500 to 18 500
  segments arrive twice at 90 ms (measured).
* **At 1 % with BBR the datagram carrier collapses** (measured: 3.35 and
  2.20 MiB/s against 86.0 and 60.9 for the stream; 4 timeouts and gaps of
  8 s per run): at 1 % of a fast BBR flow the receiver's 32 out-of-order
  ranges are used up all the time (110 000 segments dropped by the
  receiving TCP, inferred, against 1 700 to 1 900 lost on the link), and
  every timeout resends the window.
* **A 200 ms minimum RTO helps a little with BBR** (measured: 80.2 against
  77.4 at 0.01 %, 36 ms; 62.1 against 52.8 at 0.1 %, 90 ms; shorter gaps:
  0.4 against 1.1 s) and hurts with Cubic (more spurious timeouts and
  duplicates: 2 200 against 900 at 0.1 %, 90 ms).

**The ACK direction** (the coordinator's question; ACK datagrams' wait in
QUIC's send buffer, 99th percentile and largest, ms, and the ACK
direction's QUIC congestion window at the end, KiB):

| QUIC | RTT | loss | chosen: ACK wait p99 | max | ACK cwnd KiB | chosen 200: ACK wait p99 | max | ACK cwnd KiB |
|---|---|---|---|---|---|---|---|---|
| Cubic | 36 ms | 0.01 % | 57.0 (56.0-74.0) | 57.7 (56.0-75.2) | 125 (49.0-152) | 63.0 (62.0-557) | 65.0 (63.7-577) | 94.2 (60.7-188) |
| Cubic | 36 ms | 0.1 % | 25.1 (24.8-175) | 26.7 (26.7-181) | 8.12 (7.30-24.6) | 178 (172-190) | 182 (177-200) | 7.70 (6.41-7.81) |
| Cubic | 36 ms | 1 % | 2.15 (2.15-2.21) | 8.87 (5.63-15.4) | 5.81 (2.92-5.96) | 2.17 (2.15-2.37) | 8.45 (3.76-15.1) | 6.81 (5.32-7.80) |
| Cubic | 90 ms | 0.01 % | 148 (144-2104) | 151 (149-2130) | 89.0 (77.2-179) | 160 (144-1811) | 164 (148-1832) | 175 (82.1-183) |
| Cubic | 90 ms | 0.1 % | 53.5 (46.2-463) | 55.6 (48.4-471) | 14.5 (14.4-14.7) | 394 (45.1-425) | 409 (47.5-439) | 11.0 (10.9-14.6) |
| Cubic | 90 ms | 1 % | 5.63 (2.15-5.94) | 18.8 (15.3-19.2) | 5.67 | 2.32 (1.97-3.20) | 12.8 (10.7-16.2) | 5.67 (5.67-7.09) |
| BBR | 36 ms | 0.01 % | 139 (136-139) | 172 (168-176) | 518 (472-747) | 138 (135-142) | 171 (169-174) | 477 (471-513) |
| BBR | 36 ms | 0.1 % | 59.1 (20.0-70.1) | 93.7 (71.0-116) | 544 (380-898) | 7.51 (2.68-32.7) | 30.3 (28.4-59.2) | 598 (169-664) |
| BBR | 36 ms | 1 % | 1.13 (0.94-55.7) | 10.2 (5.78-73.7) | 366 (51.9-393) | 1.21 (1.00-105) | 20.9 (4.00-120) | 404 (50.3-456) |
| BBR | 90 ms | 0.01 % | 179 (140-189) | 192 (182-213) | 1164 (1037-1447) | 158 (149-180) | 191 (184-196) | 1189 (1176-1285) |
| BBR | 90 ms | 0.1 % | 62.2 (57.0-70.7) | 84.3 (78.7-134) | 1496 (1352-1573) | 48.9 (1.40-84.0) | 76.9 (71.1-131) | 1686 (1201-2209) |
| BBR | 90 ms | 1 % | 0.00 (0.00-78.7) | 12.1 (1.14-84.0) | 171 (63.0-654) | 69.0 (9.51-84.2) | 76.0 (60.8-124) | 599 (169-754) |

* **With BBR the ACK direction does not collapse here** (measured, 36
  runs of the two datagram configurations with loss, and DY's clean cell):
  no ACK datagram waited more than 213 ms in QUIC's send buffer, and the
  ACK direction's congestion window ended at 50 KiB to 2.2 MiB. The
  collapse seen in other measurements of this carrier (a window of 15 to
  27 KB, ACKs waiting 1 to 2 s) did not appear with smoltcp's ACKs and
  BBR in these cells.
* **With Cubic at 0.01 % loss the same thing happens in some runs**
  (measured after the carrier fix: 3 of 12 runs, one in each of chosen at
  90 ms, chosen 200 at 90 ms and chosen 200 at 36 ms). In those runs the
  ACK direction's QUIC window grew to 89 to 120 KB at most, against 300 to
  380 KB in the others (two congestion events each); the ACKs of the data
  direction's recovery filled its whole 1 MiB send buffer (13 000 to 13 900
  ACK datagrams) and waited up to 0.58, 1.8 and 2.1 s; the data direction
  stopped for up to 3 s, and those runs averaged 5.6 to 9.7 against 9.5 to
  12.2 MiB/s. Inferred: a random loss in the ACK direction's slow start
  left it with a window far smaller than the burst of ACKs that follows,
  and Cubic opens it slowly. Before the fix QUIC also dropped the oldest
  ACKs in such runs (26 000 to 29 000 per run, waits up to 12.9 s).
* **At 0.1 and 1 % with Cubic the ACK direction's window ends as small**
  (6 to 15 KiB, measured) but the data direction then carries 0.1 to 2
  MiB/s and sends few ACKs: they wait 2 to 54 ms (99th percentile, chosen;
  0.46 s in one run). With the 200 ms minimum RTO they wait 178 to 394 ms
  at 0.1 %: the spurious resends bring more ACKs.
* **So, the answer to whether the ACK direction collapses here** is no with
  BBR and yes with Cubic, rarely (3 of 12 runs at 0.01 %, none at higher
  loss, where there is too little data), and in each case after a loss
  early in the ACK direction (inferred). A larger initial QUIC window
  removes the ACK direction's slow start as a limit at 250 ms (section 13).

## 11. Link, length, size and direction

### DL: the link at 90 ms

100 Mbit/s, 10 Gbit/s and an unlimited link with the 4 MiB queue, and 1
Gbit/s with queues of 1 and 16 MiB (1 Gbit/s with 4 MiB: table DR); TCP
buffer 32 MiB:

    ... --set network.delay=45ms --set network.rate=10gbit --set network.queue=4MiB ... --set carrier.kind=datagram --set tcp.sack-recovery=true --set tcp.buffer=32MiB --repeat 3 --label DL-chosen-10g

| link | stream: MiB/s avg | timeouts | as is: MiB/s avg | timeouts | chosen: MiB/s avg | timeouts | resent MiB | TCP RTT p50 / p99 ms | CPU s/GiB |
|---|---|---|---|---|---|---|---|---|---|
| 100 Mbit/s, 4 MiB | 10.5 (10.5-10.5) | 0 | 8.91 (8.88-9.20) | 2 (1-2) | 8.09 (8.08-9.11) | 1 | 41.1 (26.0-41.3) | 458 / 4047 | 176 |
| 1 Gbit/s, 1 MiB | 79.8 (79.8-81.4) | 0 | 71.0 (55.6-71.4) | 1 (1-2) | 71.8 (71.3-73.1) | 1 | 30.5 (30.3-47.8) | 106 / 143 | 24.7 |
| 1 Gbit/s, 4 MiB (DR) | 98.8 (98.4-99.1) | 0 | 66.0 (65.1-66.0) | 3 | 90.5 (90.2-90.9) | 0 | 63.4 (49.7-65.1) | 108 / 441 | 21.2 |
| 1 Gbit/s, 16 MiB | 99.9 (99.9-100.0) | 0 | 77.1 (76.1-77.5) | 2 | 94.9 (87.0-95.2) | 0 (0-1) | 31.2 (30.1-31.5) | 212 / 449 | 20.4 |
| 10 Gbit/s, 4 MiB | 272 (272-272) | 0 | 115 (106-134) | 5 (4-5) | 192 (168-196) | 0 (0-1) | 27.3 (20.0-41.8) | 97.8 / 468 | 9.60 |
| unlimited | 271 (271-271) | 0 | 121 (115-147) | 4 (3-4) | 182 (172-194) | 1 (0-1) | 54.6 (2.55-61.1) | 95.9 / 506 | 9.29 |

TCP RTT and CPU are the chosen configuration's. The stream carrier's TCP
RTT p50 / p99: 2619 / 3468 ms at 100 Mbit/s, 334 / 1186 with the 1 MiB
queue, 269 / 1053 with 16 MiB, 92 / 327 at 10 Gbit/s; its CPU 62.4, 17.2,
16.5 and 4.9 s/GiB. The CPU per GiB at 100 Mbit/s is high on every carrier
because the process's fixed cost per second is spread over few bytes.

* **At 100 Mbit/s the steady rate is the link's on every carrier**
  (measured: 10.5 to 11.1 MiB/s of payload in the second half), but the
  datagram carriers lose 2 to 4 s to the starting burst: 32 MiB offered
  at once to a 4 MiB queue at 100 Mbit/s. Chosen: 8.09 MiB/s on average
  against 10.5 for the stream, one timeout per run, and in two of three
  runs it was spurious (14 000 duplicate segments): TCP's RTT samples
  reach 4 s in the recovery (99th percentile), segments above a hole are
  acknowledged only when it is filled. The stream carrier's TCP sees 2.6 s
  in the median instead: its whole window waits in QUIC's stream.
* **At 10 Gbit/s and without a rate limit the receiving node's CPU is
  the bottleneck, and the datagram carriers overrun it** (measured): the
  simulated host's receive buffer overflowed (`rx_buffer_full`, 4 700 to
  55 000 packets per run) in every datagram run and in no stream run. The
  datagram carriers start faster than the stream (350 against 303 MiB/s in
  the first seconds), QUIC then sees the host's drops as loss and its
  Cubic backs off: chosen 192 MiB/s on average and falling (169 in the
  second half), as is 115 with 4 to 5 timeouts; the stream 272, steady at
  302. The ACK direction is full as well: 12 483 ACK datagrams queued (the
  whole 1 MiB buffer) and ACKs waiting 250 to 290 ms. The stream carrier
  needs half the CPU per GiB here (4.9 against 9.6 s/GiB). These cells
  measure the process, two worker threads for both nodes, more than the
  carrier (inferred); they show that a datagram carrier needs a receiver
  that keeps up (section 8) at any rate.
* **A small queue at the bottleneck** (1 MiB, 1 Gbit/s): every
  configuration is slower than with 4 MiB (stream 79.8, chosen 71.8, as is
  71.0 MiB/s); chosen has one timeout in every run (a gap of 1.1 s; a lost
  retransmission, inferred), and the 1 MiB queue makes TCP's RTT short
  (106 ms median, 143 at the 99th percentile, against the stream's 334 and
  1 186).
* **A large queue** (16 MiB, 134 ms at 1 Gbit/s) holds most of the
  burst: 1 678 datagrams lost in it against 18 065 with 4 MiB (measured),
  chosen 94.9 MiB/s against 99.9 for the stream and 77.1 as is; TCP's RTT
  is then the queue's (212 ms median for the datagram carriers, 269 for
  the stream).

### DX: 60 s transfers

    ... --set network.delay=18ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --set transfer.0.duration=60s --repeat 3 --label DX-chosen-r36

| cell | MiB/s avg | steady (last 30 s) | MiB/s per 10 s (first run) | timeouts | resent MiB | CPU s/GiB |
|---|---|---|---|---|---|---|
| stream, 36 ms | 110 (110-110) | 110 | 107, 111, 111, 111, 111, 111 | 0 | 0 | 16.4 |
| as is, 36 ms | 74.4 (71.7-75.4) | 61.3 (57.5-62.7) | 80, 108, 86, 67, 47, 58 | 5 (5-6) | 102 (101-103) | 25.5 |
| chosen, 36 ms | 80.2 (79.6-82.2) | 63.4 (61.0-66.8) | 103, 103, 89, 71, 59, 53 | 0 | 32.7 (28.4-33.5) | 25.4 |
| stream, 90 ms | 108 (108-108) | 110 | 97, 111, 111, 110, 111, 109 | 0 | 0 | 16.5 |
| as is, 90 ms | 68.9 (65.5-70.3) | 58.7 (57.6-58.8) | 56, 98, 95, 60, 58, 55 | 7 | 145 (144-171) | 26.1 |
| chosen, 90 ms | 73.9 (72.5-76.6) | 58.1 (55.6-62.0) | 87, 105, 77, 65, 53, 48 | 0 (0-1) | 64.9 (64.5-65.9) | 26.4 |

Cell `DX-chosen-r36-t4`: chosen at 36 ms with 4 tokio worker threads
instead of 2, run twice (not three times): 80.5 and 77.8 MiB/s on average;
MiB/s per 5 s in the second run 96, 110, 110, 110, 110, 96, 58, 57, 54, 54,
43, 44, with the process's CPU read every 5 s from outside (`/proc`): 2.3
to 2.4 cores while it carried 110 MiB/s, 1.7 to 1.8 cores at 44 to 58.

* **The datagram carriers lose about half their rate within 60 s; the
  stream carrier does not** (measured, all 12 datagram runs, both
  configurations, both round trips). Chosen carries 103 to 110 MiB/s in
  its first 10 to 30 s, as in the 12 s tables, then falls in steps to 45
  to 60 MiB/s. Its resent bytes are those of the starting burst (the same
  as in 12 s), and it has no timeout; as is adds its timeouts.
* **What it is not** (measured, from the two extra runs and the records):
  not the CPU of the two worker threads (with 4 threads the receiving host
  dropped nothing and the decline came at 27 s just the same, with the
  process using 1.8 of 4 cores), not loss (QUIC lost no more packets in
  that 60 s run than in a 12 s one: 11 416 against 11 914, all in the
  link's queue; the starting burst alone loses that many), not
  QUIC's congestion window (9.2 MB at the end, more than the path's 8.7
  MB, while it carried 44 MiB/s), not TCP's window (32 MiB; 5 to 10 MB in
  flight at the end). With 2 threads the receiving host also dropped 360 to
  5 800 packets per run, which QUIC then saw as loss.
* **What it may be** (inferred, not established): datagrams waited longer
  in QUIC's send buffer at 60 s than at 12 s (47 against 20 ms, 99th
  percentile, at 36 ms) and the device kept being refused tokens, so the
  sending QUIC connection drained its datagram queue more slowly over time
  without being limited by its window: a serial part of the sending path
  (smoltcp's poll loop, the carrier's writer or the QUIC connection's
  driver, in the tool or in the libraries) whose cost per packet grows.
  The CPU per GiB grows with it (25 against 20 s/GiB). This is the most
  important open question of this document for the clean path: it has to
  be found before the datagram carrier is used for long transfers.

### DS: the time to deliver a size

One transfer of 1 MiB to 1 GiB (`transfer.0.amount`), seconds from the
connect until the last byte arrived (`deliver_s`), and the average over
that time:

    ... --set network.delay=45ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --set transfer.0.amount=100MiB --set transfer.0.duration=60s --repeat 3 --label DS-chosen-100MiB-r90

| size | RTT | stream: s | MiB/s | chosen: s | MiB/s | resent MiB | CPU s/GiB, stream / chosen |
|---|---|---|---|---|---|---|---|
| 1 MiB | 36 ms | 0.32 (0.32-0.32) | 2.94 | 0.32 (0.31-0.32) | 2.96 | 0 | |
| 10 MiB | 36 ms | 0.46 (0.46-0.46) | 20.7 | 0.46 (0.46-0.46) | 20.5 | 0 | |
| 100 MiB | 36 ms | 1.28 (1.27-1.28) | 77.1 | 1.50 (1.42-1.55) | 65.9 | 31.6 (21.7-36.4) | 16.2 / 25.4 |
| 1 GiB | 36 ms | 9.61 (9.61-9.62) | 106 | 9.92 (9.88-9.94) | 103 | 31.3 (23.3-32.0) | 16.4 / 20.1 |
| 1 MiB | 90 ms | 0.77 (0.77-0.77) | 1.22 | 0.77 (0.77-0.78) | 1.22 | 0 | |
| 10 MiB | 90 ms | 1.12 (1.11-1.12) | 8.58 | 1.11 (1.10-1.11) | 8.43 | 0 | |
| 100 MiB | 90 ms | 2.09 (2.08-2.12) | 46.7 | 2.55 (2.51-2.58) | 38.5 | 49.1 (48.9-51.8) | 17.7 / 31.0 |
| 1 GiB | 90 ms | 10.5 (10.5-10.5) | 97.3 | 11.6 (11.5-11.6) | 88.1 | 64.9 (64.7-65.2) | 16.6 / 21.6 |

No timeout in any run; all complete.

* **Up to 10 MiB the carriers are the same** (measured: 0.32 and 0.46 s at
  36 ms, 0.77 and 1.11 s at 90 ms): QUIC's slow start from its initial
  window decides, and a 32 MiB window never fills; nothing is lost.
* **From 100 MiB the starting burst costs time** (measured): 0.22 s more
  at 36 ms and 0.46 s at 90 ms for 100 MiB, 0.3 and 1.1 s for 1 GiB. At
  90 ms half of a 100 MiB transfer is sent twice (49 MiB resent), which is
  also why its CPU per GiB is 31 against 18 s/GiB. A path-sized buffer
  would cut it (sections 4 and 5; not measured for sizes).

### DA: download, upload and the delayed ACK

90 ms, 32 MiB. *Download*: the connecting node receives (the provider
sends); *upload* is every other table. The delayed ACK is 10 ms in every
other table (smoltcp's default); here also off and 40 ms:

    ... --set network.delay=45ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --set tcp.ack-delay=40ms --repeat 3 --label DA-chosen-ack40ms

| cell | MiB/s avg | steady | timeouts | resent MiB | link drops | ACKs sent | TCP RTT p50 / p99 ms | ACK wait in QUIC p99 ms |
|---|---|---|---|---|---|---|---|---|
| stream, upload | 99.2 (99.0-99.2) | 111 | 0 | 0 | 16 753 (QUIC's) | 421 068 | 269 / 1053 | n/a |
| stream, download | 98.3 (98.2-98.4) | 111 | 0 | 0 | 16 511 (QUIC's) | 417 766 | 269 / 1163 | n/a |
| chosen, upload | 90.8 (90.7-91.8) | 107 (102-107) | 0 | 49.9 (49.5-64.0) | 17 799 | 121 316 | 106 / 441 | 49.1 (43.9-59.6) |
| chosen, download | 90.1 (90.1-91.0) | 107 (102-109) | 0 | 63.0 (50.1-63.9) | 18 843 | 124 103 | 108 / 441 | 43.1 (43.0-62.7) |
| chosen, delayed ACK off | 92.3 (85.4-92.9) | 106 (103-108) | 0 (0-1) | 48.8 (31.7-49.3) | 11 676 | 120 845 | 122 / 407 | 107 (84.0-117) |
| chosen, delayed ACK 40 ms | 90.1 (88.7-90.6) | 106 (102-107) | 0 | 64.3 (49.4-65.2) | 17 162 | 124 622 | 106 / 441 | 52.6 (48.7-59.8) |

*ACKs sent*: segments without data from the receiver (median run).

* **Download and upload are the same** on both carriers (measured: 98.3
  against 99.2 MiB/s for the stream, 90.1 against 90.8 for chosen): the
  carrier and the simulated pair are symmetric, and which end connected
  does not matter to TCP.
* **The delayed ACK changes little** (measured: 90.1 to 92.3 MiB/s, the
  same within the spread). The receiver sends about the same number of
  ACKs with it off, at 10 ms and at 40 ms: 121 000 to 125 000 per run, one
  per nine data segments, because smoltcp answers once per batch of
  packets the carrier hands it, before any delayed-ACK timer runs out
  (inferred from the counts). With the delayed ACK off one run of three
  had a timeout; ACKs waited longer in QUIC (107 against 49 ms, 99th
  percentile). The stream carrier's receiver sends one ACK per two
  segments (measured; its packets arrive one at a time from the stream,
  inferred).

## 12. Settings added to golem-p2p

`TransportTuning` (`crates/golem-p2p/src/tuning.rs`) has five new optional
fields; `None`, the default, leaves noq's value, so nothing changes unless
they are set (a unit test checks both):

| field | noq setting | noq's default |
|---|---|---|
| `datagram_send_buffer` | `TransportConfig::datagram_send_buffer_size` | 1 MiB |
| `datagram_receive_buffer` | `datagram_receive_buffer_size` | 1 250 000 bytes |
| `initial_mtu` | `initial_mtu` | 1200 |
| `min_mtu` | `min_mtu` (also the size up to which a loss burst never counts as a black hole) | 1200 |
| `mtu_upper_bound` | `MtuDiscoveryConfig::upper_bound` | 1452 |

`smoltcp-experiments` sets them as `quic.datagram-send-buffer`,
`quic.datagram-receive-buffer`, `quic.initial-mtu`, `quic.min-mtu` and
`quic.mtu-upper-bound`. Nothing else in `crates/` changed.

## 13. DY: against the starting burst, and the ACK direction

Without a controller smoltcp sends its whole window at once; the
bottleneck's queue drops what does not fit, the receiver's 32
out-of-order ranges drop more, and the patch resends both (sections 2 and
4). Experiments against it, the chosen configuration at 90 ms with 32 MiB
unless stated:

* *QUIC's BBR* instead of Cubic (`quic.cc=bbr`), clean link;
* *smoltcp's own Reno or Cubic* on top of the carrier's back-pressure
  (`tcp.cc=reno`, `tcp.cc=cubic`): TCP's slow start instead of its window;
* at 250 ms, where the ACK direction falls behind (section 4): a delayed
  ACK of 40 ms (fewer ACKs), QUIC's initial window at 1 MB instead of 12 kB
  (`quic.initial-window=1000000`, both directions start faster), BBR;
* at 5 ms, where the 32 MiB buffer times out (section 4): a minimum RTO
  of 200 ms.

    ... --set network.delay=45ms ... --set tcp.cc=cubic --repeat 3 --label DY-chosen-tcubic

| cell | MiB/s avg | steady | ramp-up s | timeouts | resent MiB | link drops | dropped by TCP, at most | TCP RTT p50 / p99 ms | CPU s/GiB |
|---|---|---|---|---|---|---|---|---|---|
| chosen, 90 ms (DR) | 90.5 (90.2-90.9) | 107 (101-108) | 3.3 | 0 | 63.4 (49.7-65.1) | 18 065 | 40 916 | 108 / 441 | 21.2 |
| QUIC's BBR | 72.8 (70.3-73.7) | 72.9 (68.2-74.5) | 2.1 | 0 | 31.1 (29.7-31.6) | 11 482 | 17 070 | 106 / 154 | 25.7 |
| smoltcp's Reno | 30.9 (30.7-31.6) | 42.4 (42.2-44.0) | 2.6 | 1 | 12.9 (12.5-13.0) | 1 220 | 10 898 | 92 / 124 | 32.7 |
| smoltcp's Cubic | 38.1 (34.7-40.7) | 58.0 (51.9-63.3) | 2.7 | 1 | 13.5 (13.1-13.7) | 1 288 | 11 409 | 94 / 124 | 28.1 |
| chosen, 250 ms (DR) | 50.7 (50.4-51.1) | 77.4 (76.8-78.2) | 3.8 | 0 | 61.4 (60.8-61.9) | 3 242 | 54 221 | 269 / 629 | 27.7 |
| 250 ms, delayed ACK 40 ms | 53.7 (51.0-60.3) | 83.4 (77.9-89.5) | 3.8 | 0 | 61.5 (56.2-63.1) | 3 153 | 54 398 | 269 / 617 | 26.8 |
| 250 ms, QUIC initial window 1 MB | 63.7 (63.4-72.4) | 83.6 (82.3-84.6) | 2.4 | 0 | 60.6 (56.8-61.9) | 2 150 | 54 579 | 269 / 384 | 27.2 |
| 250 ms, QUIC's BBR | 22.3 (21.1-26.8) | 28.3 (25.3-31.3) | 3.1 | 1 (1-2) | 152 (108-157) | 47 429 | 89 684 | 376 / 1033 | 45.5 |
| chosen, 5 ms (DR) | 101 (101-101) | 110 | 1.6 | 1 | 25.3 (20.6-26.3) | 5 967 | 17 722 | 43 / 917 | 20.0 |
| 5 ms, minimum RTO 200 ms | 108 (108-108) | 110 | 0.8 | 1 (0-1) | 20.9 (17.9-22.5) | 6 055 | 10 643 | 44 / 80 | 19.8 |

The ACK direction in the same cells (ACK datagrams' wait in QUIC's send
buffer, 99th percentile and largest, ms; the ACK direction's QUIC
congestion window at the end, KiB):

| cell | ACK wait p99 | max | ACK cwnd KiB |
|---|---|---|---|
| chosen, 90 ms (DR) | 48.0 (45.2-60.2) | 54.0 (52.0-66.2) | 686 (632-754) |
| QUIC's BBR, 90 ms | 51.4 (38.0-74.7) | 59.0 (41.9-81.0) | 892 (892-914) |
| chosen, 250 ms (DR) | 371 (299-373) | 375 (300-376) | 985 (947-997) |
| 250 ms, delayed ACK 40 ms | 364 (321-371) | 368 (324-373) | 965 (955-997) |
| 250 ms, QUIC initial window 1 MB | 2.98 (2.01-14.0) | 11.6 (8.71-15.6) | 1054 (1026-1071) |
| 250 ms, QUIC's BBR | 147 (65.1-169) | 163 (67.2-331) | 2200 (2073-2226) |

* **Nothing here removes the burst without a cost elsewhere** (measured).
  smoltcp's own Reno or Cubic on top of the carrier's back-pressure cuts
  the link's drops by fifteen (1 220 against 18 065) but halves the rate
  or worse (30.9 and 38.1 against 90.5 MiB/s): each still has one timeout
  per run in the starting burst (the receiving TCP still drops up to
  11 000 segments it cannot hold), after which slow start begins again
  and grows by round trips that include QUIC's queue (inferred). QUIC's BBR on the clean
  path is slower than Cubic (72.8 against 90.5): its start-up overfills
  the queue as well (11 482 drops) and its steady rate stays at 73.
* **A path-sized TCP buffer remains the remedy** (sections 4 and 5): 1 453
  link drops at 90 ms, 92.3 MiB/s, and no extra machinery.
* **At 250 ms the ACK direction is the limit, and QUIC's initial window
  is its cause** (measured): with QUIC's initial window at 1 MB instead of
  12 kB the ACKs wait 3 ms (99th percentile) instead of 371, and the
  average rises from 50.7 to 63.7 MiB/s. The ACK direction's QUIC, idle
  until the data arrives, starts its own slow start from 12 kB when the
  receiver suddenly sends thousands of ACKs per round trip; at 250 ms it
  takes seconds to open. A delayed ACK of 40 ms does not help (364 ms):
  smoltcp sends as many ACKs with it (section 11). QUIC's BBR at 250 ms is
  the worst cell of the table (22.3 MiB/s, 47 000 link drops).
* **At 5 ms a minimum RTO of 200 ms turns the 1 s gap into 0.2 s**
  (measured: 108 against 101 MiB/s, longest gap 220 against 1 024 ms),
  where the 32 MiB buffer is 20 times the path. With a path-sized buffer
  there is no timeout to shorten (section 4). Under loss with Cubic the
  same bound makes spurious timeouts (section 7).

**The ACK direction under loss and with BBR** is in section 10: no
collapse with BBR; with Cubic and 0.01 % loss ACKs waited up to 2.1 s in
3 of 12 runs.

## 14. What is needed

**From smoltcp** (the stack that would run TCP on golem-p2p's side of a
datagram carrier; upstream):

* SACK-based loss recovery: the corrected patch for the measurements, a
  proper RFC 6675 version for production (section 9), upstream;
* a settable minimum RTO (in the patch);
* more out-of-order ranges (the feature `assembler-max-segment-count-32`
  exists) and an ACK for an out-of-order segment it cannot hold;
* up to three SACK blocks per ACK.

**From the QUIC library** (noq, through iroh):

* nothing is required for the clean path; the datagram send buffer's
  back-pressure (`datagram_send_buffer_space`, `send_datagram_wait`) is
  what the carrier needs and exists;
* `datagram_send_buffer_space` that counts the 32 bytes of bookkeeping
  per queued datagram it charges (section 8): today the room it reports is
  too large by 32 bytes per datagram, and a carrier that trusts it makes
  QUIC drop the oldest datagrams (the carrier now corrects for it);
* a limit on how long a datagram may wait in the send buffer (a time, not
  a size; section 8): no fixed size suits both a 1 Gbit/s and a 20 Mbit/s
  path, and TCP without a controller keeps any buffer full;
* a count of the datagrams dropped when the MTU falls (section 2): noq
  drops every queued datagram that no longer fits without telling the
  application;
* black-hole detection that does not read congestion loss of full-size
  packets as a black hole (section 6), or a switch to turn it off while
  keeping MTU discovery (today only `min_mtu` does, and it also sets the
  first packets' size);
* `max_udp_payload_size` of the endpoint settable through iroh, for paths
  above 1500 bytes (section 6);
* visibility: the congestion window, pacing and app-limited state over
  time, to find why the datagram carriers slow down over 60 s (section
  11).

**From golem-p2p** (the integration):

* the datagram carrier with back-pressure: wait for room in QUIC's
  datagram send buffer, a small queue in front, refuse the stack's
  transmit tokens while it is full;
* the MTU policy: the initial policy (1161) by default; the path policy
  only with black-hole detection made harmless (section 6);
* handle a `TooLarge` from QUIC when the MTU falls while a datagram
  waits (the tool's carrier stopped the link before this work; it now
  measures the datagram again against the new limit);
* subtract noq's per-datagram bookkeeping from the room it reports
  before handing it a datagram (`send_room` in the tool's `carrier.rs`);
* QUIC's datagram send buffer and the carrier queue at 256 KiB each
  (section 8), not 16 KiB for the queue;
* read datagrams as fast as they come, or give the reader's back-pressure
  a way back to the sender (section 8): QUIC drops what the reader does not
  take, and TCP without congestion control does not slow down;
* the settings of section 12, set on the endpoint (no peer needs to
  agree).
* a larger QUIC initial window where round trips are long (section 13:
  at 250 ms the ACK direction's slow start holds TCP's ACKs; 1 MB instead
  of 12 kB removed that; `TransportTuning` has the setting);
* the cause of the 60 s decline (section 11) found and fixed before the
  datagram carrier carries long transfers.

## 15. Remaining weaknesses

* **Long transfers lose half their rate** (measured, section 11, DX):
  after 10 to 30 s both datagram configurations fall to 45 to 60 MiB/s at
  1 Gbit/s while the stream carrier stays at 110. The cause is not
  established; CPU saturation, loss, QUIC's window and TCP's window are
  ruled out by measurement.
* **A receiver that falls behind** (measured at 10 Gbit/s, unlimited, and
  in 60 s runs with two worker threads): the receiving host's socket
  buffer overflows, QUIC sees loss and its controller backs off. The
  datagram carrier needs more CPU per GiB than the stream carrier (20 to
  26 against 16.5 s/GiB) and its sender can outrun its receiver.
* **QUIC's controller decides the rate under random loss** (measured, as
  for the stream carrier in `tcp-over-quic-results.md`): with Cubic, 0.1 %
  loss gives 0.8 to 1.1 MiB/s at 90 ms on either carrier. On the datagram carrier
  TCP's window then waits seconds in QUIC's datagram send buffer and
  smoltcp's timeouts fire for data that is not lost.
* **The starting burst**: without a controller, smoltcp sends its whole
  window at once; the path's queue drops what does not fit, the receiver's
  out-of-order ranges drop more, and the patch resends both. It costs
  resent bytes and a slower ramp-up, not timeouts (at 36 ms and above). A
  path-sized buffer is the only cheap remedy; golem-p2p does not know the
  path's queue.
* **A slow receiver** makes QUIC drop datagrams that TCP without a
  controller then resends at full speed (section 8).
* **The ACK direction** (sections 10 and 13): at 250 ms its QUIC slow
  start holds TCP's ACKs for up to 0.37 s; with Cubic and 0.01 % loss, 3
  of 12 runs had ACKs waiting up to 2.1 s after a loss early in the ACK
  direction. A larger initial window helps the first; nothing here was
  tried against the second.
* **The patch is an experiment** (section 9): no IsLost, no pipe, one SACK
  block from smoltcp's receiver, no D-SACK, no tail-loss probe; a
  retransmission lost beyond the 32 it tracks waits for the timeout.
* **MTU**: only the initial policy is safe as it is; anything larger needs
  black-hole detection that does not fire on congestion (section 6).
* **Measurement**: the TCP drops at the receiver are inferred from packet
  order (an upper bound); QUIC's figures are sampled every 100 ms (RTT,
  congestion window, MTU), the datagram waits every millisecond.

## 16. Not measured

* Real networks: everything here is the simulator, one link, one
  connection, no reordering, no jitter, no relay.
* More than one TCP connection on a datagram carrier, and fairness
  between them or against other traffic on the same QUIC connection.
* The kernel's TCP in this configuration (it has its own SACK and
  controller; `kernel-tcp-over-quic.md` measures it on the datagram
  carrier).
* Path changes (relay to direct, multipath), which could reorder
  datagrams; the patch has no reordering tolerance.
* Long-lived connections beyond 60 s, idle periods, the RTO after idle.
* A proper SACK implementation (the patch is an experiment), smoltcp's
  receiver sending three SACK blocks, an ACK for every out-of-order
  segment.
* Path-sized buffers with sizes, loss or other rates than in sections 4
  and 5; the DS, DX and DZ cells use 32 MiB.
* Why the datagram carriers slow down over 60 s (section 11): a time
  series of QUIC's window, its pacing and the per-task CPU would be the
  next step.
* QUIC's `max_udp_payload_size` above 1472 bytes, and datagram send
  buffers limited by time (neither exists in the libraries).
