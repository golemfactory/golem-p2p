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

**Correction.** The first version of this document measured the
datagram cells with a defect of the tool whose cost grew with each run's
length (section 3). It caused the decline over 60 s that the first
version reported, and it changed other results: at 10 Gbit/s, at 250 ms,
the CPU per GiB and the ACK counts. Every datagram cell was measured
again with the fix; the tables give the new runs, and section 3 lists
what changed.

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
| MiB/s, 36 ms | 107 | 76.7 | 103 |
| MiB/s, 90 ms | 98.8 | 66.5 | 91.7 |
| MiB/s, 90 ms, TCP buffer 16 MiB (≈ the path) | 98.3 | 77.2 | 95.0 |
| MiB/s, 250 ms | 77.6 | 57.9 | 70.8 |
| steady MiB/s (second half), 90 ms | 111 | 108 | 108 |
| timeouts per run, 36 to 250 ms | 0 | 1 to 3 | 0 |
| MiB resent, 90 ms (32 / 15 MiB buffer) | 0 / 0 | 96 / 30 | 65 / 18 |
| TCP RTT p50 / p99, 90 ms, ms | 269 / 1074 | 110 / 127 | 108 / 424 |
| TCP RTT p50, 100 Mbit/s, 90 ms, ms | 2619 | 449 | 458 |
| MiB/s over 60 s, 90 ms (steady) | 108 (110) | 95.4 (99.6) | 105 (108) |
| link MTU 1500 → 1400 during the run, 90 ms: MiB/s after it | 28 | | 108 (unaffected) |
| 0.1 % loss, 90 ms, QUIC's Cubic / BBR | 1.07 / 70.0 | | 0.82 / 15.9 |
| CPU s/GiB, 90 ms | 16.6 | 21.4 | 20.4 |
| peak memory of the process, MiB, 90 ms | 141 | 87.1 | 84.2 |

**What the measurements say:**

* **On a clean path chosen nearly matches the stream carrier** (measured):
  the link's rate when steady at every round trip from 5 to 250 ms (108 to
  109 MiB/s; the stream 87.5 to 111), 4 to 7 % less on average at 36 and
  90 ms, at most one timeout per run (none from 36 ms up in table DR, one
  in some 36 ms runs of sections 5 and 7). The difference is the starting
  burst: smoltcp without a controller sends its whole window,
  the path drops what does not fit, the receiver drops what its 32
  out-of-order ranges cannot hold, and the patch resends exactly the
  missing segments (section 2). A path-sized TCP buffer cuts the resent
  bytes by three or more up to 90 ms (sections 4, 5).
* **As is, the datagram carrier times out in every run** (1 to 3
  timeouts from 5 to 250 ms, each a second of silence and a go-back-N
  resend of the window). The patch and the 32 ranges remove that; the patch is an
  experiment, not production code (section 9).
* **TCP's round trip stays close to QUIC's** on the datagram carrier,
  where the stream carrier's TCP sees its whole window queued in QUIC's
  stream (269 ms median at every round trip, 2.6 s at 100 Mbit/s).
* **QUIC's datagram send buffer is a queue TCP keeps full**: on a 20
  Mbit/s path 1 MiB adds 430 ms to every round trip; 256 KiB costs no rate
  on the fast path and adds 107 ms on the slow one (section 8).
* **MTU**: the default (1161, fits QUIC's minimum) is the only safe
  policy and survives an MTU fall unharmed; the path policy (1413) dies
  of QUIC's black-hole detection in the starting burst (5 of 6 runs,
  section 6).
* **Over 60 s chosen holds the link's rate** (105 to 107 MiB/s on
  average, 108 steady, at 36 and 90 ms; section 11, DX). The decline to
  half the rate that the first version of this document reported was a
  cost of the measuring tool that grew with the run's length, now fixed
  (sections 3 and 11).
* **Weak spots**: a slow receiver makes QUIC drop datagrams that TCP
  without a controller resends at full speed (section 8); under random
  loss QUIC's controller decides, and with BBR the stream carrier stays
  well ahead (section 10).

**Recommended settings** for this configuration (each from the section
named; *inferred* where it goes beyond what was measured):

* *TCP (smoltcp)*: `cc = none`, `assembler-max-segment-count-32`, SACK
  recovery (the corrected patch for experiments; a proper RFC 6675
  version for production, section 9), minimum RTO 1 s (the default;
  lower bounds shorten the starting burst's occasional timeouts on a
  clean path but add spurious ones under loss with Cubic, sections 7, 10
  and 13), delayed ACK as it is (it halves the ACKs and does not change
  the rate, section 11).
* *TCP buffer*: the path's size, bandwidth × round trip plus the
  bottleneck's queue: 9 MiB at 36 ms, 16 MiB at 90 ms on 1 Gbit/s with a
  4 MiB queue. Never below bandwidth × round trip (TCP is then
  window-limited exactly as on the stream carrier). Larger costs resent
  bytes with the patch, and where it is several times the path an
  occasional timeout; without the patch it costs timeouts (sections 4,
  5). Where the path is unknown, about twice the largest
  expected bandwidth × round trip (inferred).
* *Carrier*: back-pressure (refuse the stack's transmit tokens while the
  carrier queue is full, wait for room in QUIC's datagram send buffer
  and correct for noq's bookkeeping), a small carrier queue (16 to 256
  KiB made no difference, section 8).
* *QUIC's datagram send buffer*: 256 KiB instead of 1 MiB (the same rate
  on the fast path, a quarter of the queueing delay on slow paths,
  section 8); a time limit would be better (section 14, inferred).
* *MTU*: the initial policy (1161, `carrier.mtu = "initial"`); the path
  policy only once black-hole detection cannot fire on congestion
  (section 6).
* *QUIC's controller*: Cubic on the clean path (BBR is slower there,
  section 13; under loss BBR is faster on both carriers but the stream
  carrier stays ahead, section 10).
* *QUIC's initial window*: 12 kB, noq's default; 1 MB at 250 ms shortened
  the ACK direction's waits (7 against 47 ms) but did not change the rate
  (section 13).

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
runs, measured with the fix of section 3):

| | stream | as is | chosen | chosen, 15 MiB buffer | chosen, 0.1 % loss (DT, 1 s) |
|---|---|---|---|---|---|
| emitted | 875 090 | 947 040 | 1 114 989 | 1 097 509 | 15 426 |
| refused tokens | 798 195 | 789 365 | 941 305 | 1 000 946 | 5 336 |
| handed to QUIC | 875 092 | 947 042 | 1 114 991 | 1 097 511 | 15 276 |
| unsent in QUIC | n/a | 0 | 0 | 0 | 878 |
| lost on the path | n/a (QUIC: 16 642 packets) | 20 219 | 20 853 | 619 | 43 (15 random) |
| dropped at the receiver | n/a | 0 | 0 | 0 | 0 |
| dropped by the receiving TCP, at most | 0 | 39 639 | 39 316 | 14 966 | 0 |
| delivered | 875 090 | 926 822 | 1 094 137 | 1 096 891 | 14 354 |
| segments resent | 0 | 59 866 | 60 168 (60 162 holes) | 15 584 | 925 (915 holes) |
| timeouts | 0 | 2 | 0 | 0 | 0 |
| duplicates at the receiver | 0 | 9 | 0 | 0 | 910 |

*handed to QUIC* is *emitted* plus the connection's two handshake
segments in every clean run; under loss 152 segments were still in the
carrier's queue when the run stopped (inferred). On the stream carrier a
segment is a write to the QUIC stream; nothing is lost or dropped between
the two TCPs.

* **With the stream carrier nothing is lost between the two TCPs**: QUIC
  lost 16 642 of its own packets in the link's queue and repaired them.
* **On every carrier the queue in front of QUIC holds TCP back all the
  time**: the device refused 798 195 (stream), 789 365 (as is) and
  941 305 (chosen) transmit tokens, a count of the loop's attempts while
  the queue was full, not of packets. The first version of this document
  counted about 30 000 on the datagram carriers: its loop made fewer
  rounds (section 3).
* **Without random loss the datagram carrier loses only in the starting
  burst, and only in the link's queue** (measured: 20 853 datagrams; the
  link's queue dropped 20 867 packets and nothing else was dropped;
  nothing unsent in QUIC, nothing dropped by the receiving QUIC). The
  carrier's back-pressure works: it never hands QUIC more than its
  datagram send buffer has room for, so QUIC never drops a datagram to
  make room (by construction).
* **Most of what is resent was dropped by the receiving TCP, not by the
  network** (inferred from `ooo_unans`): 39 316 segments against 20 853
  lost on the link, with 32 out-of-order ranges; 39 639 with smoltcp's
  default of 4, whose timeouts cut the burst short (inferred).
  Each hole on the link splits the receiver's out-of-order data into
  another range; when the ranges are used up every further segment above
  the first hole is dropped, silently.
* **The patch resends exactly what is missing**: 60 162 hole
  retransmissions against 20 853 + 39 316 = 60 169 missing, no duplicate
  at the receiver, no timeout. Without the patch the same burst costs two
  timeouts, go-back-N resends of the whole window (59 866 segments) and
  about 1.1 s of silence each time. A path-sized buffer (15 MiB) cuts
  the link's losses by thirty (619) and the receiving TCP's by two and a
  half (14 966).
* **Under loss with QUIC's Cubic the ledger is different** (table DT, 0.1 %
  at 90 ms, last column): 15 datagrams lost at random (the other 28 of the
  43 were in flight at the end, inferred), nothing lost in a queue, but 878
  datagrams still waiting in QUIC's send buffer at the end and 910
  duplicate segments at the receiver: QUIC's Cubic holds the rate at 0.8
  MiB/s, TCP's window waits in QUIC's send buffer for seconds, and the
  patch's hole retransmissions (in this run; a timeout in others) resend
  data that was never lost (section 7).
* **An MTU fall empties QUIC's queue** (measured, path policy with
  oversized packets on a stream, section 6): 724 to 725 datagrams unsent at
  the end of every completed transfer, the whole 1 MiB send buffer of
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

**Versions.** golem-p2p at 7422d88 (the first version of this document)
plus the fix described below, iroh
1.5.0 (golemfactory fork at 4ad24ac), noq 1.6.0 with the raised gap
limit, global-net-simulator 13ffdcd, smoltcp 0.14.0 (the fork pinned in
`smoltcp-experiments/Cargo.toml`, cbfe05f) with the variants above, Rust
1.96.0, release build. (cbfe05f is the 0.14.0 release: crates.io's package
was published from it, with the same sources; the tools now take it from
crates.io.)

**Machine.** As in `tcp-over-quic-results.md`.

**Re-runs.** A bug of the tool's datagram carrier was found during the
first measurements and fixed (section 8); every run in the tables has
that fix and the one of the next paragraph. In all 645 runs of the
tables the simulator kept up (no overload drops) and no connection failed. The receiving simulated host
dropped packets only in BBR runs at 90 and 250 ms (sections 10 and 13;
74 to 25 000 per run, on both carriers) and in four other runs at 90 ms
(106 to 1 308).

**A defect of the tool, found after the first version of this document
and fixed** (section 11, DX). In every round of a node's loop the tool
checked its carriers for an error through the carrier's statistics
function, and for the datagram carriers that function also summarised
every millisecond sample of their waits taken so far (two sorts of a
list that grows by 1 000 samples a second per link). A round's cost grew
with the time since the start, from the first second on: in a 60 s run it
took 72 % of the process's CPU in the first 3 s and 92 % at the end, the
loop's rounds became fewer and longer, the receiver acknowledged one
segment in 31 instead of one in two, and the datagram carriers lost half
their rate. The stream carrier has no wait samples and was not affected.
**Every datagram cell of the tables was measured again with the fix**,
and the tables give the new runs; the stream carrier's runs are those of
the first version (its MTU-fall cell was measured again and matched).
What changed most (first version → now, medians):

* the 60 s decline is gone: chosen 73.9 → 105 MiB/s over 60 s at 90 ms,
  steady 58.1 → 108 (DX);
* at 10 Gbit/s the datagram carriers are faster than the stream carrier
  instead of overrunning their receiver: chosen 192 → 317 MiB/s, as is
  115 → 318, the stream 272; no host drops (DL);
* at 250 ms chosen reaches the link's rate: 50.7 → 70.8 MiB/s, steady
  77.4 → 108; the ACK direction, the limit there in the first version
  (ACK waits of 0.37 s), is not one (47 ms), and QUIC's larger initial
  window no longer changes the rate (DR, DY);
* the CPU of the datagram carriers fell from 20 to 29 to 17 to 22 s/GiB
  at 1 Gbit/s (DR), and below the path's size they now match the stream
  carrier's window-limited rate exactly (DW);
* where the TCP buffer is several times the path, chosen now has one
  timeout per run in some cells where it had none (DR at 20 ms, DW at
  36 ms with 16 and 64 MiB): the sharper burst of a faster loop
  (inferred);
* with the path MTU policy, oversized packets on a stream no longer cost
  anything at 36 ms (71.1 → 105 MiB/s, 250 000 → 0 duplicates; at 90 ms
  little changed), and turning black-hole detection off is now slower
  than the initial policy, not faster (DM);
* without loss at 36 ms half of the clean runs of table DT now have one
  timeout in the starting burst (one of 12 before), and with it the
  minimum RTO sets the gap (DT);
* a carrier queue of 16 KiB, too small in the first version (31.7
  MiB/s), is as good as 256 KiB (91.6 against 91.7; DB);
* under random loss with BBR at 90 ms chosen is slower than measured
  first (52.8 → 15.9 MiB/s at 0.1 %, 48.1 → 33.2 at 0.01 %; a sharper
  starting burst, inferred), and with Cubic at 0.01 % the ACK
  direction's window stayed small in 7 of 12 runs instead of 3 (DZ);
* the receiver sends one ACK per two segments, as smoltcp's delayed ACK
  intends, not one per nine (DA), and the delayed ACK now matters for
  the ACK count;
* elsewhere the rates moved by a few per cent, and the CPU per GiB, the
  queue waits and TCP's RTT of the datagram carriers fell (DS, DY and
  the rest of each table).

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

Measured with the fix of section 3 (the stream carrier's runs are those
of the first version; the defect did not touch it).

TCP buffer 32 MiB:

| RTT, ms | stream: steady | avg | as is: steady | avg | chosen: steady | avg |
|---|---|---|---|---|---|---|
| 5 | 111 | 110 | 109 | 99.2 (89.7-99.2) | 109 | 101 (100-101) |
| 20 | 111 | 109 | 109 | 87.8 (81.8-87.8) | 109 (108-109) | 96.5 (95.7-98.0) |
| 36 | 111 | 107 | 109 (108-109) | 76.7 (76.1-76.8) | 108 | 103 |
| 90 | 111 | 98.8 (98.4-99.1) | 108 | 66.5 (66.5-77.1) | 108 | 91.7 (91.6-91.7) |
| 150 | 87.5 (87.3-111) | 73.1 (72.8-91.0) | 108 (100-109) | 67.1 (57.2-68.2) | 108 (108-109) | 82.8 (82.3-84.0) |
| 250 | 109 | 77.6 (77.5-78.0) | 108 (105-109) | 57.9 (56.8-64.7) | 108 (92.2-109) | 70.8 (63.5-71.2) |

TCP buffer sized to the path:

| RTT, ms (buffer) | stream: steady | avg | as is: steady | avg | chosen: steady | avg |
|---|---|---|---|---|---|---|
| 5 (5 MiB) | 111 | 110 | 109 | 89.9 (89.7-89.9) | 109 | 108 |
| 20 (7 MiB) | 111 | 109 | 109 | 88.2 (88.0-88.3) | 109 | 107 |
| 36 (9 MiB) | 111 | 107 | 108 (108-109) | 85.9 (85.3-86.0) | 109 | 104 (104-105) |
| 90 (15 MiB) | 109 | 98.1 (98.0-98.1) | 86.8 (86.7-91.7) | 77.3 | 105 (105-107) | 95.2 (94.9-95.3) |
| 150 (22 MiB) | 88.4 (87.8-89.2) | 73.1 (72.6-73.6) | 79.4 (79.3-79.8) | 66.1 (66.0-66.3) | 93.6 (93.4-94.2) | 80.8 (80.2-80.8) |
| 250 (34 MiB) | 80.0 (79.3-81.3) | 58.4 (58.1-59.0) | 79.4 (79.1-80.3) | 50.7 (50.5-51.3) | 93.6 (92.7-94.1) | 64.4 (63.7-64.5) |

The stream carrier's 250 ms cell with 34 MiB ran with QUIC windows of 64
and 256 MiB (the table's rule for buffers above 32 MiB) and is slower than
with 32 MiB (58.4 against 77.6): a larger QUIC window lets QUIC's own
starting burst lose more (inferred, not investigated).

Bytes resent, timeouts:

| RTT, ms | as is, 32 MiB: resent MiB | timeouts | longest stall ms | chosen, 32 MiB: resent MiB | timeouts | longest stall ms | as is, path: resent | timeouts | chosen, path: resent | timeouts |
|---|---|---|---|---|---|---|---|---|---|---|
| 5 | 32.0 (32.0-63.6) | 1 (1-2) | 1026 (1024-1027) | 20.7 (19.3-27.4) | 1 | 1020 (1017-1041) | 9.38 (9.34-9.43) | 2 | 4.72 (4.48-4.95) | 0 |
| 20 | 64.0 (33.7-64.0) | 2 | 1051 (1047-2045) | 30.3 (29.9-33.2) | 1 | 1047 (1041-1048) | 14.0 | 2 | 6.59 (6.45-6.69) | 0 |
| 36 | 64.0 | 2 | 2065 (2063-2067) | 38.5 (38.0-38.6) | 0 | 80 (79-81) | 18.0 | 2 | 8.73 (8.43-8.98) | 0 |
| 90 | 96.0 (64.0-96.0) | 3 (2-3) | 1143 (1138-1144) | 64.6 (64.3-64.9) | 0 | 210 (196-216) | 30.0 | 2 | 18.2 (16.7-21.0) | 0 |
| 150 | 64.0 | 2 | 1207 (1200-2200) | 54.5 (52.6-55.4) | 0 | 225 (207-298) | 44.0 | 2 | 34.6 (34.6-35.9) | 0 |
| 250 | 46.3 (32.0-63.9) | 2 (1-2) | 1297 (1289-1298) | 29.3 (29.2-57.7) | 0 | 302 (293-510) | 68.0 | 2 | 58.8 (57.5-59.6) | 0 |

The stream carrier resends nothing and has no timeouts in any cell.

| RTT, ms | stream: TCP p50 | TCP p99 | QUIC p50 | chosen: TCP p50 | TCP p99 | QUIC p50 |
|---|---|---|---|---|---|---|
| 5 | 263 | 285 | 31.4 | 42.6 (41.8-43.4) | 973 (881-992) | 32.3 (31.5-33.0) |
| 20 | 269 | 327 (327-384) | 43.0 (42.9-43.5) | 54.0 (51.9-56.2) | 1053 (140-1234) | 42.8 (42.2-44.8) |
| 36 | 269 | 537 (527-537) | 56.8 (54.5-57.6) | 68.5 (68.5-69.9) | 200 (196-204) | 57.5 (57.5-58.6) |
| 90 | 269 | 1074 (1053-1074) | 93.5 (92.9-94.7) | 108 | 424 (424-441) | 95.3 (95.1-95.5) |
| 150 | 341 (269-341) | 1834 (1798-1834) | 150 (150-158) | 170 (167-170) | 581 (477-581) | 152 |
| 250 | 274 | 3130 (3068-3130) | 259 (258-259) | 274 (274-279) | 354 (347-752) | 251 (251-252) |

QUIC's RTT includes the 4 MiB link queue (34 ms at 1 Gbit/s) when it is
full. TCP's RTT values are histogram buckets, hence the repeated values.

The chosen configuration's starting burst, by buffer: hole
retransmissions, segments the receiving TCP dropped (`ooo_unans`, an upper
bound), datagrams lost in the link's queue, the ramp-up:

| RTT, ms | 32 MiB: hole retx | ooo_unans | link drops | ramp-up s | path: hole retx | ooo_unans | link drops | ramp-up s |
|---|---|---|---|---|---|---|---|---|
| 5 | 14 098 | 13 457 | 5 834 | 1.6 | 4 411 | 3 798 | 708 | 0.6 |
| 20 | 16 877 | 20 702 | 7 688 | 2.0 | 6 164 | 5 141 | 1 025 | 0.9 |
| 36 | 36 026 | 23 747 | 11 840 | 1.5 | 8 167 | 6 855 | 1 321 | 1.1 |
| 90 | 60 457 | 39 381 | 20 867 | 3.3 | 17 018 | 15 745 | 1 276 | 2.0 |
| 150 | 50 962 | 37 953 | 12 423 | 4.0 | 32 392 | 30 909 | 1 730 | 3.1 |
| 250 | 27 441 | 26 981 | 877 | 5.2 | 55 012 | 52 389 | 2 627 | 5.1 |

Medians of three runs.

CPU and memory at 32 MiB:

| RTT, ms | stream: CPU s/GiB | peak MiB | as is: CPU | peak | chosen: CPU | peak |
|---|---|---|---|---|---|---|
| 5 | 16.2 | 116 | 17.4 | 73.2 | 17.3 | 71.9 |
| 20 | 16.1 | 123 | 18.7 | 75.5 | 18.2 | 73.5 |
| 36 | 16.4 | 127 | 19.6 | 78.7 | 19.5 | 79.5 |
| 90 | 16.6 | 141 | 21.4 | 87.1 | 20.4 | 84.2 |
| 150 | 17.1 | 143 | 20.8 | 98.3 | 20.4 | 101 |
| 250 | 16.3 | 145 | 20.6 | 106 | 19.7 | 102 |

CPU of the whole process (both nodes, simulator included) per GiB
delivered; peak resident memory of the process. Medians of three runs.

* **Without loss the chosen configuration reaches the link's rate at
  every round trip** (measured: 108 to 109 MiB/s steady with 32 MiB, 5 to
  250 ms; the stream carrier 87.5 to 111) **and times out only where the
  32 MiB buffer is many times the path** (measured: one timeout in every
  run at 5 and 20 ms, none in the other 30 runs; a lost retransmission the
  patch does not track, inferred: it remembers 32 retransmissions per
  recovery). The average is lower than the stream's because of the
  starting burst: 103 against 107 MiB/s at 36 ms, 91.7 against 98.8 at 90
  ms with a 32 MiB buffer, 95.2 against 98.1 with a path-sized one. At
  150 ms chosen is ahead (82.8 against 73.1), at 250 ms behind (70.8
  against 77.6).
* **As it is, the datagram carrier loses a second or more to timeouts in
  every run** (measured: 1 to 3 timeouts per run, a gap of 1.0 to 1.3 s,
  2.1 s at 36 ms where two came in a row) and resends whole windows: the
  resent bytes are multiples of the buffer (32, 64, 96 MiB at 32 MiB;
  twice the buffer with the path-sized one), go-back-N after each timeout,
  data the receiver had dropped because its 4 out-of-order ranges were
  used up (inferred from `ooo_unans` and the few duplicates the receiver
  saw). 66.5 MiB/s on average at 90 ms against 91.7 for the chosen
  configuration.
* **Where the bytes go** (section 2): the chosen configuration's resent
  segments are the datagrams the link's queue dropped plus the segments
  the receiving TCP could not hold, within 1 % (measured: at 90 ms, 60 457
  hole retransmissions against 20 867 + 39 381). No segment arrived twice
  (`dup_in` 0 in every chosen run): nothing was resent that the receiver
  had.
* **A path-sized buffer cuts the burst by three or more** at 5 to 90 ms
  (measured: resent 18.2 instead of 64.6 MiB at 90 ms, link drops 1 276
  instead of 20 867; 4.72 instead of 20.7 MiB and no timeout at 5 ms) and
  raises the average (95.2 against 91.7 at 90 ms, 107 against 96.5 at 20
  ms). At 150 and 250 ms it does not help: at 150 ms the rate falls from
  109 to 94 MiB/s after 7 s in every run (80.8 against 82.8 on average;
  not examined), at 250 ms (34 MiB, about the same as 32) it resends more
  and averages less (64.4 against 70.8).
* **TCP's round trip stays near QUIC's on the datagram carrier** (measured:
  median 108 against 95 ms at 90 ms) where the stream carrier's TCP sees
  269 ms and a 99th percentile of 1.07 s: the stream carrier buffers TCP's
  whole window in QUIC's stream, which the datagram carrier cannot (inferred).
  The chosen configuration's 99th percentile (424 ms at 90 ms) is the
  recovery of the starting burst: segments sent after a hole are
  acknowledged when the hole is filled.
* **250 ms**: every configuration reaches the link's rate (108 to 109
  MiB/s steady); the averages differ by the starting burst (measured):
  chosen 70.8 and as is 57.9 against the stream's 77.6. In the fifth
  second, after its slow start, the stream carrier is at 108 MiB/s,
  chosen at 40 (recovering the burst), as is at 0 (a timeout). The ACK
  direction is not a limit: ACKs waited 47 ms in QUIC's send buffer (99th
  percentile) and the receiver's device was refused no transmit token in
  any run. *The first version of this document found the ACK direction
  limiting here* (waits of 0.37 s, 750 to 1 430 refused tokens, chosen at
  50.7 MiB/s): that was the defect of section 3. One chosen run of three
  slowed to 28 MiB/s in its last second (not examined).
* **150 ms with a 32 MiB buffer**: the stream carrier is the slow one (73.1
  against 82.8): QUIC's Cubic recovers slowly from the starting burst's
  losses at this round trip (one run of three reached 91.0).
* **CPU**: the datagram carrier costs 5 to 30 % more CPU per GiB than the
  stream carrier (measured: 20.4 against 16.6 s/GiB at 90 ms, 17.3
  against 16.2 at 5 ms), one QUIC datagram and one smoltcp segment per
  1121 bytes of payload against stream writes in chunks; it uses less
  memory (84 against 141 MiB peak at 90 ms).

## 5. DW: the TCP buffer against the path

The chosen configuration at 36 and 90 ms with TCP buffers of 1.25 MB, 4,
8, 16 and 64 MiB (32 MiB and the path-sized 9 and 15 MiB: table DR). The
path holds BDP + queue: 4.5 + 4.2 = 8.7 MB at 36 ms, 11.3 + 4.2 = 15.4 MB at
90 ms.

    ... --set network.delay=45ms ... --set tcp.buffer=16MiB --repeat 3 --label DW-chosen-r90-b16MiB

Measured with the fix of section 3 (the stream carrier's runs are those
of the first version).

36 ms (path: 8.7 MB):

| TCP buffer | stream avg | as is avg | timeouts | chosen avg | timeouts | resent MiB | ramp-up s |
|---|---|---|---|---|---|---|---|
| 1.25 MB | 32.1 | 32.1 | 0 | 32.1 | 0 | 0 | 0.8 |
| 4 MiB | 104 | 105 | 0 | 105 | 0 | 0 | 0.9 |
| 8 MiB | 107 (106-107) | 85.5 (85.5-85.6) | 2 | 104 (104-105) | 0 | 7.35 (0.09-7.93) | 1.1 (1.0-1.1) |
| 9 MiB (DR) | 107 | 85.9 (85.3-86.0) | 2 | 104 (104-105) | 0 | 8.73 (8.43-8.98) | 1.1 (1.1-1.2) |
| 16 MiB | 107 | 40.9 (40.3-41.0) | 3 | 95.2 (94.5-95.2) | 1 | 31.7 (30.5-40.1) | 2.3 (2.3-2.5) |
| 32 MiB (DR) | 107 | 76.7 (76.1-76.8) | 2 | 103 | 0 | 38.5 (38.0-38.6) | 1.5 |
| 64 MiB | 107 | 91.6 (90.9-91.8) | 1 | 95.9 (95.7-103) | 1 (0-1) | 39.5 (38.8-41.0) | 2.4 (1.5-2.5) |

90 ms (path: 15.4 MB):

| TCP buffer | stream avg | as is avg | timeouts | chosen avg | timeouts | resent MiB | ramp-up s |
|---|---|---|---|---|---|---|---|
| 1.25 MB | 12.4 | 12.4 | 0 | 12.4 | 0 | 0 | 1.3 |
| 4 MiB | 40.9 | 40.9 | 0 | 40.9 (40.9-41.0) | 0 | 0 | 1.5 |
| 8 MiB | 81.1 (80.9-81.1) | 81.1 (81.0-81.1) | 0 | 81.0 (81.0-81.1) | 0 | 0 | 1.6 |
| 15 MiB (DR) | 98.1 (98.0-98.1) | 77.3 | 2 | 95.2 (94.9-95.3) | 0 | 18.2 (16.7-21.0) | 2.0 |
| 16 MiB | 98.3 (98.3-98.4) | 77.2 (76.4-78.3) | 2 | 95.0 (94.9-95.1) | 0 | 22.9 (22.7-22.9) | 2.0 |
| 32 MiB (DR) | 98.8 (98.4-99.1) | 66.5 (66.5-77.1) | 3 (2-3) | 91.7 (91.6-91.7) | 0 | 64.6 (64.3-64.9) | 3.3 |
| 64 MiB | 99.4 (99.3-99.6) | 69.3 (69.2-84.4) | 2 (1-2) | 94.6 (94.3-94.7) | 0 | 43.5 (42.5-43.8) | 2.5 (2.5-2.6) |

* **The starting burst appears once the buffer exceeds what the path
  holds** (measured): nothing lost up to 4 MiB at 36 ms and 8 MiB at 90
  ms; at 8 MiB (36 ms), about the path, 7.4 to 7.9 MiB resent in two of
  three runs (0.09 in the third); above it, in every run (22.9 MiB at 16
  MiB and 43.5 at 64 MiB, 90 ms).
* **What it costs**: with the patch, a little rate (measured, 90 ms: 95.0
  MiB/s at 16 MiB, 95.2 at 15, 91.7 at 32, 94.6 at 64, no timeout), the
  resent bytes (CPU and the path's capacity), a longer ramp-up (2.0 s at
  16 MiB, 2.5 to 3.3 s above) and memory. At 36 ms 16 and 64 MiB cost a
  timeout as well (one in every run at 16 MiB, in two of three at 64;
  95.2 and 95.9 against 104 MiB/s at the path's size; a lost
  retransmission the patch does not track, inferred), 32 MiB did not
  (table DR). Without the patch, timeouts in every run above the path's
  size (`as is`: 77.2 at 16 MiB and 69.3 at 64 MiB, 90 ms; at 16 MiB and
  36 ms three timeouts took the first 8 s, 40.9 MiB/s).
* **Below the path's size TCP is window-limited** exactly as on the stream
  carrier (measured: 40.9 against 40.9 MiB/s at 4 MiB, 90 ms; 81.0 against
  81.1 at 8 MiB; 105 against 104 at 4 MiB, 36 ms).
* **Best size** (measured): the path's size, BDP + queue rounded up: 8 to
  9 MiB at 36 ms (104 MiB/s), 15 to 16 MiB at 90 ms (95 MiB/s). As
  golem-p2p does not know the bottleneck's queue, the practical rule is
  inferred: 2 × the largest expected BDP; above that, the patch keeps the
  cost to resent bytes and, where the buffer is several times the path,
  an occasional timeout.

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

Measured with the fix of section 3 (the stream carrier's runs are those
of the first version, except the MTU fall's, measured again).

| MTU policy | IP MTU | MiB/s avg, 36 ms | MiB/s avg, 90 ms | overhead %, 36 / 90 | CPU s/GiB, 36 / 90 | complete |
|---|---|---|---|---|---|---|
| fixed 576 (`tcp.mtu=576`) | 576 | 93.8 (89.1-96.2) | 74.5 (74.0-74.5) | 15.6 / 19.0 | 23.6 / 26.0 | 6/6 |
| fixed 1000 | 1000 | 102 (95.6-102) | 88.5 (88.4-88.6) | 13.0 / 15.0 | 21.2 / 22.0 | 6/6 |
| *initial* (1161, default) | 1161 | 103 | 91.8 (91.8-92.0) | 12.3 / 14.2 | 19.6 / 20.4 | 6/6 |
| *path*, drop | 1413 | 0.95 (0.94-95.2) | 1.69 (1.68-3.34) | 57.5 / 58.5 | 125 / 82.2 | 1/6 |
| *path*, drop, `quic.min-mtu=1452` | 1413 | 95.1 (94.4-96.3) | 88.3 (86.7-88.9) | 11.8 / 12.4 | 17.3 / 17.8 | 6/6 |
| *path*, stream | 1413 | 105 | 72.5 (71.9-72.5) | 9.81 / 48.8 | 19.5 / 27.3 | 6/6 |
| stream carrier (DR) | 1500 | 107 | 98.8 (98.4-99.1) | 7.70 / 7.68 | 16.4 / 16.6 | 6/6 |
| jumbo link (9000), *path*, `quic.min-mtu=1452` | 1433 |  | 1.68 | 58.9 | 82.1 | 0/3 |
| jumbo link (9000), stream carrier | 9000 |  | 101 (101-102) | 4.85 | 12.8 | 3/3 |

*overhead* is the data direction's bytes on the link over the payload
delivered, less one, resends included (measured). Per full-size segment
the headers alone are 40 bytes of TCP/IP, about 38 of QUIC (short header,
DATAGRAM frame, AEAD tag: 1452 − 1414, noq's own figure) and 28 of UDP/IP:
9.5 % at 1161, 7.7 % at 1413, 11.0 % at 1000; at 576 QUIC packs two
datagrams into one packet (measured: 1210 bytes per packet on the link),
about 14 % (inferred). The stream carrier: about 7.5 % at TCP's 1500 bytes
(inferred), 4.9 % measured with 9000-byte TCP packets.

**What happens with the path policy** (measured, 5 of 6 runs at 36 and 90
ms): QUIC's black-hole detection lowers the data direction's MTU to 1200
in the starting burst's losses (0.6 s into the transfer at 36 ms, 1.4 to
1.9 s at 90 ms; sampled every 100 ms). Every full-size segment (1413) is
then too large and dropped; TCP resends the same segment, which is
dropped again, while its timeouts back off: the connection delivers
nothing more (0.95 and 1.69 MiB/s average). In the sixth run, at 36 ms,
the detector did not fire and the transfer completed at 95.2 MiB/s. With
the initial policy the same detector fired in 29 of the 138
initial-policy runs of DR, DW and DM (in the starting burst, at 20 to
150 ms; 4 of 156 in the first version, whose bursts were slower) and did
no harm: its datagrams still fit at 1200.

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
  (`quic.min-mtu=1452`, the path's MTU): the connection survives, with
  less overhead (11.8 against 12.3 % at 36 ms) and CPU (17.3 against 19.6
  s/GiB), but it is slower than the initial policy (95.1 and 88.3 against
  103 and 91.8 MiB/s at 36 and 90 ms) and has one timeout in every run
  (larger packets make a larger starting burst in bytes, inferred). And
  QUIC's minimum MTU is also the size of its first packets and
  a promise about the path: a path that cannot carry 1452 bytes fails
  completely (below). And it must equal the MTU the carrier uses: with a
  higher bound discovery reached 1472, black-hole detection fell back to
  1452 and the carrier's 1433-byte packets no longer fitted
  (`DM-chosen-jumbo-r90`: 0 of 3 complete).
* *Oversized packets on a stream*: the connection survives. At 36 ms
  the stream kept up (measured: 105 MiB/s, 12 900 hole retransmissions,
  no duplicate at the receiver); at 90 ms every full-size segment goes on
  the stream behind every other, TCP sees holes that are only late and
  resends them (measured: 72.5 MiB/s, 264 000 hole retransmissions and
  238 000 duplicate segments at the receiver, 346 MiB resent; TCP's RTT
  269 ms). Why the two round trips differ was not examined. It is a
  fallback, not a mode to run in. (The first version measured 71.1 MiB/s
  and 250 000 duplicates at 36 ms too: the defect of section 3.)
* *One byte under the maximum* is already part of both policies (noq drops
  a queued datagram that is not strictly smaller than a lowered limit); it
  does not prevent the fall.

**When the link's MTU falls mid-transfer** (1500 to 1400 bytes 8 s after
the simulator starts: about 7.6 s into the transfer at 90 ms, 6.3 s with
the path policy's wait):

| policy | MiB/s avg | MiB/s in the last 3 s (runs) | QUIC MTU min | timeouts | complete | mtu_exceeded |
|---|---|---|---|---|---|---|
| *initial* (1161) | 91.6 (91.4-92.0) | 108.2, 108.2, 108.2 | 1200 | 0 | 3/3 | 0 |
| *path*, drop | 1.68 (1.68-1.70) | 0.0, 0.0, 0.0 | 1200 | 4 | 0/3 | 0 |
| *path*, drop, `quic.min-mtu=1452` | 28.3 (27.0-28.4) | 0.0, 0.0, 0.0 | 1452 | 3 | 0/3 | 25 806 (25 544-25 922) |
| *path*, stream | 71.8 (69.2-72.1) | 80.5, 81.3, 109.7 | 1200 | 0 (0-1) | 3/3 | 0 |
| stream carrier | 63.2 (62.9-63.9) | 27.4, 27.8, 27.9 | 1200 | 0 | 3/3 | 20 648 (20 420-20 822) |

*QUIC MTU min*: the smallest MTU QUIC used in the run; *mtu_exceeded*:
packets the link dropped as too large. The same cells without the fall:
91.8 (initial) and 98.8 (stream carrier), 107 to 110 MiB/s per second
before it.

* *initial policy*: unaffected (measured: 91.6 against 91.8 MiB/s): its
  1200-byte QUIC packets fit the new link.
* *path policy with the minimum MTU at 1452*: QUIC cannot go below 1452;
  every packet of the data direction is dropped by the link from then on
  (25 500 to 25 900 `mtu_exceeded`), the connection stops (0 of 3 complete).
* *path policy, drop or stream*: as without the fall (the MTU had already
  fallen at the start).
* *the stream carrier*: QUIC's black-hole detection lowers the MTU to 1200
  about 1.4 s after the link's change (measured, 3 of 3), after a gap
  without data of 1.3 s; the average falls from 98.8 to 63.2 MiB/s, and
  for the rest of the run it carries 27 to 28 MiB/s, a quarter of the rate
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

| policy | MiB/s avg | timeouts | duplicates at the receiver | overhead % | CPU s/GiB | mtu falls |
|---|---|---|---|---|---|---|
| *initial* (1161) | 0.82 | 0 (0-1) | 909 | 20.0 | 97.2 | 0 |
| *path*, drop | 1.14 (0.99-1.22) | 1 | 762 | 14.0 | 79.3 | 0 |
| *path*, drop, `quic.min-mtu=1452` | 1.00 (0.99-1.05) | 1 | 754 | 13.9 | 80.3 | 0 |

Larger packets carry more per QUIC congestion window (20 to 40 % here),
but at these rates it does not matter. The CPU per GiB is high because
the simulator and the runtime idle at a fixed cost per second.

## 7. DT: the minimum RTO

The chosen configuration with smoltcp's minimum RTO at 1 s (its default,
RFC 6298), 500, 200 and 100 ms (`tcp.min-rto`), clean and with 0.1 %
random loss, QUIC's Cubic:

    ... --set network.delay=45ms ... --set tcp.min-rto=200ms --set network.loss=0.1% --repeat 3 --label DT-rto200-r90-l0.1

Measured with the fix of section 3.

At 36 ms:

| min RTO | clean: MiB/s avg | timeouts | resent MiB | TCP RTT p99 ms | 0.1 %: MiB/s avg | timeouts | resent MiB | duplicates | TCP RTT p50 / p99 ms | wait in QUIC p99 ms |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 s | 103 (95.5-103) | 0 (0-1) | 38.3 (32.1-39.4) | 200 (200-1210) | 1.62 | 1 | 1.01 | 918 (916-919) | 709 / 2191 | 1263 |
| 500 ms | 101 (99.8-103) | 1 (0-1) | 29.2 (18.5-38.7) | 458 (200-642) | 1.62 (1.62-1.70) | 1 | 1.00 (0.99-1.00) | 905 (901-913) | 723 / 1985 | 1269 |
| 200 ms | 103 (101-103) | 0 (0-1) | 37.3 (34.4-38.4) | 204 (196-570) | 1.62 | 4 (4-5) | 0.99 (0.99-1.00) | 903 (901-905) | 709 / 1985 | 1278 |
| 100 ms | 103 (101-103) | 1 (0-1) | 37.5 (33.4-50.8) | 238 (204-376) | 1.50 (1.50-1.52) | 12 (11-13) | 3.04 (2.77-3.04) | 2814 (2566-2814) | 709 / 1969 | 1276 |

At 90 ms:

| min RTO | clean: MiB/s avg | timeouts | resent MiB | TCP RTT p99 ms | 0.1 %: MiB/s avg | timeouts | resent MiB | duplicates | TCP RTT p50 / p99 ms | wait in QUIC p99 ms |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 s | 91.8 (91.7-92.0) | 0 | 63.3 (62.9-64.1) | 424 (424-432) | 0.82 | 0 (0-1) | 0.99 | 910 (909-912) | 1446 / 3388 | 2935 |
| 500 ms | 91.9 (91.8-92.1) | 0 | 64.4 (64.0-65.1) | 432 (415-432) | 0.82 (0.64-0.82) | 2 (2-3) | 0.99 (0.99-2.23) | 912 (912-2073) | 1096 / 5135 | 2963 |
| 200 ms | 92.2 (92.0-92.2) | 0 | 63.2 (63.1-64.2) | 415 (347-424) | 0.68 (0.65-0.74) | 10 (8-11) | 3.40 (2.31-3.88) | 3170 (2142-3610) | 1534 / 3256 | 2949 |

*duplicates*: segments the receiver already had. The 0.1 % cells do not
finish their transfer in 12 s (0 of 3, by design).

* **Without loss the minimum RTO changes little** (measured): at 90 ms no
  timeout in the 12 clean runs, the same rates (91.8 to 92.2 MiB/s) and
  resent bytes. At 36 ms 6 of the 12 clean runs had one timeout in the
  starting burst (a lost retransmission the patch does not track,
  inferred), and there the bound sets the gap: 1.09 s at 1 s, 0.54 s at
  500 ms, 0.25 s at 200 ms, 0.20 s at 100 ms; at 100 ms both timeouts
  were spurious (5 000 and 10 000 duplicate segments). The averages differ
  by less than the spread (101 to 103 MiB/s). At 5 ms, where the 32 MiB
  buffer times out in every run, 200 ms gains 6 % (section 13).
* **With 0.1 % loss and QUIC's Cubic every timeout is spurious**
  (measured): TCP's round trip is 0.7 s (36 ms) and 1.1 to 1.5 s (90 ms)
  in the median, 2 to 5 s at the 99th percentile, because QUIC's Cubic
  holds the rate at 1.6 and 0.8 MiB/s and TCP's window waits in QUIC's
  datagram send buffer (up to 1.3 and 2.9 s there, 99th percentile). What
  is resent is data still waiting, and it arrives twice: about 910
  duplicate segments per run at 90 ms with the 1 s bound, whether a
  timeout resent them (one run of three) or the patch's hole
  retransmissions did (914 and 915 in the other two, not examined
  further); 8 to 11 timeouts and 2 100 to 3 600 duplicates at 200 and 100
  ms. The rate, QUIC's, falls with the lower bounds (1.50 against 1.62
  MiB/s at 100 ms and 36 ms; 0.66 to 0.68 against 0.82 at 90 ms): the
  duplicates take QUIC's window.
* **So the default of 1 s stays** (inferred): little to win on the clean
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

Measured with the fix of section 3. QUIC's datagram send buffer
(`quic.datagram-send-buffer`, both nodes):

| send buffer | path | MiB/s avg | steady | timeouts | wait in QUIC p50 / p99, ms | TCP RTT p50 / p99, ms | unsent at end |
|---|---|---|---|---|---|---|---|
| 64 KiB | fast | 92.2 (92.0-92.3) | 108 | 0 | 1.00 / 3.00 | 100 / 391 | 0 |
| 256 KiB | fast | 92.2 (92.1-92.2) | 108 | 0 | 3.00 / 4.62 | 102 / 415 | 0 |
| 1 MiB (default) | fast | 91.7 (91.6-92.1) | 108 | 0 | 9.00 / 21.3 | 108 / 432 | 0 |
| 4 MiB | fast | 90.4 (90.4-90.5) | 108 | 0 | 35.0 / 110 | 134 / 487 | 0 |
| 64 KiB | 20 Mbit/s | 1.96 (1.95-1.97) | 2.17 (2.17-2.18) | 1 | 26.6 / 66.1 | 258 / 1390 | 54 |
| 256 KiB | 20 Mbit/s | 1.89 (1.88-1.92) | 2.18 (2.17-2.18) | 1 | 107 / 173 | 341 / 1798 | 219 |
| 1 MiB (default) | 20 Mbit/s | 2.04 (2.01-2.04) | 2.17 (2.17-2.19) | 0 | 429 / 496 | 668 / 1908 | 878 |
| 4 MiB | 20 Mbit/s | 1.57 (1.55-1.58) | 2.11 | 1 | 1712 / 1768 | 1985 / 7049 | 3512 |

*unsent at end*: datagrams still in QUIC's send buffer when the run
stopped (the slow cells do not finish their 12 s transfer, 0 of 3 complete
by design: the amount is larger than 20 Mbit/s carries).

The carrier queue:

| carrier queue | fast: MiB/s avg | TCP RTT p50, ms | wait in carrier p99, ms | 20 Mbit/s: MiB/s avg | TCP RTT p50, ms |
|---|---|---|---|---|---|
| 16 KiB | 91.6 (91.5-91.8) | 108 | 2.09 | 2.05 (2.01-2.05) | 617 |
| 64 KiB | 91.7 (91.5-91.7) | 108 | 2.70 | 2.01 (2.01-2.04) | 617 |
| 256 KiB (default) | 91.7 (91.6-92.1) | 108 | 4.30 | 2.04 (2.01-2.04) | 668 |

The 256 KiB row is the send-buffer table's 1 MiB row (the same settings).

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

* **On the fast path the size of QUIC's send buffer hardly changes the
  rate** (measured: 90.4 to 92.2 MiB/s average, 108 steady, from 64 KiB
  to 4 MiB), but it sets how long TCP's segments wait in it: a median of
  1, 3, 9 and 35 ms. TCP's RTT grows with it (100 to 134 ms on a 90 ms
  path). The buffer fills because TCP without a controller
  offers its whole window and QUIC's Cubic paces it (inferred).
* **On the 20 Mbit/s path every size is full all the time** (measured):
  QUIC's controller is the limit and TCP keeps the buffer full, so a
  datagram waits the buffer's size over the rate: 27, 107, 429 and 1718
  ms. TCP's RTT p50 is 258, 341, 668 and 1985 ms. The steady rate is the
  link's in all four (2.11 to 2.18 MiB/s of payload on 2.38 MiB/s).
  Each run but those at 1 MiB has one timeout, 2.6 to 2.9 s into the
  transfer (the starting burst's losses in the link's 256 KiB queue; 678
  to 4419 duplicate segments at the receiver, so the timeout was at least
  partly spurious). 4 MiB costs a quarter of the rate: its timeout came
  after a 1.9 s gap. The defect of section 3 changed nothing measurable
  on this path (within 1 % of the first version's runs).
* **The carrier queue's size makes no difference** from 16 to 256 KiB
  (measured: 91.6 to 91.7 MiB/s on the fast path, 2.01 to 2.05 on the
  slow one); a larger queue only adds wait (2.1 against 4.3 ms, 99th
  percentile). *The first version found 16 KiB too small* (31.7 MiB/s):
  with the defect of section 3 the loop's rounds were long enough for a
  16 KiB queue to drain between them (0.13 ms at 1 Gbit/s; inferred).
* **What to use** (inferred from the above): 256 KiB for QUIC's datagram
  send buffer; the carrier queue's size matters little (16 to 256 KiB),
  provided the stack's loop refills it at once. A fixed byte size cannot be right for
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
| 200 Mbit/s | 1.25 MB | none | 0.89 (0.85-0.90) | 0.77 (0.64-0.79) | 4 | 8118 | 103 150 (102 925-106 060) | 136 (135-140) |
| 200 Mbit/s | 8 MiB | none | 1.66 (1.59-1.97) | 1.17 (1.10-1.68) | 4 (3-4) | 8048 | 96 963 (95 255-103 793) | 145 (137-154) |
| 500 Mbit/s | 1.25 MB | none | 3.34 (3.33-3.41) | 2.07 (2.04-2.10) | 4 | 8052 | 73 819 (72 415-73 872) | 152 (151-155) |
| 500 Mbit/s | 8 MiB | none | 23.0 (22.9-24.2) | 24.5 (24.2-24.5) | 8 | 1050 | 111 572 (109 948-113 527) | 293 (288-294) |
| 200 Mbit/s | 1.25 MB | Cubic | 21.9 (21.8-21.9) | 23.0 | 0 | 86 | 13 (12-13) | 0.01 |

The reader's capacity is 23.8 MiB/s at 200 Mbit/s and 59.6 at 500 Mbit/s.

* **Datagrams are dropped at the receiver as soon as the reader is slower
  than the sender** (measured): 72 400 to 113 500 datagrams per run, at
  either buffer size; a larger buffer only delays it. The fix of
  section 3 changed these cells little (the same timeouts, drops within
  10 %).
* **Without congestion control TCP does not slow down for it** (measured):
  the drops happen after QUIC acknowledged the datagrams, so QUIC's
  controller never sees them, and smoltcp without a controller sends its
  window again: 4 to 8 timeouts per run, gaps of 1 to 8 s, 0.9 to 23 MiB/s
  where the reader could take 23.8 or 59.6.
* **With smoltcp's Cubic the same reader is followed** (measured: 21.9
  MiB/s against the reader's 23.8, 12 to 13 datagrams dropped, no
  timeout). The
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
| clean, 90 ms, 32 MiB | 91.2 (91.1-91.2) | 0 | 64.4 (64.4-64.6) | 1 (1-2) | 91.7 (91.6-91.7) | 0 | 64.6 (64.3-64.9) | 0 |
| 0.1 %, 90 ms, minimum RTO 1 s | 0.82 | 0 | 0.99 | 914 (913-915) | 0.82 | 0 (0-1) | 0.99 | 910 (909-912) |
| 1 %, 90 ms | 0.08 | 3 | 0.98 | 892 | 0.08 | 4 | 1.45 (0.97-1.45) | 799 (799-882) |

Measured with the fix of section 3; the corrected columns are the cells of
tables DR, DT and DZ.

The corrections change no rate here (measured): the clean path never
reaches the cases of findings 1, 2, 6 and 7, and under loss QUIC's Cubic
sets the rate. What shows is findings 3 and 4: the first version sends 1
to 2 segments the receiver already had in each clean run, the corrected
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

Measured with the fix of section 3 (the stream carrier's runs are those
of the first version).

| QUIC | RTT | loss | stream: MiB/s | timeouts | chosen: MiB/s | timeouts | chosen 200: MiB/s | timeouts |
|---|---|---|---|---|---|---|---|---|
| Cubic | 36 ms | 0.01 % | 15.0 (13.4-15.0) | 0 | 12.2 (11.5-12.2) | 0 (0-1) | 10.5 (9.78-10.7) | 2 (2-3) |
| Cubic | 36 ms | 0.1 % | 1.95 | 0 | 1.62 | 1 | 1.54 (1.52-1.54) | 6 |
| Cubic | 36 ms | 1 % | 0.41 | 0 | 0.22 | 1 | 0.19 | 8 |
| Cubic | 90 ms | 0.01 % | 11.6 (11.6-11.7) | 0 | 8.55 (8.35-9.53) | 1 (0-1) | 9.46 (6.12-9.48) | 0 (0-6) |
| Cubic | 90 ms | 0.1 % | 1.07 | 0 | 0.82 (0.71-0.82) | 1 (1-2) | 0.72 (0.66-0.74) | 8 (8-10) |
| Cubic | 90 ms | 1 % | 0.17 | 0 | 0.08 | 4 | 0.08 | 6 (5-6) |
| BBR | 36 ms | 0.01 % | 97.4 (96.7-98.7) | 0 | 84.0 (82.4-90.8) | 1 (1-2) | 92.3 (91.2-98.9) | 1 (1-2) |
| BBR | 36 ms | 0.1 % | 92.5 (91.0-93.8) | 0 | 78.3 (69.9-79.4) | 2 (2-3) | 85.0 (78.8-93.5) | 3 (2-3) |
| BBR | 36 ms | 1 % | 86.0 (85.7-86.9) | 0 | 3.06 (2.39-3.11) | 4 | 3.70 (3.43-5.19) | 6 |
| BBR | 90 ms | 0.01 % | 72.9 (72.1-74.4) | 0 | 33.2 (21.9-39.9) | 3 (3-4) | 53.4 (22.0-55.1) | 4 (3-5) |
| BBR | 90 ms | 0.1 % | 70.0 (69.5-72.5) | 0 | 15.9 (14.2-49.7) | 5 (2-6) | 54.9 (47.4-55.6) | 3 (2-4) |
| BBR | 90 ms | 1 % | 60.9 (58.4-63.4) | 0 | 2.10 (1.86-2.15) | 4 (3-4) | 2.83 (2.69-2.90) | 6 |

Average MiB/s over 12 s. The stream carrier resends nothing at TCP's
level in any cell (QUIC repairs its losses).

* **With QUIC's Cubic both carriers carry what Cubic allows** (measured):
  1.95 and 1.62 MiB/s (stream, chosen) at 0.1 % and 36 ms, 1.07 and 0.82 at
  90 ms; the stream slightly ahead. As in `tcp-over-quic-results.md`, QUIC's
  controller is the decision. On the datagram carrier TCP's window waits in
  QUIC's datagram send buffer meanwhile (1.3 s at 36 ms, 3.0 s at 90 ms,
  99th percentile, at 0.1 %; 3 to 7 s at 1 %), so what TCP resends is data
  still waiting, and the receiver gets it twice (800 to 1 800 duplicate
  segments per run at 0.1 and 1 %).
* **With BBR the stream stays ahead, far ahead at 90 ms** (measured): 92.5
  against 78.3 MiB/s at 0.1 % and 36 ms, 70.0 against 15.9 (14.2 to 49.7)
  at 90 ms. The datagram carrier pays for every loss twice: TCP must
  resend it (QUIC does not) and BBR's start-up overfills the link's queue
  (26 000 datagrams lost in the queue at 90 ms, 0.01 %; 8 700 to 52 800 at
  0.1 %), which with the receiver's 32 out-of-order ranges costs 2 to 6
  timeouts per run at 90 ms, partly spurious: 3 700 to 20 500 segments
  arrive twice (measured). *The first version measured 48.1 and 52.8
  MiB/s at 90 ms*: the faster loop of the fix makes a sharper burst
  (inferred).
* **At 1 % with BBR the datagram carrier collapses** (measured: 3.06 and
  2.10 MiB/s against 86.0 and 60.9 for the stream; 4 timeouts and gaps of
  8 s per run): at 1 % of a fast BBR flow the receiver's 32 out-of-order
  ranges are used up all the time (108 000 to 125 000 segments dropped by
  the receiving TCP, inferred, against 1 600 to 2 000 lost at random on
  the link), and every timeout resends the window.
* **A 200 ms minimum RTO helps with BBR** (measured: 92.3 against 84.0 at
  0.01 %, 36 ms; 54.9 against 15.9 at 0.1 %, 90 ms; shorter gaps: 0.6
  against 4.1 s there) **and hurts with Cubic** (more spurious timeouts
  and duplicates: 2 500 against 900 at 0.1 %, 90 ms; 10.5 against 12.2
  MiB/s and 14 000 duplicates against none at 0.01 %, 36 ms).

**The ACK direction** (ACK datagrams' wait in
QUIC's send buffer, 99th percentile and largest, ms, and the ACK
direction's QUIC congestion window at the end, KiB):

| QUIC | RTT | loss | chosen: ACK wait p99 | max | ACK cwnd KiB | chosen 200: ACK wait p99 | max | ACK cwnd KiB |
|---|---|---|---|---|---|---|---|---|
| Cubic | 36 ms | 0.01 % | 97.0 (46.0-404) | 102 (49.7-413) | 25.8 (18.1-38.2) | 263 (246-397) | 270 (252-406) | 19.7 (17.8-31.4) |
| Cubic | 36 ms | 0.1 % | 15.9 (14.5-23.0) | 21.9 (19.6-27.4) | 10.0 (9.32-12.6) | 180 (178-186) | 185 (182-195) | 9.49 (7.85-9.66) |
| Cubic | 36 ms | 1 % | 2.17 | 3.22 (3.21-3.27) | 3.50 (2.84-5.67) | 2.19 (2.17-2.29) | 6.84 (3.31-9.66) | 3.26 (2.84-5.46) |
| Cubic | 90 ms | 0.01 % | 1139 (98.2-1395) | 1174 (105-1424) | 46.7 (40.3-214) | 93.0 (92.0-1325) | 97.0 (96.0-1340) | 47.9 (45.1-192) |
| Cubic | 90 ms | 0.1 % | 39.3 (38.6-395) | 42.9 (42.8-405) | 17.7 (16.4-18.4) | 396 (31.4-404) | 401 (34.4-410) | 16.0 (15.7-19.8) |
| Cubic | 90 ms | 1 % | 2.32 (2.15-6.50) | 21.6 (12.2-25.3) | 5.67 (4.25-5.67) | 6.45 (2.15-8.41) | 20.3 (12.3-55.5) | 4.25 |
| BBR | 36 ms | 0.01 % | 83.0 (81.0-249) | 169 (161-253) | 623 (607-690) | 74.0 (61.0-83.0) | 168 (168-171) | 639 (281-680) |
| BBR | 36 ms | 0.1 % | 34.0 (21.0-205) | 54.0 (36.0-208) | 640 (631-768) | 201 (0-233) | 204 (18.1-240) | 677 (266-796) |
| BBR | 36 ms | 1 % | 4.15 (1.00-21.1) | 25.1 (2.19-42.1) | 506 (455-513) | 5.57 (1.01-148) | 22.9 (9.05-211) | 91.3 (30.9-490) |
| BBR | 90 ms | 0.01 % | 127 (123-128) | 155 (147-157) | 1247 (1122-1482) | 115 (93.8-141) | 169 (139-170) | 1286 (1138-1968) |
| BBR | 90 ms | 0.1 % | 21.0 (9.44-63.0) | 71.5 (71.3-109) | 1404 (420-1558) | 41.4 (30.9-42.9) | 71.0 (69.3-83.0) | 1537 (1252-1586) |
| BBR | 90 ms | 1 % | 0 (0-71.0) | 52.3 (49.4-75.0) | 652 (119-796) | 58.0 (0-59.3) | 61.5 (1.20-78.0) | 810 (784-871) |

* **With BBR the ACK direction does not collapse here** (measured, 36
  runs of the two datagram configurations with loss): no ACK datagram
  waited more than 253 ms in QUIC's send buffer, and the ACK direction's
  congestion window ended at 31 KiB to 1.9 MiB. The collapse seen in
  other measurements of this carrier (a window of 15 to 27 KB, ACKs
  waiting 1 to 2 s) did not appear with smoltcp's ACKs and BBR in these
  cells.
* **With Cubic at 0.01 % loss the same thing happens in about half the
  runs** (measured: 7 of 12). In those runs the ACK direction's QUIC
  window grew to 87 to 134 KiB at most, against 220 to 440 KiB in the
  others; ACKs waited up to 0.25 to 0.41 s at 36 ms (4 of 6 runs) and 1.2
  to 1.4 s at 90 ms (3 of 6 runs), where the data direction stopped for
  up to 2.1 s and those runs averaged 6.1 to 8.6 against 9.5 MiB/s.
  Inferred: a random loss in the ACK direction's slow start left it with
  a window far smaller than the burst of ACKs that follows, and Cubic
  opens it slowly. The first version saw it in 3 of 12 runs; before the
  carrier fix of section 8 QUIC also dropped the oldest ACKs in such runs
  (26 000 to 29 000 per run, waits up to 12.9 s).
* **At 0.1 and 1 % with Cubic the ACK direction's window ends as small**
  (3 to 20 KiB, measured) but the data direction then carries 0.1 to 2
  MiB/s and sends few ACKs: they wait 2 to 39 ms (99th percentile, chosen;
  0.4 s in one run). With the 200 ms minimum RTO they wait 178 to 404 ms
  at 0.1 % in 5 of 6 runs: the spurious resends bring more ACKs.
* **So, the answer to whether the ACK direction collapses here** is no with
  BBR and yes with Cubic at 0.01 %, in about half the runs, with waits
  over a second at 90 ms (3 of 6 runs); not at higher loss, where there
  is too little data. In each case it followed a loss early in the ACK
  direction (inferred). A larger initial QUIC window was not tried under
  loss; without loss at 250 ms it shortened the ACK waits but not the
  transfer (section 13).

## 11. Link, length, size and direction

### DL: the link at 90 ms

100 Mbit/s, 10 Gbit/s and an unlimited link with the 4 MiB queue, and 1
Gbit/s with queues of 1 and 16 MiB (1 Gbit/s with 4 MiB: table DR); TCP
buffer 32 MiB:

    ... --set network.delay=45ms --set network.rate=10gbit --set network.queue=4MiB ... --set carrier.kind=datagram --set tcp.sack-recovery=true --set tcp.buffer=32MiB --repeat 3 --label DL-chosen-10g

| link | stream: MiB/s avg | timeouts | as is: MiB/s avg | timeouts | chosen: MiB/s avg | timeouts | resent MiB | TCP RTT p50 / p99 ms | CPU s/GiB |
|---|---|---|---|---|---|---|---|---|---|
| 100 Mbit/s, 4 MiB | 10.5 (10.5-10.5) | 0 | 9.14 (8.90-9.19) | 1 (1-2) | 8.44 (8.43-9.01) | 1 | 35.6 (26.5-36.0) | 458 / 5342 | 94.0 |
| 1 Gbit/s, 1 MiB | 79.8 (79.8-81.4) | 0 | 71.3 (58.9-72.0) | 1 (1-2) | 71.0 (68.8-71.2) | 1 | 44.4 (42.4-49.8) | 104 / 1234 | 20.7 |
| 1 Gbit/s, 4 MiB (DR) | 98.8 (98.4-99.1) | 0 | 66.5 (66.5-77.1) | 3 (2-3) | 91.7 (91.6-91.7) | 0 | 64.6 (64.3-64.9) | 108 / 424 | 20.4 |
| 1 Gbit/s, 16 MiB | 99.9 (99.9-100.0) | 0 | 76.0 (75.9-77.5) | 2 | 93.3 (93.3-93.3) | 0 | 53.1 (52.6-53.7) | 177 / 441 | 19.6 |
| 10 Gbit/s, 4 MiB | 272 (272-272) | 0 | 318 (318-318) | 0 | 317 (317-318) | 0 | 0 | 90.4 / 108 | 5.98 |
| unlimited | 271 (271-271) | 0 | 317 (317-317) | 0 | 317 (317-318) | 0 | 0 | 90.4 / 110 | 4.84 |

Measured with the fix of section 3 (the stream carrier's runs are those of
the first version; the defect did not touch it). TCP RTT and CPU are the
chosen configuration's. The stream carrier's TCP RTT p50 / p99: 2619 /
3468 ms at 100 Mbit/s, 334 / 1186 with the 1 MiB queue, 269 / 1053 with
16 MiB, 92 / 327 at 10 Gbit/s; its CPU 62.4, 17.2, 16.5 and 4.9 s/GiB. The
CPU per GiB at 100 Mbit/s is high on every carrier because the process's
fixed cost per second is spread over few bytes.

* **At 100 Mbit/s the steady rate is the link's on every carrier**
  (measured: 10.8 to 11.1 MiB/s of payload in the last seconds), but the
  datagram carriers lose 2 to 4 s to the starting burst: 32 MiB offered
  at once to a 4 MiB queue at 100 Mbit/s. Chosen: 8.44 MiB/s on average
  against 10.5 for the stream, one timeout per run, and in two of three
  runs it was spurious (9 200 to 9 400 duplicate segments): TCP's RTT
  samples reach 5 s in the recovery (99th percentile), segments above a
  hole are acknowledged only when it is filled. The stream carrier's TCP
  sees 2.6 s in the median instead: its whole window waits in QUIC's
  stream.
* **At 10 Gbit/s and without a rate limit the datagram carriers are
  faster than the stream** (measured): 355 MiB/s from the third second on
  in every run of both datagram configurations, against 302 for the
  stream; 317 against 272 on average. Nothing was lost or resent, the
  receiving host dropped nothing, and TCP's RTT stayed at 90 to 110 ms.
  355 MiB/s is TCP's window: 32 MiB per 90 ms round trip (inferred from
  the figures). What holds the stream carrier at 302 was not examined.
  The stream carrier needs less CPU per GiB (4.3 to 4.9 against 4.8 to
  6.0 s/GiB). *The first version of this document reported the opposite*
  (the receiving host overrun, chosen at 192 MiB/s and falling, as is at
  115 with 4 to 5 timeouts): that was the defect of section 3.
* **A small queue at the bottleneck** (1 MiB, 1 Gbit/s): every
  configuration is slower than with 4 MiB (stream 79.8, chosen 71.0, as is
  71.3 MiB/s); chosen has one timeout in every run (a gap of 1.1 s; a lost
  retransmission, inferred), and the 1 MiB queue keeps TCP's RTT short in
  the median (104 ms, against the stream's 334); the 99th percentile is
  the timeout's recovery (127 to 1 596 ms).
* **A large queue** (16 MiB, 134 ms at 1 Gbit/s) holds more of the
  burst: 6 749 datagrams lost in it against 20 867 with 4 MiB (measured),
  chosen 93.3 MiB/s against 99.9 for the stream and 76.0 as is; TCP's RTT
  is then the queue's (177 ms median for the datagram carriers, 269 for
  the stream).

### DX: 60 s transfers

    ... --set network.delay=18ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --set transfer.0.duration=60s --repeat 3 --label DX-chosen-r36

With the fix of the tool described below:

| cell | MiB/s avg | steady (last 30 s) | MiB/s per 10 s (first run) | timeouts | resent MiB | TCP RTT p50 / p99 ms | CPU s/GiB |
|---|---|---|---|---|---|---|---|
| stream, 36 ms | 110 (110-110) | 110 | 107, 110, 110, 110, 110, 110 | 0 | 0 | 269 / 285 | 16.5 |
| as is, 36 ms | 99.0 (98.2-99.0) | 103 (101-105) | 69, 109, 106, 100, 100, 109 | 4 | 98.7 (98.6-98.7) | 71.3 / 80.3 | 18.7 |
| chosen, 36 ms | 107 (107-107) | 108 | 102, 108, 108, 108, 108, 108 | 0 | 37.8 (37.7-38.1) | 72.7 / 80.3 | 19.2 |
| stream, 90 ms | 108 (108-108) | 110 | 97, 110, 110, 110, 110, 109 | 0 | 0 | 269 / 369 | 16.6 |
| as is, 90 ms | 95.4 (95.4-97.6) | 99.6 | 57, 108, 108, 95, 108, 95 | 5 (4-5) | 144 (112-146) | 124 / 134 | 19.6 |
| chosen, 90 ms | 105 (105-105) | 108 | 88, 108, 108, 108, 108, 107 | 0 | 64.3 (64.0-65.0) | 122 / 154 | 19.3 |

Before the fix (the same cells; the runs of the first version of this
document):

| cell | MiB/s avg | steady (last 30 s) | MiB/s per 10 s (first run) | CPU s/GiB |
|---|---|---|---|---|
| as is, 36 ms | 74.4 (71.7-75.4) | 61.3 (57.5-62.7) | 80, 108, 86, 67, 47, 58 | 25.5 |
| chosen, 36 ms | 80.2 (79.6-82.2) | 63.4 (61.0-66.8) | 103, 103, 89, 71, 59, 53 | 25.4 |
| as is, 90 ms | 68.9 (65.5-70.3) | 58.7 (57.6-58.8) | 56, 98, 95, 60, 58, 55 | 26.1 |
| chosen, 90 ms | 73.9 (72.5-76.6) | 58.1 (55.6-62.0) | 87, 105, 77, 65, 53, 48 | 26.4 |

The stream carrier's cells were the same before (110 and 108 MiB/s).

Cell `DX-chosen-r36-t4`, chosen at 36 ms with 4 tokio worker threads
instead of 2: 106 (105-106) MiB/s on average, 108 steady, one timeout in
each run (46.7 MiB resent); before the fix 80.5 and 77.8 MiB/s (two runs).

* **Over 60 s chosen holds the link's rate** (measured, all six runs at
  36 and 90 ms): 105 to 107 MiB/s on average and 108 steady, flat from the second 10 s
  to the end; the first 10 s hold the starting burst, as in the 12 s
  tables. The stream carrier gives 108 to 110: its QUIC packets are
  larger (1 452 bytes against datagrams of 1 161-byte IP packets; the 2 %
  difference is inferred from that). No timeout; most of the resent bytes
  are the starting burst's. As is reaches 95 to 99 MiB/s with 4 to 5
  timeouts per run, and its rate also dips later in the run.
* **The decline was the tool's own cost, not TCP's, QUIC's or the
  carrier's** (measured): every round of a node's loop checked its
  carriers for an error through the carrier's statistics function, and
  since the ledger of section 2 samples the datagram carriers every
  millisecond that function also summarised every sample taken so far:
  two passes and two sorts over a list that grows by 1 000 samples a
  second per link. A round's cost grew with the run's length. The stream
  carrier has no samples, so its statistics stayed cheap and it did not
  decline. The fix: the loop reads only the carrier's error; the summary
  is made once, at the end of the run.
* **How it was found** (measured; one 60 s run of chosen at 36 ms for
  each step). The per-second series (`run.series`, new; README) showed
  the two worker threads busy 93 to 96 % from the second second to the
  end while the rate fell; the rounds of the sending node's loop fell
  from 11 900 a second at 2 s to 900 at 50 s, the receiving node's from
  28 800 to 1 300, and with them the receiver's ACKs, from 23 700 to 480
  a second. QUIC had data and window but did not send them: its datagram
  send buffer was full the whole run and its window 5.7 to 8.1 MB, but it
  sent 102 000 packets a second at 2 s and 52 000 at 50 s, about 2.4 MB
  in flight by then (rate times RTT; noq does not report it), and it lost
  packets only in the starting burst and twice later (97 and 554). TCP
  was not the limit either: its send buffer full, the peer's window 32
  MiB, retransmissions only for those two losses. The parts of the loop's
  rounds the series timed (packets in, the workload, packets out, the
  sniffer included) took 7 % of a core at most and 2 to 3 % most of the
  run; the error check sat between those parts and was not timed. A
  sampling profile of the same run (a scratch build with frame pointers,
  the process's CPU sampled every 2 ms) then found it: the statistics
  function took 72 % of all samples at 1 to 3 s, 88 % at 4 to 14 s and
  92 % at 46 to 56 s, while the share of QUIC's connection drivers fell
  from 10 to 5 and 3 %.
* **It also changed what TCP and QUIC did** (measured, chosen at 36 ms,
  one 60 s run before and after): with short rounds the receiver
  acknowledges every second segment instead of every 31st (one ACK per
  round), TCP's RTT p99 is 80 against 115 ms, datagrams wait 9 against
  48 ms in QUIC's send buffer (99th percentile) and 1 against 52 ms in
  the ACK direction, and the process needs 19.4 against 25.8 s of CPU
  per GiB (the tokio threads 14.6 against 24.0). In the table's six
  chosen runs neither the receiving host nor the receiving QUIC dropped a
  packet; before the fix they dropped 360 to 3 858 and 41 to 2 871 per
  run. Section 3 lists what the defect changed in the other tables, all
  measured again.
* **Ruled out on the way** (measured): the sequence space (the sequence
  numbers wrapped at 35 s in the series run, more than 10 s after the
  decline had begun, with no change at the wrap; the sniffer's comparisons
  are modulo 2^32); the volume (at 100 Mbit/s, 0.7 GB in 60 s, the rate
  held 11 MiB/s for 37 s and then fell to 9, while the receiving node's
  loop was busy all 60 s and the process used 1.5 cores, 154 s/GiB). Not
  needed once the profile had found the cause: QUIC datagrams without
  TCP, a second connection after the decline, the other noq version.

### DS: the time to deliver a size

One transfer of 1 MiB to 1 GiB (`transfer.0.amount`), seconds from the
connect until the last byte arrived (`deliver_s`), and the average over
that time:

    ... --set network.delay=45ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --set transfer.0.amount=100MiB --set transfer.0.duration=60s --repeat 3 --label DS-chosen-100MiB-r90

Measured with the fix of section 3 (the stream carrier's runs are those
of the first version).

| size | RTT | stream: s | MiB/s | chosen: s | MiB/s | resent MiB | CPU s/GiB, stream / chosen |
|---|---|---|---|---|---|---|---|
| 1 MiB | 36 ms | 0.32 | 2.94 | 0.32 | 2.96 | 0 |  |
| 10 MiB | 36 ms | 0.46 | 20.7 | 0.46 | 20.7 | 0 |  |
| 100 MiB | 36 ms | 1.28 (1.27-1.28) | 77.1 | 1.45 (1.43-1.53) | 68.2 | 25.6 (23.7-38.9) | 16.2 / 22.6 |
| 1 GiB | 36 ms | 9.61 (9.61-9.62) | 106 | 9.90 (9.90-10.1) | 103 | 25.1 (24.7-38.1) | 16.4 / 18.8 |
| 1 MiB | 90 ms | 0.77 | 1.22 | 0.77 (0.76-0.77) | 1.22 | 0 |  |
| 10 MiB | 90 ms | 1.12 (1.11-1.12) | 8.58 | 1.11 (1.11-1.12) | 8.57 | 0 |  |
| 100 MiB | 90 ms | 2.09 (2.08-2.12) | 46.7 | 2.58 (2.56-2.58) | 38.1 | 49.3 (49.2-49.4) | 17.7 / 29.7 |
| 1 GiB | 90 ms | 10.5 | 97.3 | 11.3 | 90.4 | 65.0 (62.8-65.2) | 16.6 / 20.5 |

No timeout in any run; all complete.

* **Up to 10 MiB the carriers are the same** (measured: 0.32 and 0.46 s at
  36 ms, 0.77 and 1.11 s at 90 ms): QUIC's slow start from its initial
  window decides, and a 32 MiB window never fills; nothing is lost.
* **From 100 MiB the starting burst costs time** (measured): 0.17 s more
  at 36 ms and 0.49 s at 90 ms for 100 MiB, 0.3 and 0.8 s for 1 GiB. At
  90 ms half of a 100 MiB transfer is sent twice (49 MiB resent), which is
  also why its CPU per GiB is 30 against 18 s/GiB. A path-sized buffer
  would cut it (sections 4 and 5; not measured for sizes).

### DA: download, upload and the delayed ACK

90 ms, 32 MiB. *Download*: the connecting node receives (the provider
sends); *upload* is every other table. The delayed ACK is 10 ms in every
other table (smoltcp's default); here also off and 40 ms:

    ... --set network.delay=45ms ... --set tcp.sack-recovery=true --set tcp.buffer=32MiB --set tcp.ack-delay=40ms --repeat 3 --label DA-chosen-ack40ms

Measured with the fix of section 3 (the stream carrier's runs are those
of the first version).

| cell | MiB/s avg | steady | timeouts | resent MiB | link drops | ACKs sent | TCP RTT p50 / p99 ms | ACK wait in QUIC p99 ms |
|---|---|---|---|---|---|---|---|---|
| stream, upload | 99.2 (99.0-99.2) | 111 | 0 | 0 | 16 753 (QUIC's) | 421 068 | 269 / 1053 | n/a |
| stream, download | 98.3 (98.2-98.4) | 111 | 0 | 0 | 16 511 (QUIC's) | 417 766 | 269 / 1163 | n/a |
| chosen, upload | 91.8 (91.8-92.0) | 108 | 0 | 64.6 (64.5-64.7) | 20 585 | 567 303 | 108 / 441 | 6.00 (4.03-6.07) |
| chosen, download | 91.4 (91.3-91.4) | 108 | 0 | 64.8 (64.7-65.2) | 20 678 | 564 877 | 108 / 432 | 4.98 (2.99-8.59) |
| chosen, delayed ACK off | 90.8 (87.8-90.8) | 104 (104-106) | 0 | 54.7 (53.5-64.9) | 14 099 | 1 024 718 | 104 / 361 | 62.0 (41.0-66.0) |
| chosen, delayed ACK 40 ms | 91.8 (91.5-91.8) | 108 | 0 | 64.3 (63.0-64.4) | 20 315 | 567 195 | 108 / 432 | 6.00 (4.92-8.00) |

*ACKs sent*: segments without data from the receiver (median run).

* **Download and upload are the same** on both carriers (measured: 98.3
  against 99.2 MiB/s for the stream, 91.4 against 91.8 for chosen): the
  carrier and the simulated pair are symmetric, and which end connected
  does not matter to TCP.
* **The delayed ACK changes the ACK count, not the rate** (measured: 90.8
  to 91.8 MiB/s). With it, at 10 or 40 ms alike, the receiver sends one
  ACK per 1.9 data segments (567 000 per run); without it one per 1.1
  (1 025 000), and those ACKs wait longer in QUIC's send buffer (62
  against 6 ms, 99th percentile). The same count at 10 and 40 ms means
  smoltcp acknowledges every second segment before either timer runs out
  (inferred from the counts). The stream carrier's receiver sends one ACK
  per 2.1 segments. *The first version counted one ACK per nine segments*
  (121 000 per run) with every setting: with the defect of section 3 the
  receiver answered once per round of its loop, and the rounds were long.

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
* at 250 ms, where the first version of this document found the ACK
  direction falling behind (section 4): a delayed ACK of 40 ms (fewer
  ACKs), QUIC's initial window at 1 MB instead of 12 kB
  (`quic.initial-window=1000000`, both directions start faster), BBR;
* at 5 ms, where the 32 MiB buffer times out (section 4): a minimum RTO
  of 200 ms.

    ... --set network.delay=45ms ... --set tcp.cc=cubic --repeat 3 --label DY-chosen-tcubic

Measured with the fix of section 3; the rows marked DR are table DR's.

| cell | MiB/s avg | steady | ramp-up s | timeouts | resent MiB | link drops | dropped by TCP, at most | TCP RTT p50 / p99 ms | CPU s/GiB |
|---|---|---|---|---|---|---|---|---|---|
| chosen, 90 ms (DR) | 91.7 (91.6-91.7) | 108 | 3.3 | 0 | 64.6 (64.3-64.9) | 20 867 | 39 381 | 108 / 424 | 20.4 |
| QUIC's BBR | 58.1 (57.4-62.3) | 67.8 (67.7-72.3) | 2.7 | 1 (0-1) | 45.8 (31.9-98.6) | 19 892 | 19 169 | 108 / 537 | 21.6 |
| smoltcp's Reno | 60.1 (60.0-60.2) | 108 | 6.5 | 1 | 20.0 | 6 287 | 12 444 | 94.0 / 110 | 21.2 |
| smoltcp's Cubic | 30.2 (29.9-32.9) | 47.7 (45.9-50.9) | 2.5 | 2 | 33.9 (33.7-33.9) | 6 857 | 24 867 | 90.4 / 119 | 24.6 |
| chosen, 250 ms (DR) | 70.8 (63.5-71.2) | 108 (92.2-109) | 5.2 | 0 | 29.3 (29.2-57.7) | 877 | 26 981 | 274 / 354 | 19.7 |
| 250 ms, delayed ACK 40 ms | 66.2 (65.9-71.3) | 101 (101-109) | 5.1 | 0 | 56.0 (28.9-56.0) | 1 049 | 50 841 | 279 / 830 | 20.9 |
| 250 ms, QUIC initial window 1 MB | 71.8 (70.6-73.2) | 85.4 (84.3-87.0) | 2.4 | 0 | 58.0 (57.8-58.3) | 1 888 | 52 501 | 274 / 424 | 22.2 |
| 250 ms, QUIC's BBR | 17.6 (13.7-17.9) | 18.7 (16.1-23.7) | 2.8 | 2 (2-3) | 130 (113-140) | 46 627 | 66 324 | 537 / 2317 | 47.4 |
| chosen, 5 ms (DR) | 101 (100-101) | 109 | 1.6 | 1 | 20.7 (19.3-27.4) | 5 834 | 13 457 | 42.6 / 973 | 17.3 |
| 5 ms, minimum RTO 200 ms | 107 (107-108) | 109 | 0.8 | 1 | 22.6 (19.6-26.1) | 5 546 | 13 375 | 42.6 / 122 | 17.2 |

The ACK direction in the same cells (ACK datagrams' wait in QUIC's send
buffer, 99th percentile and largest, ms; the ACK direction's QUIC
congestion window at the end, KiB):

| cell | ACK wait p99 | max | ACK cwnd KiB |
|---|---|---|---|
| chosen, 90 ms (DR) | 6.92 (4.00-7.01) | 41.2 (40.2-41.3) | 783 (758-785) |
| QUIC's BBR, 90 ms | 6.97 (4.71-35.9) | 18.8 (18.1-56.1) | 1097 (921-1357) |
| chosen, 250 ms (DR) | 47.0 (42.5-76.9) | 53.0 (51.1-79.0) | 1289 (1286-1367) |
| 250 ms, delayed ACK 40 ms | 48.0 (47.0-51.0) | 57.0 (53.2-59.0) | 1423 (1255-1425) |
| 250 ms, QUIC initial window 1 MB | 7.07 (2.00-11.0) | 33.0 (23.0-36.9) | 1625 (1590-1653) |
| 250 ms, QUIC's BBR | 127 (11.6-131) | 131 (77.0-171) | 2110 (1989-2160) |

* **Nothing here removes the burst without a cost elsewhere** (measured).
  smoltcp's own Reno or Cubic on top of the carrier's back-pressure cuts
  the link's drops by three (6 287 and 6 857 against 20 867) but each
  still times out in the starting burst, Reno once and Cubic twice per run
  (the receiving TCP still drops up to 12 000 and 25 000 segments it
  cannot hold), after which slow start begins again and grows by round
  trips that include QUIC's queue (inferred). Reno then reaches the link's
  rate (106 to 108 MiB/s from the seventh second) and averages 60.1 against 91.7;
  Cubic reaches it only after 10 s (30.2 on average). QUIC's BBR on the
  clean path is slower than Cubic (58.1 against 91.7, one timeout in two
  of three runs): its start-up overfills the queue as well (19 892 drops)
  and its steady rate stays at 68.
* **A path-sized TCP buffer remains the remedy** (sections 4 and 5): 1 276
  link drops at 90 ms, 95.2 MiB/s, and no extra machinery.
* **At 250 ms nothing here helps** (measured): chosen reaches the link's
  rate as it is (section 4), and its ACKs wait 47 ms (99th percentile).
  QUIC's initial window at 1 MB shortens that wait to 7 ms and the ramp-up
  from 5.2 to 2.4 s, but the average stays where it was (71.8 against
  70.8 MiB/s): in every run the rate fell for a second or two at 8 to 9 s
  and stayed at 86 MiB/s after it (not examined). A delayed ACK of 40
  ms changes nothing (66.2 MiB/s, ACKs wait 48 ms): smoltcp sends as many
  ACKs with it (section 11). QUIC's BBR at 250 ms is the worst cell of the
  table (17.6 MiB/s, 46 627 link drops, 2 to 3 timeouts). *The first
  version of this document found the ACK direction the limit at 250 ms and
  QUIC's initial window its cause* (ACK waits of 371 ms, 50.7 against 63.7
  MiB/s): that was the defect of section 3.
* **At 5 ms a minimum RTO of 200 ms turns the 1 s gap into 0.26 s**
  (measured: 107 against 101 MiB/s, longest gap 263 against 1 020 ms),
  where the 32 MiB buffer is 20 times the path. With a path-sized buffer
  there is no timeout to shorten (section 4). Under loss with Cubic the
  same bound makes spurious timeouts (section 7).

**The ACK direction under loss and with BBR** is in section 10: no
collapse with BBR; with Cubic and 0.01 % loss the ACK direction's window
stayed small in 7 of 12 runs, and in 3 of them ACKs waited 1.2 to 1.4 s.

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
* visibility: bytes in flight, pacing and the app-limited state of a
  path (noq's path statistics give the window and the RTT, not what is in
  flight; the series of section 11 could only infer it).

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
* QUIC's datagram send buffer at 256 KiB (section 8); the carrier
  queue's size matters little;
* read datagrams as fast as they come, or give the reader's back-pressure
  a way back to the sender (section 8): QUIC drops what the reader does not
  take, and TCP without congestion control does not slow down;
* the settings of section 12, set on the endpoint (no peer needs to
  agree);
* keep the per-packet and per-round work of the carrier constant over a
  connection's life: the 60 s decline of section 11 was a statistics call
  in every round of the stack's loop whose cost grew with the run's
  length (fixed in the tool).

## 15. Remaining weaknesses

* **CPU per byte** (measured): the datagram carrier needs more CPU per
  GiB than the stream carrier, 17 to 21 against 16 to 17 s/GiB at 1
  Gbit/s (table DR) and 4.8 to 6.0 against 4.3 to 4.9 at 10 Gbit/s
  (table DL): one QUIC datagram and one smoltcp segment per 1121 bytes of
  payload. In these runs it was not the limit; at 10 Gbit/s TCP's window
  was (section 11). The first version of this document found the
  receiving host overrun at 10 Gbit/s; that was the defect of section 3.
* **QUIC's controller decides the rate under random loss** (measured, as
  for the stream carrier in `tcp-over-quic-results.md`): with Cubic, 0.1 %
  loss gives 0.8 to 1.1 MiB/s at 90 ms on either carrier. On the datagram carrier
  TCP's window then waits seconds in QUIC's datagram send buffer and
  smoltcp's timeouts fire for data that is not lost.
* **The starting burst**: without a controller, smoltcp sends its whole
  window at once; the path's queue drops what does not fit, the receiver's
  out-of-order ranges drop more, and the patch resends both. It costs
  resent bytes, a slower ramp-up and now and then a timeout (a lost
  retransmission the patch does not track, inferred; sections 5 and 7). A
  path-sized buffer is the only cheap remedy; golem-p2p does not know the
  path's queue.
* **A slow receiver** makes QUIC drop datagrams that TCP without a
  controller then resends at full speed (section 8).
* **The ACK direction** (section 10): with Cubic and 0.01 % loss, 7
  of 12 runs had a small ACK window after a loss early in the ACK
  direction, and in 3 of them (at 90 ms) ACKs waited 1.2 to 1.4 s;
  nothing here was tried against it. (At 250 ms without loss it is not a
  limit, section 13.)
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
* QUIC's `max_udp_payload_size` above 1472 bytes, and datagram send
  buffers limited by time (neither exists in the libraries).
