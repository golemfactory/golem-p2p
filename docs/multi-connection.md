# Several TCP connections inside one QUIC connection

Status: measurements, 2026-12-15. How 1 to 20 TCP connections between the
same two nodes behave when they all travel inside the one golem-p2p (QUIC)
connection of the pair: how they share the link, what their buffers cost,
what a busy connection does to a small one beside it, and what changes
with the Linux kernel at one end. Two configurations are compared, the
stream carrier and the datagram carrier chosen in `datagram-carrier.md`,
and four ways of giving the connections their buffers. The tool is the
`sim` mode of `smoltcp-experiments` (its README, tables `M1` to `M4KS` of
`smoltcp-experiments/matrix.py`), the simulator is described in
`simulated-network.md`. Every figure is from the simulator, run on
GitHub's runners and checked on a local machine; nothing here ran on a
real network. The results feed `tcp-over-quic-proposal.md`, which this
document does not change.

## 1. Summary

*Stream* is the stream carrier with one QUIC stream per TCP connection
and smoltcp 0.14.0 as pinned (the carrier waits, nothing is dropped
between TCP and QUIC). *Chosen* is the datagram carrier of
`datagram-carrier.md`: back-pressure from QUIC's datagram send buffer,
smoltcp without congestion control (`cc = none`), 32 out-of-order ranges,
the SACK-recovery patch, QUIC's Cubic, IP MTU 1161. *P* is the path's
size: the link's rate times the round trip plus the link's queue. The
buffer arrangements (section 2.3): *own* (every connection its own buffers
of the given size), *split* (a budget B per pair divided by the number of
connections), *shared-send* (every connection has buffers of B, and the
application writes at most a share of B; smoltcp unchanged) and *shared*
(the same, and the receive window is held to a share too, which needs a
patch of smoltcp).

500 Mbit/s, 90 ms (P = 7.5 MiB), 20 connections that start together, each
cell the median of three runs, stream / chosen where two figures are given
(measured):

| | 1 connection, own buffer of P | 20, own buffers of P each | 20, split of a budget of P | 20, shared budget of P |
|---|---|---|---|---|
| MiB/s, steady | 55.4 / 54.6 | 55.4 / 54.6 | 55.4 / 54.6 | 55.4 / 54.6 |
| fairness (Jain's index) | | 1.00 / 0.99 | 1.00 / 0.99 | 1.00 / 0.99 |
| fairness at 100 Mbit/s | | 1.00 / 0.90 | 1.00 / 0.98 | 1.00 / 0.97 |
| timeouts per run | 0 / 0 | 0 / 20 | 0 / 0 | 0 / 0 |
| MiB resent | 0 / 7.9 | 0 / 23.9 | 0 / 0.78 | 0 / 0.76 |
| TCP round trip, median, ms | 137 / 115 | 2372 / 119 | 137 / 115 | 137 / 115 |
| one busy connection beside 19 idle ones, MiB/s | | 55.4 / 54.6 | 4.16 / 4.15 | 55.4 / 54.6 |
| bytes held in the sender's buffers, MiB | 7.5 | 150 | 7.5 | 7.5 |
| socket buffers resident in memory, MiB | 15 | 300 | 16.6 | 300 |
| peak memory of the process, MiB | 58 / 46 | 303 / 193 | 81 / 51 | 222 / 190 |
| request answer time beside the bulk, median, ms | 103 / 113 | 110 / 115 | | 103 / 113 |
| the same, 99th percentile, ms | 123 / 133 | 126 / 120 | | 123 / 130 |

(The request rows have 1 and 19 bulk connections beside the request
connection, section 5.1; split was not measured with requests.)

**What the measurements say:**

* **Together the connections carry what one connection carries: the
  link** (measured). From 1 to 20 connections, on both carriers, at 36 and
  90 ms and at 500 and 100 Mbit/s, the steady rate is the link's rate
  (55.4 MiB/s on the stream, 54.6 in datagrams at 500 Mbit/s; 11.1 and
  10.8 to 10.9 at 100 Mbit/s). CPU per GiB does not grow with the number
  of connections.
* **On the stream the connections share evenly; in datagrams they do not
  always** (measured). The stream gives Jain's index 1.00 in every cell.
  In datagrams it is 0.99 to 1.00 at 500 Mbit/s, but at 100 Mbit/s 0.98
  with 8 connections, 0.96 with 16 and 0.89 to 0.90 with 20: there the
  first 9 of 20 connections get 0.75 MiB/s each and the other 11 get 0.37
  to 0.38, the same split in every run, at both round trips and when the
  connections join one by one. The datagram carrier puts all connections
  of a pair on one device, and smoltcp serves its sockets in a fixed order
  until the device refuses (read from source, section 3.3); that the order
  causes the split is inferred. A budget does not remove it (0.97 to 0.98).
* **The size that gives the link's rate is the same total for any number
  of connections: one path per pair** (measured). With a budget of P per
  pair, 20 connections reach the link's rate with no timeouts and less
  than 1 MiB resent, as one connection does with a buffer of P. Half a
  path gives 75 % of the link at 90 ms for 1 and for 20 connections alike
  (41.3 to 41.6 MiB/s). Twice the path adds nothing: on the stream it
  doubles TCP's round trip, in datagrams it costs 19 to 20 timeouts per run
  with 20 connections (one with one connection).
* **A path-sized buffer per connection is not the remedy for the starting
  burst once there are several connections** (measured; this contradicts
  section 4 of the proposal for that case). With own buffers of P each,
  every datagram connection times out once at the start (2 to 20 timeouts
  per run for 2 to 20 connections, about 1.1 s each, 12 to 34 MiB resent),
  because together they send N paths into one path. On the stream nothing
  is lost, but the data waits in QUIC's buffers and TCP's round trip grows
  with the number of connections, to 2.4 s with 20 at 90 ms. A budget of
  one path per pair removes both. Connections that join one by one also
  avoid the timeouts.
* **A late connection gets its share within about a second, and its join
  costs the others nothing** (measured): no timeouts in any staggered run;
  each newcomer reached half of the fair share over a one-second window
  1.0 to 1.3 s after it connected (1.0 s is the least this measure can
  show).
* **A static split starves a lone busy connection** (measured): beside 19
  idle connections, a connection with B/20 of a budget of P moves 4.15 MiB/s
  instead of the link's 55. The shared arrangements give it the whole link.
* **Sharing the budget limits the bytes in flight, not the memory**
  (measured). A buffer costs memory only once it is used: 19 idle
  connections with buffers of 7.5 MiB each cost 0.3 MiB of resident memory
  together. But a buffer that has carried more than its size is resident
  in full, and stays so while the socket exists: smoltcp's ring buffers
  wrap through every page (read from source, section 4.3). 20 busy
  connections with buffers of P under a shared budget of P hold only
  7.5 MiB at a time, yet keep 300 MiB of buffers resident, as much as own
  buffers of P each. Only smaller buffers save memory (split: 16.6 MiB),
  and they cost the lone connection its rate. This contradicts the
  proposal's "a TCP buffer is paid whether it is used or not" in one way
  (unused buffers cost nothing resident) and confirms its memory concern in
  another (a used buffer is paid in full, budget or not).
* **A request beside bulk transfers waits for the link's queue, not for
  the other connections** (measured). Answer times stay at the round trip
  plus the queue the bulk keeps at the link, beside 1, 4 or 19 bulk
  connections and on both carriers: 103 to 115 ms at the median at 90 ms.
  A shared budget shortens them only where it keeps the bulk below the
  path (90 ms against 103 to 113 with one bulk connection).
* **The share rule counts a small connection as a full share** (measured):
  with one bulk and one request connection under a shared budget of P,
  the bulk gets half the budget and 40.5 to 41.6 MiB/s at 90 ms instead of
  54.6 to 55.4, because the request connection always has bytes in flight.
* **A slow or stalled reader does not slow the others** (measured): the
  other connections keep 53.3 to 55.4 MiB/s in every arrangement. With own
  buffers the sending node holds N × P (150 MiB for 20), with a shared
  budget the budget (7.5 MiB). The receiving node holds about one path
  for a reader that never reads, in both arrangements.
* **Both directions at once carry the link both ways** (measured): 101 to
  107 MiB/s in total at the median, Jain's index 1.00. With one datagram
  connection each way, 2 of 13 runs at 36 ms on the runners were slower,
  63.7 and 76.5 MiB/s in total: in the middle of the run both links
  overflowed at once and one direction lost 3 to 7 s to successive
  timeouts. Both runs had started without a loss; QUIC's congestion window
  then grew all the time (to 34 and 52 MiB on a path of 4.25 MiB) while
  TCP's buffer of one path kept the link's queues nearly full. A loss at
  the start holds QUIC's window near the path instead. What set off the
  overflow is not recorded. On the local machine all 35 runs lost data at
  the start and none slowed down. At 90 ms every one of 13 runs lost one
  direction for 1.1 s to a timeout at the start (section 5.3).
* **With the kernel at one end** (measured, section 6): one kernel sender at
  90 ms is held to 30 to 35 MiB/s by its 4 MiB send buffer on either
  carrier; four or twenty kernel senders reach the link. Twenty kernel
  senders overflow the TUN device's queue of 10 000 packets: on the stream
  at 90 ms about 24 000 packets dropped and 25 000 resent by the kernel per
  run, in datagrams 650 to 1 600 dropped per run at 36 and 90 ms. This
  contradicts, for 20 connections, the proposal's finding that nothing was
  dropped at the kernel's device. In datagrams the kernel resends 2 300
  to 13 000 segments per run with 4 or 20 connections, and 20 kernel
  senders share with Jain's index 0.82 to 0.93 at 90 ms. A shared budget
  on the smoltcp end (table M4KS, three runs per cell) removed the TUN
  drops in every run, the kernel's retransmissions and the long round trip
  on the stream (137 ms instead of 839 at 90 ms), and the uneven sharing in
  datagrams (0.99 to 1.00). It did not hold the first burst of 20 kernel
  senders in datagrams: at 90 ms they still resend about 9 800 segments
  per run, nearly all in the first three seconds, about as many as with
  own buffers. The likely cause is how the tool's share rule counts
  receiving connections at the start (inferred, section 6.3).
* **The condition "several TCP connections on one pair are measured" of
  the proposal is met in the simulator, with caveats** (section 7.3): in
  datagrams it needs a budget per pair, not per connection, and the
  datagram carrier is not fair at 100 Mbit/s with many connections.

## 2. Method

### 2.1 Setup

Two nodes, one golem-p2p connection between them, one simulated link of
500 or 100 Mbit/s in each direction with a drop-tail queue, a round trip
of 36 or 90 ms, no random loss and no reordering. Node a runs smoltcp, node
b runs smoltcp or (tables M4K and M4KS) the Linux kernel in a network
namespace behind a TUN device. The connections of a table start together
unless stated otherwise; bulk transfers last 20 s (M1, M2, M2I, M3R, M3S,
M3B), 30 s (M4K, M4KS) or 40 s (M1S). Each cell ran three times (one cell
of M3B ten times more, section 5.3); tables give the median and, where the
runs differ, the range in brackets.

### 2.2 Sizes per rate

Every size follows the link's rate R (s = R / 1 Gbit/s), so that each rate
has the same queueing time and the same buffers relative to its path:

| | rule | 500 Mbit/s | 100 Mbit/s |
|---|---|---|---|
| link queue | 4 MiB × s (34 ms at any rate) | 2048 KiB | 410 KiB |
| path P, 36 / 90 ms | R × RTT / 8 + the queue, rounded up to 256 KiB | 4352 / 7680 KiB | 1024 / 1536 KiB |
| QUIC stream window (send window four times that) | 32 MiB × s, power of two | 16 MiB | 4 MiB |
| QUIC datagram send buffer | 1 MiB × s, power of two | 512 KiB | 128 KiB |
| carrier queue | 256 KiB × s, power of two | 128 KiB | 32 KiB |

Buffers and budgets are given in units of P: half a path (0.5 P), one
path (P) and two paths (2 P).

### 2.3 Buffer arrangements

The setting `tcp.buffers` of the tool (README) gives the sockets of one
node to one peer their memory:

| arrangement | socket buffers | what limits a connection | smoltcp |
|---|---|---|---|
| own | each its own of the given size | its buffers | as pinned |
| split | B / N each, both directions | its buffers | as pinned |
| shared-send | B each | the application writes at most `max(floor, B / n)` unacknowledged bytes, n the connections with data to send (including those still connecting) | as pinned |
| shared | B each | as shared-send, and the advertised window is held to the same share of the receiving connections (those with unread data or a read in the last 500 ms; a connection not counted gets the share of n + 1) | with the receive-limit patch |

The floor is 4 KiB. The receive limit of the patch is
`window = min(free, max(limit − unread, promised))`: smoltcp never takes
back a window it has advertised. B is per pair and node; both nodes apply
the same arrangement.

### 2.4 What each cell records

Rates in MiB/s of TCP payload: *steady* over the second half of the
transfer, *from the start* over the whole transfer. Fairness is Jain's
index of the connections' rates in the second half of the window in which
all of them exist. A *timeout* is an RTO event of a smoltcp sender (the
README explains how the tool tells it from a fast retransmit); *resent* is
the data a smoltcp sender sent twice. TCP's round trip comes from the RTT
samples smoltcp takes. *Held* is the most bytes a node had in its socket
buffers at once (unacknowledged and unsent on a sender, unread on a
receiver). *Resident* is the part of the socket buffers in memory, read
from `/proc/self/pagemap` once a second, summed over both nodes: when the
sockets are created, at its maximum and at the end. *Peak memory* is the
process's peak resident set size; both nodes and the simulator are one
process. Requests are 100 bytes answered with 1000, one every 50 ms; the
answer time is from the request's write to the answer's last byte.

Every run of the tables also keeps a sample a second of each link
direction (packets delivered and dropped, the queue), of QUIC on each node
(congestion window, congestion events, path MTU, round trip, room in the
datagram send buffer) and of each TCP connection and node (timeouts,
retransmissions, bytes in flight, segments the carrier refused). The
merged results leave these samples out; the shards' files keep them.

### 2.5 Measuring on GitHub's runners

The tables ran on GitHub's hosted runners (workflow
`.github/workflows/measure.yml`, started by hand; workflow run
49540265424): 20 shards of 30 to 31 runs each, one run at a time per
runner, 612 runs in all, each shard 10 to 16.5 minutes after a 5.7-minute
build. A runner has 4 virtual CPUs; the
shards drew six CPU models (Intel Xeon 6975P-C, Platinum 8573C and 8370C;
AMD EPYC 9V74, 9V45 and 7763).

**Absolute maximum rates are not what these tables are for.** They compare
numbers of connections, arrangements and carriers at one rate, with every
size scaled to that rate. The main rate is 500 Mbit/s, the slower one
100 Mbit/s: links of up to 500 Mbit/s were chosen for the runners, so that
a four-CPU runner carries both nodes, the simulator and, in M4K, the
kernel with room to spare. The 1 Gbit/s figures of the proposal come from a
larger machine and are not repeated here.

**Calibration.** Before the tables, one connection of each configuration
and plain QUIC streams ran at 50, 100, 200 and 500 Mbit/s, 36 and 90 ms,
with 2 and 4 runtime threads, three times each, on the runners (144 runs,
workflow run 49536230367) and on the local machine (8 CPUs reserved). The
share of the link's rate was the same on both: 0.95 to 0.96 for plain
QUIC, 0.92 to 0.93 for the stream, 0.90 to 0.92 for chosen. The runners
spent more CPU: at 500 Mbit/s with 4 threads 37 to 41 CPU seconds per GiB
for TCP against 25 to 32 locally, and with 2 threads the busiest thread
was at 0.63 to 0.80 of a core on average and up to 0.94 in single seconds
(locally 0.45 to 0.48). All tables therefore run with 4 threads, where the
busiest thread was at 0.47 to 0.53 of a core on the runners. Two
calibration runs were limited: one at 50 Mbit/s and 36 ms with 4 threads
by a timing error of 1.9 ms, one at 500 Mbit/s and 36 ms with 2 threads by
its busiest thread (0.87 of a core) and its workers; none at 500 Mbit/s
with 4 threads.

**Reference runs.** Every shard ran plain QUIC, the stream and chosen at
500 Mbit/s and 90 ms (2 threads, 15 s) at its start and its end. Their
rates were the same on every shard and model: 57.1, 55.4 and 54.6 MiB/s.
CPU per GiB differed by model: 33 to 45 s for chosen, with the EPYC 7763
about 20 % above the others; that model's plain-QUIC reference was the only
one outside the 20 % tolerance. Speed differences between runners
therefore show in CPU per GiB, not in rates.

**Limited runs.** Each run records why the machine rather than the
simulated network may have limited it (`cpu.limited_by`, README): the
busiest thread at 0.85 of a core or more on average or at 0.95 in over a
tenth of the seconds, the runtime's workers or the process at 0.85 of
their cores, the simulator late by over 1 ms at the 99.9th percentile or
dropping for overload, a node's UDP receive buffer overflowing. A limited
run is left out of the tables. 19 of the 612 runs were limited, all by the
simulator's timing: 16 of the 18 runs of the kernel sending on the stream
(M4K download, section 6), one kernel-sending datagram run, and one run of
each configuration with one busy connection beside idle split ones. Over
all 612 runs the busiest thread never exceeded 0.61 of a core on average
or 0.68 in any second, the process used at most 2.75 of its 4 CPUs, and no
packet was dropped for overload or at a node's receive buffer. Outside the
kernel cells the simulator's timing error at the 99.9th percentile was 84
to 144 µs at the median of each table.

**Two runs after the tables.** Table M4KS (section 6.3; workflow run
49550450833): 48 runs in six shards, all with a result, one limited by the
simulator's timing (section 8). The datagram cell of M3B with one
connection each way, ten runs per round trip (section 5.3; workflow run
49550501209): 20 runs in four shards, all with a result, none limited.
Their shards drew the models above and a Xeon 6973P-C; the reference runs
gave 57.1, 55.4 and 54.6 MiB/s on every shard, as before. In both runs the
busiest thread stayed at or below 0.60 of a core on average and 0.62 in
any second, the process used at most 2.5 of its 4 CPUs, and no packet was
dropped for overload or at a node's receive buffer. The simulator's
timing error at the 99.9th percentile was 80 to 981 µs in M4KS (median
466), raised as in M4K, and 83 to 196 µs in M3B.

**How the tool was ruled out.** For every finding below: the busiest
thread and the process stayed under the limits above; the nodes' loops
were busy at most 49 % of the time (median 7 to 20 % per table; a kernel
node's agent at most 66 %); the sending applications always had data
waiting (the senders' buffers full: held N × P with own buffers, the
budget with shared ones), and the receiving applications kept up (no
unread data at any sample in M1, M1S and M2); the reference runs show the
same rate on every runner. Where a finding needs more, its section says
so.

### 2.6 Local checks

Specific doubts were checked on the local machine with the same binaries
and the rules of the runners, one run at a time on 8 reserved CPUs:

* the kernel sending on the stream (all six cells, two runs each), since
  the runners left too few unlimited runs (section 8);
* the kernel sending in datagrams with 20 connections (two runs per round
  trip), since the runners' timing error was raised there (median 649 µs);
* one run per carrier of the kernel sending to a smoltcp node with a
  shared budget (table M4KS), to check that the cells work before a run on
  the runners (whose runs section 6.3 uses);
* five runs of the datagram cell with one connection each way at 36 ms,
  for its outlier, and thirty more, built from the same source as the
  runners' binaries (section 5.3).

None of the 53 local runs was limited (timing error at the 99.9th
percentile 3 to 42 µs, busiest thread at most 0.39 of a core).

### 2.7 A defect of the tool, fixed before these runs

In the first local runs of the shared arrangements a connection that was
still connecting did not count against the shared budget. When 20
connections started together, each got the share of a lone connection, the
whole budget, before the others counted, so the budget did not limit the
starting burst. With the fix, a sender counts from its first SYN. Local
runs at 500 Mbit/s:

| cell | held per node, MiB | timeouts | MiB resent |
|---|---|---|---|
| chosen, shared P, 20 connections, 90 ms, before | 150 | 20 | 29.0 |
| the same, after | 7.5 | 0 | 0.8 |
| the same on the runners, after | 7.5 | 0 | 0.76 |
| chosen, shared-send 0.5 P, 20 connections, 36 ms, before | 42.5 | 20 | 10.4 |
| the same, after | 2.1 | 0 | 0 |

Every table in this document ran with the fix.

## 3. Scaling with the number of connections

### 3.1 Starting together

Own buffers of P per connection, 500 Mbit/s (table M1). The steady rate
was 55.4 MiB/s on the stream and 54.2 to 54.6 in datagrams in every cell,
so the table shows the rate from the start, which includes the starting
burst:

| connections | MiB/s from the start | fairness | timeouts, chosen | MiB resent, chosen | TCP round trip, median, ms | peak memory, MiB |
|---|---|---|---|---|---|---|
| 90 ms: 1 | 52.0 / 50.6 | | 0 | 7.9 | 137 / 115 | 58 / 46 |
| 2 | 52.5 / 48.1 | 1.00 / 1.00 | 2 | 29.3 | 274 / 117 | 79 / 55 |
| 4 | 52.6 / 48.8 | 1.00 / 1.00 | 4 | 33.8 | 548 / 122 | 124 / 70 |
| 8 | 52.7 / 50.6 | 1.00 / 1.00 | 8 | 34.3 | 1096 / 119 | 188 / 103 |
| 16 | 53.0 / 51.3 | 1.00 / 1.00 | 16 | 25.3 | 1628 / 117 | 265 / 163 |
| 20 | 53.0 / 51.5 | 1.00 / 0.99 | 20 (9–20) | 23.9 | 2372 / 119 | 303 / 193 |
| 36 ms: 1 | 54.3 / 53.2 | | 0 | 4.2 | 77 / 69 | 44 / 38 |
| 2 | 54.4 / 50.3 | 1.00 / 1.00 | 2 | 12.6 | 154 / 71 | 58 / 45 |
| 4 | 54.5 / 51.0 | 1.00 / 1.00 | 4 (3–4) | 18.4 | 309 / 70 | 78 / 54 |
| 8 | 54.5 / 52.3 | 1.00 / 1.00 | 8 (0–8) | 13.1 | 617 / 70 | 123 / 71 |
| 16 | 54.5 / 53.0 | 1.00 / 1.00 | 16 | 14.8 | 1210 / 71 | 208 / 105 |
| 20 | 54.5 / 53.5 | 1.00 / 0.99 | 20 | 11.9 | 1390 / 71 | 231 / 124 |

The stream had no timeouts and resent nothing. CPU per GiB was 37 to 46 s
at every number of connections; the busiest thread at 0.44 to 0.58 of a
core.

What it says:

* The link's rate does not depend on the number of connections (measured).
* On the stream, TCP's round trip grows with the number of connections,
  by about one path per connection divided by the rate: 548 ms for 4 and
  1096 ms for 8 at 90 ms, 1.6 and 2.4 s for 16 and 20 (measured). Each
  connection keeps a path's worth of data in flight, and what the link
  does not carry waits in QUIC's send buffers (inferred from the bytes in
  flight: 74 to 76 MiB for 20 connections through the whole run).
* In datagrams, each connection times out once at the start once there are
  two or more (measured). With 20 connections at 90 ms the data in flight
  reached 35 to 79 MiB at the start, against a path of 7.5 MiB, and all
  connections timed out together 2.8 to 3.0 s after the start (1.6 s at
  36 ms). Between 9 and 20 timeouts per run means some runs lost fewer
  connections. One connection alone has no timeout; the patch's SACK
  recovery repairs its losses. TCP's round trip stays at the path's.
* Peak memory grows by about one path per connection on the stream and
  about half that in datagrams; section 4.3 has the socket buffers alone.

At 100 Mbit/s and 90 ms (P = 1.5 MiB):

| connections | steady MiB/s | fairness | slowest connection, MiB/s | timeouts, chosen | TCP round trip, median, ms |
|---|---|---|---|---|---|
| 1 | 11.0 / 10.8 | | 11.0 / 10.8 | 0 | 137 / 119 |
| 2 | 11.1 / 10.8 | 1.00 / 1.00 | 5.53 / 5.22 | 2 | 274 / 129 |
| 4 | 11.1 / 10.9 | 1.00 / 1.00 | 2.76 / 2.63 | 4 | 548 / 124 |
| 8 | 11.1 / 10.9 | 1.00 / 0.98 | 1.38 / 1.13 | 8 | 1096 / 122 |
| 16 | 11.1 / 10.9 | 1.00 / 0.96 | 0.64 / 0.38 | 8 (6–15) | 2106 / 124 |
| 20 | 11.1 / 10.8 | 1.00 / 0.90 | 0.49 / 0.37 | 17 (15–19) | 2567 / 124 |

At 36 ms the same pattern: fairness in datagrams 0.98, 0.96 and 0.89 for
8, 16 and 20 connections, 20 (18–20) timeouts with 20. The busiest thread
was at 0.17 to 0.32 of a core.

### 3.2 Joining one by one

Connections joining at equal steps over 20 s, then 20 s all together, own
buffers of P (table M1S):

| cell | steady MiB/s | fairness | timeouts | MiB resent, chosen | seconds to half the fair share | TCP round trip, median, ms |
|---|---|---|---|---|---|---|
| 500 Mbit/s, 36 ms, 4 | 55.4 / 54.6 | 1.00 / 1.00 | 0 / 0 | 4.0 | 1.0 to 1.1 | 234 / 70 |
| 8 | 55.4 / 54.6 | 1.00 / 1.00 | 0 / 0 | 4.1 | 1.0 to 1.1 | 309 / 70 |
| 20 | 55.4 / 54.6 | 1.00 / 0.99 | 0 / 0 | 4.0 | 1.0 to 1.1 | 468 / 70 |
| 500 Mbit/s, 90 ms, 4 | 55.3 / 54.5 | 1.00 / 1.00 | 0 / 0 | 7.9 | 1.0 to 1.1 | 407 / 117 |
| 8 | 55.3 / 54.6 | 1.00 / 1.00 | 0 / 0 | 7.4 | 1.0 to 1.1 | 559 / 117 |
| 20 | 55.4 / 54.6 | 1.00 / 0.99 | 0 / 0 | 7.5 | 1.0 to 1.1 | 1096 / 117 |
| 100 Mbit/s, 90 ms, 20 | 11.1 / 10.9 | 1.00 / 0.90 | 0 / 0 | 1.4 | 1.2 to 1.3 | 1033 / 119 |

"Seconds to half the fair share" is the time from a connection's start
until its rate over the last second reached half the mean rate of the
connections present; the measure cannot show less than 1.0 s. The column
gives the largest value of any connection in the run.

What it says (measured): a late connection takes its share at once, on
both carriers, and no join cost another connection a timeout. In
datagrams the data resent per run (4 to 8 MiB) is what one connection
alone resends at its start; the peak in flight with 20 connections at
90 ms was 25 MiB, and no connection timed out. The stream's round trip
grows with the connections present, as in 3.1.

### 3.3 Order of sending in datagrams

The unfair split in datagrams has a fixed form. Rates per connection in
the common window, in the order the connections were opened:

| cell | rates, MiB/s |
|---|---|
| chosen, 100 Mbit/s, 90 ms, 20 | 0.75 (connections 1 to 9), 0.37 to 0.38 (10 to 20) |
| chosen, 100 Mbit/s, 90 ms, 16 | 0.75 (1 to 13), 0.38 (14 to 16) |
| chosen, 100 Mbit/s, 90 ms, 8 | 1.49 (1 to 5), 1.12 to 1.13 (6 to 8) |
| chosen, 500 Mbit/s, 90 ms, 20 | 2.90 (1 to 13), 2.42 (14 to 20) |
| chosen, 500 Mbit/s, 90 ms, 20, shared budget of P | 2.90 (1 to 13), 2.42 to 2.43 (14 to 20) |
| stream, 100 Mbit/s, 90 ms, 20 | 0.56 to 0.58 (1 to 9), 0.48 to 0.58 (10 to 20) |

The split is the same in every run and on every runner model, and
appears at 36 ms, when joining one by one, and under a budget. The
busiest thread was at 0.17 to 0.32 of a core at 100 Mbit/s, so the
machine did not cause it.

Read from source (smoltcp 0.14, `Interface::socket_egress` and
`tcp::Socket::dispatch`): the datagram carrier gives all connections of a
pair one lane and one device; a socket sends at most one segment per pass
over the sockets; the pass goes through the sockets in the order they were
added and stops at the first socket the device refuses, which it does
while the carrier's queue is full; the next pass starts again at the first
socket. Inferred: each pass gives every socket one segment until the room
runs out, so the first sockets get the remainder of every pass; a fixed
amount of room per pass gives fixed ratios such as 2 : 1 and 6 : 5. On the
stream every connection has its own lane and QUIC stream, and QUIC
schedules the streams in turn; a trace of the same order remains there
(the first nine connections at the top of the range), with Jain's index
1.00.

## 4. Buffer arrangements and their size

### 4.1 The size

20 connections at 500 Mbit/s, 90 ms, budgets of half, one and two paths
per pair, against one connection with an own buffer of the same size
(table M2):

| budget | arrangement | MiB/s | timeouts, chosen | MiB resent, chosen | TCP round trip, median, ms |
|---|---|---|---|---|---|
| 0.5 P | 1 connection, own | 41.5 / 41.6 | 0 | 0 | 90 / 90 |
| | 20, split | 41.6 / 41.5 | 0 | 0 | 90 / 90 |
| | 20, shared-send | 41.3 / 41.4 | 0 | 0 | 90 / 90 |
| | 20, shared | 41.3 / 41.5 | 0 | 0 | 90 / 90 |
| P | 1 connection, own | 55.4 / 54.6 | 0 | 8.2 | 137 / 115 |
| | 20, split | 55.4 / 54.6 | 0 | 0.78 | 137 / 115 |
| | 20, shared-send | 55.4 / 54.6 | 0 | 0.81 | 137 / 115 |
| | 20, shared | 55.4 / 54.6 | 0 | 0.76 | 137 / 115 |
| 2 P | 1 connection, own | 55.4 / 54.6 | 1 | 26.2 | 269 / 115 |
| | 20, split | 55.4 / 54.6 | 20 (19–20) | 21.4 | 274 / 117 |
| | 20, shared-send | 55.4 / 54.6 | 19 (19–20) | 21.2 | 274 / 117 |
| | 20, shared | 55.4 / 54.7 | 19 (19–20) | 22.3 | 274 / 117 |
| P each (20 P) | 20, own (M1) | 55.4 / 54.6 | 20 (9–20) | 23.9 | 2372 / 119 |
| 2 P each (40 P) | 20, own | 55.4 / 54.6 | 20 | 28.5 | 4744 / 119 |

At 36 ms (P = 4.25 MiB) the same: half a path gives 54.1 to 54.4 MiB/s
(half of this path is about the bandwidth-delay product), one path the
link with no timeouts and 0.43 MiB resent in datagrams, two paths 20
timeouts and 6.5 MiB resent in datagrams and a round trip of 154 ms on
the stream. At 100 Mbit/s and 90 ms a budget of P gives 11.1 / 10.9 MiB/s
in all three arrangements, with fairness in datagrams of 0.98 (split) and
0.97 (shared-send and shared).

What it says (measured): the total that gives the link's rate is one path
per pair for 1 and for 20 connections, as the hypothesis said. Below it the
rate is the budget per round trip; above it nothing is gained, and the
excess is the starting burst in datagrams and added delay on the stream.
The arrangement does not change the total's effect when all connections
are busy.

### 4.2 One busy connection beside idle ones

One bulk connection and 19 idle ones on the same pair, budget P,
500 Mbit/s, 90 ms (table M2I):

| arrangement | MiB/s | resident socket buffers, MiB | peak memory, MiB |
|---|---|---|---|
| own (P each) | 55.4 / 54.6 | 15.3 | 61 / 47 |
| split | 4.16 / 4.15 (two runs each) | 3.4 / 3.1 | 30 / 28 |
| shared-send | 55.4 / 54.6 | 15.3 | 61 / 47 |
| shared | 55.4 / 54.6 | 15.3 | 62 / 47 |

Split gives every connection 384 KiB, which carries 4.2 MiB/s at 90 ms,
whether the others use their part or not (measured). Each split cell lost
one run to the limited flag; the two runs left agree to 0.01 MiB/s.

### 4.3 Memory

20 connections at 500 Mbit/s, 90 ms, all busy unless stated:

| buffers | allocated, MiB | resident when created | resident, max | held per node | peak memory, MiB |
|---|---|---|---|---|---|
| 1 connection, own P | 30 | 0.02 | 15.0 | 7.5 | 58 / 45 |
| own P each | 600 | 0.31 | 300 | 150 | 303 / 193 |
| split of P | 30 | 3.3 (2.2–4.4) | 16.6 | 7.5 | 81 / 51 |
| shared-send, P | 600 | 0.31 | 300 | 7.5 | 223 / 190 |
| shared, 0.5 P | 300 | 0.31 | 150 | 3.75 | 136 / 109 |
| shared, P | 600 | 0.31 | 300 | 7.5 | 222 / 190 |
| shared, 2 P | 1200 | 0.31 | 600 | 15 | 388 / 340 |
| own 2 P each | 1200 | 0.31 | 600 | 300 | 455 / 344 |
| 1 busy, 19 idle, own or shared P | 600 | 0.31 | 15.3 | 7.5 | 61 / 47 |

"Allocated" is the size of all socket buffers of both nodes, "resident"
the part of it in memory; the transfers go one way, so half of the
buffers (the senders' receive buffers and the receivers' send buffers)
carry only ACKs. Resident at the end equals the maximum in every cell.

Measured:

* Large buffers are not resident when created: a buffer from
  `vec![0; n]` is mapped fresh by the allocator, and only the pages
  written count. The smaller buffers of split (384 KiB) were partly
  resident from the start, 2.2 to 4.4 MiB of 30.
* A buffer that carries data becomes resident in full: the senders' send
  buffers and the receivers' receive buffers of every busy connection, 300
  MiB for 20 connections with buffers of P, whether the budget lets each
  connection have 7.5 MiB or 384 KiB in flight.
* It stays resident until the end of the run.
* Idle connections cost nothing resident.

Read from source (smoltcp 0.14, `storage::RingBuffer`): a socket buffer is
a ring. The send ring starts again at its first byte when it is empty and
the application writes (`enqueue_many_with`), so a sender that empties its
queue between bursts touches only the pages of its largest burst. The
receive ring has no such reset: data is written after the last byte, so
any connection that receives more than the ring's size touches every page.
A long transfer under a budget therefore makes the whole ring resident on
both sides, however little is in flight at a time (inferred from both).

### 4.4 What unmodified smoltcp can do

* **Send side.** smoltcp needs no change for a shared send budget: the
  application decides how much to write (shared-send). Measured: between
  two smoltcp nodes shared-send and shared gave the same rates, timeouts,
  resent data and round trips in every cell of M2 and M2I, since the
  sender alone already limits what is in flight.
* **Receive side.** Unmodified smoltcp advertises the free space of its
  ring, so without a patch the only way to limit what the other side may
  send is a smaller ring (split), which costs the lone connection its
  rate. A limit below the ring's size needs the receive-limit patch
  (shared). It matters when the sender is not under our budget: the
  kernel of a VM (section 6) or a peer that does not apply one.
* **Memory.** Neither arrangement saves memory with buffers of B each
  (4.3). That needs another buffer scheme in smoltcp (section 7.2).

## 5. Interference

### 5.1 Requests beside bulk transfers

A request connection (100 bytes answered with 1000, every 50 ms, from 2 s
to 19 s) beside 1, 4 or 19 bulk connections of the same pair, 500 Mbit/s,
buffers of P each (own) or a shared budget of P (table M3R). Answer
times, median / 99th percentile, ms, and the bulk's steady rate:

| | stream, own | chosen, own | stream, shared | chosen, shared |
|---|---|---|---|---|
| 36 ms, 1 bulk | 58.6 / 69.1 | 68.6 / 77.8 | 39.1 / 39.3 | 39.2 / 39.3 |
| 4 bulk | 59.1 / 61.7 | 68.9 / 71.2 | 62.6 / 62.8 | 62.8 / 62.8 |
| 19 bulk | 60.7 / 75.7 | 68.5 / 72.9 | 59.1 / 70.0 | 68.5 / 73.7 |
| 90 ms, 1 bulk | 103 / 123 | 113 / 133 | 90.2 / 91.2 | 90.2 / 91.2 |
| 4 bulk | 106 / 109 | 115 / 117 | 110 / 111 | 110 / 111 |
| 19 bulk | 110 / 126 | 115 / 120 | 103 / 123 | 113 / 130 |
| bulk MiB/s, 90 ms, 1 / 4 / 19 | 55.4 / 55.4 / 55.4 | 54.6 / 54.6 / 54.6 | 41.6 / 53.9 / 55.4 | 40.5 / 52.7 / 54.6 |
| bulk MiB/s, 36 ms, 1 / 4 / 19 | 55.4 / 55.4 / 55.4 | 54.6 / 54.6 / 54.6 | 54.2 / 54.2 / 55.4 | 53.5 / 53.6 / 54.6 |

What it says:

* The answer time is the round trip plus the time the request waits in
  the link's queue behind the bulk data (measured; the queue holds 34 ms
  at any rate). It does not grow with the number of bulk connections, on
  either carrier. On the stream the request has a QUIC stream of its own
  and does not wait for the bulk's TCP: with 19 own bulk connections at
  90 ms the bulk's TCP round trip was 2.3 s while the requests were
  answered in 110 ms.
* In datagrams the answers are 5 to 10 ms slower than on the stream with
  own buffers; with 19 own bulk connections the bulk had 18 to 19
  timeouts per run at the start at 90 ms (9 to 14 at 36 ms), and the
  requests were not affected (measured).
* A shared budget shortens answers only where it keeps the bulk below the
  path: with one bulk connection the request connection counts as a second
  sender, the bulk gets half the budget, the link's queue stays empty and
  answers come in the round trip, at the cost of a quarter of the bulk's
  rate at 90 ms (measured). With 4 bulk connections the bulk gets 4/5 of
  the budget; with 19, 19/20 and full rate.

The proposal measured requests beside one bulk connection at 1 Gbit/s
(90 / 91 ms with a stream per connection and default windows, 102 / 111
with 16 MiB windows). The figures here have the same form: the request
waits only for the link's queue.

### 5.2 A slow or a stalled reader

One connection whose reader reads 8 Mbit/s (slow) or nothing until the end
(stalled), beside 3 or 19 bulk connections, 500 Mbit/s, 90 ms (table M3S):

| cell | others, MiB/s | sending node holds, MiB | timeouts of the bulk, chosen | bulk TCP round trip, stream, ms |
|---|---|---|---|---|
| slow, 3 others, own | 54.4 / 53.7 | 30 | 3 | 415 |
| slow, 3 others, shared | 53.4 / 53.3 | 7.5 | 0 | 106 |
| slow, 19 others, own | 54.4 / 53.7 | 150 | 19 | 2280 |
| slow, 19 others, shared | 54.5 / 53.7 | 7.5 | 0 | 132 |
| stalled, 3 others, own | 55.4 / 54.6 | 30 | 3 | 407 |
| stalled, 3 others, shared | 54.3 / 54.2 | 7.5 | 0 | 104 |
| stalled, 19 others, own | 55.4 / 54.7 | 150 | 19 | 2325 |
| stalled, 19 others, shared | 55.4 / 54.6 | 7.5 | 0 | 129 |

Measured:

* The other connections keep their rate in every arrangement.
* The slow reader received 0.95 MiB/s, its reading rate, in every second,
  in every arrangement. The stalled one received nothing until it read
  at the end.
* With own buffers the bulk senders hold their full buffers (N × P), and
  in datagrams every bulk connection times out once at the start, as in
  M1. With a shared budget the sending node holds the budget and nothing
  times out.
* The timeouts the tool counts on the slow or stalled connection itself
  (0 to 5 per run, in every arrangement) are its window probes while its
  receiver's window is closed; they are not losses.
* The receiving node held 7.3 to 7.5 MiB for the stalled reader in both
  arrangements. Under the shared budget the reader was offered the whole
  budget before the other connections counted as receiving, and a window
  once offered is not taken back (inferred from the rule in 2.3). Several
  readers that stall at once could each hold up to B; this was not
  measured.

### 5.3 Both directions at once

N connections each way, 500 Mbit/s, own buffers of P (table M3B):

| cell | total MiB/s | each way, MiB/s | fairness | timeouts, chosen | MiB resent, chosen | TCP round trip, median, ms |
|---|---|---|---|---|---|---|
| 36 ms, 1 each way | 106 / 105 (63.7–108) | 52.5 and 54.6 / 51.5 and 53.8 | 1.00 / 1.00 | 1 (0–5) | 12.4 | 82 / 79 |
| 4 | 107 / 105 | 53.2 and 54.6 / 50.8 and 54.4 | 1.00 / 1.00 | 8 | 42.1 | 321 / 85 |
| 10 | 106 / 107 | 51.3 and 54.6 / 52.7 and 54.3 | 1.00 / 1.00 | 20 | 50.4 | 830 / 82 |
| 90 ms, 1 each way | 105 / 101 | 50.6 and 54.7 / 47.5 and 52.3 | 1.00 / 1.00 | 1 | 26.7 | 148 / 140 |
| 4 | 106 / 105 | 54.7 and 51.2 / 52.4 and 54.4 | 1.00 / 1.00 | 8 | 62.4 | 559 / 134 |
| 10 | 105 / 103 | 54.7 and 50.8 / 54.3 and 48.6 | 1.00 / 1.00 | 20 | 73.8 | 1210 / 134 |

Measured: both directions together carry about twice the link, and the
connections of each direction share evenly. A direction carries 47.5 to
54.7 MiB/s, up to 13 % less than one way alone; data and the other
direction's ACKs share each link direction. As in M1, own buffers give
the datagram connections one timeout each at the start and the stream a
round trip that grows with N.

One run of three in the datagram cell with one connection each way at
36 ms was slow: about 9 s into the run both directions stalled; one
recovered after about 2 s, the other after about 7 s and three timeouts in
a row of 1, 2 and 4 s, with 24 MiB resent; its total was 63.7 MiB/s. Five
local runs of the cell did not repeat it (106 MiB/s, 0 or 1 timeout each).
The cell therefore ran ten more times per round trip on the runners
(section 8) and thirty more times at 36 ms on the local machine, with
nodes a and b as in 2.1 (the times are when delivery stopped before a
timeout):

| runs | total MiB/s | timeouts per run | when, which direction | MiB resent per run |
|---|---|---|---|---|
| runners, 36 ms, 10 | 106 (76.5–107) | none in 4 runs, one in 5, three in 1 | the single ones at 0.9 to 1.1 s, b to a, 1.0 s each | 8.3 (0–26.6) |
| runners, 90 ms, 10 | 102 (99.0–106) | one in every run | at 1.8 to 2.2 s, a to b in 9 runs, 1.1 s each | 23.8 (18.1–27.0) |
| local, 36 ms, 30 | 106 (102–107) | none in 15 runs, one in 15 | at 0.9 to 1.0 s, b to a in 14 runs, 1.0 s each | 11.1 (4.4–16.7) |

Measured: the slowdown repeated once on the runners (76.5 MiB/s) and not
in the 30 local runs. Over all runs at 36 ms, 2 of 13 on the runners had
it and none of 35 on the local machine; the others carried 101.9 to
107.8 MiB/s in total. At 90 ms a timeout at the start is the rule: every
one of the 13 runs lost one direction for 1.1 s from about 2 s, and
carried 99.0 to 106 MiB/s in total.

**What the slow runs have that the others do not.** Measured, from the
samples a second (2.4) of the 13 runs at 36 ms on the runners and of the
30 local runs:

* *A start without a loss.* Five of the 13 runs on the runners lost
  nothing in their first seconds: three lost nothing in 20 s, the two
  slow runs nothing until 8 and 10 s. The other eight, and all 35 local
  runs, lost data in their first two seconds.
* *Without a loss QUIC never limits.* Its congestion window grew the
  whole time, from 8 to 17 MiB after 2 s to 34 MiB after 10 s in the slow
  re-run, 52 MiB after 8 s in the first slow run and 19 to 49 MiB after
  20 s in the three runs without any loss, against a path of 4.25 MiB.
  After the first second QUIC's datagram buffer refused at most 137
  segments a second, the TCP senders had their whole buffer of 4.25 MiB
  in flight, and QUIC's round trip was 77 to 81 ms, the path's 36 ms plus
  both queues. The link's queues stood at 1.1 to 1.9 MiB of 2 MiB from a
  to b and at 0.7 to 1.5 MiB from b to a in every second, never empty.
* *With a loss at the start QUIC limits.* The loss cut QUIC's window in
  the first two seconds, and after 5 s it stayed at 2.8 to 4.1 MiB, below
  the path (5.0 to 7.2 MiB at 90 ms, where the path is 7.5 MiB), on the
  runners and locally alike. QUIC's datagram buffer then refused a median
  of 37 000 to 98 000 segments a second on at least one node, and at
  least one direction's queue emptied at times.
* *The stall.* In the second from 10 to 11 s (the re-run) and from 8 to
  9 s (the first slow run) both links began to drop, with queues and
  windows as in the seconds before. In the re-run 2 420 and 1 284
  datagrams were dropped in that second and 1 441 and 1 188 in the next;
  in the first slow run the drops went on for five seconds, 451 to 2 868
  a second in a direction. QUIC counted up to 262 congestion events a
  second on a node, and its window fell from 26 to 54 MiB to 3 to 5 MiB
  within two to five seconds. TCP's senders missed their fast
  retransmits, as in every run, and timed out; the links went on dropping
  after the first timeouts (until 12 s in the re-run, 13 s in the first
  slow run), and the next timeouts waited twice and four times as long.
* *Where the segments were lost.* Only at the link: QUIC's lost packets
  equal the link's drops, the carrier and QUIC discarded nothing and had
  nothing too large or left unsent, and in the whole run no datagram
  waited longer than 227 ms in QUIC's send buffer or 108 ms in the
  carrier's queue, against timeouts of 1 s and more. So the timeouts
  fired for segments the link dropped, not for segments waiting behind
  QUIC's smaller window (inferred from these counters, which are kept
  for the whole run, not per second).
* *After the stall* QUIC's window stayed near 3 MiB and grew slowly, as
  in the runs that lost data at the start. In the re-run QUIC then
  limited the direction from a to b (50 000 to 62 000 refusals a second)
  to 42.8 to 47.7 MiB/s until the end, against 52.8 before; directions
  that QUIC limits in other runs carry as little (42.8 to 45.9 MiB/s in
  the last seconds of a run at 90 ms). In the first slow run that
  direction was back at 50 to 52 MiB/s after its last timeout.
* *The path MTU.* On node a QUIC's black-hole detection lowered the path
  MTU from 1452 to 1200 during the stall in both slow runs, and it stayed
  there. The same happened in the starting losses of 8 of the other 24
  runs on the runners and of 9 of the 30 local runs. Directions whose
  sending node's MTU fell carried 47.4 to 53.9 MiB/s in those runs, the
  others 45.8 to 54.3: the carrier's datagrams of 1161 bytes fit the
  lower MTU (`datagram-carrier.md`, section 6), and the lower MTU does
  not by itself slow a direction.

Inferred: a loss early in the run is what holds QUIC's window near the
path; without one nothing does, and TCP's buffer of exactly one path each
way, with the other direction's ACKs on the same links, keeps the queues
within 0.1 to 1.3 MiB of overflowing for the whole run. With a window of
eight to twelve paths QUIC no longer paces either: its pacer releases
1.25 windows per round trip (read from source). A burst then overflows a
queue, and as neither TCP (without congestion control) nor QUIC (its
window still far above the path) slows down, the links keep dropping
until QUIC's window has come down, for two to five seconds; TCP misses
its fast retransmits in this and times out. What set off the first drops
is not in the samples, which are a second apart: with the queue that
full, a pause of a few milliseconds and the burst after it are enough
(0.1 MiB is 1.7 ms of the link). The runners' timing is coarser than the
local machine's (the release error at the 99.9th percentile 83 to 196 µs
against 5 to 8 µs, the two slow runs the highest of their matrices at 196
and 157 µs; the largest single delays, 0.9 to 3.0 ms on the runners and
0.3 to 3.4 ms locally, are alike), and no local run started without a
loss (0 of 35, against 5 of 13 on the runners); why the start differs is
not in the records. At the runners' rate of 2 in 13, 30 local runs
without a slowdown would have a chance of 0.7 %, but as no local run met
the condition, they say nothing about the software either way.

Read from source (the QUIC library, noq-proto 1.6.0, and its connection
driver, noq 1.6.0): Cubic does not grow the window while the path is
marked as limited by the application, and a path is marked so only when
a call to build packets built none without being held back by the window
or the pacer; the mark is that of the last call. The driver stops after
20 datagrams without making such a call, and its own comment notes that
the window then keeps growing. A signal that the window itself was full
exists, but only the library's BBR uses it. Inferred: with TCP handing
QUIC a steady stream well below its window, most calls build a packet,
the path is rarely marked, and the window grows with almost every
acknowledgement, which RFC 9002 (section 7.8) advises against when the
window is not fully used. Of the 86 datagram cells of the main tables at
500 Mbit/s, only this one had QUIC's window above 3.2 paths in a run (up
to 13 paths); elsewhere the losses of the starting burst keep it down.

Both directions were measured with own buffers only. With one connection
each way a budget per pair of one path gives each connection the same
buffer (2.3), so the same would hold there (inferred, not measured).

### 5.4 Egress order and the starting burst with 20 connections

The starting burst is in 3.1 and 4.1, the order of sending in 3.3. Total
rate in the first seconds at 90 ms, MiB/s per second:

| cell | second 1 | 2 | 3 | 4 | 5 |
|---|---|---|---|---|---|
| chosen, 1 connection, own P | 5 | 36 | 55 | 55 | 49 |
| chosen, 20, own P each | 5 | 13 | 13 | 115 | 55 |
| chosen, 20, shared budget P | 6 | 49 | 55 | 53 | 53 |
| stream, 20, own P each | 6 | 54 | 55 | 55 | 55 |

With own buffers the 20 datagram connections carry 13 MiB/s for two
seconds while their burst is lost and resent, then deliver the repaired
data at once: 115 MiB/s, more than the link, which can only come from the
receivers' buffers once their holes are filled (inferred). With a
shared budget the start looks like one connection's.

## 6. The Linux kernel at one end

Node b is the Linux kernel in a network namespace, set up like the
provider's VM (`kernel-tcp-over-quic.md`): Cubic, pfifo_fast, the kernel's
buffer maxima of 4 MiB for sending and 32 MiB for receiving, a TUN
device with a queue of 10 000 packets. Node a is smoltcp with own buffers
of P per connection. 500 Mbit/s, 30 s (table M4K).

### 6.1 The kernel receiving (upload from smoltcp)

| cell | MiB/s | fairness | timeouts, chosen | TCP round trip, median, ms |
|---|---|---|---|---|
| 36 ms, 1 | 55.2 / 54.4 | | 0 | 77 / 70 |
| 4 | 55.4 / 54.6 | 1.00 / 1.00 | 4 | 309 / 70 |
| 20 | 55.4 / 54.6 | 1.00 / 0.99 | 18 (17–18) | 954 / 74 |
| 90 ms, 1 | 55.3 / 54.6 | | 0 | 137 / 117 |
| 4 | 55.3 / 54.5 | 1.00 / 1.00 | 4 | 548 / 119 |
| 20 | 55.3 / 54.6 | 1.00 / 0.99 | 19 (15–20) | 1210 / 117 |

Measured: as between two smoltcp nodes. The smoltcp sender with own
buffers sets the burst and the delay; the kernel receives at the link's
rate.

### 6.2 The kernel sending (download to smoltcp)

The runners limited 16 of the 18 stream runs (section 8); the stream
figures are therefore from the local runs (two per cell, ranges in
brackets), which the runners' limited runs agree with. The datagram
figures are from the runners, with the local runs for 20 connections
where they add to them:

| cell | MiB/s | fairness | kernel retransmissions | TUN drops | TCP round trip, median, ms |
|---|---|---|---|---|---|
| 36 ms, 1 | 55.0 / 54.2 | | 0 / 46 | 0 / 0 | 60 / 57 |
| 4 | 55.4 / 54.6 | 1.00 / 0.99 (0.96–1.00) | 0 / 6 741 (221–6 840) | 0 / 0 | 238 / 70 |
| 20 | 55.1 / 54.6 | 1.00 / 0.74 (0.69–0.99); local 0.99 | 0 / 2 323; local 2 715 | 0 / 1 221; local 1 238 | 806 / 71 |
| 90 ms, 1 | 32.1 (29.7–34.5) / 32.4 (29.9–35.0) | | 0 / 642 to 4 770 | 0 / 0 | 110 / 104 |
| 4 | 55.3 / 54.4 | 1.00 / 0.98 | 0 / 13 051 | 0 / 0 | 306 / 127 |
| 20 | 55.0 / 54.6 | 1.00 / 0.84 (0.82–0.86); local 0.89 (0.85–0.93) | 25 309 (23 708–26 910) / 9 568; local 10 452 | 23 904 (21 077–26 730) / 780; local 663 | 839 / 117 |

What it says:

* **One kernel sender at 90 ms is held by its send buffer** (measured):
  30 to 35 MiB/s on either carrier, the limit of a send buffer of at most
  4 MiB; the proposal (section 3.5) found the same limit at 1 Gbit/s.
  With 4 or 20 connections each has its own send buffer, and together
  they reach the link.
* **Twenty kernel senders overflow the TUN device's queue of 10 000
  packets** (measured). On the stream at 90 ms: 21 077 to 26 730 drops per
  run locally, 14 227 to 29 159 in the runners' limited runs; the kernel
  resends what was dropped, the steady rate stays at the link, but the
  rate from the start fell to 46 to 53 MiB/s locally. In datagrams fewer:
  646 to 1 631 drops per run at 36 and 90 ms, on the runners and locally
  alike. With 1 or 4 connections, and on the stream at 36 ms, nothing was
  dropped. The stream carrier waits for QUIC (read from source), so the
  agent stops taking packets from the device while QUIC's buffers are
  full; the receivers' windows (20 × P = 150 MiB) let the kernel have far
  more in flight than the path holds (inferred). This contradicts, for 20
  connections, the proposal's "Nothing was dropped at the kernel's device
  (with a queue of 10 000 packets)" and "With 10 000 packets no device
  dropped anything in datagrams up to 150 ms" (section 3.5), which were
  measured with one connection.
* **In datagrams the kernel resends much more than the path drops**
  (measured): with 4 connections at 90 ms, 13 051 retransmissions against
  2 888 datagrams lost at the link; while all 32 out-of-order ranges of
  the smoltcp receiver were in use it left 10 634 segments unanswered, so
  the kernel learned of the losses late (inferred). The rate stays at the
  link.
* **Twenty kernel senders in datagrams share unevenly at 90 ms**: Jain's
  index 0.82 to 0.86 on the runners and 0.85 to 0.93 locally (measured).
  At 36 ms the runners gave 0.69 to 0.99 and the local runs 0.98 to 0.99;
  the runners' timing error was raised in these cells (median 649 µs
  against 84 to 144 elsewhere), so no conclusion is drawn for 36 ms.

### 6.3 A shared budget against the kernel

Table M4KS repeats the cells of M4K with 4 and 20 connections, with the
smoltcp node on a shared budget of P instead of own buffers; the kernel
end is unchanged. Three runs per cell on the runners (section 2.5). The
kernel sending (download to smoltcp), the rows "own" from 6.2 (the
stream's from the local runs):

| cell | MiB/s | fairness | kernel retransmissions | TUN drops | TCP round trip, median, ms |
|---|---|---|---|---|---|
| 36 ms, 4, own | 55.4 / 54.6 | 1.00 / 0.99 | 0 / 6 741 | 0 / 0 | 238 / 70 |
| 4, shared | 55.4 / 54.5 | 1.00 / 0.97 (0.96–1.00) | 0 / 97 (32–926) | 0 / 0 | 77 / 70 |
| 20, own | 55.1 / 54.6 | 1.00 / 0.74; local 0.99 | 0 / 2 323 | 0 / 1 221 | 806 / 71 |
| 20, shared | 55.4 / 54.6 | 1.00 / 1.00 | 0 / 1 146 (1 013–1 618) | 0 / 0 | 77 / 71 |
| 90 ms, 4, own | 55.3 / 54.4 | 1.00 / 0.98 | 0 / 13 051 | 0 / 0 | 306 / 127 |
| 4, shared | 55.4 / 54.0 | 1.00 / 0.97 (0.96–0.97) | 0 / 182 (151–658) | 0 / 0 | 137 / 117 |
| 20, own | 55.0 / 54.6 | 1.00 / 0.84; local 0.89 | 25 309 / 9 568 | 23 904 / 780 | 839 / 117 |
| 20, shared | 55.3 / 54.6 | 1.00 / 0.99 (0.99–1.00) | 0 / 9 778 (9 142–9 888) | 0 / 0 | 137 / 115 |

What it says:

* **No TUN drops** (measured): none in any of the 48 runs, against about
  24 000 per run on the stream and 646 to 1 568 in datagrams with 20
  connections and own buffers. The receive limit held the kernel senders
  back on every connection: they were limited by the offered window for
  56 to 115 s in total with 4 connections and 384 to 587 s with 20, in
  runs of 30 s (with own buffers 0 to 5 s). From the fifth second on, the
  kernel senders together never had more than one path unacknowledged
  (at most 1.00 P in any sample; in datagrams with own buffers up to 1.7
  to 5.7 P), and no connection much more than its share (from the
  kernel's own counts of unacknowledged segments, sampled every 100 ms).
* **On the stream the kernel resent nothing, and TCP's round trip is that
  of one connection** (measured): 77 and 137 ms against 238 to 839 ms
  with own buffers. These cells also stayed within the runners' limits,
  11 of 12 runs (timing error 269 to 981 µs at the 99.9th percentile,
  against 1.2 to 2.1 ms with own buffers), so they are the runners'
  figures; they agree with the local check of 2.6.
* **The datagram connections share evenly with 20** (measured): 0.99 to
  1.00 against 0.82 to 0.86 (locally 0.85 to 0.93) at 90 ms with own
  buffers. With 4 the index is 0.97, the slowest connection at 9.4 and
  10.9 MiB/s of an even 13.5 to 13.6, slightly below own buffers (0.98
  to 0.99).
* **With 4 kernel senders the budget also holds the start** (measured):
  in datagrams 97 and 182 retransmissions per run at the median, against
  6 741 and 13 051 with own buffers. In the first five seconds the kernel
  senders together had at most 0.74 to 1.00 P unacknowledged (own buffers
  1.16 to 1.38 P).
* **With 20 kernel senders in datagrams it does not hold the start**
  (measured). At 90 ms the kernel still resends 9 142 to 9 888 segments
  per run (10.5 MiB), about as many as with own buffers (8 405 to 9 775).
  They are lost in two places: 5 683 to 5 929 datagrams at the link's
  queue in the direction of the data, and 3 315 to 4 096 segments that
  the smoltcp receiver left unanswered while all its 32 out-of-order
  ranges were in use; the two add up to the kernel's count within two
  segments in every run, and nothing is lost at the TUN device. 98.7 to
  99.8 % of the retransmissions fall in the first three seconds, 10 to 29
  per run later: it is the starting burst, not a continuous loss. With
  own buffers at 90 ms 90 to 93 % fell in the first three seconds; the
  rest, about as many as the TUN drops, is what the budget removed. At
  36 ms the same holds with fewer losses (1 013 to 1 618 per run, about
  99 % at the start). In the first five seconds the kernel senders
  together had up to 1.44 to 1.67 P unacknowledged, as with own buffers
  (1.29 to 1.65 P), and in the first three 15 to 18 of the 20 connections
  had more than their share, up to three times as much. The local run of
  2.6, on a machine with a timing error of tens of µs, gave the same
  (11 038 retransmissions).

Read from source (the tool's share rule, 2.3): a connection counts as
receiving only once it has unread data or has read within 500 ms; until
then it gets the share it would have as one more, which is the whole
budget while none counts, and the receive-limit patch never takes back a
window it has advertised. Inferred: when 20 connections start together,
the windows advertised before all of them count add up to more than the
budget, and the kernel's slow start fills them, as the sending side did
before the fix in 2.7. Counting a receiving connection from its
handshake, as a sender counts from its SYN, would hold that burst too
(not measured). On the stream the first burst (up to 1.8 P
unacknowledged) cost the kernel no retransmission (measured); QUIC's
buffers held it (inferred).

The kernel receiving (upload from smoltcp; compare 6.1), measured: the
link's rate on both carriers, fairness 0.99 to 1.00, no timeouts (with
own buffers 4 and 15 to 20 per run in datagrams), 0.48 to 1.50 MiB resent
per run in datagrams at the median (own buffers 9.4 to 28 MiB), and TCP's
round trip of one connection, 70 to 77 ms at 36 ms and 117 to 137 ms at
90 ms (own buffers on the stream 309 to 1 210 ms). The smoltcp node
received no data there, so this is the send-side share alone, which
unmodified smoltcp can do (shared-send, 4.4).

Resident socket buffers stay N × P with the budget (85 and 150 MiB for 20
connections at 36 and 90 ms), as with own buffers (4.3). Unmodified
smoltcp (shared-send) would behave like own buffers when the kernel
sends, since it cannot limit what the kernel sends (inferred, 4.4).

## 7. What follows for the proposal

### 7.1 Arrangement and size by role

**The requestor** runs smoltcp and holds many connections, several to the
same provider among them; memory matters.

* A budget per pair of one path (the link's rate times the round trip,
  plus the link's queue), shared among the pair's connections. It gives
  the link's rate for 1 to 20 connections, no starting burst in
  datagrams, the round trip of one connection on the stream, and a lone
  busy connection the whole link. More does not help; half costs a
  quarter of the rate at 90 ms.
* The receive limit (the smoltcp patch, arrangement shared) where
  downloads come from a kernel, which is every requestor-to-VM connection:
  without it nothing on the requestor limits what 20 kernel senders put
  in flight (6.2); with it no device dropped anything and the kernel
  senders kept to one path after the start (6.3). Its share has to count
  a receiving connection from the handshake, as the send side counts a
  sender from its SYN (2.7): counted only once data has arrived, 20 kernel
  senders that start together still overrun the path in datagrams
  (measured, 6.3; the cause inferred). Send-side sharing alone
  (shared-send) needs no change to smoltcp and is enough for uploads,
  where the requestor sends: against a kernel receiver it gave no
  timeouts and the round trip of one connection (6.3).
* Memory is set by the ring per connection, not by the budget: one ring
  per direction in which a connection has carried more than a ring's
  worth, resident from then until the socket closes (the send ring of the
  sending node, the receive ring of the receiving one). A preset has to
  state it per connection, as item 2 of the proposal says. With rings of P
  that is 7.5 MiB per busy connection and direction at 500 Mbit/s and
  90 ms.
* The share rule needs refining before production: a connection with a
  little data in flight (requests, control traffic) counts as a full share
  and halves a lone bulk connection's rate (5.1). Counting connections by
  their demand rather than by having any data in flight would avoid it
  (not measured).

**The provider (exe unit)** has one or a few connections, and its TCP is
the VM's kernel; memory matters little.

* The kernel's send buffer limits one download at 90 ms to 30 to 35 MiB/s
  at 500 Mbit/s (item 3 of the proposal); several connections are not
  limited by it.
* The TUN device's queue of 10 000 packets is not enough for 20 kernel
  senders: on the stream at 90 ms they overflowed it by about 24 000
  packets per run, in datagrams by 650 to 1 600. A receive budget on the
  requestor's end removed the drops in every run of table M4KS (6.3); a
  larger queue was not measured.
* Where a node runs smoltcp with one or a few connections, own buffers of
  one path each are right for one connection. For two to four, a shared
  budget of one path avoids one timeout per connection at the start in
  datagrams and the doubled to quadrupled round trip on the stream, at
  no cost in rate; the memory of rings of P each (7.5 MiB per busy
  connection and direction at 500 Mbit/s and 90 ms) is small there.

### 7.2 The direction "one buffer shared across multiple connections"

What a shared budget does, measured: it controls the bytes in flight per
pair, the starting burst, TCP's delay on the stream, what a node holds
for slow and stalled readers, and what kernel senders may send once their
connections count (not, with the tool's share rule, the first burst of 20
kernel senders in datagrams, 6.3); and it lets one busy connection use
the whole budget. What it does not do: save
memory. smoltcp gives every socket its own ring, and a ring that has
carried more than its size is resident in full; under a budget of P, 20
busy connections keep 300 MiB resident at 500 Mbit/s and 90 ms, as own
buffers of P do (4.3).

If memory shall follow the budget as well, these are the options, none
of them measured:

* **Smaller rings under the budget.** Rings of R < P per connection, the
  budget on top. Memory is at most R per busy connection and direction;
  a lone connection is limited to R per round trip (split is the case
  R = B / N, 4.2). Needs no change to smoltcp; R is a preset.
* **Rings that grow on demand.** A connection starts with a small ring and
  gets a larger one when its share and its traffic call for it, and a
  smaller one when it goes idle. smoltcp 0.14 cannot replace the buffers
  of a live socket, so this needs a change to smoltcp: replace the ring
  while keeping the data and the window already advertised. The window
  scale is fixed at the SYN from the receive ring's size (read from
  source), so the scale has to be chosen for the largest ring from the
  start. A variant keeps one large allocation per socket and changes only
  the length at which the ring wraps, so that pages beyond it are never
  touched and can be returned to the system when the length shrinks; it
  needs the same kind of change in smoltcp's ring.
* **A pool.** All connections of a node store their data in blocks taken
  from one pool of the budget's size, as the kernel accounts socket memory
  per system. smoltcp's TCP socket addresses its send data and its
  out-of-order receive data by offset in one contiguous ring, so a pool
  means a different buffer type inside the TCP socket: the largest change.
* **Returning idle rings.** The pages of a ring whose connection has gone
  idle with nothing queued could be returned to the system, so that a
  connection that once carried a bulk transfer no longer keeps its rings.
  smoltcp does not expose its buffers, so this needs either a change that
  does or buffers that the application owns and lends to smoltcp. It does
  nothing for busy connections.

### 7.3 The condition "several TCP connections on one pair are measured"

Met, in the simulator, for 1 to 20 connections on one pair, at 500 and
100 Mbit/s, 36 and 90 ms, both carriers, smoltcp on both ends and the
kernel on one. The proposal's table in section 6, item 4, row "Several TCP
connections, several nodes", can read for datagrams: measured on one pair,
the link's rate for 1 to 20 connections; fairness 0.99 to 1.00 at
500 Mbit/s and 0.89 to 0.96 with 16 to 20 connections at 100 Mbit/s.

Caveats:

* In datagrams, own buffers of a path per connection cost every connection
  one timeout at the start once there are two or more. The datagram
  carrier as proposed needs the budget per pair (7.1), and the proposal's
  remedy for the starting burst, a buffer of the path's size, holds per
  pair, not per connection. With the budget, data sent twice at the start
  fell from 24 MiB to 0.76 MiB for 20 connections at 90 ms.
* The datagram carrier's order of sending favours the first connections
  of a pair (3.3). A fair order needs either a change to smoltcp (start
  each pass at a different socket) or a lane per connection with a fair
  scheduler in the carrier.
* Kernel senders: with own buffers 20 of them overflow the TUN device's
  queue, heavily on the stream at 90 ms and slightly in datagrams; in
  datagrams they also resend much and share unevenly (6.2). A shared
  budget on the smoltcp end removed the drops, the stream's delay and the
  uneven sharing in every run of table M4KS. In datagrams 20 kernel
  senders that start together still lose about 9 800 segments per run at
  90 ms in their first three seconds; the share rule has to count
  receiving connections from the handshake (6.3, inferred).
* Three runs per cell of 20 to 40 s. With one datagram connection each
  way, 2 of 13 runs at 36 ms stalled for a few seconds in the middle of
  the run, after a start without a loss had let QUIC's window grow far
  beyond the path, and at 90 ms every run lost one direction for 1.1 s
  at the start (5.3).
* Not measured: several pairs with several connections each, rates above
  500 Mbit/s, longer paths, random loss, a real network (section 10).

## 8. Runs excluded, local checks and re-runs

Cells that lost runs to the limited flag (section 2.5):

| cell | runs left | what was done |
|---|---|---|
| M4K, stream, kernel sending, 1 connection, 36 ms | 2 of 3 | local runs agree (55.0 against 55.1 MiB/s) |
| the same, 4 and 20 connections at 36 ms, 1, 4 and 20 at 90 ms | 0 of 3 | figures from two local runs each, not limited; the runners' limited runs agree with them (for example 55.41 MiB/s with 4 at 36 ms, 29.6 to 29.7 with 1 at 90 ms) |
| M4K, chosen, kernel sending, 1 connection, 90 ms | 2 of 3 | the two runs differ (29.9 and 35.0 MiB/s), as do the stream's local ones; both lie at the kernel's send-buffer limit |
| M2I, split, both carriers | 2 of 3 | the runs left agree to 0.01 MiB/s |
| M4KS, stream, shared, kernel sending, 20 connections, 36 ms | 2 of 3 | the limited run (timing error 1 159 µs) agrees with the two left: 55.4 MiB/s, no drops, no retransmissions |

One cell kept its runs but is not used for a conclusion: the kernel
sending in datagrams with 20 connections at 36 ms, whose fairness was 0.69
to 0.99 on the runners (timing error raised, median 649 µs) and 0.98 to
0.99 in two local runs.

No conclusion rests on a cell with fewer than two unlimited runs. The
kernel-sending stream cells with own buffers are limited on the runners by
the simulator's timing (1.1 to 2.1 ms at the 99.9th percentile) in every
round, so a re-run there would likely be limited again; the local runs
answer the question, and no re-run of them is proposed. With a shared
budget the same cells kept within the limits (table M4KS, 11 of 12 runs).

Runs after the tables (section 2.5):

* **Table M4KS** (workflow run 49550450833): the cells of M4K with 4 and
  20 connections and the smoltcp node on a shared budget of P; 16 cells,
  48 runs in six shards, all with a result, one limited (the row above).
  Started with:

      gh workflow run measure.yml -f tables=M4KS -f shards=6 -f max_parallel=6 \
          -f threads=4

* **M3B, datagrams with one connection each way** (workflow run
  49550501209), ten runs per round trip, to tell how rare the outlier of
  5.3 is; 20 runs in four shards, all with a result, none limited. The
  slowdown repeated in 1 of the 10 runs at 36 ms (76.5 MiB/s); 5.3 has
  the figures. Started with:

      gh workflow run measure.yml -f tables=M3B -f filter='^M3B-chosen-n1x2-' \
          -f runs=10 -f shards=4 -f max_parallel=4 -f threads=4

## 9. Limits

* The simulator runs both nodes and the links in one process on one
  machine (`simulated-network.md`): no network interface, no random loss,
  no reordering, a drop-tail queue per link direction.
* The rates are 500 and 100 Mbit/s and the round trips 36 and 90 ms.
  Sizes scale with the rate, so the comparisons carry over to other rates
  where the machine keeps up; the absolute figures do not.
* Three runs per cell, 20 to 40 s each; thirteen for the datagram cell
  with one connection each way, where 2 of 13 runs at 36 ms were slow
  (5.3), so rarer events in other cells may have been missed. The
  starting burst weighs more in the rate from the start than it would in
  longer transfers.
* How a run starts can depend on the machine: in that cell 5 of 13 runs
  on the runners started without a loss and none of 35 on the local
  machine, whose timing is finer (5.3). The slowdown needs such a start,
  so the local machine could not show whether it comes from the runners
  or from the software.
* Residency was read with the system allocator, which maps large zeroed
  buffers fresh. Another allocator could touch or keep pages differently.
  Peak memory is that of the whole process: both nodes, the simulator and
  QUIC's buffers.
* The share rule is the tool's (`max(floor, B / n)`, receiving activity
  over 500 ms). Other rules were not measured.
* The kernel end is a network namespace on the same machine, not a VM;
  its settings are those of `kernel-tcp-over-quic.md`.
* On the runners the kernel-sending stream cells with own buffers
  strained the simulator's timing (section 8); their figures come from
  the local machine. With a shared budget they did not (6.3).

## 10. Not measured

* Several pairs (a requestor with several providers) with several
  connections each, and a budget per node across pairs.
* Rates above 500 Mbit/s, round trips above 90 ms, random loss,
  reordering, a real network.
* More than 20 connections per pair, connections that open and close all
  the time, and connections that are idle for long and then busy.
* The kernel at both ends with several connections.
* Several slow or stalled readers at once under a shared budget.
* Both directions at once under a budget per pair (M3B ran with own
  buffers), and what sets off the first drops of the stall of 5.3: the
  records keep the links and QUIC once a second (2.4), and the first
  drops fall between two samples.
* A QUIC window that grows only while it is full (5.3); and a run that
  starts without a loss on the local machine, to tell whether the stall
  needs the runners' timing.
* Rings that grow, pools, returning idle rings, a fair order of sending in
  datagrams, a share rule by demand (section 7), and a receive share that
  counts a connection from its handshake (6.3).
