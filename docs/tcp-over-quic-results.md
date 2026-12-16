# TCP over QUIC: measurements on the simulator

Status: measurements, 2026-12-14. How TCP of smoltcp 0.14.0 behaves when
golem-p2p connections carry its packets between nodes of a simulated
network, which settings make it fast, and where it breaks. The proposal
(`tcp-over-quic-proposal.md`) says why this is measured; the tool is the
`sim` mode of `smoltcp-experiments` (its README); the simulator and the raw
QUIC figures quoted here are in `simulated-network.md`.

## 1. Method

**Setup.** Every node of a scenario runs in one process: a golem-p2p
endpoint bound on a host of a network simulated by global-net-simulator, in
real time, and one smoltcp interface with one IPv4 address. Each IP packet
goes to the node owning its destination, over the golem-p2p connection of
the pair, by one of three carriers:

* `stream`: length-prefixed packets on one bidirectional QUIC stream per
  pair. A full stream pushes back on the stack (its device refuses transmit
  tokens), so nothing is lost between TCP and QUIC.
* `stream-drop`: the same stream behind a queue of N packets that drops the
  newest packet when full (default 1024); TCP sees the drops as loss.
* `datagram`: one IP packet per unreliable QUIC datagram. The IP MTU is the
  largest datagram at QUIC's initial path MTU less one byte, 1161 bytes
  (MSS 1121; table A explains the byte), so no packet is ever too large
  (none was, in any run). QUIC does not repair datagrams; TCP does.

The TCP counters (retransmissions, duplicate ACKs, fast retransmits, timeouts,
data in flight, round-trip times) are read from the packets at each device
and classified with smoltcp's own rules, because smoltcp 0.14 exposes none of
them. The README of `smoltcp-experiments` describes the tool, the scenario
format and every output field.

**Conditions.** One run at a time on an otherwise idle machine, 2 tokio
worker threads for all nodes (`run.threads=2`; see A for why) plus 2
simulator threads, the process pinned to 8 hyperthread-free cores
(`taskset -c 0,2,4,6,8,10,12,14`), simulator spin 0. Each cell is three
runs of 12 s (one TCP connection unless stated), each on a fresh network
with fresh endpoints. Figures are the median of the three, with the lowest
and highest in brackets where they differ. *Steady* is the rate over the
second half of a transfer, *average* over the whole transfer from the TCP
connect, both up to the transfer's end (data still in the sender's buffer
then arrives later and is not counted). *Ramp* is the time from the connect
until a 0.5 s window first reaches 90 % of the steady rate. Delays are one
way per link: on a pair 18, 45 and 75 ms give round trips of 36, 90 and
150 ms; on a star each access link has 22.5 ms, so any two hosts are 90 ms
apart. MiB/s are of TCP payload. The simulator kept up in all 693 runs
(no overload drops) and no connection failed; in 315 runs, all but two of
them below 12 MiB/s, what TCP still held at the end of the transfer had
not all arrived 5 s later (the tool's `complete` is false), which does not
change the rates, measured up to the end.

**Builds.** *Shipped*: the repository as it is (noq-proto 1.4.0 from
`Cargo.lock`). *Patched*: noq 1.6.0 with noq-proto's gap limit raised
(`simulated-network.md` section 5), needed for stream windows above about
2 MiB. Only the patched build is run with large QUIC windows. Variants of
smoltcp (table B) are built the same way, outside the repository.

**Versions.** golem-p2p at commit 5fefefb plus the changes of this work,
iroh 1.5.0 (golemfactory fork at 4ad24ac), global-net-simulator a7084de,
smoltcp 0.14.0 (scx1332 fork at cbfe05f), Rust 1.96.0, release build.
(cbfe05f is the 0.14.0 release: crates.io's package was published from
it, with the same sources; the tools now take it from crates.io.)

**Machine.** 13th Gen Intel Core i9-13900, 24 cores (8 performance cores
with two threads each, 16 efficiency cores), Linux 7.0.

**Repetition.** Every cell of a table is one command line of the form
`smoltcp-experiments sim --scenario S --set ... --repeat 3 --label ID`
(ID names the cell in the tables); each table gives the command of one
cell. `smoltcp-experiments/matrix.py` holds all of them (`matrix.py cells
B` lists table B), runs a table and summarises its results; its README
section says how.

## 2. A: one connection without loss

One TCP upload between two nodes, 12 s, smoltcp's congestion control off
(`none`, its default), no loss. *Default windows*: QUIC as golem-p2p ships it
(stream window 1.25 MB, send window 10 MB), TCP buffers of 1.25 MB, shipped
build. *32 MiB windows*: stream window 32 MiB, send window 128 MiB, TCP
buffers of 32 MiB, patched build. *Raw QUIC* is one golem-p2p stream with
the same windows and no TCP (`golem-p2p-sim`). Steady and average MiB/s of
TCP payload; TCP RTT is the median round trip of the data as the sender's
packets show it; cores are CPU time over the run's wall time (both nodes,
the simulator included).

One cell (`A-stream-large-1g-r90-bm`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set carrier.kind=stream --set tcp.buffer=33554432 --repeat 3

and its raw QUIC counterpart: `golem-p2p-sim --delay-ms 45 --rate 1gbit
--queue 4MiB --secs 12 --threads 2 --sim-spin-us 0 --stream-window 32MiB
--send-window 128MiB`. `--set network.rate=unlimited` drops the link limit,
`--set carrier.kind=datagram` changes the carrier.

Default windows (shipped build):

| RTT ms | link | raw QUIC | stream steady | stream avg | datagram steady | datagram avg | TCP RTT p50 stream / datagram | ramp s stream / datagram | cores raw / stream / datagram |
|---|---|---|---|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 29.2 (29.1-29.2) | 28.3 (28.2-28.3) | 27.5 | 33.0 | 32.1 | 41.8 / 36.4 | 0.8 / 0.8 | 0.66 / 1.01 / 1.05 |
| 36 | unlimited | 32.2 (32.1-32.6) | 31.2 (31.1-31.2) | 30.4 | 33.0 | 32.1 | 37.1 / 36.4 | 0.8 / 0.8 | 0.27 / 0.37 / 0.31 |
| 90 | 1 Gbit/s | 11.7 | 11.4 (11.3-11.4) | 10.6 | 13.2 | 12.4 | 104 / 90.4 | 1.3 / 1.3 | 0.31 / 0.34 / 0.77 |
| 90 | unlimited | 13.1 | 12.7 (12.6-12.7) | 11.8 | 13.2 | 12.4 | 92.2 / 90.4 | 1.3 / 1.3 | 0.12 / 0.16 / 0.09 |
| 150 | 1 Gbit/s | 7.06 (7.04-7.08) | 6.83 (6.83-6.85) | 6.14 | 7.94 (7.93-7.94) | 7.10 | 174 / 151 | 1.8 / 1.8 | 0.18 / 0.23 / 0.43 |
| 150 | unlimited | 7.78 (7.76-7.81) | 7.52 (7.50-7.53) | 6.67 | 7.93 (7.93-7.94) | 7.07 | 157 / 151 | 1.9 / 1.9 | 0.08 / 0.10 / 0.17 |

32 MiB windows (patched build):

| RTT ms | link | raw QUIC | stream steady | stream avg | datagram steady | datagram avg | TCP RTT p50 stream / datagram | ramp s stream / datagram | cores raw / stream / datagram |
|---|---|---|---|---|---|---|---|---|---|
| 36 | 1 Gbit/s | 114 | 111 | 107 | 109 (108-109) | 76.7 | 269 / 67.2 | 0.9 / 4.6 | 1.19 / 1.68 / 1.47 |
| 36 | unlimited | 777 | 734 (731-736) | 704 | 822 (684-828) | 781 | 39.3 / 37.8 | 1.0 / 1.0 | 1.79 / 2.05 / 2.24 |
| 90 | 1 Gbit/s | 114 | 111 | 98.8 | 108 | 66.5 | 269 / 108 | 2.1 / 6.1 | 1.14 / 1.57 / 1.37 |
| 90 | unlimited | 310 (307-310) | 303 (302-303) | 272 | 355 (355-356) | 317 | 92.2 / 90.4 | 1.7 / 2.0 | 1.02 / 1.14 / 1.47 |
| 150 | 1 Gbit/s | 114 (89.3-114) | 87.9 (87.4-88.4) | 73.3 | 108 | 65.8 | 341 / 177 | 2.7 / 6.0 | 1.05 / 1.22 / 1.33 |
| 150 | unlimited | 187 | 181 (181-182) | 151 | 213 | 175 | 154 / 151 | 2.6 / 2.8 | 0.90 / 0.89 / 0.98 |

TCP buffer against the QUIC stream window, 90 ms, 1 Gbit/s, steady MiB/s:

| windows | carrier | buffer half | matched | double | TCP RTT p50 half / matched / double |
|---|---|---|---|---|---|
| default | stream | 6.61 (6.60-6.61) | 11.4 (11.3-11.4) | 11.3 | 90.4 / 104 / 104 |
| default | datagram | 6.60 (6.60-6.61) | 13.2 | 26.5 (26.4-26.5) | 90.4 / 90.4 / 90.4 |
| 32 MiB | stream | 110 | 111 | 111 | 145 / 269 / 269 |
| 32 MiB | datagram | 108 | 108 | 109 | 104 / 108 / 108 |

### What limits each carrier

* **The stream carrier reaches 96.5 to 97.5 % of raw QUIC** in every cell
  with a clean path (measured), with default and with 32 MiB windows: the
  stream carries the TCP and IP headers and a 4-byte length with each
  1460-byte segment, 97.1 % of payload. Like raw QUIC it is limited by the
  QUIC stream window: TCP's window of 1.25 MB plus headers is a little more
  than QUIC's 1.25 MB, so QUIC's flow control is what binds, and the rest of
  TCP's window waits in QUIC's send buffer (TCP sees 104 ms at 90 ms behind
  the 1 Gbit/s link, 174 ms at 150 ms). The one exception, 150 ms with
  32 MiB behind 1 Gbit/s (88 MiB/s), is QUIC's own: Cubic's slow start
  overshoots into the 4 MiB queue (about 12 000 packets lost, repaired by
  QUIC, unseen by TCP) and its window then grows back more slowly than the
  run lasts (15.6 MB at the end against a path of 19 MB); one of the three
  raw runs did the same (89.3 MiB/s).
* **The datagram carrier is limited by TCP's window alone** (measured): with
  default buffers it delivers 1.25 MB per round trip exactly (33.0, 13.2 and
  7.9 MiB/s), 2 to 13 % more than raw QUIC, because no QUIC flow control
  sits between the two TCP ends (raw QUIC loses a little to the stream
  window's updates, `simulated-network.md` section 6.3, and more behind a
  link). With 32 MiB buffers and no link limit it is again TCP's window,
  822, 355 and 213 MiB/s, above raw QUIC at the same windows.
* **With 32 MiB windows behind 1 Gbit/s the datagram carrier pays for its
  start** (measured): the steady rate is the link (108 to 109 MiB/s, the
  most a 1 Gbit/s link carries in 1161-byte packets), but the average is
  66 to 77 MiB/s and the ramp-up 4.6 to 6.1 s, against 0.9 to 2.7 s on the
  stream. QUIC's slow start overshoots the queue as for streams, but here
  the 10 000 to 21 000 packets QUIC loses are TCP segments, and smoltcp
  recovers from such a burst only by timeouts: its receiver keeps at most
  four holes and drops further out-of-order segments without acknowledging
  them, so few duplicate ACKs come back; its fast retransmit resends one
  segment, and in these runs it mostly never went out (1 to 3 per run were
  due while the carrier queue refused segments, and smoltcp 0.14 then drops
  them); each of the 2 or 3 timeouts per run (1 s at least) resends the
  whole window from the first hole (go-back-N), 2 to 4 times 32 MiB per
  run. Table B and the smoltcp variants follow this up.
* **Ramp-up** is QUIC's slow start in every clean cell, the same as raw
  QUIC: 0.8 s at 36 ms, 1.3 s at 90 ms and 1.8 to 1.9 s at 150 ms with
  default windows; 0.9 to 2.7 s with 32 MiB. smoltcp without congestion
  control sends its whole window at once and QUIC paces it out. Over 12 s
  the average is 3 to 8 % below the steady rate with default windows and up
  to 17 % with 32 MiB at 150 ms.

### One byte less per datagram

The first runs of the 32 MiB datagram cells behind 1 Gbit/s used the full
datagram size (MTU 1162). In 11 of 15 runs, 858 to 3594 TCP segments
handed to QUIC were never sent (measured: datagrams handed over minus
DATAGRAM frames sent), in steps of 858 to 878, a full 1 MiB send buffer.
Exactly those 11 runs ended with QUIC's path MTU at 1200: the loss burst of
slow start makes QUIC's black-hole detection lower the MTU, and noq-proto
(1.4.0 and 1.6.0, `Datagrams::drop_oversized`) then drops every queued
datagram that is not strictly smaller than the new maximum: all full-size
ones. With 1161 bytes
none is dropped (the cells of the table); the rates hardly changed, as the
burst already cost thousands of segments. Upstream, the comparison should
keep datagrams of exactly the maximum size.

### Writes to the stream: one per batch, not one per packet

The first version of the stream carrier wrote every IP packet to the QUIC
stream as a chunk of its own. With 32 MiB windows it reached only 169, 111
and 88 MiB/s at 36, 90 and 150 ms without a link limit (22 to 47 % of raw
QUIC, TCP round trips of 170 to 334 ms), at 8.9 to 14.8 CPU seconds per GiB.
No QUIC or TCP setting changed it (larger initial window, BBR, delayed ACK
off or 50 ms, a 4 MiB carrier queue, 4 threads). The cause is in
noq-proto's send buffer (`SendBufferData`, 1.4.0 and 1.6.0): every chunk
larger than 1452 bytes is kept as a segment of its own, and each STREAM
frame it builds finds its data by walking the segments from the oldest
unacknowledged one. With a chunk per 1504-byte packet and 32 MiB in flight
that is about 22 000 segments per frame; the cost per packet grows with the
data in flight, so throughput times data in flight stays roughly constant
(169² × 0.036 ≈ 111² × 0.090 ≈ 88² × 0.150). Joining the packets of each
batch (up to the 256 KiB carrier queue) into one write gives the figures
in the table: 734, 303 and 181 MiB/s, 3.0 to 6.1 CPU seconds per GiB
(both versions measured, all stream cells of the table). Raw QUIC writes
large chunks and never meets this. Upstream, `get_into` could
start from the segment of the previous call or search by offset.

### TCP buffers against the QUIC window

At 90 ms behind 1 Gbit/s, with TCP buffers of half, equal to and twice the
QUIC stream window (measured, table above):

* **Smaller TCP buffer**: TCP's window limits, as it would anywhere (6.6
  MiB/s from 625 kB per 90 ms). With 32 MiB windows half is still above the
  path's 11 MB, so nothing is lost, and TCP's round trip is shorter (145 ms
  against 269 ms).
* **Larger TCP buffer**: the stream carrier gains nothing, QUIC's window
  limits (11.3 MiB/s); the datagram carrier doubles (26.5 MiB/s), as it is
  bound by TCP's window only.
* **Windows far above the path only add delay.** With 32 MiB behind 1 Gbit/s,
  QUIC's send window (128 MiB) takes TCP's whole window, which waits in
  QUIC's send buffer: TCP measures 269 ms at 36 and 90 ms (32 MiB at
  111 MiB/s), 341 ms at 150 ms. Nothing in this path keeps a queue short;
  table F shows what it does to a second connection on the same pair.

### CPU

Two tokio threads were enough for every cell (at most 2.05 cores busy, at
734 MiB/s, simulator included); more threads only spread the same work
(1.42 cores with 2 threads, 2.12 with 4 in a first probe at 105 MiB/s), so
all cells use 2. CPU seconds per GiB without a link limit (a 1 Gbit/s link
adds the simulator's pacing work to every cell alike):

| RTT ms | raw QUIC, 32 MiB | stream, 32 MiB | datagram, 32 MiB | raw QUIC, default | stream, default | datagram, default |
|---|---|---|---|---|---|---|
| 36 | 2.45 | 2.98 | 2.94 | 8.69 | 12.3 | 9.87 |
| 90 | 3.71 | 4.29 | 4.76 | 9.82 | 14.0 | 7.06 |
| 150 | 5.82 | 6.07 | 5.74 | 11.4 | 16.1 | 24.2 |

At high rates TCP over either carrier costs up to a quarter more CPU per
byte than raw QUIC (stream 4 to 22 %, datagram -1 to 28 %; measured), for
both TCP stacks, the carrier and the packets of the ACKs. At low rates fixed
costs (timers, polling) dominate and the figures are noisy. Peak
resident memory with 32 MiB windows: 55 to 66 MiB raw, 133 to 140 MiB
stream, 97 to 100 MiB datagram; smoltcp allocates both 32 MiB buffers of a
socket up front, at each end (inferred from the buffer sizes).

## 3. B: random loss

One TCP upload, 12 s, 1 Gbit/s with a 4 MiB queue, random loss in both
directions, 16 MiB QUIC stream window, 64 MiB send window and 16 MiB TCP
buffers (patched build). Columns: carrier and smoltcp's congestion control
(`none`, `reno`, `cubic`); the two tables are QUIC's controller. Steady
MiB/s with the range, the average in brackets. `stream-drop` uses its
default queue of 1024 packets.

One cell (`B-stream-qbbr-tnone-r90-l0.1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set carrier.kind=stream --set tcp.cc=none \
        --repeat 3

The Gilbert-Elliott rows replace the loss with `--set 'network.loss={ model
= "gilbert-elliott", p = "0.01%", r = "10%" }'`: bursts of 10 packets on
average, 0.1 % of packets in all.

QUIC cubic: steady MiB/s (average)

| RTT ms | loss % | stream / none | stream / reno | stream-drop / none | stream-drop / reno | datagram / none | datagram / reno | datagram / cubic |
|---|---|---|---|---|---|---|---|---|
| 36 | 0.01 | 7.25 (7.17-7.25) (16.7) | 5.34 (5.29-5.66) (10.2) | 0.24 (0.42) | 4.37 (3.35-7.11) (7.17) | 12.0 (12.0-12.1) (8.11) | 2.91 (2.25-3.98) (4.89) | 4.67 (4.51-7.18) (8.58) |
| 36 | 0.1 | 1.62 (1.61-1.62) (1.95) | 1.31 (1.29-1.32) (1.52) | 0.31 (0.34) | 1.33 (1.30-1.53) (1.54) | 0.78 (0.78-1.28) (0.98) | 0.68 (0.52-0.81) (0.82) | 0.91 (0.85-0.94) (1.05) |
| 36 | 1 | 0.39 (0.39-0.40) (0.41) | 0.39 (0.40) | 0.27 (0.17) | 0.39 (0.40) | 0.04 (0.04) | 0.19 (0.16-0.19) (0.18) | 0.12 (0.09-0.19) (0.16) |
| 90 | 0.01 | 6.18 (6.15-7.02) (11.7) | 5.46 (5.45-8.64) (7.02) | 0.43 (0.37-0.47) (0.34) | 2.10 (1.76-4.51) (3.14) | 7.13 (7.12-7.72) (6.60) | 1.71 (1.22-1.83) (3.08) | 4.43 (4.37-5.17) (5.51) |
| 90 | 0.1 | 0.46 (0.46-0.47) (1.07) | 0.55 (0.55-0.56) (0.66) | 0.24 (0.22-0.26) (0.34) | 0.57 (0.56-0.57) (0.67) | 0.29 (0.36) | 0.23 (0.19-0.43) (0.40) | 0.43 (0.38-0.47) (0.51) |
| 90 | 1 | 0.18 (0.17-0.18) (0.17) | 0.17 (0.15) | 0.17 (0.09) | 0.17 (0.15) | 0.06 (0.05-0.06) (0.03) | 0.10 (0.09-0.10) (0.09) | 0.11 (0.09-0.12) (0.10) |

QUIC bbr: steady MiB/s (average)

| RTT ms | loss % | stream / none | stream / reno | stream-drop / none | stream-drop / reno | datagram / none | datagram / reno | datagram / cubic |
|---|---|---|---|---|---|---|---|---|
| 36 | 0.01 | 96.3 (96.1-97.9) (95.8) | 98.3 (95.0-99.1) (84.8) | 0.24 (0.24-0.62) (0.34) | 3.92 (2.72-13.0) (6.56) | 6.09 (2.21-19.4) (3.49) | 3.50 (3.04-3.94) (4.83) | 5.36 (4.69-6.54) (8.72) |
| 36 | 0.1 | 98.7 (97.6-99.5) (87.9) | 97.8 (96.8-101) (80.5) | 0.24 (0.42) | 3.55 (2.76-7.35) (3.99) | 0.35 (0.14-0.92) (1.21) | 0.65 (0.55-0.80) (0.86) | 0.74 (0.73-0.89) (1.00) |
| 36 | 1 | 89.9 (79.1-90.1) (88.5) | 53.4 (48.7-54.9) (35.3) | 0.40 (0.24-0.45) (0.34) | 2.74 (1.50-5.31) (4.33) | 0.04 (0.02-0.05) (0.09) | 0.17 (0.15-0.19) (0.15) | 0.20 (0.18-0.23) (0.18) |
| 90 | 0.01 | 62.9 (61.3-76.7) (57.8) | 21.2 (19.2-63.2) (13.0) | 0.31 (0.30-0.31) (0.34) | 7.41 (1.92-7.85) (3.60) | 2.74 (0.07-6.93) (3.04) | 2.86 (0.74-6.01) (1.97) | 3.25 (2.83-6.30) (2.44) |
| 90 | 0.1 | 64.2 (64.0-72.0) (59.6) | 29.6 (25.7-38.3) (16.4) | 0.34 (0.25-0.53) (0.34) | 2.23 (1.51-3.40) (2.49) | 3.17 (3.09-3.34) (1.49) | 0.20 (0.18-0.20) (0.23) | 0.30 (0.29-0.31) (0.33) |
| 90 | 1 | 56.5 (53.7-58.4) (50.1) | 3.23 (3.07-4.50) (2.69) | 0.38 (0.27-0.43) (0.34) | 3.27 (3.22-6.16) (2.72) | 0.10 (0.01-0.11) (0.08) | 0.09 (0.07-0.09) (0.08) | 0.09 (0.09-0.10) (0.09) |

Gilbert-Elliott, 90 ms, BBR: steady MiB/s (average), retransmissions,
timeouts, longest stall ms

| cell | steady (avg) | retx | rto | stall ms |
|---|---|---|---|---|
| B-ge-stream-qbbr-tnone-r90 | 59.7 (57.7-62.6) (56.6) | 0 | 0 | 145 |
| B-ge-datagram-qbbr-tnone-r90 | 2.52 (2.49-6.97) (3.63) | 44906 | 3 | 4099 |
| B-ge-datagram-qbbr-treno-r90 | 0.95 (0.62-1.26) (1.37) | 23 | 6 | 1092 |

Details of the 90 ms cells (sums over the connection: TCP segments
retransmitted, fast retransmits, fast retransmits that never came,
timeouts, gaps of more than 200 ms without data and the longest, TCP's
round trip, packets QUIC declared lost in both directions, packets the
`stream-drop` queue dropped):

| cell | steady | retx | fast | missed | timeouts | stalls | longest stall ms | TCP RTT p50 | p99 | QUIC lost | queue drops |
|---|---|---|---|---|---|---|---|---|---|---|---|
| B-stream-qcubic-tnone-r90-l0.1 | 0.46 (0.46-0.47) | 0 | 0 | 0 | 0 | 0 | 135 | 3256 | 15564 | 29 | 0 |
| B-stream-qcubic-treno-r90-l0.1 | 0.55 (0.55-0.56) | 0 | 0 | 0 | 0 | 0 | 138 | 2468 | 5342 | 22 | 0 |
| B-stream-drop-qcubic-tnone-r90-l0.1 | 0.24 (0.22-0.26) | 34482 | 9 | 0 | 3 | 6 | 4165 | 593 | 772 | 18 | 41826 |
| B-stream-drop-qcubic-treno-r90-l0.1 | 0.57 (0.56-0.57) | 0 | 0 | 0 | 0 | 0 | 135 | 2325 | 5449 | 23 | 0 |
| B-datagram-qcubic-tnone-r90-l0.1 | 0.29 | 6540 | 0 | 2 | 3 | 9 | 4754 | 496 | 593 | 30 | 0 |
| B-datagram-qcubic-treno-r90-l0.1 | 0.23 (0.19-0.43) | 7 | 7 | 0 | 0 | 0 | 135 | 92.2 | 220 | 17 | 0 |
| B-datagram-qcubic-tcubic-r90-l0.1 | 0.43 (0.38-0.47) | 11 | 11 | 0 | 0 | 0 | 132 | 90.4 | 216 | 24 | 0 |
| B-stream-qbbr-tnone-r90-l0.1 | 64.2 (64.0-72.0) | 0 | 0 | 0 | 0 | 0 | 152 | 220 | 864 | 44544 | 0 |
| B-stream-qbbr-treno-r90-l0.1 | 29.6 (25.7-38.3) | 0 | 0 | 0 | 0 | 0 | 127 | 263 | 695 | 13119 | 0 |
| B-stream-drop-qbbr-tnone-r90-l0.1 | 0.34 (0.25-0.53) | 34483 | 9 | 0 | 3 | 3 | 4166 | 468 | 648 | 20 | 41833 |
| B-stream-drop-qbbr-treno-r90-l0.1 | 2.23 (1.51-3.40) | 629 | 4 | 0 | 6 | 2 | 1414 | 137 | 3068 | 45 | 326 |
| B-datagram-qbbr-tnone-r90-l0.1 | 3.17 (3.09-3.34) | 44912 | 12 | 1 | 3 | 6 | 4098 | 1798 | 1862 | 89 | 0 |
| B-datagram-qbbr-treno-r90-l0.1 | 0.20 (0.18-0.20) | 7 | 7 | 0 | 0 | 0 | 108 | 92.2 | 212 | 12 | 0 |
| B-datagram-qbbr-tcubic-r90-l0.1 | 0.30 (0.29-0.31) | 7 | 7 | 0 | 0 | 0 | 136 | 90.4 | 192 | 15 | 0 |

### What the loss does to each carrier

* **Best combination at every loss rate: the stream carrier with QUIC's
  BBR and no congestion control in smoltcp** (measured): 96 to 99 MiB/s at
  36 ms up to 0.1 % loss and 90 at 1 %; 63, 64 and 57 MiB/s at 90 ms; 60
  with bursty loss. Raw QUIC with BBR and 64 MiB windows gives 101, 101 and
  95 at 36 ms, 76, 78 and 65 at 90 ms (`simulated-network.md` 6.4); the
  16 MiB windows here are part of the difference at 90 ms. With Reno in
  smoltcp the stream ties it at 36 ms up to 0.1 % and falls behind
  elsewhere (below). Every combination other than the stream with BBR
  stays below 13 MiB/s (medians), and at 1 % below 3.3 MiB/s.
* **With QUIC's Cubic the stream carrier is as slow as raw QUIC with
  Cubic**: 7.3, 1.6 and 0.4 MiB/s at 36 ms, 6.2, 0.5 and 0.2 at 90 ms, the
  loss-based rates of `simulated-network.md` 6.4. The QUIC controller is the
  decision; nothing on the TCP side recovers what Cubic gives up.
* **QUIC's repair does not trigger TCP timeouts** (measured): no
  retransmission and no timeout in any of the 25 stream cells, although
  TCP's round trip reached seconds. smoltcp restarts its retransmission
  timer at every ACK of new data, and the stream keeps delivering: the
  longest gap without data was 52 to 182 ms (medians; 247 ms in the worst
  run), the time QUIC takes to repair a loss (about one round trip plus the
  loss detection). What QUIC's repair does cost is delay: data behind a
  lost QUIC packet waits for it.
* **But TCP's window waits in QUIC's send buffer** (measured): when QUIC's
  controller is the limit, smoltcp without congestion control has its whole
  16 MiB in flight, most of it queued in QUIC. TCP's median round trip with
  Cubic at 90 ms is 0.8 s at 0.01 %, 3.3 s at 0.1 % and 8.9 s at 1 % loss
  (p99 up to 16.8 s); with BBR, which keeps the link full, 0.2 to 0.3 s.
  A timeout would still not fire, as long as some data arrives every
  second (inferred from smoltcp's timer rule above).
* **smoltcp's own controller over the stream can only lose** (measured):
  the stream hides all loss, so Reno never backs off, but it also opens
  slowly. smoltcp's Reno grows its window by at most one segment per ACK
  (no byte counting), and the receiver acknowledges the bursts that arrive
  after each QUIC repair with few ACKs; with BBR at 90 ms and 1 % loss
  Reno's data in flight grew from nothing to 1.7 MB in 12 s (3.2 MiB/s
  against 57 without it), at 0.01 and 0.1 % it reached 21 and 30 MiB/s
  against 63 and 64. At 36 ms it catches up at 0.01 and 0.1 % (98 MiB/s,
  with a lower average) but reaches only 53 at 1 %.
* **`stream-drop` collapses without a controller in smoltcp** (measured):
  0.17 to 0.43 MiB/s in every cell, 34 000 to 46 000 segments
  retransmitted, 31 000 to 52 000 packets dropped by the queue, gaps of 3
  to 8 s. smoltcp sends its 16 MiB window at once, the 1024-packet queue
  drops most of it, and each retransmission timeout resends everything
  outstanding. With Reno it
  works, at 0.17 to 7.4 MiB/s: as the stream with Reno under QUIC's Cubic,
  which is slow anyway, far below it under BBR.
* **TCP over datagrams recovers badly** (measured). Without a controller in
  smoltcp each burst of QUIC losses ends in timeouts: smoltcp's receiver
  keeps four out-of-order ranges and drops further segments without an
  ACK, so few duplicate ACKs come back; its fast retransmit resends one
  segment, and up to 5 times per run not even that (the fast retransmit was
  due while the carrier queue refused segments, and smoltcp 0.14 then drops
  it); every timeout (at least 1 s, doubling) resends the whole 16 MiB
  window. 2 to 9 timeouts per run, gaps of 4 to 8.6 s, 0.04 to 12 MiB/s.
  With Reno or Cubic in smoltcp there is no collapse, but the rate is that
  of a loss-based controller with 1121-byte segments: 0.2 to 0.9 MiB/s at
  0.1 % loss (Mathis: 1.15 at 36 ms, 0.46 at 90 ms), 0.1 to 0.2 at 1 %.
  QUIC's controller below no longer matters (Cubic and BBR give the same),
  because TCP's own window is far smaller than QUIC's.
* **Bursty loss** (Gilbert-Elliott, 0.1 % in bursts of 10) changes little
  for the stream with BBR (60 MiB/s against 64 with random 0.1 %); TCP over
  datagrams loses more segments per burst than four holes can hold (2.5 MiB/s
  without a controller, 0.95 with Reno).
* At 90 ms QUIC's BBR lost 3 to 17 % of its data packets (table above,
  *QUIC lost*), most of them its own overshoot into the 4 MiB queue rather
  than the random loss (the reverse direction, carrying only ACKs, lost
  what the link drops: 0.01 to 1 %); at 36 ms 0.1 to 1.2 %. QUIC repairs
  them; on a stream TCP does not notice.

### smoltcp variants on the datagram carrier

The loss recovery of smoltcp 0.14 is what fails on the datagram carrier, so
the same cells (QUIC BBR) were run with three variants, built outside the
repository against a local branch of smoltcp (`tcp-over-quic-experiments`,
one commit on v0.14.0, `src/socket/tcp.rs` only):

* *32 segments*: smoltcp's receiver keeps up to 32 out-of-order ranges
  instead of 4 (the existing Cargo feature
  `assembler-max-segment-count-32`, no code change).
* *SACK recovery*: 32 segments and the patch. The sender keeps the ranges
  the receiver reports in SACK options (RFC 2018; smoltcp's receiver
  already sends one block per ACK, its sender ignored them), and after a
  fast retransmit resends every hole below the highest reported range
  once, until the data outstanding at the fast retransmit is acknowledged
  (in the spirit of RFC 6675, without its pipe accounting). After a
  timeout it does not resend ranges the receiver reported. A fast
  retransmit the device refuses stays pending instead of being dropped.
  Off by default (`Socket::set_sack_recovery`).
* *SACK recovery, min RTO 200 ms*: as before, with the lower bound of the
  retransmission timeout at 200 ms instead of 1 s
  (`Socket::set_min_rto`, new; smoltcp has a fixed 1 s).

Steady MiB/s (average in brackets), and the median number of timeouts per
run. *As shipped* is the datagram cell of the table above. One cell
(`Bs-sack-tnone-r90-l0.1`); the settings `tcp.sack-recovery` and
`tcp.min-rto` exist only in the variant builds, which point `Cargo.toml` at
the local branch and add the two settings to the tool:

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.loss=0.1% \
        --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set carrier.kind=datagram \
        --set tcp.cc=none --set tcp.sack-recovery=true --repeat 3

| case | smoltcp cc | as shipped | 32 segments | SACK recovery | SACK recovery, min RTO 200 ms | timeouts: shipped / 32 / SACK / SACK+RTO |
|---|---|---|---|---|---|---|
| r36-l0.1 | none | 0.35 (0.14-0.92) (1.21) | 2.67 (2.39-2.93) (2.13) | 100 (80.2-101) (73.8) | 96.4 (77.4-97.7) (73.9) | 4 / 4 / 4 / 5 |
| r36-l0.1 | reno | 0.65 (0.55-0.80) (0.86) | 0.67 (0.62-0.68) (0.74) | 0.72 (0.61-0.79) (0.80) | 0.67 (0.64-0.67) (0.78) | 0 / 0 / 0 / 0 |
| r36-l1 | none | 0.04 (0.02-0.05) (0.09) | 0.50 (0.39-0.81) (0.69) | 3.22 (1.97-8.44) (2.30) | 9.65 (1.23-9.80) (6.48) | 4 / 4 / 3 / 11 |
| r36-l1 | reno | 0.17 (0.15-0.19) (0.15) | 0.17 (0.17-0.21) (0.16) | 0.23 (0.20-0.23) (0.18) | 0.20 (0.19-0.21) (0.20) | 4 / 4 / 2 / 3 |
| r90-l0.1 | none | 3.17 (3.09-3.34) (1.49) | 1.80 (0.28-3.13) (3.71) | 63.1 (5.86-67.1) (44.7) | 64.1 (22.5-66.1) (40.2) | 3 / 3 / 4 / 3 |
| r90-l0.1 | reno | 0.20 (0.18-0.20) (0.23) | 0.27 (0.20-0.32) (0.24) | 0.20 (0.19-0.26) (0.24) | 0.21 (0.19-0.23) (0.23) | 0 / 0 / 0 / 0 |
| r90-l1 | none | 0.10 (0.01-0.11) (0.08) | 0.56 (0.33-0.67) (0.54) | 1.20 (0.46-4.22) (2.00) | 2.27 (1.31-3.88) (3.44) | 4 / 4 / 4 / 9 |
| r90-l1 | reno | 0.09 (0.07-0.09) (0.08) | 0.09 (0.08-0.11) (0.08) | 0.07 (0.07-0.08) (0.07) | 0.08 (0.08-0.11) (0.09) | 1 / 1 / 1 / 1 |
| ge-r90 | none | 2.52 (2.49-6.97) (3.63) | 2.49 (2.49-3.03) (3.67) | 13.2 (5.88-51.8) (8.72) | 52.6 (1.69-54.9) (38.9) | 3 / 3 / 6 / 7 |
| ge-r90 | reno | 0.95 (0.62-1.26) (1.37) | 0.85 (0.73-1.58) (1.32) | 2.29 (1.28-2.35) (1.76) | 3.60 (2.00-3.63) (1.76) | 6 / 6 / 0 / 0 |

* **SACK recovery makes TCP over datagrams as fast as the stream at
  0.1 % loss** (measured): 100 MiB/s at 36 ms and 63 to 64 at 90 ms, against
  0.35 and 3.2 as shipped and 98.7 and 64.2 on the stream with BBR. Every
  hole is resent within a round trip (400 to 800 fast retransmissions,
  each followed by the other holes, per run). The ranges are wide (one run of
  three at 90 ms reached only 5.9): a retransmission that is lost again
  still waits for a timeout.
* **At 1 % loss and with bursts it helps, but not enough**: 3.2 and 1.2
  MiB/s at 36 and 90 ms, 13 with bursty loss, with 3 to 6 timeouts per run
  left (lost retransmissions; at 90 ms BBR's own overshoot loses several
  percent more). A 200 ms minimum RTO shortens those: 9.7, 2.3 and 53 MiB/s.
  The stream with BBR gives 90, 57 and 60 on the same paths.
* **32 out-of-order ranges alone change little** (0.5 to 2.7 MiB/s): the
  receiver keeps more of what arrives, but the sender still repairs one
  segment per three duplicate ACKs and the rest by timeouts.
* **With Reno in smoltcp none of the variants matters**: Reno halves its
  window at each loss, and that, not the repair, sets the rate (0.07 to
  0.7 MiB/s, 2.3 to 3.6 with bursts).

So a TCP stack on datagrams needs loss recovery that repairs many losses
per round trip (SACK-based, as in Linux), no congestion control of its own
(QUIC's BBR below sets the rate), and a shorter minimum RTO; smoltcp 0.14
has none of the three. Even then, at 1 % loss the stream is far ahead.

## 4. C: dropping in front of the stream

`stream` against `stream-drop` with queues of 64, 1024 and 8192 packets,
90 ms, 1 Gbit/s, 16 MiB windows and TCP buffers (patched build), without
loss and with 0.1 % loss. Steady MiB/s (average), the packets the queue
dropped, and TCP's median round trip. One cell (`C-drop1024-qbbr-treno-l0.1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --set quic.cc=bbr --set carrier.kind=stream-drop \
        --set carrier.queue=1024p --set tcp.cc=reno --repeat 3

| loss % | QUIC | smoltcp cc | stream | drop 64 | drop 1024 | drop 8192 | carrier drops 64 / 1024 / 8192 | TCP RTT p50 stream / 64 / 1024 / 8192 |
|---|---|---|---|---|---|---|---|---|
| 0 | cubic | none | 111 (99.2) | 0.01 (0.03) | 0.62 (0.61-0.62) (0.34) | 10.2 (5.65-11.6) (6.05) | 57091 / 41824 / 16889 | 134 / 309 / 581 / 177 |
| 0 | cubic | reno | 110 (110-111) (87.7) | 0.37 (0.05-0.64) (2.94) | 0.43 (0.38-1.52) (4.30) | 111 (88.8) | 3243 / 1084 / 0 | 134 / 92.2 / 94.0 / 145 |
| 0.1 | cubic | none | 0.46 (1.07) | 0.01 (0.03) | 0.25 (0.21-0.26) (0.34) | 1.14 (0.67) | 57093 / 41824 / 29543 | 3256 / 302 / 617 / 1628 |
| 0.1 | cubic | reno | 0.56 (0.55-0.57) (0.66) | 0.46 (0.40-0.46) (0.41) | 0.55 (0.55-0.57) (0.66) | 0.56 (0.55-0.57) (0.67) | 94 / 0 / 0 | 2372 / 119 / 2419 / 2325 |
| 0.1 | bbr | none | 60.9 (56.5-62.4) (56.2) | 0.01 (0.03) | 0.46 (0.30-0.49) (0.34) | 11.6 (10.3-11.8) (8.62) | 57100 / 41833 / 26615 | 229 / 184 / 468 / 253 |
| 0.1 | bbr | reno | 35.8 (31.7-42.1) (19.1) | 0.68 (0.36-0.71) (0.47) | 2.23 (2.07-3.87) (2.45) | 34.2 (33.5-38.1) (19.2) | 21 / 1681 / 0 | 196 / 95.9 / 192 / 200 |

* **A dropping queue never helped** (measured). Where it drops, smoltcp
  recovers by timeouts and the transfer collapses: 0.01 to 2.2 MiB/s with
  64 and 1024 packets (the stream: 111 without loss, 61 with BBR and
  0.1 % loss), 1.1 to 12 MiB/s with 8192 packets and no controller in
  smoltcp. Where it does not drop (8192 packets with Reno; 1024 with Reno
  under QUIC's Cubic, which is slow anyway), it is the plain stream: 111
  MiB/s without loss, 34 with BBR and 0.1 % loss, like the stream with
  Reno.
* **The drops are not a congestion signal** (inferred from where the queue
  sits). The queue is in front of QUIC's send buffer, which takes up to
  the stream window (16 MiB here) before the queue fills at all. Without a
  controller smoltcp sends its whole window in one burst at the start,
  faster than the writer moves it into QUIC, so the queue overflows once,
  and the timeouts that follow (3 to 4 per run, 4 to 8 s of stall) decide
  the run. With Reno the window grows slowly enough that the queue
  overflows only when TCP's window exceeds QUIC's; QUIC's own congestion
  (Cubic at 0.1 % loss: 0.5 MiB/s everywhere) is invisible to TCP either way,
  as the bottleneck queue is QUIC's send buffer.
* For a drop to tell TCP about congestion, the queue would have to be the
  bottleneck: QUIC's send buffer limited to about the path's bandwidth-delay
  product, with the queue (or a drop decision based on QUIC's buffer) after
  it. Not measured.

## 5. D: parallel connections on one pair

1, 4 and 16 TCP connections of one upload between two nodes, 90 ms,
1 Gbit/s, 16 MiB of TCP buffer shared out (16, 4 and 1 MiB per
connection), 16 MiB QUIC stream windows (patched build). *One stream*: all
connections on one QUIC stream; *stream per connection*:
`carrier.lanes=per-connection`; *datagram* with Reno in smoltcp (without
it the datagram carrier collapses, table B). Without loss under QUIC's
Cubic, with 0.1 % loss under BBR. *Stalls* are gaps of more than 100 ms in
a connection's data (all connections counted), the longest of them in
any connection. One cell (`D-perconn-n16-l0.1`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set network.loss=0.1% --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=1MiB --set quic.cc=bbr --set carrier.kind=stream \
        --set carrier.lanes=per-connection --set tcp.cc=none \
        --set transfer.0.connections=16 --set run.stall=100ms --repeat 3

| loss % | connections | carrier | total steady MiB/s | total avg | Jain | slowest / fastest | longest stall ms | stalls |
|---|---|---|---|---|---|---|---|---|
| 0 | 1 | one stream | 111 | 99.2 | 1.000 | 110.7 / 110.7 | 118 | 2 |
| 0 | 1 | stream per connection | 111 | 99.5 | 1.000 | 110.7 / 110.7 | 117 | 1 |
| 0 | 1 | datagram, Reno | 40.0 (37.7-60.4) | 24.3 | 1.000 | 40.0 / 40.0 | 1091 | 3 |
| 0 | 4 | one stream | 111 | 99.5 | 1.000 | 27.2 / 27.8 | 566 | 14 |
| 0 | 4 | stream per connection | 110 | 98.6 | 1.000 | 27.5 / 27.5 | 128 | 8 |
| 0 | 4 | datagram, Reno | 90.2 (89.3-90.4) | 53.8 | 1.000 | 22.5 / 22.6 | 1092 | 14 |
| 0 | 16 | one stream | 111 | 99.4 | 1.000 | 6.4 / 7.0 | 396 | 63 |
| 0 | 16 | stream per connection | 110 | 99.2 | 1.000 | 6.9 / 6.9 | 128 | 24 |
| 0 | 16 | datagram, Reno | 85.4 (75.0-86.3) | 52.8 | 0.943 | 0.4 / 5.8 | 1092 | 46 |
| 0.1 | 1 | one stream | 57.4 (56.8-60.0) | 56.4 | 1.000 | 57.4 / 57.4 | 167 | 25 |
| 0.1 | 1 | stream per connection | 74.7 (59.8-77.4) | 62.8 | 1.000 | 74.7 / 74.7 | 142 | 8 |
| 0.1 | 1 | datagram, Reno | 0.22 (0.18-0.27) | 0.27 | 1.000 | 0.2 / 0.2 | 118 | 2 |
| 0.1 | 4 | one stream | 68.3 (65.8-77.0) | 60.3 | 1.000 | 16.9 / 17.2 | 155 | 52 |
| 0.1 | 4 | stream per connection | 77.1 (71.5-77.1) | 69.2 | 1.000 | 19.2 / 19.3 | 138 | 72 |
| 0.1 | 4 | datagram, Reno | 1.46 (1.37-1.94) | 1.68 | 0.920 | 0.3 / 0.5 | 180 | 13 |
| 0.1 | 16 | one stream | 68.5 (68.1-69.5) | 60.4 | 1.000 | 4.2 / 4.3 | 447 | 319 |
| 0.1 | 16 | stream per connection | 75.9 (75.2-77.0) | 64.3 | 1.000 | 4.6 / 4.9 | 215 | 476 |
| 0.1 | 16 | datagram, Reno | 5.65 (5.42-5.95) | 6.93 | 0.917 | 0.2 / 0.5 | 1091 | 53 |

* **Sharing is fair on both stream carriers** (measured): Jain's index
  1.000 with 4 and 16 connections, with and without loss; the slowest and
  the fastest connection within 9 % of each other. The total is the
  link without loss (110 to 111 MiB/s) whatever the number of connections.
  On datagrams each connection runs its own Reno and they are less even
  (0.92 to 0.94; at 16 connections without loss the slowest got 0.4 MiB/s,
  the fastest 5.8).
* **Head-of-line blocking on the shared stream shows in the gaps, hardly in
  the rate.** With 16 connections at 0.1 % loss the longest gap of a
  connection was 447 ms on one stream and 215 ms with a stream per
  connection; with 4 and 1 connection the gaps are alike (138 to 167 ms).
  Without random loss the same shows after the packets QUIC's Cubic loses
  in slow start: 396 and 566 ms on one stream with 16 and 4 connections,
  128 ms with a stream per connection.
  The totals are 68 and 76 MiB/s with 4 and 16 connections on one stream
  against 77 and 76 per connection, but the two single-connection cells,
  which are the same setup, differ as much (57 and 75): BBR at 0.1 % loss
  varies that much from run to run, so no rate difference is shown
  (measured gaps, rate difference within noise).
* **On datagrams more connections add up**: 0.2, 1.5 and 5.7 MiB/s with 1,
  4 and 16 connections at 0.1 % loss, each Reno taking its loss-limited
  share; still a tenth of one stream.

## 6. E: several nodes on a shared network

A star: every node on its own 1 Gbit/s access link (22.5 ms, 4 MiB queue)
to one router, so any two nodes are 90 ms apart, and the shared links are
the access links. One TCP connection per transfer, 12 s, QUIC's Cubic,
stream carrier, 4 tokio threads for all nodes. *Default*: golem-p2p's
windows, 1.25 MB TCP buffers (shipped build); *16 MiB*: 16 MiB stream
windows, 64 MiB send windows, 16 MiB TCP buffers (patched build); the
datagram rows use 16 MiB TCP buffers and no controller in smoltcp. Flows in
the order of the scenario (fan-out: provider 1 to 4; exchange: p1 to p2,
p2 to p1, requestor to p1, requestor to p2). One cell (`E-fanout-up-large`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/fan-out.toml \
        --set run.grace=5s --set transfer.0.duration=12s --set transfer.1.duration=12s \
        --set transfer.2.duration=12s --set transfer.3.duration=12s \
        --set quic.stream-window=16MiB --set quic.send-window=64MiB \
        --set tcp.buffer=16MiB --repeat 3

(`fan-in.toml` and `exchange.toml` likewise; downloads add
`--set transfer.N.direction=download` for N = 0 to 3.)

| case | carrier, windows | flows steady MiB/s (median run) | total steady | total avg | Jain | peak RSS MiB | cores |
|---|---|---|---|---|---|---|---|
| requestor uploads to 4 | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 42.4 | 1.000 | 59.2 | 1.55 |
| requestor uploads to 4 | stream, 16 MiB | 27.0 / 29.3 / 26.9 / 27.5 | 111 | 103 | 0.999 | 291 | 2.14 |
| requestor downloads from 4 | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 42.2 | 1.000 | 63.4 | 1.44 |
| requestor downloads from 4 | stream, 16 MiB | 27.7 / 27.6 / 27.2 / 28.3 | 111 | 102 | 0.999 | 316 | 2.14 |
| 4 requestors upload to one provider | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 42.4 | 1.000 | 62.7 | 1.43 |
| 4 requestors upload to one provider | stream, 16 MiB | 27.6 / 28.4 / 27.6 / 27.2 | 111 | 103 | 1.000 | 300 | 2.16 |
| 4 requestors download from one provider | stream, default | 11.3 / 11.3 / 11.3 / 11.3 | 45.2 | 42.3 | 1.000 | 58.6 | 1.46 |
| 4 requestors download from one provider | stream, 16 MiB | 27.7 / 27.5 / 27.4 / 28.1 | 111 | 102 | 1.000 | 293 | 2.13 |
| p1 and p2 exchange, requestor uploads to both | stream, default | 11.2 / 11.1 / 11.3 / 11.3 | 45.0 (44.7-45.0) | 40.3 | 1.000 | 54.4 | 1.62 |
| p1 and p2 exchange, requestor uploads to both | stream, 16 MiB | 73.6 / 71.3 / 39.3 / 28.9 | 213 (200-218) | 182 | 0.881 | 301 | 2.76 |
| requestor uploads to 4 | datagram, 16 MiB TCP | 27.4 / 26.9 / 27.2 / 27.4 | 109 | 72.7 | 1.000 | 187 | 2.04 |
| 4 requestors upload to one provider | datagram, 16 MiB TCP | 25.1 / 27.4 / 29.4 / 26.5 | 108 (108-109) | 72.2 | 0.998 | 181 | 2.10 |

* **Default windows: every flow is held by its stream window** (measured),
  11.1 to 11.3 MiB/s each, 45 MiB/s in all, as raw QUIC streams sharing
  one 1 Gbit/s link (46.6 in `simulated-network.md` 6.5); uploads and
  downloads alike, fair (1.000).
* **16 MiB windows fill the shared link and share it fairly** in fan-out
  and fan-in, both directions: 111 MiB/s in all, 27 to 29 per flow, Jain
  0.999 to 1.000 (raw QUIC there: 114.3; the 3 % is TCP's headers).
* **The exchange is uneven** (measured): the two provider-to-provider flows
  got 71 to 74 MiB/s and the requestor's flows 29 and 39, with p1's
  downlink full (71 + 39 = 110) and p2's nearly (74 + 29 = 103). The
  requestor's QUIC connections lost 7 900 to 10 000 packets, the providers'
  300 to 2 600 (most of them in slow start, inferred), and Cubic did not
  even the shares out within 12 s (the rates were flat over the last
  seconds). The total, 213 MiB/s, is more than one link because the
  exchange uses both directions of the providers' links.
* **Memory**: peak resident memory 54 to 63 MiB with default windows, 291
  to 316 MiB with 16 MiB windows, for 3 to 5 nodes and 4 connections: smoltcp
  allocates 2 × 16 MiB per socket at both ends (256 MiB), and QUIC buffers
  what is in flight (measured peaks; the split is inferred from the buffer
  sizes). The datagram cells need 181 to 187 MiB: no stream buffers in
  QUIC.
* **Datagrams** reach the link too (108 to 109 MiB/s, fair) but, as in
  table A, the start costs: the average is 72 MiB/s against 102 to 103 on
  the stream.

## 7. F: requests beside a bulk transfer

A bulk upload of 15 s and, on a second TCP connection between the same two
nodes from 1 s to 14 s, a request of 100 bytes answered by 100 bytes five
times a second (one outstanding at a time), 90 ms, 1 Gbit/s, 4 MiB queue, QUIC's Cubic, no
loss, smoltcp without congestion control. QUIC's send window is twice the
stream window, as section 6 of the proposal suggests: *default* is a
1.25 MB stream window, 2.5 MB send window and 1.25 MB TCP buffers (shipped
build); *16 MiB* is 16 MiB, 32 MiB and 16 MiB (patched build). The answer
time is from the request's write until the whole answer is read, 64 or 65
requests per run; percentiles per run, median of the three runs. One cell
(`F-perconn-large`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/interactive.toml \
        --set run.threads=2 --set run.grace=5s \
        --set quic.stream-window=16MiB --set quic.send-window=32MiB --set tcp.buffer=16MiB \
        --set carrier.lanes=per-connection --repeat 3

| windows | carrier | bulk steady MiB/s | answer p50 ms | p99 ms | max ms | TCP RTT p50 of the bulk ms |
|---|---|---|---|---|---|---|
| default | one stream | 11.3 (11.3-11.4) | 102 (101-102) | 115 (115-116) | 116 (115-118) | 104 |
| default | stream per connection | 11.4 | 90.1 | 90.9 (90.6-91.0) | 91.0 (90.8-91.1) | 104 |
| default | datagram | 13.2 | 90.1 | 90.2 | 90.2 | 90.4 |
| 16 MiB | one stream | 111 | 133 | 178 (177-202) | 232 (231-232) | 134 |
| 16 MiB | stream per connection | 111 | 102 (102-103) | 111 (111-112) | 116 (115-119) | 134 |
| 16 MiB | datagram | 109 | 103 (103-104) | 133 (133-134) | 134 (133-147) | 108 |
| default, no bulk | one stream | 0 | 90.8 (90.7-90.8) | 91.0 | 91.0 | - |
| default, no bulk | datagram | 0 | 90.7 (90.7-90.8) | 91.0 (90.9-91.0) | 91.0 (91.0-91.1) | - |

* **An answer waits for whatever is queued in front of it** (measured).
  Alone, a request takes the round trip (90.7 to 91 ms). On the bulk
  connection's stream it waits behind the bulk data that TCP's window has
  put into QUIC and the link has not taken yet, the same queue the bulk
  connection's own round trip shows: 102 ms (p99 115) with default windows,
  133 ms (p99 178, worst 232) with 16 MiB windows, where 16 MiB of TCP
  window sit in front of a path that holds 11 MB.
* **A stream per TCP connection removes that wait** (measured): 90.1 ms
  (p99 90.9) with default windows, as on an idle path; with 16 MiB windows
  102 ms (p99 111), which is the link's 4 MiB queue that QUIC's Cubic keeps
  partly full, shared by everything on the path. QUIC sends the streams of
  one connection in turn, so a short stream does not wait behind a long one
  (inferred from noq's scheduling; the figures agree).
* **Datagrams** behave like a stream per connection with default windows
  (90.1 ms: the bulk is limited by TCP's window, nothing queues) and wait in
  QUIC's datagram queue and the link's queue with 16 MiB windows (103 ms,
  p99 133).
* The bulk transfer is the same in every case (11.3 to 13.2 MiB/s with
  default windows, 109 to 111 with 16 MiB). The direction of the answers
  carries only the bulk's ACKs, so answers do not wait.

## 8. G: the MTU of the stream carrier

One upload on the stream carrier, 90 ms, 32 MiB windows and TCP buffers
(patched build), the IP MTU of the smoltcp interfaces from 1220 to 65535
bytes, behind 1 Gbit/s and without a link limit. Raw QUIC with the same
windows: 114 MiB/s at 11.1 CPU s per GiB behind 1 Gbit/s, 310 at 3.71
without a limit (table A). One cell (`G-mtu9000-1g`):

    smoltcp-experiments sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set run.threads=2 --set run.grace=5s --set transfer.0.duration=12s \
        --set network.delay=45ms --set network.rate=1gbit --set network.queue=4MiB \
        --set quic.stream-window=32MiB --set quic.send-window=128MiB \
        --set tcp.buffer=32MiB --set tcp.mtu=9000 --repeat 3

| MTU | link | steady MiB/s | avg MiB/s | cores | CPU s per GiB | TCP RTT p50 ms |
|---|---|---|---|---|---|---|
| 1220 | 1 Gbit/s | 110 | 98.2 | 1.62 | 16.9 | 269 |
| 1500 | 1 Gbit/s | 111 | 98.8 | 1.57 | 16.3 | 269 |
| 9000 | 1 Gbit/s | 114 | 102 | 1.23 | 12.3 | 269 |
| 65535 | 1 Gbit/s | 114 | 100 | 1.15 | 11.7 | 269 |
| 1220 | unlimited | 301 (300-301) | 270 | 1.14 | 4.31 | 92.2 |
| 1500 | unlimited | 303 (302-303) | 271 | 1.14 | 4.29 | 92.2 |
| 9000 | unlimited | 310 | 278 | 1.09 | 4.00 | 92.2 |
| 65535 | unlimited | 311 | 275 | 1.02 | 3.80 | 92.2 |

* **Throughput gains only the headers** (measured): each segment carries
  44 bytes of IP and TCP headers and length prefix, 3.6 % of a 1220-byte
  packet, 2.9 % of 1500, 0.5 % of 9000. Behind 1 Gbit/s that is 110, 111
  and 114 MiB/s, the last equal to raw QUIC; without a link limit 301, 303
  and 310, where QUIC's own limit at these windows (310 raw) is reached.
* **CPU per byte falls with the MTU** (measured): from 1500 to 65535 bytes by
  28 % behind 1 Gbit/s (16.3 to 11.7 CPU s per GiB) and by 11 % without a
  limit (4.29 to 3.80), to within 2 to 6 % of raw QUIC. Larger packets cut
  the per-packet work of smoltcp and of the carrier; QUIC still sends
  packets of the path MTU, so its share does not change (inferred). The
  higher figures behind 1 Gbit/s are the simulator's pacing, the same for
  raw QUIC.
* 65535 bytes worked without any change (an MSS of 65495 bytes); the
  stream carries each packet as one record. A larger MTU does not help the
  datagram carrier, whose packets must fit a QUIC datagram (1161 bytes).

## 9. Answers

*Measured* means read from the runs above; *inferred* means explained from
smoltcp's or noq's code and consistent with the runs, not tested by a run of
its own.

**A. One connection, no loss.**

* Does the stream carrier reach raw QUIC? Yes, 96.5 to 97.5 % of it in
  every clean cell, the rest being TCP's headers (measured). It needs the
  carrier to write each batch of packets as one chunk; a chunk per packet
  costs up to three quarters of the rate with 32 MiB windows, through
  noq-proto's send buffer (measured; the cause inferred from its code).
* CPU: TCP over either carrier costs up to 28 % more per byte than raw
  QUIC at high rates, and 1.5 to 2.5 times the memory with 32 MiB windows
  (measured).
* Mismatched buffers: a TCP buffer below the QUIC window limits the rate to
  TCP's window; above it the stream carrier gains nothing and the excess
  waits in QUIC's send buffer as delay (measured). The datagram carrier has
  no QUIC window, so its rate follows TCP's buffer alone (measured).
* What limits the datagram carrier: TCP's window without loss; behind a
  link, the losses of QUIC's slow start, from which smoltcp recovers by
  timeouts, so the average is 10 to 33 % below the stream's (measured).
* Ramp-up: QUIC's slow start, as for raw QUIC, 0.8 to 2.7 s (measured);
  smoltcp without congestion control adds nothing.

**B. Random loss.**

* Does QUIC's repair trigger TCP's retransmission timeouts? No: no timeout
  and no retransmission in any stream cell (measured). smoltcp restarts the
  timer at every ACK of new data and the stream keeps delivering, the
  longest gap being about a round trip plus QUIC's loss detection
  (inferred from smoltcp's code; the gaps measured). What does grow is
  TCP's round trip, to seconds under QUIC's Cubic, because TCP's window
  waits in QUIC's send buffer (measured).
* How does smoltcp recover over datagrams? Badly (measured): four
  out-of-order ranges, one segment per fast retransmit, fast retransmits
  lost when the device is busy, go-back-N timeouts of at least 1 s. With
  SACK-based recovery added it matches the stream at 0.1 % loss and stays
  far behind at 1 % (measured, patched smoltcp).
* Best combination per loss rate: the stream carrier, QUIC's BBR, no
  controller in smoltcp, at 0.01, 0.1 and 1 % and with bursty loss
  (measured). On the stream QUIC's Cubic is 10 to 300 times slower than
  BBR at these loss rates.

**C. Dropping queue.** `stream-drop` never beat `stream` (measured): the
drops come in bursts that smoltcp repairs by timeouts, and they say nothing
about QUIC's congestion, because the queue sits in front of QUIC's send
buffer, not at the bottleneck (inferred).

**D. Parallel connections.** On one stream or on a stream each, connections
share fairly (Jain 1.000) and add up to the link (measured). Head-of-line
blocking on the shared stream doubles the longest gap of a connection
with 16 connections (447 against 215 ms at 0.1 % loss) without a
measurable loss of rate (measured). On datagrams the connections add up
but stay far below the stream.

**E. Several nodes.** With 16 MiB windows fan-out and fan-in fill the
shared 1 Gbit/s link and share it fairly (111 MiB/s, Jain 0.999 to 1.000);
with default windows each flow is held by its stream window at 11.3 MiB/s
(measured). Two flows of different QUIC connections into one node do not
always share evenly within 12 s (exchange: 71 against 39 MiB/s, measured).
Memory: about 290 to 316 MiB at peak for 4 connections with 16 MiB
windows, most of it smoltcp's buffers, allocated up front (measured peak,
split inferred).

**F. Requests beside a bulk transfer.** On the bulk connection's stream
the answer waits behind the bulk data queued in QUIC: 102 ms median with
default windows and 133 ms (p99 178) with 16 MiB windows, against 91 ms
alone. With a stream per TCP connection it waits only for the link's
queue: 90 ms with default windows, 102 ms (p99 111) with 16 MiB (measured).

**G. MTU.** A larger MTU raises throughput only by the headers saved (2 to
3 % from 1500 to 9000) and lowers CPU per byte by 11 to 28 % from 1500 to
65535 (measured): 8 to 11 % above raw QUIC's CPU per byte with 9000 bytes,
2 to 5 % with 65535.

## 10. Consequences for the design

These follow from the tables above; the numbers refer to the proposal's
section 6.

1. **Carry TCP on QUIC streams, not datagrams** (item 5). With smoltcp 0.14
   the stream carrier is as fast as raw QUIC on clean paths and the only
   usable one on lossy paths; datagrams lose 10 to 33 % of the average
   rate on clean paths behind a link and collapse under loss. Datagrams
   would need a TCP stack with SACK-based loss recovery, no congestion
   control of its own and a short minimum RTO, and would still trail the
   stream at 1 % loss (table B, smoltcp variants).
2. **One QUIC stream per TCP connection.** It costs nothing in throughput
   or fairness and removes the wait of a short exchange behind a bulk
   transfer on the same pair (table F: 102 ms against 133, p99 111 against
   178 with 16 MiB windows), and it halves the longest stall per connection
   under loss with many connections (table D). This also answers item 3
   for TCP: control and data on one QUIC connection is fine, provided each
   TCP connection has its own stream. The number of concurrent streams a
   peer allows then has to cover the TCP connections of a pair.
3. **No congestion control in smoltcp on the stream carrier.** The stream
   hides every loss, so Reno in smoltcp can only slow TCP down (equal at
   best, a third to a twentieth of the rate at 90 ms under loss, table B);
   QUIC's controller decides. BBR in QUIC is what makes lossy paths usable
   (10 to 300 times Cubic); its behaviour next to other traffic (section 4
   of the proposal) is still open, and it loses 3 to 17 % of its own
   packets to the queue at 90 ms, which QUIC repairs.
4. **Back-pressure, never drops, between TCP and a stream** (item 4,
   confirmed under loss, table C). A dropping queue in front of QUIC's send
   buffer is not a congestion signal; it only causes timeouts.
5. **Keep the windows consistent, and no larger than the path needs**
   (items 1 and 2). A TCP buffer above the QUIC stream window gains nothing
   on a stream; any window well above the bandwidth-delay product parks
   TCP's whole window in QUIC's send buffer: TCP round trips of 269 ms
   instead of 90 at 1 Gbit/s, seconds under Cubic with loss, and every
   other user of the same stream waits as long (table F). smoltcp
   allocates its buffers in full when a socket is created, so a window
   preset costs its full size per TCP connection at each end, idle or not
   (table E: about 290 to 316 MiB for four 16 MiB connections).
6. **Report two more noq-proto issues upstream** (item 7). The send
   buffer's segment walk (`SendBufferData::get_into`) makes the rate fall
   with the data in flight when the application writes small chunks; the
   carrier works around it by writing each batch as one chunk, so this is
   not urgent for us. `Datagrams::drop_oversized` drops datagrams of
   exactly the maximum size when the path MTU falls; a datagram carrier
   avoids it by sending one byte less.
7. **smoltcp 0.14** (item 6 and section 4 of the proposal): its one-second
   minimum RTO does not matter on the stream carrier (no timeout fired in
   any stream cell), and its window scaling carries 32 MiB windows at up
   to 734 MiB/s. Its controllers only cost (item 3). The dropped fast
   retransmit when the device is busy is a bug worth reporting upstream
   whatever the carrier. SACK-based recovery and a settable minimum RTO
   matter only for datagrams.
8. **The library** would need, for a datagram carrier, datagrams on its
   `Connection` (send, send waiting for buffer space, receive, the current
   maximum size and the free send buffer) and the datagram buffer sizes in
   `TransportTuning`; and for any carrier, per-connection QUIC statistics
   (packets sent and lost, congestion window, round trip, path MTU). The
   tool reaches them through the underlying iroh connection
   (`Connection::iroh_connection`) and the endpoint's connection list.

## 11. Not measured

* smoltcp's Cubic over the stream carriers (table B has it on datagrams
  only): over the stream Reno already shows the cost of a controller in
  smoltcp, and smoltcp's Cubic grows per ACK in the same way (inferred).
* Bursty loss only at 90 ms and for three combinations; no jitter,
  reordering or 10 Gbit/s links.
* Table F only without loss, and table E with datagrams only for the two
  upload cases.
* Windows set differently per node, and many idle connections on one node
  (the tool supports the first; neither is in a table).
* smoltcp's delayed ACK: only in one probe, off and 50 ms against the
  default, at 36 ms without a link limit with the first, per-packet stream
  writer (169 MiB/s in all three, one run each); the writer was the limit
  there.
* A fixed number of streams per pair (`carrier.lanes = N`): implemented
  and tested, not measured; one stream per connection was measured instead.
* The comparison with the smoltcp 0.8.1 fork of the VPN (step 7 of the
  proposal's method).
* Three runs of 12 s per cell. With BBR under loss runs of one cell differ
  by up to 30 % (table D, one connection: 57 and 75 MiB/s in two cells of
  the same setup), so differences of that size between cells are not
  findings.
