# smoltcp 0.8.1 against 0.14: TCP over QUIC on the simulator

Status: measurements, 2026-12-14. Step 7 of `tcp-over-quic-proposal.md`:
the cases of `tcp-over-quic-results.md` again with the TCP stack that
yagna's VPN ships, smoltcp 0.8.1 (the crates.io package `ya-smoltcp` 0.1.0),
next to smoltcp 0.14.0, as the evidence for item 5 of the proposal (moving
the VPN to current smoltcp). Same tool, method and conditions as the
results document; every 0.8.1 cell stands next to the published 0.14 cell
of the same id. *Measured* marks what the runs show, *inferred* what is
explained from the code and consistent with the runs but not tested by a
run of its own.

## Summary

* **On the stream carrier the version makes no difference** (measured):
  in tables A, D, E, F and G and the stream columns of B, 0.8.1 gives
  0.14's rate, fairness, answer times, CPU per GiB and peak memory within
  the spread of the runs. **QUIC's repair never made 0.8.1 retransmit**:
  no retransmission, fast retransmit or timeout in 195 stream runs of
  tables A to D, F and G, with large and with default windows, at 0.01 to
  1 % loss and with bursty loss (sections 4, 5). The only timeouts on the
  stream came without any loss, once at the start of each run of table
  E's exchange, where ACKs queue behind data on a shared stream; 0.14
  timed out there too, in two of six runs (section 8).
* **A queue that drops in front of the stream favours 0.8.1** (measured;
  tables B and C): faster in 16 of 21 cells, by up to 70 times, because
  its go-back-N fast retransmit goes out at once when the whole window is
  in flight and its timeout follows the round trip down to 10 ms, where
  0.14 waits at least a second and doubles. The VPN as shipped has such a
  queue (1024 frames per peer).
* **0.8.1 has three defects that upstream fixed long ago** (measured;
  the causes from the code, isolated with mixed pairs and patched builds,
  sections 4, 5, 10 and 12). On the datagram carrier its receiver drops
  the next expected segment once it holds 31 out-of-order ranges (fixed
  in 0.9.0), so it stalls with 16 to 64 MiB windows behind the link (28 to
  178 MiB in a run against 809 to 943); and its sender holds every
  retransmission back while it has new data to send (changed in 0.14.0),
  so under QUIC's Cubic at 1 % loss (0.1 % at 90 ms) it never
  retransmits. Behind a dropping queue its timer stops with data still
  outstanding (fixed in 0.9 to 0.13); with that fix ported the longest
  gaps there shrank from 1.1 to 2.6 s to 0.3 to 0.6 s in five of nine
  cells.
  With upstream's three changes ported to 0.8.1 (diffs in
  `smoltcp-experiments/patches/`), it works on the datagram carrier:
  0.14's rate in table A, above it under BBR in table B, at the price of
  five to nine times as much retransmission there.
* **The VPN as shipped**: the replica gives the real upload (13.8 MiB/s
  at 36 ms against 14.3 to 14.5 measured): 512 KiB, the send budget, per
  round trip, on 0.8.1 and on 0.14 alike (5.55 and 3.33 MiB/s at 90 and
  150 ms). The real download (6.5 MiB/s) is reproduced with the VM's
  sender on 0.14 with Cubic: 6.60 MiB/s, set by drops at the provider's
  queue of 1024 frames (section 11).
* **The fork** `ya-smoltcp` 0.1.0 is smoltcp 0.8.1 with one fix (a SACK
  overflow), which upstream has had since 0.13.1; its unpublished timer
  fix is in 0.14 as well (section 3).
* **An upgrade** touches 38 lines in three yagna files and 164 in
  `ya-relay-stack` (outside tests), whose interface code needs reworking
  for 0.14's ownership model (section 14).
* **Judgement** (section 16): the smoltcp version is not what limits the
  VPN today; the push queue that drops frames is where the versions part,
  and there 0.14's one-second minimum timeout would hurt. Stop dropping
  frames in front of the stream first; then move to 0.14, which removes
  0.8.1's defects for any lossy path, when `ya-relay-stack` is reworked or
  a lossy carrier is planned.

## 1. Method

**The same runs as before, on the other stack.** Every cell here is a
cell of `tcp-over-quic-results.md` with `--set tcp.stack=0.8.1` added: the
same scenario, network, QUIC settings, carrier, TCP buffers and workload,
and the same tool, now able to run a node on either version. Its id is
`V081-` and the id of the 0.14 cell, which the tables quote next to it
(*0.14* below is always the published figure, unless a table says
otherwise). smoltcp 0.8.1 has no congestion control, so only the cells
with `tcp.cc` `none` exist on 0.8.1.

**How a 0.8.1 node is driven.** Both versions are linked into one binary
(0.8.1 under the name `smoltcp_081`). A node's loop and workload are the
same code for both (`smoltcp-experiments/src/router.rs`): each round takes
in every packet that arrived, lets the workload move data, then sends, and
sleeps until a packet, room in the carrier queue, smoltcp's next timer or a
workload deadline. smoltcp 0.8.1's `Interface` owns its device and its
sockets, so a 0.8.1 node has one interface per peer and lane (0.14: one
interface, a socket set per peer and lane); back-pressure stays per peer.
0.8.1 has one `poll` that takes in packets and sends; for the first step of
a round it is polled with a device that hands out the arrived packets and
the reply token of each, and refuses every other transmit token, so the
sockets send nothing else before the workload has run. smoltcp 0.8.1
changes a socket's state only after its packet was taken, so a refused
token changes nothing, except that a retransmission timer that expired
rewinds the socket in this step instead of the next one of the same round.
0.8.1 receives each packet as a mutable buffer, so a 0.8.1 node copies each
received packet once (0.14 reads it in place). The 0.14 path is unchanged:
the same smoltcp calls in the same order (the control cells below
reproduce the published figures, except two whose outcome varies between
runs of the same binary, section 4).

**What TCP did, read from the packets.** As for 0.14, the counters come from
the TCP headers at each device, classified with the rules of the sending
node's version. Each rule against the 0.8.1 code (`src/socket/tcp.rs` of
`ya-smoltcp` 0.1.0):

| Rule of the sniffer | 0.14 | 0.8.1 |
|---|---|---|
| Duplicate ACK: no data, the same acknowledgement as the last ACK, below the highest sequence sent since the last rewind | and the same window | **differs**: no window check, so a pure window update counts |
| Fast retransmit: a retransmission of the first unacknowledged segment within 100 ms of the third duplicate ACK | resends one segment; sending goes on from the highest sequence | **differs**: 0.8.1 rewinds and sends everything again (go-back-N), as after a timeout; the sniffer rewinds too |
| Missed fast retransmit: a third duplicate ACK not followed by a fast retransmit within 100 ms | 0.14 drops a fast retransmit the device refuses | **differs in cause**: 0.8.1 keeps it through a refused token, but sends it only once nothing new can be sent, and replaces it by the retransmission timer if it sent new data and then has nothing more to send. A fast retransmit that comes later than 100 ms is counted as a timeout and a missed fast retransmit |
| Timeout: any other retransmission of the first unacknowledged segment | go-back-N | the same |
| RTO, emulated from the same RTT samples (one timed segment at a time, none during a retransmission) | 1 s to 60 s, doubling | **differs**: 0.8.1's estimator (section 2): 700 ms before the first sample, 10 ms to 10 s, no doubling; the RTT estimate doubles after three retransmissions without a sample |
| Keep-alive and zero-window probes | none in these runs (keep-alive off, no zero window in a 0.14 cell) | the same: keep-alive off; 0.8.1 has no zero-window probes. A keep-alive probe (one byte below the acknowledged sequence) would count as a retransmission |

The 100 ms window is kept for both versions, so the counts compare; a
`sniffer_rules_of_081` unit test pins the 0.8.1 rules.

**Conditions.** As in the results document: one run at a time, 2 tokio
worker threads for all nodes (`run.threads=2`) plus 2 simulator threads,
the process pinned to `taskset -c 0,2,4,6,8,10,12,14`, simulator spin 0,
three runs of 12 s per cell, medians with the range in brackets. As in
the results document, *steady*, *average* and the stall counts run up to
the transfer's end or **the last byte delivered, whichever is earlier**: a
transfer that stops delivering early (several 0.8.1 datagram cells) keeps
the rate of its first second as its "steady" rate. Where that happens the
tables also give the MiB delivered and the time of the last byte (which
can fall in the 5 s grace after the 12 s transfer). Builds and short
probes of this work ran on other cores of the machine at times during
the runs; one 0.14 cell of each table was run again in the same session
as a control (below), and no run lost packets to the simulator falling
behind (`valid`, every run). Runs in which the simulator released packets late
by more than 2.5 ms at the 99.9th percentile (the most seen in the
published runs) were set aside and their cells run again: six cells of
tables VA, VB and VT, one or two such runs each. The measurements took
2 h 55 min; nothing was cut.

**Builds.** *Shipped* and *patched* as in the results document (the
patched one with noq 1.6.0 and noq-proto's gap limit raised, for stream
windows above about 2 MiB), built from this repository with the changes of
this work. *Timer fix*: the same two with `ya-smoltcp` replaced by the
fork's branch `ya-smoltcp-timer-fix` (section 3). *Assembler fix* and *all
three*: `ya-smoltcp` 0.1.0 with ports of upstream fixes applied (section
12). Each in a copy of the repository with a `[patch.crates-io]` entry; the
diffs and build notes are in `smoltcp-experiments/patches/`.

**Versions.** golem-p2p at commit f576d98 plus the changes of this work,
iroh 1.5.0 (golemfactory fork at 4ad24ac), global-net-simulator a7084de,
smoltcp 0.14.0 (the fork pinned in `smoltcp-experiments/Cargo.toml`, at
cbfe05f), `ya-smoltcp` 0.1.0 from crates.io, Rust 1.96.0, release build.
(cbfe05f is the 0.14.0 release: crates.io's package was published from
it, with the same sources; the tools now take it from crates.io.)
Same machine as the results document (13th Gen Intel Core i9-13900,
Linux 7.0).

**Repetition.** `smoltcp-experiments/matrix.py` has every cell: tables
`VA` to `VG` (the 0.8.1 cells of tables A to G, and the controls), `VBW`
(the stream carrier with default windows), `VM` (mixed pairs), `VS` (the
VPN's settings), `VT` (timer fix), `VAF` (assembler fix) and `VFX` (all
three fixes), run as for the results document:

    python3 smoltcp-experiments/matrix.py run VB results-VB.jsonl \
        --cpus 0,2,4,6,8,10,12,14 --bin shipped=PATH --bin patched=PATH \
        --bin shipped-timerfix=PATH --bin patched-timerfix=PATH \
        --bin shipped-asmfix=PATH --bin patched-asmfix=PATH \
        --bin shipped-fixes=PATH --bin patched-fixes=PATH
    python3 smoltcp-experiments/matrix.py summary results-VB.jsonl steady avg retx rto

**Control cells** (0.14, published against run again in this session,
steady and average MiB/s):

| 0.14 cell run again | steady published | steady now | avg published | avg now |
|---|---|---|---|---|
| `A-stream-def-1g-r90-bm` | 11.4 (11.3-11.4) | 11.4 | 10.6 | 10.7 |
| `A-stream-large-1g-r150-bm` | 87.9 (87.4-88.4) | 88.1 (87.2-111) | 73.3 | 73.4 |
| `A-datagram-def-unl-r90-bm` | 13.2 | 13.2 | 12.4 | 12.4 |
| `B-stream-qbbr-tnone-r90-l0.1` | 64.2 (64.0-72.0) | 65.4 (55.8-71.6) | 59.6 | 60.2 |
| `C-drop1024-qcubic-tnone-l0.1` | 0.25 (0.21-0.26) | 0.24 (0.21-0.25) | 0.34 | 0.34 |
| `D-stream-n4-l0` | 111 | 111 | 99.5 | 99.6 |
| `E-fanin-up-def` | 45.2 | 45.2 (45.2-45.3) | 42.4 | 42.4 |
| `F-stream-def` | 11.3 (11.3-11.4) | 11.4 (11.3-11.4) | 10.8 | 10.8 |
| `G-mtu1500-1g` | 111 | 111 | 98.8 | 98.8 |

## 2. What smoltcp 0.8.1 can do

From the sources of `ya-smoltcp` 0.1.0 (`src/socket/tcp.rs`,
`src/iface/interface.rs`, `src/storage/assembler.rs`) and of the smoltcp
0.14.0 the tool pins; *measured* where a table below shows it.

| | smoltcp 0.8.1 (`ya-smoltcp` 0.1.0) | smoltcp 0.14.0 |
|---|---|---|
| Window scaling | yes: shift = bits of the receive buffer's size - 16, so the advertised window covers the whole buffer | the same |
| Largest buffer | receive buffer at most 1 GiB (a larger one panics), send buffer unlimited; 64 MiB measured (table A) | the same |
| MSS | IP MTU - 40, sent in the SYN; 536 if the peer sends none. An MTU of 65535 gives an MSS of 65495 (measured, table G) | the same |
| Buffers | allocated by the caller, in full, when the socket is created | the same |
| Delayed ACK | 10 ms by default (`set_ack_delay`); at the latest every second segment received | 10 ms; at the latest when more than one MSS is unacknowledged |
| Window updates | an ACK as soon as the window grew at all (after the delayed ACK) | only when the window at least doubles |
| Nagle | on by default (`set_nagle_enabled`) | the same |
| SACK | the receiver offers SACK and, if the peer agrees, sends one SACK block per ACK while it holds data out of order; the sender ignores SACK | the same |
| Out-of-order ranges kept by the receiver | 31 (32 slots with `std` or `alloc`, one of them for the free space at the end). When all are in use, a segment that needs another range is dropped, **the next expected one included** unless it reaches the first range (measured on the crate, section 4; fixed upstream in 0.9.0, 8bd28ab) | 4 (a Cargo feature raises it to 32); the next expected segment is always taken |
| Congestion control | none | none by default; Reno and Cubic as Cargo features |
| Duplicate ACK | no data, the same acknowledgement as the last ACK, data outstanding | the same, and the same window |
| Fast retransmit | at the third duplicate ACK; rewinds and sends everything from the first unacknowledged byte again (go-back-N), but only once the socket has nothing new to send; if it then sends new data and has nothing more to send, the retransmission timer replaces it; a device that refuses the packet only delays it | at the third duplicate ACK, also with new data to send; resends the first unacknowledged segment only; lost if the device refuses the packet at that moment |
| Retransmission timeout | 300 ms + 4 x 100 ms = 700 ms before the first sample; then the smoothed RTT + max(5 ms, 4 x deviation), 10 ms to 10 s. No backoff: after three retransmissions without a new sample the RTT estimate doubles instead | RFC 6298: 1 s before the first sample, then 1 s to 60 s, doubled at every timeout |
| Retransmission timer | started after a send that leaves nothing more to send, if not running; stopped by any ACK of new data, even with data still outstanding; an expired timer is acted on **only once the socket has nothing new to send** (as up to smoltcp 0.13); then everything from the first unacknowledged byte is sent again (go-back-N) | RFC 6298 (5.1) to (5.4): started when data is sent and it is not running, restarted by an ACK of new data, stopped when everything is acknowledged, acted on at once (since 0.14.0, d84a898); go-back-N after a timeout |
| Zero-window probes | none | yes |
| Timestamps (RFC 7323) | no | optional |
| Keep-alive, user timeout | yes, off by default | the same |
| Interface | owns its device and its sockets; one `poll` takes in every packet the device offers and sends what the sockets have, one packet per socket per pass, until nothing moves; errors returned to the caller | the device and the socket set are passed to each call; `poll_ingress_single` and `poll_egress` separately; no errors |
| Device | `receive` and `transmit` without a timestamp in the token; the received packet as `&mut [u8]`; `consume` returns a `Result` | tokens with generic associated types; the received packet as `&[u8]`; no `Result` |

The rows on the reassembly, the retransmission timer and the fast
retransmit are the differences that matter on a carrier that loses
segments (datagrams, a dropping queue); on the stream carrier, which loses
nothing, only the timer's length could matter (section 5).

## 3. The fork: `ya-smoltcp` 0.1.0 against smoltcp 0.8.1

`ya-smoltcp` 0.1.0 on crates.io was published from the fork's commit
d0d62f9 (its `.cargo_vcs_info.json`); its sources are identical to that
commit. Against upstream v0.8.1 it differs in two files:

| Change | Purpose | In 0.14 |
|---|---|---|
| `src/storage/assembler.rs`, `AssemblerIter::next` (fork commit acb743b): `saturating_add` for the range ends and a check that a range is not empty | The SACK block of an ACK is built from the receive assembler with the acknowledgement number as offset, cast from `i32` to `usize`. An acknowledgement number just below the wrap of the sequence space becomes a value just below 2^64, and adding the offset of the out-of-order data overflows: a panic where overflow checks are on (debug builds); without them the sum wraps and the block comes out right. With the change the sum saturates and such a block is left out (or its right edge is wrong) | **Has it**: upstream fixed the same overflow differently in 25d4f7c ("tcp: fix sack sequence number overflow", v0.13.1); the assembler no longer takes an offset and the sequence arithmetic wraps. Nothing to carry over |
| `Cargo.toml`: name `ya-smoltcp`, version 0.1.0, authors, homepage, repository, keywords | Publishing the fork under its own name | **Doesn't need it**: an upgrade uses upstream smoltcp |

Nothing else: no change to TCP, to the interface or to the device API.

The fork has one more change on a branch, not published: version 0.1.1
(`ya-smoltcp-timer-fix`, commit 7a391b5), which keeps the retransmission
timer running until everything sent is acknowledged. Before it, an ACK of
new data stopped the timer while data was still outstanding; if the rest of
the data in flight was then lost and no duplicate ACKs came, nothing was
sent again until the keep-alive probes ran out, which the fork's commit
message ties to stalls of 60 to 90 s. It ports upstream a25c9f2 (v0.9.0),
13774ff, f09883d and b38faa5 (v0.13.0). **0.14 has all four.** The diff is
`smoltcp-experiments/patches/ya-smoltcp-0.1.0-timer-fix.diff`; section 12
measures it.

**Upstream changes since 0.8.1 that these runs touch**, none of them in
`ya-smoltcp` 0.1.0 (the first two are what made 0.8.1 stall in sections 4
and 5; the builds of section 12 port them):

| Change | Upstream | Effect on 0.8.1 here | Diff for 0.8.1 |
|---|---|---|---|
| The next expected segment is always accepted, even with the reassembly buffer full (8bd28ab) | 0.9.0 | without it the datagram carrier with large windows stalls (table A) | `ya-smoltcp-0.1.0-assembler-fix.diff` |
| An expired retransmission timer, and a fast retransmit, are acted on even when new data could be sent (d84a898, which also makes the fast retransmit one segment) | 0.14.0 | without it a lost segment is not sent again while the sender still has window to fill (table B, datagram carrier with Cubic) | `ya-smoltcp-0.1.0-retransmit-fix.diff` (keeps go-back-N) |
| The retransmission timer runs until everything is acknowledged (a25c9f2, 13774ff, f09883d, b38faa5) | 0.9.0, 0.13.0 | see above | `ya-smoltcp-0.1.0-timer-fix.diff` (the fork's branch) |
| SACK sequence overflow (25d4f7c) | 0.13.1 | the fork's own fix | none needed |
| One-second minimum RTO, doubled at each timeout (RFC 6298, 9b9f60b) | 0.13.0 | the opposite trade-off: 0.8.1 retransmits sooner (sections 5 and 6) | not ported |

Around the fork, ya-relay-stack has a `GetSocketSafe` trait
(`patch_smoltcp.rs`) that looks a socket up without panicking when its
handle is gone; 0.14's `SocketSet::get_mut` still panics on a missing
handle, so that helper stays. `Network::send_queue`, which yagna's send
budget uses, exists only in the ya-relay fork, not in smoltcp.

## 4. A: one connection without loss

Table A of the results document on 0.8.1: one TCP upload, 12 s, no loss;
*default windows* (QUIC as golem-p2p ships it, TCP buffers of 1.25 MB,
shipped build) and *32 MiB windows* (QUIC stream window 32 MiB, send window
128 MiB, TCP buffers of 32 MiB, patched build). Steady MiB/s with the
range; for 0.8.1 also the average, TCP's median round trip, the segments
retransmitted and the cores used (both nodes and the simulator).

One cell (`V081-A-datagram-large-1g-r90-bm`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set carrier.kind=datagram --set tcp.buffer=33554432 \
        --set tcp.stack=0.8.1 --repeat 3

Default windows (shipped build): steady MiB/s, 0.14 (published) | 0.8.1

| RTT ms | link | stream 0.14 | stream 0.8.1 | datagram 0.14 | datagram 0.8.1 | avg 0.8.1 stream / datagram | TCP RTT p50 0.8.1 stream / datagram | retx 0.8.1 stream / datagram | cores 0.14 / 0.8.1 stream |
|---|---|---|---|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 28.3 (28.2-28.3) | 28.2 | 33.0 | 33.0 | 27.5 / 32.1 | 41.8 / 36.4 | 0 / 0 | 1.01 / 1.03 |
| 36 | unlimited | 31.2 (31.1-31.2) | 31.1 (31.1-31.2) | 33.0 | 32.9 | 30.4 / 32.1 | 37.1 / 36.4 | 0 / 0 | 0.37 / 0.38 |
| 90 | 1 Gbit/s | 11.4 (11.3-11.4) | 11.4 | 13.2 | 13.2 | 10.7 / 12.4 | 104 / 90.4 | 0 / 0 | 0.34 / 0.41 |
| 90 | unlimited | 12.7 (12.6-12.7) | 12.6 (12.6-12.7) | 13.2 | 13.2 | 11.7 / 12.3 | 92.2 / 90.4 | 0 / 0 | 0.16 / 0.17 |
| 150 | 1 Gbit/s | 6.83 (6.83-6.85) | 6.85 (6.82-6.86) | 7.94 (7.93-7.94) | 7.93 | 6.15 / 7.10 | 174 / 151 | 0 / 0 | 0.23 / 0.24 |
| 150 | unlimited | 7.52 (7.50-7.53) | 7.53 (7.52-7.53) | 7.93 (7.93-7.94) | 7.93 | 6.67 / 7.08 | 157 / 151 | 0 / 0 | 0.10 / 0.10 |

32 MiB windows (patched build): steady MiB/s, 0.14 (published) | 0.8.1

| RTT ms | link | stream 0.14 | stream 0.8.1 | datagram 0.14 | datagram 0.8.1 | avg 0.8.1 stream / datagram | TCP RTT p50 0.8.1 stream / datagram | retx 0.8.1 stream / datagram | cores 0.14 / 0.8.1 stream |
|---|---|---|---|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 111 | 111 | 109 (108-109) | 4.41 (0.00-52.3) | 107 / 2.82 | 269 / 57.3 | 0 / 241724 | 1.68 / 1.69 |
| 36 | unlimited | 734 (731-736) | 730 (726-731) | 822 (684-828) | 790 (3.91-806) | 700 / 759 | 39.3 / 37.8 | 0 / 0 | 2.05 / 2.03 |
| 90 | 1 Gbit/s | 111 | 111 | 108 | 0.01 | 99.0 / 1.65 | 269 / 115 | 0 / 239464 | 1.57 / 1.59 |
| 90 | unlimited | 303 (302-303) | 302 | 355 (355-356) | 355 (354-356) | 272 / 318 | 92.2 / 90.4 | 0 / 0 | 1.14 / 1.13 |
| 150 | 1 Gbit/s | 87.9 (87.4-88.4) | 111 | 108 | 6.39 (0.00-11.3) | 91.1 / 4.81 | 269 / 174 | 0 / 218599 | 1.22 / 1.46 |
| 150 | unlimited | 181 (181-182) | 181 (181-182) | 213 | 213 | 150 / 176 | 154 / 151 | 0 / 0 | 0.89 / 0.67 |

TCP buffer against the QUIC stream window, 90 ms, 1 Gbit/s, steady MiB/s:

| windows | carrier | half 0.14 | half 0.8.1 | matched 0.14 | matched 0.8.1 | double 0.14 | double 0.8.1 |
|---|---|---|---|---|---|---|---|
| default | stream | 6.61 (6.60-6.61) | 6.60 (6.60-6.61) | 11.4 (11.3-11.4) | 11.4 | 11.3 | 11.3 |
| default | datagram | 6.60 (6.60-6.61) | 6.60 (6.60-6.61) | 13.2 | 13.2 | 26.5 (26.4-26.5) | 26.5 |
| 32 MiB | stream | 110 | 110 | 111 | 111 | 111 | 111 |
| 32 MiB | datagram | 108 | 76.4 (1.57-91.9) | 108 | 0.01 | 109 | 41.5 (40.1-42.1) |

The datagram carrier with 32 MiB windows, per cell (medians of three
runs): MiB delivered in the run, TCP segments QUIC declared lost (datagrams
are not repaired), timeouts and MiB retransmitted as the sniffer counts
them, duplicate ACKs received, the 0.8.1 sender's smoothed round trip at
the end, the longest gap without data:

| cell | steady 0.14 / 0.8.1 | avg 0.14 / 0.8.1 | delivered MiB 0.14 / 0.8.1 | segments lost in QUIC 0.14 / 0.8.1 | timeouts 0.14 / 0.8.1 | retransmitted MiB 0.14 / 0.8.1 | dup ACKs 0.14 / 0.8.1 | fast retransmits 0.8.1 | smoothed RTT ms at the end 0.8.1 | longest stall ms 0.14 / 0.8.1 |
|---|---|---|---|---|---|---|---|---|---|---|
| `A-datagram-large-1g-r36-bm` | 109 / 4.41 | 76.7 / 2.82 | 943 / 48.0 | 10600 / 10628 | 2 / 9 | 64 / 258 | 28 / 239512 | 0 | 644 | 2068 / 3194 |
| `A-datagram-large-1g-r90-bs` | 108 / 76.4 | 77.4 / 10.5 | 940 / 178 | 2364 / 2408 | 2 / 11 | 32.0 / 188 | 2085 / 169219 | 1 | 1216 | 1136 / 854 |
| `A-datagram-large-1g-r90-bm` | 108 / 0.01 | 66.5 / 1.65 | 817 / 28.0 | 20703 / 13181 | 3 / 8 | 96 / 256 | 28 / 239635 | 0 | 852 | 1143 / 5546 |
| `A-datagram-large-1g-r90-bl` | 109 / 41.5 | 69.1 / 1.65 | 869 / 28.1 | 19719 / 19331 | 2 / 4 | 128 / 256 | 19 / 239772 | 0 | 424 | 1142 / 19.4 |
| `A-datagram-large-1g-r150-bm` | 108 / 6.39 | 65.8 / 4.81 | 809 / 81.7 | 14697 / 15559 | 2 / 7 | 64 / 234 | 173 / 209900 | 1 | 996 | 1263 / 2246 |
| `A-datagram-large-unl-r36-bm` | 822 / 790 | 781 / 759 | 9400 / 9136 | - / 1 | 0 / 0 | 0.00 / 0.00 | 0 / 0 | 0 | 44 | 18.1 / 18.2 |

CPU seconds per GiB without a link limit (the CPU of both nodes and the
simulator over the bytes delivered), and peak memory of the process over
the 12 cells of each kind:

| RTT ms | stream 32 MiB 0.14 | stream 32 MiB 0.8.1 | datagram 32 MiB 0.14 | datagram 32 MiB 0.8.1 | stream default 0.14 | stream default 0.8.1 | datagram default 0.14 | datagram default 0.8.1 |
|---|---|---|---|---|---|---|---|---|
| 36 | 2.98 | 2.97 | 2.94 | 3.02 | 12.3 | 12.7 | 9.87 | 19.6 |
| 90 | 4.29 | 4.26 | 4.76 | 4.85 | 14.0 | 14.6 | 7.06 | 21.7 |
| 150 | 6.07 | 4.55 | 5.74 | 5.49 | 16.1 | 16.2 | 24.2 | 24.5 |

| cells | peak RSS MiB 0.14 | peak RSS MiB 0.8.1 |
|---|---|---|
| stream, default windows | 25 to 32 | 24 to 32 |
| datagram, default windows | 22 to 27 | 22 to 29 |
| stream, 32 MiB windows | 119 to 145 | 121 to 149 |
| datagram, 32 MiB windows | 70 to 111 | 72 to 114 |

### What changes with 0.8.1

* **The stream carrier: no difference** (measured). Every stream cell
  gives the same rate on 0.8.1 as on 0.14 within the range of the runs,
  with no retransmission, the same TCP round trip (the window waiting in
  QUIC's send buffer) and the same CPU per GiB, but for one cell (32 MiB
  windows at 150 ms without a link limit: 4.55 against 6.07 s per GiB, not
  run again). Window scaling carries 32 MiB and 64 MiB windows (730 MiB/s
  without a link limit, 111 MiB/s, the link, with a 64 MiB buffer). One
  cell looked like an exception: 32 MiB windows at 150 ms behind the link
  gave 111 MiB/s in all three 0.8.1 runs against 87.9 (87.4 to 88.4)
  published for 0.14. Run again, 0.14 gave 87.2, 88.1 and 110.7, with the
  same QUIC losses (about 11 700 packets in slow start) and QUIC's window
  regrowing to 15.6 MB in the slow runs and 22 MB in the fast ones. Six
  more 0.14 runs at the end of the session: the binary of the published
  runs gave 110.7, 87.8 and 87.0, this work's build 110.7 three times. The
  cell has two outcomes, set by how QUIC's Cubic recovers from its
  slow-start losses, and lands on either with both versions and both
  binaries (measured); 0.8.1's three fast runs against 0.14's 5 of 12 are
  too few to show a version effect.
* **The datagram carrier without loss: no difference** (measured): 33.0,
  13.2 and 7.93 MiB/s with default windows, TCP's window per round trip, as
  on 0.14; with 32 MiB windows and no link limit 790, 355 and 213 MiB/s
  (one of the three runs at 36 ms stalled as in the next point after
  datagrams were lost: 3.9 MiB/s, 11 timeouts, nothing after 7.7 s).
* **The datagram carrier behind the 1 Gbit/s link with 16 to 64 MiB
  buffers: 0.8.1 stalls** (measured): 28 to 178 MiB delivered in the run
  (medians per cell) against 809 to 943 MiB on 0.14, every run incomplete,
  the whole buffer in flight and the last byte delivered between 0.5 and
  10.5 s. Both versions start the same way: QUIC's slow start overshoots
  the 4 MiB queue and loses 2 000 to 21 000 datagrams, which are TCP
  segments. 0.14 recovers with two or three timeouts (go-back-N of the
  window each time). 0.8.1 does not, because of its receiver (from the
  code, checked on the crate, see below): it keeps at most 31 ranges of
  out-of-order data, and once it holds 31 it drops every segment that
  would need another range, *including the next expected one* when that
  one does not reach the first range. A go-back-N retransmission sends the
  segments of each hole in order; the receiver drops all of them but the
  one adjacent to data, so each timeout shrinks each hole by one or two
  segments, and a burst of losses never heals in 12 s. Every retransmitted
  segment the receiver already holds is acknowledged at once, hence the
  170 000 to 240 000 duplicate ACKs. Upstream fixed this in smoltcp 0.9.0
  (8bd28ab, "tcp: ensure we always accept the segment at offset=0 even if
  the assembler is full"); 0.14 has the fix and four ranges. This is
  measured, not only read: a 0.8.1 sender with a 0.14 receiver reaches 108
  MiB/s in the 90 ms cell (section 10), and 0.8.1 with the fix ported
  reaches 83 to 109 MiB/s in the five cells, against 108 to 109 on 0.14
  (section 12).
* **CPU and memory**: the same per GiB on the stream carrier, and the same
  peak memory: both versions allocate the buffers in full when a socket is
  created (measured; inferred from the code for the allocation). The
  datagram carrier with default windows, which uses a quarter of a core,
  showed 19.6 to 24.5 CPU s per GiB on 0.8.1 against 7.06 to 24.2
  published for 0.14; the 0.14 cell at 90 ms run again gave 14.9 to 21.1
  (published 7.06): such light cells' CPU per GiB varies between sessions
  more than between versions (measured), so no version difference in CPU
  is shown.

The receiver's behaviour, checked on the two crates directly (a program
outside the repository that fills the reassembly buffer of each version,
then adds the segment at the front of a hole ten segments long): 0.8.1
holds 31 ranges and refuses the segment (`TooManyHolesError`; the TCP
socket then drops it, `src/socket/tcp.rs`, "too many holes"), and takes
only the segment that touches the first range; 0.14 holds 4 ranges and
takes the segment (`add_then_remove_front`, which the TCP socket uses).

## 5. B: random loss

Table B of the results document on 0.8.1, the `none` columns: one TCP
upload, 12 s, 1 Gbit/s with a 4 MiB queue, random loss in both directions,
16 MiB QUIC stream window, 64 MiB send window, 16 MiB TCP buffers (patched
build); QUIC's controller Cubic or BBR. Steady MiB/s with the range, the
average in brackets; 0.14 is the published cell.

One cell (`V081-B-stream-qbbr-tnone-r90-l0.1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set carrier.kind=stream --set tcp.cc=none \
        --set tcp.stack=0.8.1 --repeat 3

QUIC cubic: steady MiB/s (average), smoltcp without congestion control

| RTT ms | loss % | stream 0.14 | stream 0.8.1 | stream-drop 0.14 | stream-drop 0.8.1 | datagram 0.14 | datagram 0.8.1 |
|---|---|---|---|---|---|---|---|
| 36 | 0.01 | 7.25 (7.17-7.25) (16.7) | 7.25 (6.91-7.26) (16.7) | 0.24 (0.42) | 6.42 (5.75-6.72) (2.38) | 12.0 (12.0-12.1) (8.11) | 7.81 (7.79-8.02) (8.47) |
| 36 | 0.1 | 1.62 (1.61-1.62) (1.95) | 1.61 (1.61-1.62) (1.95) | 0.31 (0.34) | 0.71 (0.71-0.73) (0.76) | 0.78 (0.78-1.28) (0.98) | 1.06 (1.01) |
| 36 | 1 | 0.39 (0.39-0.40) (0.41) | 0.40 (0.39-0.40) (0.41) | 0.27 (0.17) | 0.28 (0.27-0.28) (0.17) | 0.04 (0.04) | 0.15 (0.10-0.15) (0.00) |
| 90 | 0.01 | 6.18 (6.15-7.02) (11.7) | 6.17 (6.16-6.18) (11.7) | 0.43 (0.37-0.47) (0.34) | 2.35 (1.08-5.50) (2.55) | 7.13 (7.12-7.72) (6.60) | 6.46 (6.41-6.93) (6.62) |
| 90 | 0.1 | 0.46 (0.46-0.47) (1.07) | 0.46 (0.45-0.46) (1.07) | 0.24 (0.22-0.26) (0.34) | 0.08 (0.02-0.08) (0.42) | 0.29 (0.36) | 1.69 (1.68-1.73) (0.05) |
| 90 | 1 | 0.18 (0.17-0.18) (0.17) | 0.18 (0.17-0.18) (0.17) | 0.17 (0.09) | 0.17 (0.09) | 0.06 (0.05-0.06) (0.03) | 0.09 (0.09-0.10) (0.00) |

QUIC bbr: steady MiB/s (average), smoltcp without congestion control

| RTT ms | loss % | stream 0.14 | stream 0.8.1 | stream-drop 0.14 | stream-drop 0.8.1 | datagram 0.14 | datagram 0.8.1 |
|---|---|---|---|---|---|---|---|
| 36 | 0.01 | 96.3 (96.1-97.9) (95.8) | 97.1 (91.7-98.7) (93.8) | 0.24 (0.24-0.62) (0.34) | 17.1 (11.0-20.4) (2.56) | 6.09 (2.21-19.4) (3.49) | 0.80 (0.01-0.94) (1.04) |
| 36 | 0.1 | 98.7 (97.6-99.5) (87.9) | 93.7 (91.4-101) (93.0) | 0.24 (0.42) | 4.85 (3.79-6.96) (2.39) | 0.35 (0.14-0.92) (1.21) | 14.1 (0.08-14.1) (1.03) |
| 36 | 1 | 89.9 (79.1-90.1) (88.5) | 87.0 (80.3-89.3) (87.0) | 0.40 (0.24-0.45) (0.34) | 2.65 (1.93-2.77) (1.53) | 0.04 (0.02-0.05) (0.09) | 0.01 (0.00-0.03) (0.00) |
| 90 | 0.01 | 62.9 (61.3-76.7) (57.8) | 77.6 (62.6-78.8) (66.3) | 0.31 (0.30-0.31) (0.34) | 8.24 (2.14-11.9) (2.62) | 2.74 (0.07-6.93) (3.04) | 18.1 (4.39-18.8) (2.22) |
| 90 | 0.1 | 64.2 (64.0-72.0) (59.6) | 68.8 (59.9-70.2) (59.5) | 0.34 (0.25-0.53) (0.34) | 6.82 (4.85-6.84) (2.39) | 3.17 (3.09-3.34) (1.49) | 3.05 (2.78-9.84) (2.08) |
| 90 | 1 | 56.5 (53.7-58.4) (50.1) | 53.5 (52.3-56.4) (48.8) | 0.38 (0.27-0.43) (0.34) | 1.04 (0.75-4.28) (0.93) | 0.10 (0.01-0.11) (0.08) | 0.01 (0.01-0.02) (0.00) |

Gilbert-Elliott, 90 ms, BBR: steady MiB/s (average)

| carrier | 0.14 | 0.8.1 |
|---|---|---|
| stream | 59.7 (57.7-62.6) (56.6) | 64.3 (61.3-78.0) (57.3) |
| datagram | 2.52 (2.49-6.97) (3.63) | 11.5 (5.96-16.0) (3.36) |

### Does QUIC's repair trigger 0.8.1's retransmissions on the stream?

Every 0.8.1 stream cell: TCP segments retransmitted, fast retransmits and
timeouts as the sniffer classifies them with 0.8.1's rules, MiB
retransmitted, MiB of duplicate data the receiver got, the longest gap
without data, TCP's round trip (median / p99) and the largest
retransmission timeout 0.8.1's estimator reached on the same samples
(emulated by the sniffer):

| cell | steady 0.14 | steady 0.8.1 | retx | fast | timeouts | retx MiB | dup MiB recv | longest stall ms | TCP RTT p50 / p99 | RTO max ms |
|---|---|---|---|---|---|---|---|---|---|---|
| B-stream-qcubic-tnone-r36-l0.01 | 7.25 (7.17-7.25) | 7.25 (6.91-7.26) | 0 | 0 | 0 | 0 | 0 | 70.0 | 487 / 2468 | 4432 |
| B-stream-qbbr-tnone-r36-l0.01 | 96.3 (96.1-97.9) | 97.1 (91.7-98.7) | 0 | 0 | 0 | 0 | 0 | 69.6 | 148 / 297 | 843 |
| B-stream-qcubic-tnone-r36-l0.1 | 1.62 (1.61-1.62) | 1.61 (1.61-1.62) | 0 | 0 | 0 | 0 | 0 | 57.0 | 6136 / 10684 | 10000 |
| B-stream-qbbr-tnone-r36-l0.1 | 98.7 (97.6-99.5) | 93.7 (91.4-101) | 0 | 0 | 0 | 0 | 0 | 59.4 | 151 / 341 | 839 |
| B-stream-qcubic-tnone-r36-l1 | 0.39 (0.39-0.40) | 0.40 (0.39-0.40) | 0 | 0 | 0 | 0 | 0 | 66.2 | 8259 / 16847 | 840 |
| B-stream-qbbr-tnone-r36-l1 | 89.9 (79.1-90.1) | 87.0 (80.3-89.3) | 0 | 0 | 0 | 0 | 0 | 73.7 | 164 / 361 | 840 |
| B-stream-qcubic-tnone-r90-l0.01 | 6.18 (6.15-7.02) | 6.17 (6.16-6.18) | 0 | 0 | 0 | 0 | 0 | 121 | 847 / 2725 | 4635 |
| B-stream-qbbr-tnone-r90-l0.01 | 62.9 (61.3-76.7) | 77.6 (62.6-78.8) | 0 | 0 | 0 | 0 | 0 | 133 | 196 / 814 | 776 |
| B-stream-qcubic-tnone-r90-l0.1 | 0.46 (0.46-0.47) | 0.46 (0.45-0.46) | 0 | 0 | 0 | 0 | 0 | 135 | 3256 / 15564 | 10000 |
| B-stream-qbbr-tnone-r90-l0.1 | 64.2 (64.0-72.0) | 68.8 (59.9-70.2) | 0 | 0 | 0 | 0 | 0 | 166 | 212 / 864 | 775 |
| B-stream-qcubic-tnone-r90-l1 | 0.18 (0.17-0.18) | 0.18 (0.17-0.18) | 0 | 0 | 0 | 0 | 0 | 152 | 8940 / 16714 | 762 |
| B-stream-qbbr-tnone-r90-l1 | 56.5 (53.7-58.4) | 53.5 (52.3-56.4) | 0 | 0 | 0 | 0 | 0 | 144 | 291 / 954 | 773 |
| B-ge-stream-qbbr-tnone-r90 | 59.7 (57.7-62.6) | 64.3 (61.3-78.0) | 0 | 0 | 0 | 0 | 0 | 153 | 238 / 864 | 776 |

* **No** (measured, 16 MiB windows). In all 13 stream cells (39 runs:
  36 and 90 ms, 0.01 to 1 % loss and the Gilbert-Elliott losses, under
  Cubic and BBR) 0.8.1 sent no segment twice: no fast retransmit, no
  timeout, no duplicate data at the receiver, no duplicate ACK. The rates
  are 0.14's within the range of the runs (0.14 retransmitted nothing
  there either). The longest gap in the data was 57 to 166 ms.
* **Why** (inferred from the code; consistent with the counters): QUIC
  repairs a loss inside the stream, so TCP sees a delay and never a hole,
  and only a timer could resend. 0.8.1's timer runs only while the sender
  has nothing new to send, and every ACK of new data stops it. On the
  stream ACKs of new data keep coming, at most 166 ms apart here, while
  the shortest timeout 0.8.1's estimator reached was 762 ms: the window
  waits in QUIC's send buffer, so TCP's round trip is 148 ms to 8.9 s
  (median) and the timeout follows it. Round trips beyond the 10 s
  ceiling (p99 16.7 s under Cubic at 1 %) still caused no timeout, because
  the timer measures the time since the last ACK of new data, not the age
  of a segment.
* So the question stays open only where the timeout is short: small
  windows, where TCP's round trip is close to the path's and 0.8.1's
  timeout can be the round trip plus 5 ms. The next table measures that.

### The stream carrier with default windows

The stream cells again with the windows golem-p2p ships (QUIC's defaults,
TCP buffers of 1.25 MB, shipped build), at 36 and 90 ms, 0.1 and 1 % loss,
both versions run in this session; with the 0.8.1 timeouts the sniffer
emulates (at the end of the run, and the largest). One cell
(`VBW-081-stream-qcubic-r36-l1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=18ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=1% --set tcp.buffer=1250000 --set quic.cc=cubic \
        --set carrier.kind=stream --set tcp.cc=none --set tcp.stack=0.8.1 --repeat 3

| QUIC | RTT ms | loss % | steady 0.14 | steady 0.8.1 | retransmitted segments 0.14 / 0.8.1 | timeouts 0.14 / 0.8.1 | TCP RTT p50 / p99 0.8.1 | 0.8.1 RTO at the end / largest ms | longest stall ms 0.14 / 0.8.1 |
|---|---|---|---|---|---|---|---|---|---|
| cubic | 36 | 0.1 | 1.62 | 1.62 (1.61-1.62) | 0 / 0 | 0 / 0 | 629 / 1417 | 1364 / 2122 | 58.5 / 56.2 |
| cubic | 36 | 1 | 0.39 (0.39-0.40) | 0.40 (0.39-0.40) | 0 / 0 | 0 / 0 | 2779 / 3552 | 7043 / 7043 | 108 / 109 |
| cubic | 90 | 0.1 | 0.46 (0.46-0.48) | 0.45 (0.45-0.48) | 0 / 0 | 0 / 0 | 617 / 3256 | 4834 / 4954 | 135 / 139 |
| cubic | 90 | 1 | 0.18 | 0.18 (0.17-0.18) | 0 / 0 | 0 / 0 | 6384 / 8033 | 10000 / 10000 | 151 / 153 |
| bbr | 36 | 0.1 | 20.2 (19.9-21.3) | 20.8 (20.7-22.1) | 0 / 0 | 0 / 0 | 54.0 / 110 | 114 / 843 | 48.2 / 57.8 |
| bbr | 36 | 1 | 14.1 (14.1-15.5) | 13.1 (12.2-14.2) | 0 / 0 | 0 / 0 | 77.1 / 164 | 157 / 843 | 97.5 / 74.4 |
| bbr | 90 | 0.1 | 8.75 (8.67-8.91) | 8.75 (8.46-8.87) | 0 / 0 | 0 / 0 | 129 / 369 | 231 / 800 | 98.9 / 108 |
| bbr | 90 | 1 | 6.12 (6.09-6.28) | 6.03 (5.77-6.30) | 0 / 0 | 0 / 0 | 188 / 458 | 294 / 775 | 193 / 207 |

* **Still no** (measured): with default windows 0.8.1 retransmitted
  nothing in any of the 24 runs either, and 0.14 neither; the rates are
  equal. Under BBR TCP's round trip stays near the path's (54 to 188 ms
  median) and 0.8.1's timeout ends the runs at 114 to 294 ms, two round
  trips or so (its deviation term), while the longest gap in the data
  was 58 to 207 ms. Under Cubic the window again waits in QUIC's buffer
  (round trip 0.6 to 6.4 s) and the timeout is seconds long. In every
  cell the longest gap stayed below 0.8.1's timeout at the end of the
  run; for a gap to fire the timer, a repair would have to take longer
  than about two round trips with no ACK of new data in between, which
  QUIC's repair (about one round trip plus its loss detection) did not
  here (inferred).

### The other carriers on 0.8.1

Details of the 90 ms cells on 0.8.1 (as in the results document; *fast
missed* are third duplicate ACKs not followed by a fast retransmit within
100 ms):

| cell | steady | retx | fast | missed | timeouts | dup ACKs | stalls | longest stall ms | TCP RTT p50 | p99 | QUIC lost | queue drops |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| B-stream-qcubic-tnone-r90-l0.01 | 6.17 (6.16-6.18) | 0 | 0 | 0 | 0 | 0 | 0 | 121 | 847 | 2725 | 21 | 0 |
| B-stream-drop-qcubic-tnone-r90-l0.01 | 2.35 (1.08-5.50) | 217238 | 17 | 2 | 2 | 24771 | 8 | 2609 | 581 | 679 | 12 | 218756 |
| B-datagram-qcubic-tnone-r90-l0.01 | 6.46 (6.41-6.93) | 21018 | 0 | 4 | 5 | 74815 | 6 | 2721 | 258 | 2619 | 24 | 0 |
| B-stream-qbbr-tnone-r90-l0.01 | 77.6 (62.6-78.8) | 0 | 0 | 0 | 0 | 0 | 0 | 133 | 196 | 814 | 54127 | 0 |
| B-stream-drop-qbbr-tnone-r90-l0.01 | 8.24 (2.14-11.9) | 228492 | 19 | 1 | 1 | 28097 | 17 | 1672 | 468 | 558 | 12 | 227715 |
| B-datagram-qbbr-tnone-r90-l0.01 | 18.1 (4.39-18.8) | 145271 | 1 | 3 | 9 | 119107 | 2 | 829 | 188 | 760 | 11668 | 0 |
| B-stream-qcubic-tnone-r90-l0.1 | 0.46 (0.45-0.46) | 0 | 0 | 0 | 0 | 0 | 0 | 135 | 3256 | 15564 | 27 | 0 |
| B-stream-drop-qcubic-tnone-r90-l0.1 | 0.08 (0.02-0.08) | 113990 | 5 | 0 | 5 | 5325 | 3 | 5684 | 581 | 767 | 26 | 114390 |
| B-datagram-qcubic-tnone-r90-l0.1 | 1.69 (1.68-1.73) | 0 | 0 | 0 | 0 | 13488 | 0 | 17.5 | 506 | 596 | 28 | 0 |
| B-stream-qbbr-tnone-r90-l0.1 | 68.8 (59.9-70.2) | 0 | 0 | 0 | 0 | 0 | 0 | 166 | 212 | 864 | 45310 | 0 |
| B-datagram-qbbr-tnone-r90-l0.1 | 3.05 (2.78-9.84) | 119736 | 0 | 2 | 8 | 41173 | 3 | 5956 | 145 | 524 | 164 | 0 |
| B-stream-qcubic-tnone-r90-l1 | 0.18 (0.17-0.18) | 0 | 0 | 0 | 0 | 0 | 0 | 152 | 8940 | 16714 | 38 | 0 |
| B-stream-drop-qcubic-tnone-r90-l1 | 0.17 | 45959 | 1 | 0 | 3 | 961 | 0 | 153 | 4839 | 9118 | 40 | 52298 |
| B-datagram-qcubic-tnone-r90-l1 | 0.09 (0.09-0.10) | 0 | 0 | 0 | 0 | 2361 | 0 | 18.0 | 167 | 220 | 52 | 0 |
| B-stream-qbbr-tnone-r90-l1 | 53.5 (52.3-56.4) | 0 | 0 | 0 | 0 | 0 | 0 | 144 | 291 | 954 | 29907 | 0 |
| B-stream-drop-qbbr-tnone-r90-l1 | 1.04 (0.75-4.28) | 114587 | 6 | 4 | 4 | 11188 | 7 | 2610 | 548 | 652 | 398 | 115115 |
| B-datagram-qbbr-tnone-r90-l1 | 0.01 (0.01-0.02) | 119736 | 0 | 2 | 8 | 20905 | 1 | 1624 | 92.2 | 182 | 1459 | 0 |
| B-ge-stream-qbbr-tnone-r90 | 64.3 (61.3-78.0) | 0 | 0 | 0 | 0 | 0 | 0 | 153 | 238 | 864 | 100814 | 0 |
| B-stream-drop-qbbr-tnone-r90-l0.1 | 6.82 (4.85-6.84) | 240312 | 18 | 2 | 2 | 25990 | 13 | 1110 | 548 | 648 | 72 | 236145 |
| B-ge-datagram-qbbr-tnone-r90 | 11.5 (5.96-16.0) | 135664 | 3 | 0 | 10 | 54581 | 3 | 5980 | 188 | 642 | 6453 | 0 |

The datagram cells, both versions: MiB delivered in the run, when the last
byte arrived (the run goes on 5 s after the 12 s transfer), timeouts, MiB
retransmitted, and third duplicate ACKs on which 0.8.1 sent nothing:

| QUIC | RTT ms | loss % | delivered MiB 0.14 / 0.8.1 | last byte at s 0.14 / 0.8.1 | timeouts 0.14 / 0.8.1 | MiB retransmitted 0.14 / 0.8.1 | fast retransmits held back 0.8.1 |
|---|---|---|---|---|---|---|---|
| cubic | 36 | 0.01 | 117 / 144 | 13.4 / 10.7 | 9 / 9 | 39.6 / 28.7 | 5 |
| cubic | 36 | 0.1 | 16.7 / 17.2 | 16.6 / 16.4 | 6 / 4 | 13.6 / 11.4 | 1 |
| cubic | 36 | 1 | 0.69 / 0.02 | 10.8 / 0.11 | 3 / 0 | 4.20 / 0 | 0 |
| cubic | 90 | 0.01 | 92.9 / 112 | 14.1 / 11.7 | 6 / 5 | 31.9 / 22.5 | 4 |
| cubic | 90 | 0.1 | 6.10 / 0.80 | 13.5 / 0.75 | 3 / 0 | 6.99 / 0 | 0 |
| cubic | 90 | 1 | 0.45 / 0.02 | 12.3 / 0.27 | 2 / 0 | 1.49 / 0 | 0 |
| bbr | 36 | 0.01 | 59.3 / 17.7 | 12.8 / 1.21 | 6 / 10 | 57.8 / 155 | 2 |
| bbr | 36 | 0.1 | 20.6 / 17.6 | 15.9 / 2.36 | 4 / 9 | 63.3 / 144 | 3 |
| bbr | 36 | 1 | 1.57 / 0.05 | 15.3 / 1.32 | 4 / 9 | 64.0 / 144 | 2 |
| bbr | 90 | 0.01 | 51.6 / 37.7 | 14.1 / 3.09 | 3 / 9 | 48.0 / 155 | 3 |
| bbr | 90 | 0.1 | 25.3 / 35.3 | 13.0 / 10.5 | 3 / 8 | 48.0 / 128 | 2 |
| bbr | 90 | 1 | 1.43 / 0.05 | 16.0 / 1.85 | 4 / 8 | 64.0 / 128 | 2 |
| bbr | 90 | GE | 53.4 / 57.1 | 15.3 / 11.2 | 3 / 10 | 48.0 / 145 | 0 |

* **stream-drop: 0.8.1 is better almost everywhere** (measured): 0.71 to
  17.1 MiB/s at 0.01 and 0.1 % loss against 0.24 to 0.43 on 0.14; equal at
  1 % under Cubic; one cell worse (Cubic, 90 ms, 0.1 %: 0.08 against
  0.24). As in table C (section 6): the queue drops when TCP's window
  arrives at once; 0.8.1 then has nothing new to send, so its fast
  retransmit goes out at the third duplicate ACK, while 0.14 waits for
  timeouts of 1 s and more (longest gaps mostly 1.1 to 3.2 s on 0.8.1
  against 3.2 to 8.1 s). The price is volume: 52 000 to 236 000 queue
  drops per run against 42 000 to 52 000.
* **datagram: both versions fail, in different ways** (measured; the
  mechanisms inferred from the code). TCP without congestion control over
  a carrier that loses packets does not work on either version (the
  results document's conclusion); what differs:
  * Under Cubic at 0.1 % (90 ms) and 1 % loss **0.8.1 never retransmits**.
    The 16 MiB window is not all sent yet when the first segment is lost
    (QUIC's Cubic carries less), and 0.8.1 acts on its timer and on the
    third duplicate ACK only when it has nothing new to send. Nothing
    arrives after 0.1 to 0.75 s; 0.02 to 0.8 MiB delivered against 0.45
    to 6.1 on 0.14. These cells' "steady" rates (1.69 MiB/s at 90 ms and
    0.1 %) cover that first 0.75 s only. Upstream changed this in 0.14.0
    (section 3); section 12 runs 0.8.1 with the change ported.
  * Under BBR **0.8.1 times out 8 to 10 times** and sends the whole
    16 MiB window again each time (128 to 155 MiB retransmitted against 48
    to 64 MiB on 0.14), and in every cell but two (90 ms at 0.1 %: last
    byte at 10.5 s, 35 against 25 MiB; Gilbert-Elliott: 11.2 s, 57
    against 53 MiB) it stops delivering after 1.2 to 3.1 s: 17.7 against
    59.3 MiB (36 ms, 0.01 %), 0.05 against 1.4 to 1.6 MiB (1 %). The
    reassembly limit of section 4 fits this (once
    31 ranges are held, a hole longer than one segment shrinks by one
    segment per retransmission round); section 12 runs two of these cells
    with the assembler fix alone.
  * At 0.01 % under Cubic 0.8.1 delivers more (144 against 117 MiB at
    36 ms, 112 against 93 at 90 ms).

## 6. C: dropping in front of the stream

Table C of the results document on 0.8.1: `stream` against `stream-drop`
with queues of 64, 1024 and 8192 packets, 90 ms, 1 Gbit/s, 16 MiB windows
and TCP buffers (patched build), without loss and with 0.1 % loss, smoltcp
without congestion control. Steady MiB/s (average); for 0.8.1 also the
packets the queue dropped and the timeouts. One cell
(`V081-C-drop1024-qbbr-tnone-l0.1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set carrier.kind=stream-drop \
        --set carrier.queue=1024p --set tcp.cc=none --set tcp.stack=0.8.1 --repeat 3

| loss % | QUIC | stream 0.14 | stream 0.8.1 | drop 64 0.14 | drop 64 0.8.1 | drop 1024 0.14 | drop 1024 0.8.1 | drop 8192 0.14 | drop 8192 0.8.1 | queue drops 0.8.1 64 / 1024 / 8192 | timeouts 0.8.1 64 / 1024 / 8192 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 0 | cubic | 111 (99.2) | 111 (99.5) | 0.01 (0.03) | 0.35 (0.24) | 0.62 (0.61-0.62) (0.34) | 10.4 (9.86-10.8) (6.30) | 10.2 (5.65-11.6) (6.05) | 53.3 (53.3-54.5) (35.7) | 525648 / 488905 / 181519 | 0 / 0 / 0 |
| 0.1 | cubic | 0.46 (1.07) | 0.47 (0.46-0.47) (1.07) | 0.01 (0.03) | 0.31 (0.19-0.32) (0.10) | 0.25 (0.21-0.26) (0.34) | 0.26 (0.07-0.27) (0.42) | 1.14 (0.67) | 1.19 (1.14-1.25) (0.68) | 217039 / 83671 / 75511 | 0 / 3 / 6 |
| 0.1 | bbr | 60.9 (56.5-62.4) (56.2) | 73.7 (67.6-76.8) (67.9) | 0.01 (0.03) | 0.31 (0.18-0.32) (0.10) | 0.46 (0.30-0.49) (0.34) | 7.77 (6.57-9.31) (3.24) | 11.6 (10.3-11.8) (8.62) | 32.1 (13.2-36.9) (21.8) | 217099 / 310834 / 115807 | 0 / 2 / 0 |

How each version repairs the drops (medians of three cells):

| cell | version | steady | retransmitted segments | fast retransmits | timeouts | MiB retransmitted | longest stall ms | queue drops |
|---|---|---|---|---|---|---|---|---|
| `C-drop1024-qcubic-tnone-l0` | 0.14 | 0.62 (0.61-0.62) | 34479 | 6 | 3 | 48.0 | 4165 | 41824 |
| `C-drop1024-qcubic-tnone-l0` | 0.8.1 | 10.4 (9.86-10.8) | 494148 | 43 | 0 | 688 | 270 | 488905 |
| `C-drop8192-qcubic-tnone-l0` | 0.14 | 10.2 (5.65-11.6) | 34482 | 8 | 3 | 48.0 | 4172 | 16889 |
| `C-drop8192-qcubic-tnone-l0` | 0.8.1 | 53.3 (53.3-54.5) | 471164 | 41 | 0 | 656 | 314 | 181519 |
| `C-drop1024-qbbr-tnone-l0.1` | 0.14 | 0.46 (0.30-0.49) | 34480 | 8 | 3 | 48.0 | 4174 | 41833 |
| `C-drop1024-qbbr-tnone-l0.1` | 0.8.1 | 7.77 (6.57-9.31) | 318774 | 25 | 2 | 444 | 1597 | 310834 |

* **A dropping queue costs 0.8.1 far less than 0.14, and still never
  helps** (measured). Without loss 0.8.1 reaches 10.4 MiB/s with 1024
  packets and 53 with 8192, against 0.62 and 10.2 on 0.14; the plain
  stream gives 111 on both. With BBR and 0.1 % loss, 7.8 and 32 against
  0.46 and 11.6 (the stream: 74 and 61).
* **Why** (counters measured, mechanism from the code): the drops come
  when TCP's whole window arrives at once and the queue overflows. 0.14
  waits for its retransmission timer, 1 s at least and doubled each time:
  3 to 4 timeouts and up to 8 s of stall per run. 0.8.1 has its whole
  window in flight, so nothing new to send, and its fast retransmit goes
  out at the third duplicate ACK: 41 to 45 go-back-N rounds per run with
  no timeout at all, the longest gap 240 to 310 ms. Each round sends the
  window again, 650 to 720 MiB retransmitted per 12 s run, most of it
  dropped again by the queue or already held by the receiver.
* So 0.8.1's more aggressive recovery makes the shipped VPN's dropping
  queue survivable at the cost of large amounts of duplicate traffic;
  with 0.14 the same queue would cost seconds per overflow (inferred for
  the VPN from these cells and section 11).

## 7. D: parallel connections on one pair

Table D of the results document on 0.8.1, the stream rows: 1, 4 and 16
TCP connections of one upload, 90 ms, 1 Gbit/s, 16 MiB of TCP buffer
shared out, 16 MiB QUIC stream windows (patched build), all connections on
one QUIC stream or a stream per connection; no loss under QUIC's Cubic,
0.1 % loss under BBR. Stalls are gaps of more than 100 ms in a
connection's data. (The datagram rows need Reno in smoltcp, which 0.8.1
does not have.) One cell (`V081-D-perconn-n16-l0.1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=1MiB --set quic.cc=bbr --set carrier.kind=stream \
        --set carrier.lanes=per-connection --set tcp.cc=none \
        --set transfer.0.connections=16 --set run.stall=100ms --set tcp.stack=0.8.1 --repeat 3

| loss % | connections | carrier | total steady 0.14 | total steady 0.8.1 | avg 0.8.1 | Jain 0.8.1 | slowest / fastest 0.8.1 | longest stall ms 0.14 / 0.8.1 | stalls 0.14 / 0.8.1 | timeouts 0.8.1 |
|---|---|---|---|---|---|---|---|---|---|---|
| 0 | 1 | one stream | 111 | 111 | 99.4 | 1.000 | 110.7 / 110.7 | 118 / 117 | 2 / 2 | 0 |
| 0 | 1 | stream per connection | 111 | 111 | 99.3 | 1.000 | 110.7 / 110.7 | 117 / 122 | 1 / 2 | 0 |
| 0 | 4 | one stream | 111 | 111 | 99.5 | 1.000 | 27.2 / 27.8 | 566 / 569 | 14 / 13 | 0 |
| 0 | 4 | stream per connection | 110 | 110 | 98.7 | 1.000 | 27.5 / 27.5 | 128 / 128 | 8 / 8 | 0 |
| 0 | 16 | one stream | 111 | 111 | 99.6 | 1.000 | 6.4 / 7.0 | 396 / 400 | 63 / 62 | 0 |
| 0 | 16 | stream per connection | 110 | 110 | 99.1 | 1.000 | 6.9 / 6.9 | 128 / 129 | 24 / 27 | 0 |
| 0.1 | 1 | one stream | 57.4 (56.8-60.0) | 74.1 (56.8-74.2) | 65.4 | 1.000 | 74.1 / 74.1 | 167 / 164 | 25 / 5 | 0 |
| 0.1 | 1 | stream per connection | 74.7 (59.8-77.4) | 68.1 (63.2-74.1) | 59.0 | 1.000 | 68.1 / 68.1 | 142 / 115 | 8 / 18 | 0 |
| 0.1 | 4 | one stream | 68.3 (65.8-77.0) | 66.6 (59.5-75.2) | 60.2 | 1.000 | 16.5 / 16.7 | 155 / 140 | 52 / 67 | 0 |
| 0.1 | 4 | stream per connection | 77.1 (71.5-77.1) | 76.8 (76.0-76.9) | 71.1 | 1.000 | 18.9 / 19.5 | 138 / 164 | 72 / 64 | 0 |
| 0.1 | 16 | one stream | 68.5 (68.1-69.5) | 57.6 (57.3-74.5) | 55.5 | 1.000 | 3.5 / 3.6 | 447 / 457 | 319 / 357 | 0 |
| 0.1 | 16 | stream per connection | 75.9 (75.2-77.0) | 76.4 (72.2-76.9) | 68.5 | 1.000 | 4.7 / 4.8 | 215 / 208 | 476 / 224 | 0 |

* **No difference** (measured). Without loss every cell is the same to
  the last digit: the connections share fairly (Jain 1.000) and add up to
  the link, and the shared stream's head-of-line blocking gives the same
  longest gaps (566 and 396 ms with 4 and 16 connections on one stream,
  against 128 with a stream each). Under BBR with 0.1 % loss the totals
  differ by up to a quarter in both directions, within the spread of BBR's
  runs (the results document: up to 30 % between runs of one cell); no
  0.8.1 connection retransmitted anything.

## 8. E: several nodes on a shared network

Table E of the results document on 0.8.1: the star (each node on its own
1 Gbit/s access link, any two nodes 90 ms apart), one TCP connection per
transfer, 12 s, QUIC's Cubic, 4 tokio threads for all nodes; default
windows (shipped build) and 16 MiB windows (patched build), the stream
carrier and, for two cases, the datagram carrier with 16 MiB buffers.
Total steady MiB/s of the four flows, Jain's index over them, peak
memory and cores. One cell (`V081-E-fanout-up-large`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/fan-out.toml \
        --set run.grace=5s --set transfer.0.duration=12s --set transfer.1.duration=12s \
        --set transfer.2.duration=12s --set transfer.3.duration=12s \
        --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set tcp.stack=0.8.1 --repeat 3

| case | carrier, windows | flows 0.8.1 (median run) | total steady 0.14 | total steady 0.8.1 | total avg 0.14 / 0.8.1 | Jain 0.8.1 | peak RSS MiB 0.14 / 0.8.1 | cores 0.14 / 0.8.1 |
|---|---|---|---|---|---|---|---|---|
| requestor uploads to 4 | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 45.2 | 42.4 / 42.4 | 1.000 | 59.2 / 60.1 | 1.55 / 1.50 |
| requestor uploads to 4 | stream, 16 MiB | 27.9 / 27.9 / 28.1 / 26.9 | 111 | 111 | 103 / 103 | 0.999 | 291 / 280 | 2.14 / 2.16 |
| requestor downloads from 4 | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 45.2 (45.1-45.2) | 42.2 / 42.2 | 1.000 | 63.4 / 61.3 | 1.44 / 1.48 |
| requestor downloads from 4 | stream, 16 MiB | 26.2 / 28.8 / 28.0 / 27.7 | 111 | 111 | 102 / 102 | 0.999 | 316 / 305 | 2.14 / 2.16 |
| 4 requestors upload to one provider | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 45.2 (45.2-45.3) | 42.4 / 42.4 | 1.000 | 62.7 / 57.1 | 1.43 / 1.43 |
| 4 requestors upload to one provider | stream, 16 MiB | 28.3 / 29.3 / 26.4 / 26.8 | 111 | 111 | 103 / 103 | 0.998 | 300 / 304 | 2.16 / 2.19 |
| 4 requestors download from one provider | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 45.2 | 42.3 / 42.3 | 1.000 | 58.6 / 59.2 | 1.46 / 1.50 |
| 4 requestors download from one provider | stream, 16 MiB | 30.6 / 27.2 / 27.3 / 25.6 | 111 | 111 | 102 / 102 | 0.999 | 293 / 302 | 2.13 / 2.15 |
| p1 and p2 exchange, requestor uploads to both | stream, default | 11.2 / 11.2 / 11.3 / 11.3 | 45.0 (44.7-45.0) | 45.0 (44.9-45.0) | 40.3 / 40.5 | 1.000 | 54.4 / 58.3 | 1.62 / 1.63 |
| p1 and p2 exchange, requestor uploads to both | stream, 16 MiB | 73.5 / 71.5 / 39.2 / 29.7 | 213 (200-218) | 214 (204-214) | 182 / 184 | 0.884 | 301 / 296 | 2.76 / 2.81 |
| requestor uploads to 4 | datagram, 16 MiB TCP | 0.0 / 1.8 / 1.6 / 13.1 | 109 | 16.4 (1.32-24.9) | 72.7 / 2.57 | 0.380 | 187 / 193 | 2.04 / 1.20 |
| 4 requestors upload to one provider | datagram, 16 MiB TCP | 0.0 / 12.5 / 11.3 / 0.0 | 108 (108-109) | 23.9 (22.4-25.7) | 72.2 / 1.70 | 0.501 | 181 / 181 | 2.10 / 1.19 |

* **Stream carrier: no difference in rate** (measured): every case,
  fan-out, fan-in, both directions and the exchange, with default and
  16 MiB windows, gives 0.14's totals, shares (Jain 0.998 to 1.000; the
  exchange's uneven split with 16 MiB windows, 0.88, is 0.14's too: its
  flows share access links), peak memory and cores.
* **One timeout on the stream, not from QUIC's repair** (measured; the
  cause inferred): in the exchange, where p1 and p2 send to each other on
  one lane, the connection from p1 to p2 times out once at its start in
  all six 0.8.1 runs, and the 44 segments of its first window are sent
  again (the receiver gets them twice; its first byte had arrived after
  146 to 157 ms). 0.14 does the same in two of its three runs with
  16 MiB windows and in none with default windows. There is no loss in
  table E. p2's ACKs travel on the same stream as p2's own data to p1,
  which p2 writes a window at a time (0.8.1 has no congestion control,
  0.14 here neither), so they queue behind up to a window of data while
  QUIC is still in slow start; the first ACK comes back after 0.8.1's
  initial timeout of 700 ms, and with 16 MiB windows after 0.14's 1 s.
* **Datagram carrier with 16 MiB buffers: 0.8.1 stalls** (measured), as
  in table A: 16.4 and 23.9 MiB/s in total against 109 and 108 on 0.14,
  every flow with 7 to 9 timeouts, 7 to 22 MiB delivered in the run and
  its last byte between 1.1 and 10.2 s. Several flows sharing an access
  link lose datagrams to its queue as one flow does to the link's in
  table A (inferred).

## 9. F and G: requests beside a bulk transfer, and the MTU

Table F of the results document on 0.8.1: a bulk upload of 15 s and, on a
second connection between the same nodes, a 100-byte request answered by
100 bytes five times a second, 90 ms, 1 Gbit/s; default windows (shipped
build) and 16 MiB windows (patched build), the two connections on one
stream or a stream each; *alone* is the requests without the bulk
transfer. Bulk steady MiB/s and the answer times (percentiles per run,
median of the three runs). One cell (`V081-F-perconn-large`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/interactive.toml \
        --set run.threads=2 --set run.grace=5s \
        --set quic.stream-window=16MiB --set quic.send-window=32MiB --set tcp.buffer=16MiB \
        --set carrier.lanes=per-connection --set tcp.stack=0.8.1 --repeat 3

| windows | carrier | bulk steady 0.14 / 0.8.1 | answer p50 ms 0.14 / 0.8.1 | p99 ms 0.14 / 0.8.1 | max ms 0.14 / 0.8.1 | bulk TCP RTT p50 0.14 / 0.8.1 |
|---|---|---|---|---|---|---|
| default | one stream | 11.3 / 11.4 | 102 / 102 | 115 / 116 | 116 / 118 | 104 / 104 |
| default | stream per connection | 11.4 / 11.4 | 90.1 / 90.1 | 90.9 / 90.9 | 91.0 / 91.0 | 104 / 104 |
| 16 MiB | one stream | 111 / 111 | 133 / 132 | 178 / 193 | 232 / 233 | 134 / 134 |
| 16 MiB | stream per connection | 111 / 111 | 102 / 102 | 111 / 111 | 116 / 117 | 134 / 134 |
| default, no bulk | one stream | 0 / 0 | 90.8 / 90.8 | 91.0 / 91.0 | 91.0 / 91.0 | 91.0 / 90.8 |

Table G on 0.8.1: one upload on the stream carrier, 90 ms, 32 MiB windows
and TCP buffers (patched build), the IP MTU from 1220 to 65535 bytes,
behind 1 Gbit/s and without a link limit. One cell (`V081-G-mtu9000-1g`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set tcp.buffer=32MiB --set tcp.mtu=9000 --set tcp.stack=0.8.1 --repeat 3

| MTU | link | steady 0.14 | steady 0.8.1 | avg 0.14 / 0.8.1 | CPU s per GiB 0.14 / 0.8.1 | cores 0.14 / 0.8.1 |
|---|---|---|---|---|---|---|
| 1220 | 1 Gbit/s | 110 | 110 | 98.2 / 98.3 | 16.9 / 17.0 | 1.62 / 1.64 |
| 1500 | 1 Gbit/s | 111 | 111 | 98.8 / 99.3 | 16.3 / 16.5 | 1.57 / 1.60 |
| 9000 | 1 Gbit/s | 114 | 114 | 102 / 101 | 12.3 / 12.5 | 1.23 / 1.24 |
| 65535 | 1 Gbit/s | 114 | 114 | 100 / 100 | 11.7 / 11.8 | 1.15 / 1.16 |
| 1220 | unlimited | 301 (300-301) | 301 | 270 / 270 | 4.31 / 4.30 | 1.14 / 1.13 |
| 1500 | unlimited | 303 (302-303) | 302 (302-303) | 271 / 272 | 4.29 / 4.27 | 1.14 / 1.13 |
| 9000 | unlimited | 310 | 310 (310-311) | 278 / 279 | 4.00 / 4.03 | 1.09 / 1.10 |
| 65535 | unlimited | 311 | 311 | 275 / 275 | 3.80 / 3.82 | 1.02 / 1.02 |

* **G: no difference** (measured): every MTU from 1220 to 65535 gives
  the same rate, CPU per GiB and cores on 0.8.1 as on 0.14 (within 2 %),
  behind the link and without a limit. 0.8.1 takes an MSS of 65495 from
  an MTU of 65535 and scales its window to 32 MiB.
* **F: no difference** (measured): the bulk rate, the answer times (p50,
  p99, maximum) and the bulk connection's round trip are 0.14's within a
  few milliseconds in every cell, the requests alone included; the one
  larger gap, p99 193 against 178 ms with 16 MiB windows on one stream,
  is within the spread of the runs (177 to 202 ms on 0.14, 180 to 204 on
  0.8.1). The answer still waits behind the bulk transfer's queue in QUIC
  when both share a stream, on both versions.

## 10. Mixed: a 0.8.1 node and a 0.14 node

The cells of table A at 90 ms (the `-bm` cells: TCP buffer equal to the
window) and two cells of table B, with one node on 0.8.1 and the other on
0.14: the sender (node a) on 0.8.1, or the receiver (node b). Steady
MiB/s; the 0.14 and 0.8.1 columns are the cells with both nodes on one
version (published, and table VA/VB). One cell
(`Vmix-s081-B-datagram-qbbr-tnone-r90-l1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set carrier.kind=datagram --set tcp.cc=none \
        --set node.0.tcp-stack=0.8.1 --repeat 3

| cell | 0.14 to 0.14 | 0.8.1 to 0.8.1 | 0.8.1 sender, 0.14 receiver | 0.14 sender, 0.8.1 receiver | retx / timeouts: 0.8.1 to 0.14 | 0.14 to 0.8.1 |
|---|---|---|---|---|---|---|
| `A-stream-def-1g-r90-bm` | 11.4 (11.3-11.4) | 11.4 | 11.4 | 11.4 | 0 / 0 | 0 / 0 |
| `A-datagram-def-1g-r90-bm` | 13.2 | 13.2 | 13.2 | 13.2 | 0 / 0 | 0 / 0 |
| `A-stream-large-1g-r90-bm` | 111 | 111 | 111 | 111 | 0 / 0 | 0 / 0 |
| `A-datagram-large-1g-r90-bm` | 108 | 0.01 | 108 | 0.00 | 89793 / 3 | 119732 / 4 |
| `A-stream-def-unl-r90-bm` | 12.7 (12.6-12.7) | 12.6 (12.6-12.7) | 12.6 (12.6-12.7) | 12.6 (12.6-12.7) | 0 / 0 | 0 / 0 |
| `A-datagram-def-unl-r90-bm` | 13.2 | 13.2 | 13.2 | 13.2 | 0 / 0 | 0 / 0 |
| `A-stream-large-unl-r90-bm` | 303 (302-303) | 302 | 302 (302-303) | 303 (302-303) | 0 / 0 | 0 / 0 |
| `A-datagram-large-unl-r90-bm` | 355 (355-356) | 355 (354-356) | 356 (355-356) | 356 (355-356) | 0 / 0 | 0 / 0 |
| `B-stream-qbbr-tnone-r90-l0.1` | 64.2 (64.0-72.0) | 68.8 (59.9-70.2) | 60.2 (56.1-76.0) | 73.2 (67.1-76.0) | 0 / 0 | 0 / 0 |
| `B-datagram-qbbr-tnone-r90-l1` | 0.10 (0.01-0.11) | 0.01 (0.01-0.02) | 0.35 (0.32-0.40) | 0.01 (0.01-0.02) | 119736 / 8 | 59869 / 4 |

* **Every pair that works on one version works mixed** (measured): the
  stream cells and the datagram cells with default windows or no link
  limit give the same rates in all four combinations, without
  retransmission. The two versions interoperate (window scaling, SACK
  permitted in the SYN, MSS).
* **Where 0.8.1 fails, the receiver is the cause** (measured): with
  32 MiB windows behind the link on the datagram carrier (table A's
  stalled cell), a 0.8.1 sender and a 0.14 receiver reach 108 MiB/s, as
  two 0.14 nodes do; a 0.14 sender and a 0.8.1 receiver stall as two
  0.8.1 nodes do (0.00 MiB/s, 4 timeouts). The same with BBR and 1 % loss:
  0.35 MiB/s with the 0.14 receiver, 0.01 with the 0.8.1 receiver. This
  isolates the reassembly limit of section 4 from 0.8.1's sender (the
  retransmission timer and fast retransmit rules), which works here.
* For the VPN, where only the requestor runs smoltcp, this means a
  requestor on 0.8.1 receiving a download is exposed to the reassembly
  limit whenever frames are lost in front of it, which the provider's
  queue of 1024 frames does when it overflows (inferred). Section 11
  measures such a download, from a 0.14 sender with Cubic.
* One mixed case can hang (measured, in the tool's tests): with data in
  both directions between a 0.8.1 node and a 0.14 node on the datagram
  carrier, 100 Mbit/s, 20 ms round trip, 256 KiB buffers and 2 MiB each
  way, the upload of the 0.8.1 node never completed in 2 of 16 runs at
  0.1 % loss, and was still stalled after three minutes. The cause was not
  isolated. The test (`mixed_stacks_lossy_datagram`) is therefore not run
  by default.

## 11. The VPN as shipped

**The real settings** (read from yagna's branch `golem-p2p` and the
`ya-relay-stack` 0.5.0 it pins; inferred where marked). Only the
requestor runs smoltcp: a client's websocket ends at the requestor's
`Vpn` actor, which is a TCP endpoint on a smoltcp interface and sends
Ethernet frames over a reliable QUIC stream to the provider, where they
reach the VM's Linux TCP.

| Setting | Value | Where |
|---|---|---|
| Interface | Ethernet (TAP), MTU 1400: IP MTU 1386, MSS 1346 | `StackConfig::default`, `tap_iface` |
| Receive buffer | 4 MiB (the maximum of `Memory::default_tcp_rx`; the socket gets the maximum) | `socket.rs`, `tcp_socket` |
| Send buffer | 512 KiB, the per-peer send budget (`YA_VPN_PEER_SEND_BUDGET`); 128 KiB without a budget | `core/vpn/src/network.rs`, `stack_config` |
| Nagle | off | `TCP_NAGLE_ENABLED` |
| Delayed ACK | 40 ms | `TCP_ACK_DELAY` |
| Keep-alive, timeout | 30 s, 120 s | `TCP_KEEP_ALIVE`, `TCP_TIMEOUT` |
| Polling | on events (a frame in, data from the websocket) and every 250 ms (`YA_NET_STACK_POLL_MS`); smoltcp's own timers (`poll_delay`) are not used | `Network::spawn_local` |
| Frames to the transport | one QUIC stream per peer (the "unreliable" channel), fed from a queue of 1024 frames; a frame is dropped when the queue is full | `core/net/src/p2p/service.rs` (`push_ordered`), `transport.rs` (`PUSH_QUEUE`) |
| QUIC | as golem-p2p ships it | |

**The replica** (table VS): the pair scenario at 36, 90 and 150 ms
behind 1 Gbit/s, QUIC as shipped (shipped build), the `stream-drop`
carrier with a queue of 1024 packets, IP MTU 1386, receive buffer 4 MiB,
send buffer 512 KiB, Nagle off, delayed ACK 40 ms, and the nodes polled
every 250 ms besides on packets and on the workload (`tcp.poll-tick`, a
setting added for this; smoltcp's timers are then not used, as in
`ya-relay-stack`). Upload: node a (the requestor) sends. Download at
36 ms: node b sends with 4 MiB buffers (the VM has no send budget). The
same cells on 0.14, and the upload at 36 ms polled on smoltcp's timers
instead of the 250 ms tick. Then, closer to the real pair, the requestor
(node a) on 0.8.1 against a VM (node b) on 0.14 with Cubic and 4 MiB
buffers, standing in for the VM's Linux TCP (`VS-mix`, both directions,
36, 90 and 150 ms).

One cell (`VS-081-up-r36`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=18ms --set network.rate=1gbit --set network.queue=4MiB \
        --set carrier.kind=stream-drop --set carrier.queue=1024p --set tcp.mtu=1386 \
        --set tcp.rx-buffer=4MiB --set tcp.tx-buffer=512KiB --set tcp.nagle=false \
        --set tcp.ack-delay=40ms --set tcp.poll-tick=250ms --set tcp.stack=0.8.1 --repeat 3

(`VS-mix-down-r36` adds `--set node.0.tcp-stack=0.8.1 --set node.1.tcp-cc=cubic
--set node.1.tcp-buffer=4MiB --set transfer.0.direction=download` instead of
`--set tcp.stack=0.8.1`.) Steady MiB/s (average), real figures from yagna's
measurements (two servers 36 ms apart, one connection); timeouts, packets
dropped by the queue of 1024 and the longest gap for both 0.8.1 / both
0.14 / mixed:

| direction | RTT ms | loss % | polled | real, 1 connection | both 0.8.1 | both 0.14 | requestor 0.8.1, VM 0.14 Cubic | timeouts | queue drops | longest stall ms |
|---|---|---|---|---|---|---|---|---|---|---|
| up | 36 | 0 | 250 ms | 14.3 | 13.8 (13.5) | 13.8 (13.5) | 13.8 (13.5) | 0 / 0 / 0 | 0 / 0 / 0 | 16.1 / 11.3 / 15.7 |
| up | 90 | 0 | 250 ms | - | 5.55 (5.54-5.55) (5.25) | 5.54 (5.54-5.55) (5.25) | 5.55 (5.54-5.55) (5.25) | 0 / 0 / 0 | 0 / 0 / 0 | 24.0 / 24.7 / 25.0 |
| up | 150 | 0 | 250 ms | - | 3.33 (3.04) | 3.33 (3.04) | 3.33 (3.04) | 0 / 0 / 0 | 0 / 0 / 0 | 60.0 / 60.6 / 59.8 |
| down | 36 | 0 | 250 ms | 6.5 | 2.18 (0.97-3.00) (1.64) | 0.23 (0.39) | 6.60 (6.57-13.4) (5.29) | 1 / 4 / 64 | 49150 / 11231 / 2950 | 4642 / 8170 / 1153 |
| down | 90 | 0 | 250 ms | - | - | - | 3.38 (3.24-3.48) (3.10) | - / - / 38 | - / - / 1573 | - / - / 1277 |
| down | 150 | 0 | 250 ms | - | - | - | 3.13 (2.97-3.41) (2.02) | - / - / 28 | - / - / 1274 | - / - / 1334 |
| up | 36 | 0 | timers | - | 13.8 (13.5) | 13.8 (13.5) | - | 0 / 0 / - | 0 / 0 / - | 15.9 / 11.9 / - |
| up | 36 | 0.1 | 250 ms | - | 1.62 (1.62-1.63) (1.90) | 1.61 (1.61-1.62) (1.82) | - | 0 / 0 / - | 0 / 0 / - | 58.4 / 54.3 / - |
| up | 36 | 1 | 250 ms | - | 0.39 (0.39-0.40) (0.41) | 0.39 (0.41) | - | 0 / 0 / - | 0 / 0 / - | 102 / 112 / - |

* **Upload: the replica gives the real figure, and the send budget sets
  it** (measured on the simulator; that the same limit sets the real
  figure is inferred). 13.8 MiB/s at 36 ms against 14.3 to 14.5 MiB/s
  measured on the real VPN; 5.55 at 90 ms and 3.33 at 150 ms. These are
  512 KiB per round trip (13.9, 5.56 and 3.33 MiB/s): the send budget is
  the send buffer, so it is the window. 0.14 gives the same to the third
  digit, with no retransmission and TCP's round trip equal to the path's
  (36.4 ms): nothing waits in a queue and nothing is dropped, so the TCP
  version does not matter. Polling on smoltcp's timers instead of the
  250 ms tick changes nothing. The real upload does not grow with 8 or 32
  connections (14.5 MiB/s), which fits a budget shared by the
  connections to one peer (inferred).
* With 0.1 and 1 % random loss on the path, QUIC's Cubic (as shipped)
  holds both versions to 1.6 and 0.39 MiB/s, without any TCP
  retransmission (measured; the results document's table B shows the
  same for 0.14).
* **Download with smoltcp as the VM's sender is no replica**: 2.18 MiB/s
  (0.97 to 3.00) on 0.8.1 and 0.23 on 0.14, against 6.5 MiB/s real. A
  4 MiB window without congestion control overflows the queue of 1024
  frames at once (49 000 drops per run on 0.8.1, 11 000 on 0.14), and each
  version's recovery then sets the rate, as in table C: 0.8.1's go-back-N
  fast retransmits (about 20 per run) against 0.14's timeouts of a second
  and more (4 per run, 8.2 s without data). 0.8.1 delivered 28 to 31 MiB
  and nothing after 6.7 to 10.5 s (its RTT estimate at the 10 s ceiling),
  0.14 6.6 MiB (measured).
* **Download with the VM on 0.14 with Cubic: the real figure** (measured
  on the simulator): 6.60 MiB/s (6.57 to 13.4) at 36 ms against 6.5 real
  for one connection; 3.38 at 90 ms and 3.13 at 150 ms. Congestion control
  keeps the queue's drops at 1 300 to 3 000 per run (49 000 with 0.8.1 as
  the sender), but each overflow still costs a recovery, with gaps of up
  to 1.3 s. The upload is unchanged with the VM on 0.14 (13.8 MiB/s): the
  receiver does not matter there.
* So the replica reproduces both real figures, and they have different
  causes: the upload is the send budget per round trip; the download is
  the VM's sender, with congestion control, running into the provider's
  queue of 1024 frames, which drops (inferred for the real VPN, where
  Linux's TCP recovers from losses better than smoltcp 0.14 does, so the
  close match may be partly chance).
* The sniffer's timeout count for the 0.14 sender with Cubic (28 to 64 per
  run) overstates: in the slow start after a timeout each resent segment
  is again the first unacknowledged one and counts as another (inferred;
  its emulated timeout ran up to the 60 s ceiling, which one real
  timeout a second could not do).

**What the replica leaves out** (so the comparison with the real figures
is *inferred*, not measured):

* The provider's end is the VM's Linux TCP (Cubic, SACK-based recovery,
  its own buffers and autotuning), not smoltcp. In the upload it is the
  receiver; in the download the sender. smoltcp without congestion
  control is a different TCP altogether; smoltcp 0.14 with Cubic (the
  `VS-mix` cells) is closer, but has no SACK-based recovery, a 1 s
  minimum timeout (Linux: 200 ms) and no receive-buffer autotuning.
* The rest of the real path: the client's websocket into the requestor,
  the provider's bus, the exe unit, the runtime and the VM's virtio
  network device; Ethernet frames (14 bytes more per packet; the replica
  keeps the same MSS); the real network between the two servers (36 ms,
  rate and loss unknown).
* The send budget is shared between a requestor's connections to a peer
  (`budget.rs`); the replica has one connection with the whole budget as
  its send buffer.
* The 250 ms tick applies to both replica nodes; in yagna only the
  requestor polls on a tick, the VM's kernel runs its own timers.
* Keep-alive and the 120 s timeout are off.

## 12. 0.8.1 with upstream's fixes

The cells where 0.8.1 timed out or stalled, again with three changes to
`ya-smoltcp` 0.1.0, each a port of an upstream change (section 3), built
in copies of the repository (`smoltcp-experiments/patches/`):

* *timer fix*: the fork's branch `ya-smoltcp-timer-fix` (7a391b5): the
  retransmission timer runs until everything is acknowledged and an ACK of
  new data restarts it (upstream 0.9.0 and 0.13.0);
* *assembler fix*: the next expected segment is always accepted, even with
  the reassembly buffer full (upstream 8bd28ab, 0.9.0); run on table A's
  stalled cells and two of table B's;
* *all three*: both, and an expired retransmission timer or a fast
  retransmit acted on even when new data could be sent (upstream d84a898,
  0.14.0, without its one-segment fast retransmit).

Each change has unit tests in its diff (the crate's TCP and assembler
tests pass with each and with all three); the retransmit fix's test fails
on the unpatched crate (checked), and the assembler fix's case was checked
against the unpatched crate with the program of section 4. Steady MiB/s
(average) on each build, then timeouts, MiB retransmitted and the longest
gap without data on 0.8.1 / the timer fix / the assembler fix / all three
("-" where a cell was not run on a build):

| cell | 0.14 | 0.8.1 | timer fix | assembler fix | all three | timeouts | MiB retransmitted | longest stall ms |
|---|---|---|---|---|---|---|---|---|
| `A-datagram-large-1g-r150-bm` | 108 (65.8) | 6.39 (0.00-11.3) (4.81) | - | 108 (77.1-109) (73.7) | - | 7 / - / 2 / - | 234 / - / 64.0 / - | 2246 / - / 918 / - |
| `A-datagram-large-1g-r36-bm` | 109 (108-109) (76.7) | 4.41 (0.00-52.3) (2.82) | 0.01 (0.00-1.66) (0.99) | 109 (108-109) (88.7) | 108 (108-109) (103) | 9 / 11 / 2 / 0 | 258 / 351 / 64.0 / 38.4 | 3194 / 11122 / 919 / 81.5 |
| `A-datagram-large-1g-r90-bl` | 109 (69.1) | 41.5 (40.1-42.1) (1.65) | - | 95.8 (52.3-109) (57.8) | - | 4 / - / 4 / - | 256 / - / 131 / - | 19.4 / - / 2368 / - |
| `A-datagram-large-1g-r90-bm` | 108 (66.5) | 0.01 (1.65) | 0.04 (0.00-3.52) (3.51) | 108 (99.6-108) (74.0) | 108 (93.5) | 8 / 11 / 3 / 0 | 256 / 314 / 96.0 / 65.1 | 5546 / 6354 / 873 / 198 |
| `A-datagram-large-1g-r90-bs` | 108 (77.4) | 76.4 (1.57-91.9) (10.5) | - | 83.0 (80.7-87.5) (71.6) | - | 11 / - / 9 / - | 188 / - / 107 / - | 854 / - / 373 / - |
| `B-stream-drop-qbbr-tnone-r90-l0.01` | 0.31 (0.30-0.31) (0.34) | 8.24 (2.14-11.9) (2.62) | 9.95 (9.71-9.99) (6.15) | - | 8.23 (7.92-9.72) (5.57) | 1 / 0 / - / 0 | 318 / 687 / - / 699 | 1672 / 276 / - / 277 |
| `B-stream-drop-qbbr-tnone-r90-l0.1` | 0.34 (0.25-0.53) (0.34) | 6.82 (4.85-6.84) (2.39) | 5.55 (0.87-6.51) (4.72) | - | 7.55 (6.76-7.85) (4.96) | 2 / 0 / - / 0 | 335 / 570 / - / 657 | 1110 / 409 / - / 354 |
| `B-stream-drop-qbbr-tnone-r90-l1` | 0.38 (0.27-0.43) (0.34) | 1.04 (0.75-4.28) (0.93) | 7.04 (5.78-7.34) (2.85) | - | 5.45 (5.35-6.65) (3.49) | 4 / 0 / - / 0 | 160 / 415 / - / 491 | 2610 / 449 / - / 390 |
| `B-stream-drop-qcubic-tnone-r90-l0.01` | 0.43 (0.37-0.47) (0.34) | 2.35 (1.08-5.50) (2.55) | 4.85 (4.06-8.29) (3.93) | - | 4.10 (3.62-4.64) (3.50) | 2 / 0 / - / 0 | 302 / 448 / - / 479 | 2609 / 616 / - / 620 |
| `B-stream-drop-qcubic-tnone-r90-l0.1` | 0.24 (0.22-0.26) (0.34) | 0.08 (0.02-0.08) (0.42) | 0.07 (0.07-0.08) (0.42) | - | 0.07 (0.06-0.07) (0.42) | 5 / 5 / - / 5 | 159 / 159 / - / 159 | 5684 / 5670 / - / 5722 |
| `B-stream-drop-qcubic-tnone-r90-l1` | 0.17 (0.09) | 0.17 (0.09) | 0.17 (0.09) | - | 0.17 (0.16-0.17) (0.09) | 3 / 6 / - / 6 | 64.0 / 112 / - / 112 | 153 / 151 / - / 154 |
| `B-datagram-qbbr-tnone-r90-l0.01` | 2.74 (0.07-6.93) (3.04) | 18.1 (4.39-18.8) (2.22) | 4.61 (4.33-27.5) (3.05) | - | 7.73 (4.91-12.8) (5.74) | 9 / 10 / - / 3 | 155 / 193 / - / 136 | 829 / 5570 / - / 5987 |
| `B-datagram-qbbr-tnone-r90-l0.1` | 3.17 (3.09-3.34) (1.49) | 3.05 (2.78-9.84) (2.08) | 22.0 (12.4-34.5) (2.12) | 8.49 (6.59-8.78) (5.58) | 29.4 (26.4-30.3) (19.0) | 8 / 10 / 10 / 440 | 128 / 192 / 160 / 434 | 5956 / 540 / 1574 / 233 |
| `B-datagram-qbbr-tnone-r90-l1` | 0.10 (0.01-0.11) (0.08) | 0.01 (0.01-0.02) (0.00) | 0.04 (0.04-0.05) (0.00) | 1.10 (0.07-1.22) (0.78) | 16.1 (0.00-16.4) (11.7) | 8 / 10 / 7 / 471 | 128 / 176 / 128 / 510 | 1624 / 852 / 1806 / 488 |
| `B-datagram-qcubic-tnone-r90-l0.01` | 7.13 (7.12-7.72) (6.60) | 6.46 (6.41-6.93) (6.62) | 4.73 (4.73-5.51) (8.59) | - | 5.27 (5.24-5.27) (7.47) | 5 / 10 / - / 87 | 22.5 / 25.7 / - / 35.5 | 2721 / 4094 / - / 494 |
| `B-datagram-qcubic-tnone-r90-l0.1` | 0.29 (0.36) | 1.69 (1.68-1.73) (0.05) | 1.70 (1.69-1.71) (0.05) | - | 0.38 (0.51) | 0 / 0 / - / 22 | 0 / 0 / - / 6.91 | 17.5 / 19.1 / - / 2046 |
| `B-datagram-qcubic-tnone-r90-l1` | 0.06 (0.05-0.06) (0.03) | 0.09 (0.09-0.10) (0.00) | 0.10 (0.00) | - | 0.05 (0.04) | 0 / 0 / - / 7 | 0 / 0 / - / 2.64 | 18.0 / 16.5 / - / 7285 |
| `B-ge-datagram-qbbr-tnone-r90` | 2.52 (2.49-6.97) (3.63) | 11.5 (5.96-16.0) (3.36) | 6.30 (6.18-20.6) (5.52) | - | 43.7 (43.0-44.6) (28.8) | 10 / 9 / - / 235 | 145 / 171 / - / 263 | 5980 / 6056 / - / 266 |
| `C-drop1024-qbbr-tnone-l0.1` | 0.46 (0.30-0.49) (0.34) | 7.77 (6.57-9.31) (3.24) | 8.32 (8.17-8.87) (2.82) | - | 7.93 (6.48-7.99) (5.02) | 2 / 0 / - / 0 | 444 / 397 / - / 658 | 1597 / 350 / - / 349 |
| `C-drop1024-qcubic-tnone-l0` | 0.62 (0.61-0.62) (0.34) | 10.4 (9.86-10.8) (6.30) | 10.4 (10.2-10.4) (6.32) | - | 10.4 (9.23-10.8) (6.24) | 0 / 0 / - / 0 | 688 / 688 / - / 688 | 270 / 276 / - / 273 |
| `C-drop8192-qcubic-tnone-l0.1` | 1.14 (0.67) | 1.19 (1.14-1.25) (0.68) | 1.15 (1.14-1.15) (0.67) | - | 1.14 (1.14-1.15) (0.68) | 6 / 9 / - / 9 | 112 / 160 / - / 160 | 132 / 131 / - / 129 |

* **The assembler fix alone removes table A's stall** (measured): 0.8.1
  reaches 83 to 109 MiB/s in the five cells (0.14: 108 to 109), and the
  two BBR datagram cells of table B improve too (8.49 and 1.10 MiB/s
  against 3.05 and 0.01; 0.14: 3.17 and 0.10). The timer fix alone does
  nothing there (0.01 to 0.04 MiB/s).
* **The timer fix alone** (the fork's branch) helps where a queue drops in
  front of the stream, under BBR and at 0.01 % loss under Cubic: no
  timeouts (0 instead of 1 to 4 per run), gaps of 0.3 to 0.6 s instead
  of 1.1 to 2.6 s, and a higher rate in four of these five cells (4.85
  against 2.35, 9.95 against 8.24, 7.04 against 1.04 MiB/s; table C under
  BBR 8.32 against 7.77), a lower one in the fifth (5.55 against 6.82,
  within the spread of the runs). Under Cubic at 0.1 and 1 % it changes
  nothing, and it does not make 0.8.1 retransmit on the datagram carrier
  under Cubic (still nothing: the retransmission is held back while new
  data can be sent).
* **All three** (measured): table A's two cells at 108 MiB/s with no
  timeout and gaps of 82 and 198 ms, and a higher average than 0.14 (103
  and 93.5 against 76.7 and 66.5 MiB/s). The datagram carrier under BBR
  well above 0.14: 29.4 against 3.17 MiB/s at 0.1 %, 16.1 against 0.10
  at 1 %, 43.7 against 2.52 with the Gilbert-Elliott losses. Under Cubic
  0.8.1 now retransmits (22 timeouts per run at 0.1 %) and delivers about
  what 0.14 does (average 0.51 against 0.36 MiB/s at 0.1 %, 0.04 against
  0.03 at 1 %, 7.47 against 6.60 at 0.01 %). The cells with a dropping
  queue behave as with the timer fix alone.
* **At a price** (measured): with its short timeout, go-back-N and no
  congestion control, the fixed 0.8.1 retransmits much more on the
  datagram carrier: 263 to 510 MiB in a run under BBR (0.14: 48 to
  64 MiB), 235 to 471 timeouts per run as the sniffer counts them. The
  carrier's QUIC controller absorbs the excess (inferred); TCP congestion
  control (0.14's Reno or Cubic) is the results document's answer for the
  datagram carrier, and 0.8.1 has none.
* So the three defects explain 0.8.1's failures on the datagram carrier:
  with upstream's three changes ported it works there, as 0.14 does
  (measured on these cells; inferred beyond them).

## 13. Bugs and limits of 0.14, checked on 0.8.1

The results document found four limits of smoltcp 0.14 on lossy carriers.
On 0.8.1:

| In 0.14 | In 0.8.1 | How it shows here |
|---|---|---|
| A fast retransmit is lost when the device refuses the packet at that moment (`pending_fast_retransmit` is cleared before the packet is sent) | **Not lost.** The third duplicate ACK arms the timer for an immediate retransmission, and the rewind happens before the packet is sent and stays when the device refuses it (code). But 0.8.1's fast retransmit has its own limits: it is go-back-N; it goes out only once the socket has nothing new to send; and if new data was sent first, the retransmission timer replaces it (code) | tables B and C (measured): on the datagram carrier, where the device refuses packets, 0.14 sent 0 to 12 fast retransmits per run and missed 0 to 5; 0.8.1 sent none in 11 of the 13 cells (1 and 3 in the others) and missed 0 to 5, its third duplicate ACKs arriving while it had new data to send. On `stream-drop`, where the device never refuses, 0.14 missed none and 0.8.1 0 to 5; in table C without loss 0.8.1 sent 41 to 45 go-back-N fast retransmits per run (0.14: 4 to 8) |
| Reno grows its window by at most one segment per ACK, whatever the ACK covers | **Not applicable**: 0.8.1 has no congestion control; it sends its whole window at once, as 0.14 with `none` | table A: the same ramp-up and rate as 0.14 with `none` (measured) |
| The receiver keeps four out-of-order ranges and drops segments that would need a fifth | **31 ranges, and a worse failure**: when it holds 31 it also drops the next expected segment unless that one reaches the first range, so a go-back-N retransmission cannot fill a hole (code, and the two assemblers checked directly, section 4). Fixed upstream in 0.9.0 | table A: datagram carrier, 16 to 64 MiB windows behind the link, 28 to 178 MiB in a run against 809 to 943 (measured); section 12 with the fix ported |
| The minimum retransmission timeout is a fixed 1 s, doubled at each timeout | **10 ms minimum**, the smoothed round trip plus four deviations (at least 5 ms), 700 ms before the first sample, at most 10 s, no doubling (code). The timer stops at any ACK of new data and starts again only after a send that leaves nothing more to send | tables C and E (measured): in table C without loss 0.8.1 timed out never where 0.14 did 3 to 4 times per run, with gaps of 240 to 310 ms against 4.2 to 8.2 s. On the stream carrier its shorter timeout fired only at the start of table E's exchange (its 700 ms before the first sample; 0.14's 1 s fired in two of six runs) and never after QUIC's repair (table VBW: timeouts of 114 to 294 ms under BBR with default windows, longest gaps 58 to 207 ms) |

Other differences found on the way, from the code:

* **Retransmission timer stopped while data is outstanding.** An ACK of new
  data stops 0.8.1's timer; it starts again only after a send that leaves
  the socket with nothing more to send. If the rest of the data in flight
  is lost and nothing more is sent, no timer runs; in yagna the keep-alive
  (30 s) would end the wait, in these runs nothing would. The fork's
  unpublished timer fix and 0.14 keep the timer running (section 3).
  Measured with the fork's timer fix (section 12): where a queue drops in
  front of the stream, under BBR and at 0.01 % loss under Cubic, the
  timeouts go (0 instead of 1 to 4 per run) and the longest gaps shrink
  from 1.1 to 2.6 s to 0.3 to 0.6 s, mostly at a higher rate; under
  Cubic at 0.1 and 1 % the timeouts and the rate stay; where the receiver
  is stuck or retransmissions are held back, it changes nothing.
* **Window updates after every increase**: 0.8.1's receiver sends an ACK
  whenever its window grew (after the delayed ACK); 0.14 waits for the
  window to double. No difference in rate in table A (measured).
* **Duplicate ACKs without a window check**: 0.8.1 counts a pure window
  update as a duplicate ACK; 0.14 does not (RFC 5681). With 0.8.1's
  receiver acknowledging every segment it already holds at once, a
  go-back-N retransmission brings back one duplicate ACK per such segment
  (170 000 to 240 000 per run in table A's stalled cells, measured).
* **No zero-window probes**: a sender facing a zero window relies on the
  receiver's window update arriving; 0.14 probes. Zero windows occurred
  only in some datagram runs, 1 to 4 per run on 0.8.1 and 1 to 12 on 0.14
  (measured); whether a lost window update then delayed 0.8.1 was not
  separated from the other causes of its stalls (not measured).

## 14. What moving the VPN to 0.14 would touch

Read from yagna (the fork's branch `golem-p2p`) and from the ya-relay
revision its `Cargo.lock` pins for `ya-relay-stack` 0.5.0 (8d27390); not
built or changed.

**Where smoltcp 0.8.1 is used.** Only the requestor runs a smoltcp stack for
the VPN: `core/vpn` (the `Vpn` actor) on `ya-relay-stack` 0.5.0, through
`ya-utils-networking`. The provider's exe unit relays the VM's frames and
has no TCP stack for the VPN; its stack for outbound internet traffic
(`exe-unit/src/network/inet.rs`) uses the same `ya-relay-stack`. yagna's
`Cargo.lock` also has smoltcp 0.10.0, through `ya-relay-stack` 0.5.1 of
upstream ya-relay, used by `ya-relay-client` and `ya-relay-core` (the
relay network's client); so two versions of smoltcp, and two of
`ya-relay-stack`, are already built into yagna.

**Lines that name a smoltcp item** (outside tests / in tests; a simple
count of lines naming an imported item, `use` lines left out). `core/vpn`
and `core/net` depend on `ya-smoltcp` directly (as `smoltcp`, version
`0.1`); the exe unit reaches it through `ya-utils-networking`:

| Where | Lines | Functions (outside tests) | Items |
|---|---|---|---|
| `core/vpn/src/network.rs` | 14 / 15 | `create_network`, `create_stack_network`, `create_ethernet_addr`, `net_route`, `connect_socket`, a message `handle` | `IpCidr`, `IpAddress`, `IpEndpoint`, `Route`, `EthernetAddress`, `HardwareAddress`; tests: `TcpState`, `Ipv4Address`, Ethernet, IPv4 and TCP packets |
| `core/vpn/src/budget.rs` | 4 / 5 | `share`, `allowance`, `wake`, `queues` | `SocketHandle`, `IpAddress`; tests: UDP sockets and buffers |
| `core/net/src/p2p/router.rs` | 0 / 96 | none (tests only) | building and parsing Ethernet, IPv4, IPv6, ICMP and TCP packets (`*Repr`, `*Packet`, `TcpSeqNumber`, `ChecksumCapabilities`) |
| `exe-unit/src/network/inet.rs` | 20 / 0 | `create_network`, `bind`, `disconnect`, `get_handle`, `as_socket_desc`, `ip_packet_to_socket_desc`, `conv_ip_addr` | `IpAddress`, `IpCidr`, `IpEndpoint`, `SocketHandle`, `Ipv4Address`, `Ipv6Address`, `EthernetAddress`, `HardwareAddress` (the stack for outbound internet traffic, not the VPN) |
| `ya-relay-stack` 0.5.0, 8 files | 164 / 27 | the interface, device, sockets, polling and errors | `socket.rs` 53, `stack.rs` 32, `interface.rs` 18, `device.rs` 18, `connection.rs` 17, `network.rs` 14, `packet.rs` 6, `patch_smoltcp.rs` 6 |

So yagna itself has 38 such lines outside tests in three files, all of
them addresses, endpoints, routes and handles; the TCP stack, the device
and the polling are in `ya-relay-stack`, where the real work of an upgrade
is.

**What changes from 0.8.1 to 0.14** for those uses (smoltcp's changelog and
the two sources):

| Item | Where | Change |
|---|---|---|
| `Interface`, `InterfaceBuilder`, `NeighborCache`, `Routes`; the interface owns device and sockets | `ya-relay-stack` `interface.rs`, `stack.rs` | builder removed (0.9): `Interface::new(Config, &mut device, now)`; device and `SocketSet` passed to each call; addresses, routes and neighbours in fixed-size `heapless` storage (by default 2 addresses, 2 routes, 8 neighbours, raised by Cargo features). A redesign of the stack's ownership |
| `iface.poll(now) -> Result<bool>`, and the retry on `Error::Unrecognized` | `stack.rs` | `poll(now, &mut device, &mut sockets) -> PollResult`, no errors |
| `add_socket`, `get_socket`, `get_socket_and_context`, `remove_socket`, `sockets()` | `stack.rs`, `connection.rs`, `patch_smoltcp.rs`, `network.rs` | `SocketSet::add`, `get_mut`, `remove`, `iter`; `iface.context()`. `get_mut` still panics on a missing handle, so `GetSocketSafe` stays |
| `phy::Device<'a>`, `RxToken`, `TxToken` | `device.rs` | generic associated types; tokens without a timestamp; the received packet as `&[u8]`; `consume` returns no `Result` |
| `smoltcp::Error`, `Result` (`Exhausted`, `Unrecognized`) | `stack.rs`, `socket.rs`, `connection.rs` | removed; an error type per operation (`tcp::SendError`, `RecvError`, `ConnectError`, `udp::BindError`, ...) |
| `TcpSocket`, `UdpSocket`, `IcmpSocket`, `RawSocket`, their buffers and metadata, `TcpState` | `socket.rs`, `stack.rs`, `budget.rs` tests, `network.rs` tests | `tcp::Socket`, `udp::Socket`, ..., `tcp::State`: renames; `raw::Socket::new` takes `Option`s |
| `listen`, `bind`, `connect`, UDP `send_slice` / `recv` | `stack.rs`, `socket.rs` | `IpListenEndpoint`; UDP metadata instead of an endpoint |
| `IpEndpoint` (`Default`, `is_specified`), `IpAddress::Unspecified` | `connection.rs`, `socket.rs`, `network.rs`, `core/vpn/src/network.rs`, `inet.rs` | no unspecified address; a TCP socket's endpoints are `Option`s; matches on `Unspecified` go |
| `Ipv4Address`, `Ipv6Address` (`.0`, `from_bytes`, `as_bytes`) | `packet.rs`, `inet.rs`, `core/vpn/src/network.rs`, router tests | aliases of `core::net::Ipv4Addr` / `Ipv6Addr`: `octets()`, `From<[u8; 4]>` |
| Wire types (`EthernetFrame`, `Ipv4Packet`, `Ipv4Repr`, `TcpRepr`, ...) | router tests, `network.rs` tests | mostly the same; `protocol` is `next_header`; `TcpRepr` has new fields (timestamps) |
| TCP setters (`set_nagle_enabled`, `set_ack_delay`, `set_keep_alive`, `set_timeout`), wakers, `IpCidr`, `EthernetAddress`, `HardwareAddress`, `Route` | everywhere | unchanged or nearly |
| Behaviour | the stack's users | minimum RTO 1 s instead of 10 ms, backoff, retransmission no longer held back by new data, a one-segment fast retransmit, a choice of congestion control, 4 out-of-order ranges by default, zero-window probes (section 2); the send budget (`budget.rs`) was tuned for 0.8.1 without congestion control |
| Toolchain | the crates that depend on smoltcp | smoltcp 0.14 is edition 2024 with a minimum Rust of 1.91; yagna builds with Rust 1.97 (`mise.toml`), so a dependency on edition 2024 is no obstacle; its own crates can stay on edition 2018 |

Upstream ya-relay already moved `ya-relay-stack` to smoltcp 0.10 (the 0.5.1
in yagna's lock). 0.10 has the assembler fix (0.9.0) and the first timer
fix, but not the rest of the timer fixes, the one-second minimum RTO
(0.13.0) or the retransmission no longer waiting for new data to run out
(0.14.0) (section 3, from upstream's history; 0.10 was not run). From
0.10 to 0.14 the remaining API steps are the IP types of `core::net`
(0.12), the `&[u8]` receive token (0.12), `consume` without `Result`
(0.13), `raw::Socket::new` (0.13) and the congestion-control API (0.14).
The VPN's own changes on top (the send budget's `Network::send_queue`,
the requestor's frame path) would have to be carried onto that version
(inferred; not tried).

## 15. Answers

1. **Does QUIC's repair ever make 0.8.1 retransmit on the stream
   carrier?** No, in every run. *Measured*: 0 retransmissions, fast
   retransmits and timeouts in all 0.8.1 stream cells of tables A, B, C,
   D, F and G (171 runs), with 16 and 32 MiB windows, 0.01 to 1 % random
   loss and the Gilbert-Elliott losses; and 0 in the 24 runs of the
   stream carrier with default windows (table VBW), where TCP's round
   trip and 0.8.1's timeout are shortest (timeout 114 to 294 ms under
   BBR, longest gap 58 to 207 ms). *Inferred*, from the code: the
   0.8.1 timer is stopped by every ACK of new data and runs only when the
   sender has nothing new to send, so it measures the gap since the last
   ACK of new data, and on the stream that gap stayed far below the
   timeout. The stream can still delay an ACK long enough without any
   loss: in table E's exchange, where the ACKs share a stream with data
   going the same way, 0.8.1 timed out once at the start of every run
   and 0.14 in two of six (section 8).
2. **What can 0.8.1 do?** Window scaling to 1 GiB, windows of 64 MiB
   measured; MSS from the MTU up to 65495; SACK only as a receiver (one
   block); no congestion control; delayed ACK and Nagle as in 0.14
   (section 2, *from the code*; the rates of tables A and G *measured*).
   On the stream carrier the rate, CPU per GiB and peak memory are those of
   0.14 (*measured*, tables A, D, G).
3. **Where do the versions differ?** Only where packets are lost in front
   of TCP (*measured*):
   * a queue that drops in front of the stream (tables B and C, the VPN's
     download): 0.8.1 is faster in 16 of the 21 cells, by up to 70 times,
     equal in 4, slower in 1, because its fast retransmit goes out at once
     when the whole window is in flight and its timeout has no one-second
     floor; it retransmits 1.3 to 14 times as many bytes;
   * the datagram carrier with large windows: 0.8.1's receiver stalls
     once it holds 31 out-of-order ranges (28 to 178 MiB in a run against
     809 to 943), and its sender holds every retransmission back while it
     has new data to send (nothing at all retransmitted under Cubic at
     1 % loss, and at 0.1 % at 90 ms);
   * where neither works (TCP without congestion control on the datagram
     carrier with loss) they fail in different ways (section 5).
4. **Which of 0.14's known limits does 0.8.1 share?** (section 13) The
   lost fast retransmit: no, but 0.8.1 holds it back while new data can be
   sent (*code*, consistent with the counts). Reno's growth: not
   applicable. Four out-of-order ranges: 0.8.1 keeps 31 but then drops
   the next expected segment, a worse failure (*measured*, section 4).
   One-second minimum RTO: no; 0.8.1's is 10 ms and follows the round
   trip, and here that meant fewer timeouts, not more: none where 0.14
   had 3 to 4 per run in table C, and on the stream carrier only the one
   at the start of table E's exchange (*measured*).
5. **Is the VPN's measured throughput reproduced?** Upload yes: 13.8 MiB/s
   at 36 ms against 14.3 to 14.5 real, set by the 512 KiB send budget per
   round trip (*measured* on the simulator, the cause *inferred* for the
   real VPN). Download yes, once the VM's sender has congestion control
   (0.14 with Cubic standing in for Linux): 6.60 MiB/s against 6.5 real,
   set by losses at the provider's queue of 1024 frames (*measured* on the
   simulator, the cause *inferred*); with smoltcp without congestion
   control as the sender it is 0.23 to 2.2 MiB/s.
6. **Do upstream's fixes make 0.8.1 behave like 0.14?** On the datagram
   carrier yes, and more (*measured*, section 12): the assembler fix
   alone lifts table A's stall; the timer fix alone only shortens the
   gaps behind a dropping queue; with all three 0.8.1 reaches 0.14's rate
   in table A, beats it under BBR in table B (16.1 against 0.10 MiB/s at
   1 % loss) while retransmitting five to nine times as much, and comes
   close to it under Cubic.

## 16. Moving the VPN to smoltcp 0.14: pros and cons

**Facts** (measured here unless marked):

| | For 0.14 | Against 0.14 / for staying |
|---|---|---|
| Stream carrier, nothing dropped (the VPN's upload) | | no difference in rate, CPU or memory; the as-shipped upload is the same to the third digit on both (13.8 / 5.55 / 3.33 MiB/s at 36 / 90 / 150 ms) |
| A queue dropping in front of the stream (the VPN's push queue of 1024 frames) | 0.8.1 retransmits 1.3 to 14 times as many bytes | 0.14 is slower in 16 of 21 cells, by up to 70 times (tables B, C), with gaps of 3 to 8 s, from its one-second minimum timeout with doubling. In the as-shipped download with a sender without congestion control, 0.14 gave 0.23 MiB/s against 2.18 on 0.8.1 (section 11) |
| Datagram carrier, large windows or loss | 0.14 works where 0.8.1 stalls (809 to 943 MiB against 28 to 178 in table A); 0.14 retransmits while new data waits; 0.14 has Reno and Cubic, which the datagram carrier needs (results document) | |
| Known defects | 0.8.1's reassembly drops the next expected segment when full (fixed in 0.9.0); its timer stops with data outstanding (fixed 0.9 to 0.13); retransmissions wait for new data to run out (fixed in 0.14.0) (section 3) | 0.14 loses a fast retransmit the device refuses; Reno grows one segment per ACK (results document) |
| Code | upstream, maintained; the fork's only fix (SACK overflow) is upstream since 0.13.1 | 38 lines in yagna and 164 in `ya-relay-stack` (outside tests) name smoltcp items; the interface's ownership model changed (section 14); edition 2024, Rust 1.91 or later (yagna uses 1.97) |
| Binary | | yagna already links two smoltcp versions (0.8.1 and 0.10.0), so a third during a move costs only size *(inferred)* |

**Judgement** (not measured):

* **For the VPN as it runs today the version is not what limits it.** The
  upload is the send budget per round trip on both versions, and QUIC's
  repair never woke 0.8.1's timer. Moving to 0.14 would not by itself make
  the VPN faster.
* **The drop in the push queue is where the versions part.** There 0.8.1's
  quick, wasteful recovery is an advantage, and 0.14's one-second minimum
  timeout with doubling a regression: seconds without data at every
  overflow (tables B and C, the download replica). Moving to 0.14 should
  therefore come with not dropping frames in front of the stream
  (back-pressure into the stack, as the tool's `stream` carrier does), or
  with a lower minimum timeout, which 0.14 has only with a patch (the
  results document's patched build). With back-pressure nothing is lost in
  front of TCP, and on the stream the version then made no difference in
  any table here.
* **0.8.1's defects matter as soon as segments are lost in front of TCP**:
  a datagram carrier, or frames dropped in front of a requestor that
  receives (section 10). Upstream fixed them; carrying ports on the fork
  works (section 12) but is a fork to maintain, while 0.14 brings them,
  zero-window probes and the congestion control a datagram carrier needs.
* **Order.** First stop dropping frames in the push queue: independent of
  the version, small, and it removes the case where the versions differ
  most. Then move to 0.14 when `ya-relay-stack` is reworked anyway or a
  lossy carrier is planned; the cost of the move is in `ya-relay-stack`
  (164 lines outside tests, and its ownership model), not in yagna (38).

## 17. Not measured

* The provider's side of the VPN: in yagna the requestor's smoltcp talks
  to the Linux TCP of the VM; here both ends are smoltcp, the VM at best
  smoltcp 0.14 with Cubic (section 11 lists what else the replica leaves
  out). Linux's TCP was not run.
* The real VPN path (golem-p2p or the relay, the requestor's and the exe
  unit's frame queues, Ethernet frames, the VM's virtio network):
  everything here runs on golem-p2p's carriers in the simulator.
* smoltcp 0.8.1 with congestion control: it has none; 0.14's Reno and
  Cubic are in the results document.
* Keep-alive and the user timeout of the VPN's sockets (30 s and 120 s):
  off in every run; the runs last 12 s and no stall reached 30 s.
* smoltcp versions between 0.8.1 and 0.14 (0.10, which upstream
  ya-relay uses, in particular).
* The patched 0.14 (SACK-based recovery, settable minimum RTO) on 0.8.1's
  cells: the results document has it for table B.
* Jitter, reordering, 10 Gbit/s links; table F with loss; bursty loss
  beyond the one Gilbert-Elliott setting of table B.
* The retransmit fix alone, and the timer fix and assembler fix on the
  cells of the other: section 12 runs the timer fix, the assembler fix
  and all three on chosen cells, not every combination; nor the fixes on
  table E's datagram cells.
* Three runs of 12 s per cell, as in the results document; with BBR under
  loss runs of one cell differ by up to 30 %, so differences of that size
  between cells are not findings.
