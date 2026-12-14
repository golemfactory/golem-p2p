# golem-p2p on a simulated network

golem-p2p endpoints can run on a simulated network instead of the real
one: many nodes in one process, on hosts connected by links with the delay,
rate, queue and loss of your choice. Tests then check behaviour on a slow,
long or lossy path in seconds and repeatably, and measurements show what
limits a configuration before anyone buys a machine on another continent.

The network is [global-net-simulator](https://github.com/scx1332/global-net-simulator)
(`gns`), which runs in real time on its own worker threads. Two pieces
connect golem-p2p to it:

* **The `custom-transport` feature of `golem-p2p`** (off by default).
  `Builder::custom_transport(provider)` makes an endpoint carry all its
  packets over an iroh custom transport (iroh's `unstable-custom-transports`
  API) instead of UDP sockets and relays.
* **`crates/golem-p2p-sim`** (not published): the custom transport over the
  simulator's UDP sockets, a small API to start a network and bind endpoints
  on its hosts, the workload and statistics of the measurements, the tests,
  and the measurement tool `golem-p2p-sim`.

## 1. The custom transport

`CustomTransportProvider` has two methods: `transport(endpoint_id)` gives
the iroh custom transport of an endpoint (iroh binds it once, in
`Builder::bind`), and `addr(endpoint_id)` gives the address at which an
endpoint can be reached over it. With a provider set, `Builder::bind`

* binds only the custom transport: no UDP socket, no relay connection, no
  port mapping; `transport_mode`, `bind_addr`, `relay` and `relay_config`
  have no effect, and bind does not wait for addresses;
* publishes a record without relays and direct addresses. Peers find the
  record by node ID through discovery as usual and dial
  `provider.addr(record.endpoint_id())`.

Consequences, also in the documentation of `Builder::custom_transport`:

* Both ends need the same transport; a record without addresses is useless
  to anyone else.
* Neighbour queries (`Discovery::neighbours`, the directory) leave records
  without addresses out, as they do with the record of a node that shut
  down. Tests of neighbour discovery need UDP.
* The record `Endpoint::close` publishes (no addresses) looks the same as a
  live one, so dialing a node that has closed fails after the connect
  timeout rather than at once.
* Relays are not used at all; `Connection::path()` reports a path over the
  custom transport as `Direct`.
* iroh still runs its hole-punching timers on each connection (no packets).

Without a provider nothing changes, with or without the feature
(`Connection::path()` recognises custom paths in both builds; it never sees
one without the feature).

## 2. The simulator adapter

`golem-p2p-sim` binds one simulated UDP socket per endpoint, on the
endpoint's host at a fixed port (4433 unless chosen; endpoints sharing a
host need different ports). A registry shared by all endpoints of a
`SimNet` maps endpoint IDs to socket addresses; the provider consults it
only to dial. The custom address of an endpoint is its simulated socket
address (transport ID `0x474e53`, 6 bytes for IPv4), so sending and
receiving need no lookup. Discovery is one `MemoryDiscovery` shared by all
endpoints: no directory, relay or registry is involved.

* **Sending.** iroh hands over a transmit of up to 10 datagrams of one
  size (segmentation offload); the adapter reports 64 segments as its limit
  and passes the transmit to the simulator in one call, which copies it
  once and splits it into datagrams without copying again. Sends never wait:
  the simulator accepts every datagram or drops and counts it, as a kernel
  socket does.
* **Receiving.** Up to 32 datagrams per poll, copied once from the
  simulator's socket queue into iroh's receive buffers. The waker is
  registered under the queue's lock, so no wake-up is lost. The socket's
  receive buffer is 4 MiB of payload by default (`NodeBuilder::recv_buffer`);
  datagrams beyond it are dropped and counted (`rx_buffer_full`).
* **ECN.** iroh does not show a custom transport the ECN codepoint of a
  transmit, so all packets are sent Not-ECT.
* **Statistics.** `SimNet::snapshot` gives the simulator's counters: per
  link direction offered, delivered and dropped packets (by reason: queue
  full, loss, MTU, ...), the queue's high-water mark, and how precisely the
  simulator released packets (release error: real release time minus the
  modelled arrival time). `stats::SimSummary` condenses them.
  `stats::QuicStats` gives QUIC's view of a connection (RTT, congestion
  window, lost packets, MTU); `stats::CpuMeter` and `stats::Memory` the CPU
  and resident memory of the process.
* **Threads.** The simulator runs on its own workers (`RtConfig::workers`,
  2 by default; links are spread over them). Endpoints run on the tokio
  runtime they are bound in: one shared runtime by default, or one per
  endpoint (`NodeBuilder::runtime`).

A run is valid only if the simulator kept up: `overload` drops (a worker's
inbox overflowed) mean the network was not modelled faithfully.
`SimSummary::is_valid` and the measurement tool check this.

## 3. Writing a test

[`crates/golem-p2p-sim/examples/two_nodes.rs`](../crates/golem-p2p-sim/examples/two_nodes.rs)
is a complete program (built by `cargo test`; run it with
`cargo run -p golem-p2p-sim --example two_nodes`). The core of it:

```rust
use std::time::Duration;

use golem_p2p_sim::{
    SimNet,
    gns::{self, core::{LinkOverrides, QueueLimit, Rate}},
    topology,
};

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    // Hosts a and b, 18 ms each way, 1 Gbit/s, a 4 MiB queue.
    let link = LinkOverrides::default()
        .delay(Duration::from_millis(18))
        .rate(Rate::gbit(1))
        .queue(QueueLimit::Bytes(4 << 20));
    let topo = topology::two_hosts(link)?;
    let sim = SimNet::start(topo, gns::RtConfig::default())?;
    let a = sim.node("a").bind().await?;
    let b = sim.node("b").bind().await?;
    // ... b.endpoint().accept(), a.endpoint().request(b.node_id(), ...) ...
    a.endpoint().close().await;
    b.endpoint().close().await;
    let counters = sim.shutdown(Duration::from_secs(1));
    assert_eq!(gns::overload_drops(&counters), 0);
    Ok(())
}
```

* Topologies: `topology::two_hosts`, `star` (N hosts on one router),
  `dumbbell` (clients and servers on both sides of one bottleneck), or any
  simulator TOML file (`topology::load`, see the simulator's `examples/`).
  Link parameters are the simulator's `LinkOverrides`: delay, jitter,
  rate, queue (packets, bytes or time), loss (Bernoulli or Gilbert-Elliott),
  MTU, duplication, reordering.
* `sim.node(host)` builds an endpoint: `.port(..)`, `.tuning(..)` (QUIC
  windows, section 5), `.recv_buffer(..)`, `.runtime(..)`, and
  `.configure(|builder| ..)` for any other golem-p2p setting.
* Use a multi-threaded tokio runtime: the simulator runs in real time, and
  a current-thread runtime blocked in a test body stalls the endpoints.
* The simulator is real time: a test with 18 ms delay takes real
  milliseconds. Keep transfers short; check rates and times with margins.
* `crates/golem-p2p-sim/tests/sim.rs` has more: eight endpoints in a full
  mesh, round-trip time against the configured delay, a transfer through
  3 % loss, a stalled reader, and a check that every packet went through
  the simulated links (iroh counted no UDP or relay traffic, and the
  simulator's socket and link counters match).

## 4. The measurement tool

`golem-p2p-sim` (the crate's binary) binds fresh endpoints on a fresh
network for every run, connects each flow's client to its server by node
ID, measures the round trip with five small requests, and then transfers
on all flows at once for `--secs`. It prints one JSON line per run on
stdout and one line for people on stderr, and after `--repeat` runs a
summary line of the cell (median and range of the valid runs).

```
cargo build --release -p golem-p2p-sim
target/release/golem-p2p-sim --delay-ms 18 --streams 8 --rate 1gbit --queue 4MiB --secs 9 --repeat 3
```

* Path: `--delay-ms` (one way), `--rate` (`unlimited`, `1gbit`, ...; the
  simulator counts IP and UDP headers), `--queue` (`1000p`, `4MiB`),
  `--loss-pct` (both directions).
* Workload: `--scenario pair` (hosts a and b) or `parallel`, `fan-out`,
  `fan-in` with `--flows N` across a shared bottleneck; `--streams` per
  flow; `--direction upload|download`; `--heap-writes` (every write a new
  allocation, so that unacknowledged data costs memory as in an
  application); `--stall-at S --stall-secs D` (receivers stop reading).
* Settings: `--stream-window`, `--conn-window`, `--send-window` (all
  endpoints), `--client-windows` / `--server-windows` (all three windows of
  one side), `--cc cubic|new-reno|bbr`, `--initial-window`.
* Requests during the transfer: `--control-ms 200` times a small request
  every 200 ms, on the flow's connection or (`--control-conn separate`) on
  a second pair of endpoints on the same hosts; `--control-priority`.
* `--scenario idle --flows N`: one server and N clients, connected and
  idle; memory per endpoint and per connection.
* `--transport udp`: the same over loopback UDP sockets of the operating
  system, for comparison.
* Threads: `--threads` tokio workers (default 4; shared runtime, or per
  endpoint with `--runtime per-node`), `--sim-workers` (default 2),
  `--sim-spin-us` (the simulator's spin budget, default 50 µs).

Throughput counts application bytes received. *Average* is over the whole
transfer, *steady* from half of it to the end (`--steady-from`), *ramp-up*
the time until the rate over 0.5 s first reached 90 % of steady. MiB/s are
2^20 bytes per second, Gbit/s 10^9 bits per second, both of application
data.

## 5. QUIC windows

`Builder::transport_tuning(TransportTuning)` sets the flow-control windows
and the congestion control of all connections of an endpoint, dialed and
accepted. It needs no feature. Without it nothing changes.

| setting | direction | default | what it does |
|---|---|---|---|
| `stream_receive_window` | receiving | 1 250 000 | bytes the peer may send on one stream beyond what this application has read; one stream carries at most this per round trip |
| `receive_window` | receiving | no limit | the same for all streams of the connection together |
| `send_window` | sending | 10 000 000 | bytes written by this application and not yet acknowledged by the peer, all streams together; writes wait while it is full |
| `congestion_controller` | sending | Cubic | Cubic, NewReno or BBR (version 3) |
| `initial_window` | sending | 12 000 | congestion window of a new path |

Each endpoint has its own settings, and the receive windows of one end
limit what the other end sends:

| transfer | limited by |
|---|---|
| upload: the client writes, the server reads | the server's `stream_receive_window` and `receive_window`, the client's `send_window` and congestion control |
| download: the server writes, the client reads | the client's `stream_receive_window` and `receive_window`, the server's `send_window` and congestion control |

A transfer needs every one of its windows to be at least the
bandwidth-delay product of the path: 1 Gbit/s needs 4.5 MB at 36 ms,
11 MB at 90 ms and 19 MB at 150 ms. With the defaults one stream gets
1.25 MB per round trip (33 MiB/s at 36 ms, 13 MiB/s at 90 ms, 8 MiB/s at
150 ms), and a connection 10 MB per round trip however many streams it has.

Not exposed: the MTU (iroh discovers it, up to 1452 bytes of UDP payload),
ACK frequency and delay, the initial RTT and the loss detection thresholds
(nothing measured here needs them), datagram buffers (golem-p2p does not
use QUIC datagrams), keep-alive and idle timeout (not about throughput;
iroh's defaults), the stream limits (fixed by golem-p2p's protocol: 256
bidirectional streams, no unidirectional ones), and `send_fairness`
(section 7).

### The stream window limit of noq-proto

The receiving side of iroh's QUIC implementation, noq-proto 1.4.0 (the
version in `Cargo.lock`), keeps received data of a stream as one chunk per
packet. When a stream holds more than 2048 chunks it tries to merge them,
but it never merges full-size packets, and with more than 1024 chunks left
it closes the connection with `INTERNAL_ERROR` "too many gaps in stream
buffer". 2048 full-size packets are about 2.8 MB, so a stream window above
that closes the connection as soon as the application stops reading for a
moment, or a lost packet holds back the data behind it until it is
retransmitted. A fast stream's reader falls behind by that much now and
then even on a loss-free path: with 16 MiB windows and no rate limit
every run closed within 1 to 3 s (section 6.3). With the default stream
window (1.25 MB) it cannot happen.

noq-proto 1.6.0 merges full-size packets too, so unread data is no longer a
problem, but it still closes the connection when more than 1024 separate
gaps are buffered, which happens when slow start overshoots into a full
queue with a large window (thousands of packets dropped in one round trip).
iroh 1.5 accepts noq 1.6 and later (`noq ^1.4.0`), but golem-p2p stays on
1.4.0 here: changing a production dependency is a separate decision.

Large-window measurements below therefore use a build with noq 1.6.0 and
the gap limit raised (`MAX_CHUNKS` from 1024 to 65536 in
`noq-proto/src/connection/assembler.rs`), marked *patched*. The same cells
with the shipped build show the failure. Until noq-proto is fixed,
golem-p2p should keep the stream window at about 2 MiB or less and get
speed on long paths from more streams and a larger `send_window`
(`TransportTuning` says so).

## 6. Measurements

Measured on 2026-12-14 on one machine: 13th Gen Intel Core i9-13900
(24 cores, 32 threads), Linux 7.0. Versions: this tree (golem-p2p on
commit 140cba4 plus the changes described here), iroh 1.5.0 (the
golemfactory fork at 4ad24ac), gns at a7084de, Rust 1.96.0, release build.
QUIC: noq and noq-proto 1.4.0 as in `Cargo.lock` (*shipped*), or noq 1.6.0
with the gap limit of noq-proto raised (*patched*, section 5).

Every cell is three runs of 9 s, one run at a time, each with a fresh
network and fresh endpoints, 4 tokio worker threads and 2 simulator workers
unless stated. Figures are the median of the valid runs, with the lowest
and highest in brackets. *Steady* is the rate over the second half of a
run, *average* over the whole run including the start. MiB/s and Gbit/s
are of application data. `--delay-ms` is one way: 18, 45 and 75 ms give
round trips of 36, 90 and 150 ms.

All cells are runs of `target/release/golem-p2p-sim --label NAME ARGS`
(`--secs 9 --repeat 3` are the defaults); the arguments are given with each
table. None of the 497 runs lost packets to simulator overload. One cell
(`tuned-16-d18-10gbit`) dropped 290 packets at the receiving socket's
4 MiB buffer, as a kernel socket would; QUIC treats them as loss.

### 6.1 Reference: the real path

The real path of `tcp-over-quic-proposal.md` (two servers, 33 to 36 ms
round trip, about 1 Gbit/s) and an earlier probe of this arrangement with
its own link model, against the simulator at 18 ms each way, default
windows (shipped build):

| cell | arguments | steady MiB/s | average MiB/s | real path | probe |
|---|---|---|---|---|---|
| ref-18-1s | `--delay-ms 18` | 32.5 (32.4-32.5) | 31.5 (31.4-31.5) | 29.6 to 32.4 | 32.6 |
| long-d18-1gbit | `--delay-ms 18 --rate 1gbit --queue 4MiB` | 29.2 (29.2-29.2) | 28.4 (28.3-28.4) | | |
| ref-18-8s | `--delay-ms 18 --streams 8` | 259.9 (259.3-260.4) | 247.9 (247.7-248.7) | | |
| ref-18-8s-1g | `--delay-ms 18 --streams 8 --rate 1gbit --queue 4MiB` | 114.3 (114.3-114.3), 0.959 Gbit/s | 109.3 (109.2-109.4) | 92 to 108 | 116.4 |

* **One stream** is limited by the stream window: 1.25 MB per round trip
  is 33.0 MiB/s at 36.1 ms. The simulator gives 32.5 without a rate limit
  and 29.2 behind a 1 Gbit/s link (the receiver's window updates, section
  6.3). The real path's 29.6 to 32.4 lies between the two.
* **Eight streams without a rate limit** give eight times one stream
  (259.9 MiB/s): the connection's send window (10 MB, eight stream windows)
  is not reached.
* **Eight streams through 1 Gbit/s** fill the link. A packet carries about
  1420 bytes of application data in 1452 bytes of UDP payload; the
  simulator counts 1480 bytes on the link (IP and UDP headers included),
  so 1 Gbit/s carries at most 114.4 MiB/s of application data, which the
  steady rate reaches. The probe's link counted UDP payload only (at most
  116.6 MiB/s): that is the whole difference to its 116.4. A real 1 Gbit/s
  Ethernet link also carries 38 bytes of framing per packet (at most
  111.5 MiB/s), and the real path between two data centres had other
  traffic: 92 to 108.
* **Queue.** The 4 MiB queue at 1 Gbit/s holds 33 ms of packets. Cubic
  fills it: the round trip during the transfer is 58 ms instead of 36, and
  the overshoot of slow start costs about 1000 packets (0.14 %). The
  average is 4 % below the steady rate because of the first second.

### 6.2 The tool's ceiling

No delay, no rate limit, default windows, shipped build: what one process
can move, over the simulator (`gns`) and over loopback UDP sockets of the
operating system (`--transport udp`), the normal golem-p2p transport.

| cell | arguments | steady MiB/s | Gbit/s | CPU cores (simulator / tokio) | busiest thread |
|---|---|---|---|---|---|
| ceil-gns-1s | `--delay-ms 0` | 1246.7 (1233.7-1248.2) | 10.46 | 3.40 (0.44 / 2.96) | 0.75 |
| ceil-gns-4s | `--delay-ms 0 --streams 4` | 1260.5 (1259.5-1276.7) | 10.57 | 3.26 (0.36 / 2.90) | 0.73 |
| ceil-udp-1s | `--transport udp --delay-ms 0` | 932.8 (912.8-964.1) | 7.83 | 2.98 | 0.77 |
| ceil-udp-4s | `--transport udp --delay-ms 0 --streams 4` | 1067.4 (1057.5-1068.8) | 8.95 | 2.85 | 0.73 |
| ceil-gns-1s-t2 | `--delay-ms 0 --threads 2` | 1362.1 (1360.8-1367.2) | 11.43 | 2.31 (0.32 / 1.99) | 1.00 |
| ceil-gns-1s-t8 | `--delay-ms 0 --threads 8` | 1159.7 (1154.0-1179.8) | 9.73 | 3.36 | 0.41 |
| ceil-udp-1s-t8 | `--transport udp --delay-ms 0 --threads 8` | 739.7 (703.0-782.6) | 6.21 | 2.97 | 0.46 |

Both ends run in one process, so these are the costs of sending and
receiving together. The simulator is cheaper than the kernel's loopback
(no system calls) and is not the limit: it used 0.4 cores. The limit is
QUIC's processing on the tokio threads: with two threads both are fully
busy, and more threads make it slower, not faster (work moves between
threads; with four, no thread is saturated but three cores are used).
Cells with less than about 1 GB/s in total measure the protocol; above
that they measure this machine. Section 6.8 has the CPU of the other cells.

### 6.3 Long fast paths, one stream

One stream, upload, Cubic, 4 MiB queue. Steady MiB/s with range, then the
average over the whole run. Arguments: `--delay-ms D --rate R --queue 4MiB`,
plus `--stream-window W --conn-window W --send-window W` for the window
columns (cells `long-dD-R`, `tuned-W-dD-R` on the patched build,
`shipped-W-dD-R` on the shipped one).

| RTT ms | rate | default windows | 16 MiB (patched) | 64 MiB (patched) | 16 MiB (shipped) | 64 MiB (shipped) |
|---|---|---|---|---|---|---|
| 36 | unlimited | 32.4 (32.2-32.5) / 31.5 | 396.5 (395.6-398.4) / 377.9 | 1049.0 (1045.9-1055.1) / 994.5 | fails (3 of 3 runs) | fails (3 of 3 runs) |
| 36 | 10 Gbit/s | 32.3 (32.2-32.4) / 31.4 | 402.7 (397.9-403.1) / 383.9 | 995.3 (989.2-995.9) / 942.7 | - | - |
| 36 | 1 Gbit/s | 29.2 (29.2-29.2) / 28.4 | 114.3 (114.3-114.3) / 109.6 | 114.3 (114.3-114.3) / 109.8 | fails (3 of 3 runs) | fails (3 of 3 runs) |
| 90 | unlimited | 13.1 (13.0-13.1) / 12.0 | 159.2 (158.4-161.2) / 141.8 | 622.1 (621.8-622.3) / 536.6 | fails (3 of 3 runs) | fails (3 of 3 runs) |
| 90 | 10 Gbit/s | 13.0 (12.9-13.1) / 12.0 | 160.5 (159.7-160.6) / 142.6 | 621.9 (621.6-621.9) / 536.5 | - | - |
| 90 | 1 Gbit/s | 11.8 (11.8-11.8) / 11.0 | 114.3 (114.3-114.3) / 99.5 | 113.9 (113.9-113.9) / 98.1 | fails (3 of 3 runs) | fails (3 of 3 runs) |
| 150 | unlimited | 7.7 (7.7-7.7) / 6.8 | 97.1 (95.0-97.7) / 78.2 | 372.9 (371.9-373.2) / 287.8 | 97.2 / 77.9 (1 of 3 runs; 2 fail) | fails (3 of 3 runs) |
| 150 | 10 Gbit/s | 7.7 (7.7-7.8) / 6.7 | 97.8 (95.4-98.0) / 78.5 | 374.4 (373.0-374.7) / 288.7 | - | - |
| 150 | 1 Gbit/s | 7.2 (7.1-7.2) / 6.3 | 93.4 (93.3-93.4) / 75.6 | 100.3 (100.3-100.5) / 77.5 | 93.3 (93.3-93.4) / 75.6 | fails (3 of 3 runs) |

In Gbit/s: 114.3 MiB/s is 0.959 Gbit/s, 396.5 is 3.33, 622 is 5.22, 1049
is 8.80, 373 is 3.13.

What limits each configuration:

* **Default windows: the stream window** (measured). The steady rate is
  1.25 MB per round trip (33.0, 13.2 and 7.9 MiB/s at 36, 90 and 150 ms)
  within a few percent, the congestion window ends far above it and
  nothing is lost. Behind a 1 Gbit/s link it is 6 to 10 % lower.
* **16 and 64 MiB without a rate limit: the windows again** (measured),
  at 87 to 90 % of the window per round trip (64 MiB at 90 ms would be
  711 MiB/s; 622 measured). At 36 ms with 64 MiB the tool's ceiling is
  near (3.5 cores, 1049 MiB/s against about 1250 at no delay).
* **Why not 100 %: the receiver announces more window only in steps of an
  eighth of the window** (noq-proto, stream and connection windows alike).
  Between two announcements the sender waits for window it could have, so
  part of the window is never in use. How much depends on how the data
  arrives: in bursts (no rate limit) a whole step is read at once;
  spread out by a link it trickles in, and the announcement lags further.
  A rate sweep at 90 ms with default windows gives 11.6 to 11.8 MiB/s
  from 200 Mbit/s to 1 Gbit/s, 12.7 at 2 Gbit/s, 13.0 at 5 Gbit/s and
  13.1 without a limit; a larger initial congestion window changes
  nothing. A build that announces in steps of 1/64 (one line in
  `noq-proto/src/connection/streams/recv.rs`, measurement only) gives
  13.2 MiB/s at 90 ms with and without the 1 Gbit/s link, and 32.7 and
  32.9 at 36 ms: the full window per round trip. With a 64 MiB stream
  window, no connection window and a 128 MiB send window 700.7 MiB/s
  instead of 622 (98.5 % of the window). Upstream, a smaller step would
  give long paths 10 % for free.
* **1 Gbit/s with large windows: the link** (114.3 MiB/s), except at
  150 ms with 64 MiB, where the steady rate is 100.3: slow start overshoots
  into the full queue (23 000 packets dropped at once), Cubic cuts its
  window, and at 150 ms its growth back takes longer than the run (the
  congestion window ends at 17 MB, below the path's 18.75 MB). With
  16 MiB at 150 ms the window is below the bandwidth-delay product and
  limits (93.4).
* **The shipped build fails with 16 and 64 MiB stream windows** in nearly
  every cell (section 5): "too many gaps in stream buffer" after 1 to 3 s
  without a rate limit (the reader falls behind by more than 2048 packets
  when a whole window arrives at once), and during slow start behind a
  1 Gbit/s link (the overshoot drops thousands of packets). Only where
  neither happens does a run survive: 16 MiB at 150 ms behind 1 Gbit/s,
  where the window is too small to overflow the queue, and one of three
  runs at 150 ms without a rate limit. (A dash: not run.)

**Ramp-up and average.** Slow start doubles the window every round trip
from 12 kB, so the time to 90 % of the steady rate grows with the round
trip and the window: 0.8 s at 36 ms with default windows, 1.6 to 2.2 s at
90 ms and 2.3 to 3.1 s at 150 ms with large ones. Over 9 s the average is
therefore 4 % (36 ms) to 23 % (150 ms) below the steady rate; transfers of
a few seconds see the average or less.

### 6.4 Loss

One stream through 1 Gbit/s with a 4 MiB queue and random loss in both
directions: `--delay-ms D --rate 1gbit --queue 4MiB --loss-pct L --cc C`,
with default windows (shipped build, cells `loss-def-C-dD-lL`) and with
`--stream-window 64MiB --conn-window 64MiB --send-window 64MiB` (patched,
`loss-64-C-dD-lL`). MiB/s, steady and over the last 2 s of the run;
*lost* is the share of the sender's packets declared lost; *Mathis* is
the estimate for a Reno-like sender, MSS/RTT × 1.22/√p with an MSS of
1420 bytes.

| RTT ms | loss % | controller | default windows: steady / last 2 s | 64 MiB: steady / last 2 s | lost % (default / 64 MiB) | Mathis |
|---|---|---|---|---|---|---|
| 36 | 0.01 | Cubic | 8.0 / 5.8 | 8.9 / 7.5 | 0.011 / 1.378 | 4.6 |
| 36 | 0.01 | NewReno | 4.4 / 3.7 | 5.2 / 4.1 | 0.014 / 2.336 | 4.6 |
| 36 | 0.01 | BBR | 27.7 / 27.9 | 101.0 / 99.1 | 0.009 / 0.010 | 4.6 |
| 36 | 0.1 | Cubic | 1.8 / 1.9 | 1.8 / 1.9 | 0.099 / 0.098 | 1.5 |
| 36 | 0.1 | NewReno | 1.4 / 1.9 | 1.4 / 1.9 | 0.113 / 0.113 | 1.5 |
| 36 | 0.1 | BBR | 22.3 / 22.2 | 100.9 / 101.0 | 0.096 / 0.097 | 1.5 |
| 36 | 1 | Cubic | 0.5 / 0.5 | 0.5 / 0.4 | 1.066 / 1.062 | 0.5 |
| 36 | 1 | NewReno | 0.4 / 0.4 | 0.4 / 0.4 | 1.120 / 1.129 | 0.5 |
| 36 | 1 | BBR | 16.5 / 16.8 | 94.9 / 95.0 | 1.001 / 1.011 | 0.5 |
| 90 | 0.01 | Cubic | 9.7 / 8.7 | 8.3 / 7.9 | 0.012 / 0.010 | 1.8 |
| 90 | 0.01 | NewReno | 4.6 / 4.3 | 4.4 / 4.6 | 0.015 / 0.011 | 1.8 |
| 90 | 0.01 | BBR | 11.0 / 11.3 | 76.0 / 74.2 | 0.011 / 1.936 | 1.8 |
| 90 | 0.1 | Cubic | 0.5 / 0.3 | 0.5 / 0.3 | 0.134 / 0.133 | 0.6 |
| 90 | 0.1 | NewReno | 0.7 / 0.9 | 0.7 / 0.9 | 0.117 / 0.117 | 0.6 |
| 90 | 0.1 | BBR | 9.0 / 8.6 | 77.5 / 79.0 | 0.096 / 2.478 | 0.6 |
| 90 | 1 | Cubic | 0.2 / 0.1 | 0.2 / 0.1 | 1.227 / 1.212 | 0.2 |
| 90 | 1 | NewReno | 0.1 / 0.1 | 0.1 / 0.1 | 1.402 / 1.371 | 0.2 |
| 90 | 1 | BBR | 6.3 / 6.7 | 64.7 / 62.7 | 1.039 / 2.884 | 0.2 |

* **Cubic and NewReno are limited by the loss, not by the windows**
  (measured: the congestion window ends far below the flow-control
  windows, and the 64 MiB columns equal the default ones). At 0.1 % and
  1 % NewReno is within a factor of 2 of the Mathis estimate, and Cubic
  is close to NewReno: at windows of tens of packets Cubic runs in its
  Reno-like mode. With 64 MiB windows at 0.01 % slow start overshoots
  into the queue before the first random loss (1.4 to 2.3 % of the
  packets lost at 36 ms).
* **At 0.01 % nine seconds are too short.** Losses are rare (about one a
  second), and after each the window shrinks and grows back slowly, so the
  rate falls through the whole run from the window limit towards the
  Mathis value: Cubic at 36 ms from 29 MiB/s in the first seconds to 5.8
  at the end. One run of 30 s per case shows where it settles:

  | RTT ms | controller | by 5 s of the run, MiB/s | last 5 s | Mathis |
  |---|---|---|---|---|
  | 36 | Cubic | 20.1, 7.2, 5.5, 5.3, 5.3, 5.8 | 5.8 | 4.6 |
  | 36 | NewReno | 12.6, 4.3, 5.6, 4.3, 5.6, 5.5 | 5.5 | 4.6 |
  | 90 | Cubic | 9.7, 9.8, 5.4, 3.9, 3.9, 3.5 | 3.5 | 1.8 |
  | 90 | NewReno | 9.4, 4.0, 2.1, 2.3, 2.4, 2.2 | 2.2 | 1.8 |

  (`--loss-pct 0.01 --cc C --secs 30 --repeat 1`, default windows.) NewReno
  settles within 1.2 to 1.3 times the Mathis estimate; Cubic gets more as
  the round trip grows, as it is designed to.

* **BBR ignores random loss.** With 64 MiB windows it keeps 95 to
  101 MiB/s at 36 ms up to 1 % loss, and 63 to 79 MiB/s at 90 ms, where it
  loses 2 to 3 % of its packets to its own overshoot into the queue at
  start and then keeps its data in flight lower (BBR version 3 reacts to
  loss above 2 %; inferred). With the default windows BBR is held by the
  stream window, and loss lowers that further: data behind a lost packet
  cannot be read until the retransmission arrives, so the window opens
  again a round trip later (16.5 MiB/s at 1 % and 36 ms instead of 29).
* **A send window far above what the path carries only buffers data.**
  With 64 MiB windows and 0.1 % or 1 % loss, the data still buffered when
  the writer stopped (up to the 64 MiB send window) took longer than the
  tool's 60 s limit to deliver at 0.1 to 2 MiB/s. Six cells are therefore
  marked invalid by the tool; their rates are not affected.

### 6.5 Sharing a link

Four clients and four servers on both sides of one 1 Gbit/s link with
45 ms delay each way and a 4 MiB queue (access links 10 Gbit/s, 50 µs),
one connection and one stream per flow, upload, Cubic, all flows at once:
`--scenario S --flows 4 --delay-ms 45 --rate 1gbit --queue 4MiB`, with
default windows (shipped) or 64 MiB windows (patched). *parallel*: client
i to server i; *fan-out*: client 1 to all four servers (one endpoint, four
connections); *fan-in*: all four clients to server 1. Steady MiB/s per flow
(median run), total, and Jain's fairness index (1 is equal shares, 0.25 is
one flow taking all).

| case | windows | flows steady MiB/s | total steady MiB/s | total average | Jain steady | Jain average | CPU cores |
|---|---|---|---|---|---|---|---|
| parallel | default | 11.6 / 11.7 / 11.7 / 11.7 | 46.6 (46.6-46.6) | 43.3 (43.3-43.3) | 1.000 (1.000-1.000) | 1.000 (1.000-1.000) | 1.35 (1.35-1.37) |
| parallel | 64 MiB patched | 29.5 / 29.1 / 27.9 / 27.8 | 114.3 (114.3-114.3) | 104.2 (104.2-104.2) | 1.000 (0.999-1.000) | 1.000 (0.999-1.000) | 2.66 (2.64-2.67) |
| parallel | 64 MiB patched, runtime per node | 28.8 / 28.9 / 29.8 / 26.9 | 114.3 (114.3-114.3) | 104.1 (104.1-104.1) | 0.999 (0.999-1.000) | 0.999 (0.999-1.000) | 2.39 (2.38-2.40) |
| fan-out | default | 11.7 / 11.7 / 11.6 / 11.7 | 46.6 (46.6-46.6) | 43.3 (43.3-43.3) | 1.000 (1.000-1.000) | 1.000 (1.000-1.000) | 1.47 (1.42-1.51) |
| fan-out | 64 MiB patched | 28.4 / 28.3 / 28.4 / 29.2 | 114.3 (114.3-114.3) | 104.2 (104.2-104.3) | 1.000 (0.999-1.000) | 1.000 (0.998-1.000) | 2.75 (2.74-2.75) |
| fan-out | 64 MiB patched, runtime per node | 27.6 / 28.1 / 28.6 / 30.1 | 114.3 (114.3-114.3) | 104.2 (104.2-104.2) | 1.000 (0.999-1.000) | 1.000 (0.999-1.000) | 2.49 (2.49-2.49) |
| fan-in | default | 11.6 / 11.6 / 11.7 / 11.7 | 46.6 (46.6-46.6) | 43.3 (43.3-43.3) | 1.000 (1.000-1.000) | 1.000 (1.000-1.000) | 1.47 (1.46-1.54) |
| fan-in | 64 MiB patched | 28.5 / 27.8 / 29.2 / 28.8 | 114.3 (114.3-114.3) | 104.2 (104.1-104.2) | 1.000 (0.999-1.000) | 1.000 (0.999-1.000) | 2.74 (2.73-2.75) |
| fan-in | 64 MiB patched, runtime per node | 27.9 / 28.3 / 28.4 / 29.7 | 114.3 (114.3-114.3) | 104.1 (104.1-104.1) | 0.999 (0.999-1.000) | 0.999 (0.999-1.000) | 2.50 (2.48-2.51) |

* With default windows each flow is limited by its stream window, as alone
  (11.7 MiB/s), and the link is less than half used.
* With 64 MiB windows the four flows fill the link (114.3 MiB/s) and share
  it equally in all three cases (index 1.000; flows within 28 to 29.5
  MiB/s). With equal round trips Cubic flows converge to equal shares, and
  one endpoint with four connections behaves like four endpoints.
* Endpoints on one runtime each (`--runtime per-node --threads 1`) give
  the same rates and fairness with slightly less CPU (2.4 to 2.5 cores
  against 2.7), so the cells use one shared runtime.

### 6.6 Windows on one side

One stream, 90 ms round trip, patched build, Cubic: `--delay-ms 45 --rate R
--queue 4MiB --direction DIR` with `--server-windows 64MiB`,
`--client-windows 64MiB` or both (each sets all three windows of that
side to 64 MiB; the other side keeps the defaults). Upload: the client
writes, the server reads. Steady MiB/s with range, then the average.

| rate | direction | both default | server 64 MiB | client 64 MiB | both 64 MiB |
|---|---|---|---|---|---|
| unlimited | upload | 13.0 (13.0-13.1), avg 12.0 | 106.0 (105.9-106.0), avg 94.5 | 13.1 (13.1-13.1), avg 12.0 | 621.9 (621.9-622.3), avg 536.0 |
| unlimited | download | 13.1 (13.1-13.1), avg 11.9 | 13.1 (13.1-13.1), avg 12.0 | 105.9 (105.9-105.9), avg 93.8 | 621.9 (621.6-621.9), avg 532.6 |
| 1 Gbit/s | upload | 11.8 (11.8-11.8), avg 10.9 | 105.9 (105.9-105.9), avg 94.5 | 11.8 (11.8-11.8), avg 10.9 | 113.9 (113.9-114.0), avg 98.5 |
| 1 Gbit/s | download | 11.8 (11.7-11.8), avg 10.9 | 11.8 (11.8-11.8), avg 10.9 | 105.9 (105.9-105.9), avg 93.9 | 113.8 (113.8-113.9), avg 97.7 |

Exactly as section 5 says:

* The **receiving side's windows** decide first. Large windows on the
  server speed up uploads only, on the client downloads only. Large
  windows on the sending side alone change nothing (13 MiB/s, the
  receiver's 1.25 MB stream window).
* With the receiving side at 64 MiB, the **sending side's default send
  window** (10 MB) is the next limit: 10 MB per round trip is 106 MiB/s at
  90 ms, 93 % of a 1 Gbit/s link. A provider with large windows therefore
  receives uploads from a requestor with default settings at up to
  10 MB per round trip; a requestor that wants downloads faster than
  1.25 MB per round trip has to raise its own receive windows.
* Both sides large: the link, or 87 % of 64 MiB per round trip without a
  rate limit.

### 6.7 Memory

**Transfers.** One stream, upload, 90 ms round trip, 1 Gbit/s, 4 MiB queue,
the same windows on both sides: `--delay-ms 45 --rate 1gbit --queue 4MiB
--heap-writes` plus the windows, and `--stall-at 3 --stall-secs 3` for a
reader that stops reading for 3 s in the middle. `--heap-writes` makes
every 256 KiB write a new allocation, as an application that reads its
data into buffers; without it (*static*) the writes share one static
buffer, so the sender's buffered data costs nothing. Both endpoints and
the simulator are in one process, one process per run (three runs); the
figure is the peak resident memory over the level after connecting.
`MALLOC_ARENA_MAX=1` in the environment makes glibc use one allocation
arena instead of one per thread.

| cell | windows | reader | writes | MiB/s | peak RSS over baseline, MiB |
|---|---|---|---|---|---|
| mem-def-fast | default | fast | heap | 11.8 | 6.0 (5.7-6.1) |
| mem-def-stall | default | stalls | heap | 7.9 | 6.7 (6.5-7.1) |
| mem-16-fast-static | 16 MiB | fast | static | 114.3 | 25.5 (24.9-26.0) |
| mem-16-fast | 16 MiB | fast | heap | 114.3 | 61.3 (52.0-63.8) |
| mem-16-stall | 16 MiB | stalls | heap | 76.4 | 60.3 (59.6-65.0) |
| mem-64-fast-static | 64 MiB | fast | static | 113.9 | 36.9 (36.1-38.0) |
| mem-64-stall-static | 64 MiB | stalls | static | 86.4 | 83.7 (81.4-89.3) |
| mem-64-fast | 64 MiB | fast | heap | 113.5 | 173.5 (169.9-176.2) |
| mem-64-stall | 64 MiB | stalls | heap | 85.8 | 188.8 (188.4-202.1) |
| mem-64-fast-arena1 | 64 MiB | fast | heap, one arena | 113.8 | 97.7 (97.2-98.5) |
| mem-64-stall-arena1 | 64 MiB | stalls | heap, one arena | 85.9 | 98.1 (97.5-98.5) |
| mem-64-fast-unl | 64 MiB, no rate limit | fast | heap | 614.8 | 203.7 (201.3-206.7) |
| mem-64-stall-unl | 64 MiB, no rate limit | stalls | heap | 406.8 | 229.2 (228.5-236.6) |
| mem-64r-10s-fast | server 64 MiB, client default | fast | heap | 105.9 | 33.5 (32.3-34.2) |

**Is a large window always a memory cost?** It depends on the side:

* **Receive windows are a bound.** They are reached only when the
  application does not read (or data waits behind a lost packet). With a
  fast reader and static writes, 64 MiB windows cost 37 MiB in total, most
  of it the 15 MB of packets that the simulated network holds in flight
  (in the process here, in the network in reality). A stalled reader holds
  the window: 84 MiB.
* **The send window is used by every bulk transfer.** QUIC lets the
  application write as far ahead as the peer's stream window allows, and
  when the path is slower than the writer, that data waits in the sender's
  buffer whether the reader is fast or not. With heap writes and one
  arena, 64 MiB windows cost 98 MiB with a fast reader, 61 MiB more than
  with static writes: the window. With the client's default send window
  (10 MB) the same transfer at 106 MiB/s costs 33.5 MiB.
* **A stall moves the data rather than adding to it.** The writer can never
  be more than the stream window ahead of the reader, so when the reader
  stops, the data moves from the sender's buffer into the receiver's, and
  the total stays the same (97.7 against 98.1 MiB with one arena; with
  16 MiB windows 61.3 against 60.3).
* **The allocator nearly doubles it.** With glibc's default of one arena
  per thread, buffers freed on one tokio thread are not reused for
  allocations on another, and the process keeps them: 173.5 MiB instead
  of 97.7. Other allocators were not measured.
* **Idle connections cost nothing extra** (below): large windows are not
  allocated in advance.

So the memory a connection can hold is at most:
`min(receive_window, 256 × stream_receive_window)` of received data its
application has not read, plus `min(send_window, the peer's stream window
× bulk streams)` of written data not yet acknowledged, plus what the
allocator keeps. With the defaults the first term is 320 MB (256 streams
of 1.25 MB, no connection window), reachable only by a peer that opens
many streams and an application that reads none of them; setting
`receive_window` bounds it.

**Idle connections.** One server and N clients in one process, each
client its own endpoint, connected and idle for 5 s: `--scenario idle
--flows N --delay-ms 1`, with `--client-windows 64MiB --server-windows
64MiB` for the large windows. One run each. Per endpoint: the memory of
binding the endpoints, divided by their number; per connection: the memory
of connecting, divided by the connections (both ends together).

| clients | windows | connected | per endpoint, KiB | per connection (both ends), KiB | process RSS, MiB | idle CPU, cores |
|---|---|---|---|---|---|---|
| 100 | default | 100 | 574 | 181 | 81 | 0.03 |
| 100 | 64 MiB | 100 | 572 | 180 | 81 | 0.02 |
| 500 | default | 500 | 479 | 202 | 341 | 0.06 |
| 500 | 64 MiB | 500 | 481 | 203 | 341 | 0.06 |
| 1000 | default | 1000 | 469 | 204 | 665 | 0.11 |
| 1100 | default | 1050 | 466 | 209 | 722 | 0.12 |
| 2000 | default | 1050 | 464 | 267 | 1186 | 0.11 |

* A connection costs about 200 KiB for both ends together, whatever the
  windows; an endpoint about 0.5 MiB.
* One server stops accepting at its connection limit
  (`Builder::max_connections`, 1024 by default), not for lack of memory:
  further clients get "the server refused to accept a new connection".
  1050 were accepted: the limit is checked before the handshake, so up to
  the number of concurrent handshakes (at most 128) more get through.

### 6.8 CPU and the simulator's accuracy

CPU of the whole process (both ends, the simulator, the tool) in cores,
split into the simulator's workers and tokio's; the busiest single thread;
and the simulator's release error: how much later than modelled it handed
packets on (median, 99.9th percentile and largest of the worst link
direction, in µs). `spin` cells set the simulator's spin budget
(`--sim-spin-us`, default 50 µs).

| cell | steady MiB/s | cores (simulator / tokio) | busiest thread | release error p50 / p99.9 / max, µs |
|---|---|---|---|---|
| ceil-gns-1s | 1246.7 | 3.40 (0.44 / 2.96) | 0.75 | 3.0 / 41 / 3205 |
| ceil-gns-4s | 1260.5 | 3.26 (0.36 / 2.90) | 0.73 | 3.0 / 81 / 2551 |
| long-d18-unlimited | 32.4 | 0.43 (0.14 / 0.28) | 0.14 | 0.3 / 57 / 171 |
| long-d45-unlimited | 13.1 | 0.19 (0.06 / 0.13) | 0.06 | 0.3 / 118 / 203 |
| long-d45-1gbit | 11.8 | 0.39 (0.18 / 0.21) | 0.18 | 0.2 / 46 / 517 |
| long-d75-1gbit | 7.2 | 0.24 (0.10 / 0.14) | 0.10 | 0.3 / 108 / 605 |
| tuned-16-d45-unlimited | 159.2 | 1.24 (0.41 / 0.82) | 0.41 | 0.2 / 343 / 1194 |
| tuned-64-d18-unlimited | 1049.0 | 3.47 (0.95 / 2.51) | 0.95 | 0.1 / 88 / 1734 |
| tuned-64-d45-unlimited | 622.1 | 2.17 (0.73 / 1.43) | 0.73 | 0.1 / 290 / 2133 |
| tuned-64-d45-1gbit | 113.9 | 1.73 (0.88 / 0.84) | 0.88 | 0.1 / 2 / 358 |
| tuned-64-d75-unlimited | 372.9 | 1.37 (0.52 / 0.86) | 0.52 | 0.1 / 298 / 1917 |
| tuned-64-d75-1gbit | 100.3 | 1.50 (0.78 / 0.72) | 0.78 | 0.1 / 3 / 526 |
| ref-18-8s-1g | 114.3 | 1.84 (0.96 / 0.88) | 0.96 | 0.1 / 1 / 380 |
| the same, spin 10 µs | 114.3 | 1.80 (0.92 / 0.87) | 0.92 | 0.1 / 2 / 234 |
| the same, spin 0 | 114.3 | 1.30 (0.33 / 0.97) | 0.33 | 1.5 / 8 / 1009 |
| long-d45-1gbit, spin 0 | 11.8 | 0.32 (0.08 / 0.24) | 0.08 | 4.4 / 94 / 358 |
| share-def-parallel | 46.6 | 1.35 (1.00 / 0.35) | 0.66 | 0.1 / 44 / 918 |
| share-64-parallel | 114.3 | 2.66 (1.75 / 0.91) | 0.92 | 0.2 / 4 / 570 |
| share-64-fan-out | 114.3 | 2.75 (1.84 / 0.90) | 0.92 | 0.2 / 3 / 1061 |
| share-64-fan-in | 114.3 | 2.74 (1.85 / 0.89) | 0.92 | 0.1 / 3 / 547 |
| share-64-parallel-pernode | 114.3 | 2.39 (1.72 / 0.66) | 0.93 | 0.2 / 3 / 439 |

* **No cell lost packets to simulator overload**, and no thread was
  saturated except where the tool's ceiling is reached (section 6.2). The
  long-path cells measure the protocol, not the machine.
* **QUIC's CPU per byte depends on the rate.** Both ends together (tokio
  column) need about 2.2 to 2.3 cores per GB/s at 0.6 to 1.3 GB/s, but 7
  to 9 at 12 to 120 MB/s: at low rates every packet or small group of
  packets costs a wake-up, and acknowledgements are a larger share.
* **The simulator's cost is its spinning.** A worker with a busy
  rate-limited link spins up to its spin budget before each packet: one
  worker per link direction near a full core at 1 Gbit/s (0.96), and
  1.75 to 1.85 cores for the dumbbell of the sharing cells (more links).
  With a spin budget of 0 the same cell needs 0.33 cores, gives the same
  result, and releases packets 1.5 µs late in the median instead of
  0.1 µs: at round trips of tens of milliseconds the default budget buys
  nothing measurable.
* **Timing.** Packets leave the simulator less than 5 µs late in the
  median and within 0.35 ms at the 99.9th percentile in every cell; the
  largest single delays are 0.2 to 3 ms, when the process is busiest.
  Against round trips of 36 to 150 ms that is below 1 % (the QUIC RTT
  estimates match the configured delays within 0.2 ms when no queue
  builds), so the simulator does not shape the results.

## 7. Control and bulk traffic between the same nodes

Small control exchanges and bulk data can share one connection or use two.
What the QUIC stack allows (iroh 1.5 as pinned in `Cargo.lock`, noq and
noq-proto 1.4.0):

**Windows per stream.** No. A connection has one `stream_receive_window`.
It is the initial limit of every stream, whoever opened it and whether it
is bidirectional or not (the transport parameters
`initial_max_stream_data_bidi_local`, `_bidi_remote` and `_uni` all come
from it), and it is also the amount by which the limit moves ahead as the
application reads (`MAX_STREAM_DATA` = bytes read + window). Neither noq
nor iroh can change it for an open stream. An application can only slow a
stream down, by reading it slowly.

**Windows per connection.**

* Dialing: iroh's `Endpoint::connect_with_opts(addr, alpn,
  ConnectOptions::new().with_transport_config(..))` takes a complete
  transport configuration (windows and congestion control) per connection.
* Accepting: `Incoming::accept_with(server_config)` chooses the
  configuration per connection, but before the handshake, when only the
  remote address is known. The ALPN is known only after that
  (`Accepting::alpn()`), the peer's ID only after the handshake. So the
  accepting side cannot choose stream windows by peer or by protocol.
* golem-p2p has one configuration per endpoint (`Builder::transport_tuning`),
  dials with `Endpoint::connect`, has one ALPN, and keeps one connection
  per pair of nodes. Per-connection windows would need a dial variant that
  takes a `TransportTuning`, a rule for which settings win when the peer has
  already dialed us (the connection is shared), and, on the accepting side,
  either the endpoint's settings or `accept_with` by address.

**Changes while a connection is open.** iroh's
`Connection::set_receive_window` changes the connection receive window,
up or down (a lower limit takes effect as the application reads), and
`set_max_concurrent_bi_streams` the stream limit. noq can also change the
send window (`set_send_window`), but iroh 1.5 does not pass it on. The
stream window and the congestion controller are fixed for the life of the
connection.

**Priorities.** `SendStream::set_priority(i32)` (default 0, higher first,
can be changed at any time). Streams are scheduled packet by packet: a
stream with data of a higher priority is always written before any of
lower priority; among equal priorities the streams take turns, one frame
each (`send_fairness`, on by default in noq; off, one stream is written
until it has nothing left). golem-p2p's own stream header is written by
`open_bi` before the application can set a priority, at priority 0.

**Can bulk data delay control?** Yes, in three places, and a priority helps
only with the first:

1. In the sender's scheduler: a control frame waits for the bulk frames
   queued before it in the same packet round. A priority puts it first.
2. In the connection's send window: when the bulk stream has filled
   `send_window` with unacknowledged data, every write on the connection
   waits, the control stream's too. Each acknowledgement wakes all waiting
   writers and the bulk writer usually takes the space again. A bulk
   stream can hold up to the peer's stream window unacknowledged, so with a
   `send_window` larger than the stream windows of all bulk streams
   together this does not happen; with large stream windows and the default
   send window it does.
3. In the network: a control packet waits in the bottleneck's queue behind
   bulk packets already sent. A priority cannot help; a separate connection
   cannot either (same queue), only a smaller queue or a congestion
   controller that keeps it short (BBR) can.

On the receiving side the streams do not affect each other unless a
connection receive window is set and the application leaves bulk data
unread.

**Measured.** 90 ms round trip, 1 Gbit/s, 4 MiB queue, one bulk stream
(upload or download) and a small request (two bytes, answered with one)
every 200 ms from the client, each on a new stream, timed from opening
the stream to the answer (with `--control-priority 1` both the request
and the answer are sent at priority 1): `--delay-ms 45 --rate 1gbit
--queue 4MiB --control-ms 200 --direction DIR` plus the settings below
(patched build;
`--control-conn separate` puts the requests on a second pair of endpoints
on the same hosts, with default windows). About 44 requests per run, so
the 99th percentile is the slowest request of a run; median over three
runs, with range.

| case | bulk MiB/s | p50 ms | p90 ms | p99 (max) ms |
|---|---|---|---|---|
| no bulk transfer | 0 | 90.8 | 90.9 | 91.0 |
| default windows, upload | 11.8 | 90.2 | 90.3 | 94.3 |
| default windows, download | 11.8 | 90.2 | 90.9 | 101.5 |
| 64 MiB windows, upload | 113.9 | 351.2 (143.7-356.9) | 499.9 | 956.5 |
| the same, requests at priority 1 | 113.9 | 285.4 (284.9-351.1) | 498.4 | 961.4 |
| 64 MiB windows, download | 113.9 | 155.1 (154.7-179.0) | 301.1 | 970.8 |
| the same, requests at priority 1 | 113.9 | 150.8 (150.2-151.1) | 262.8 | 964.6 |
| 64 MiB stream window, 128 MiB send and connection windows, upload | 113.9 | 90.7 | 98.9 | 158.4 |
| the same, priority 1 | 114.0 | 91.7 | 98.8 | 254.0 |
| the same, download | 113.9 | 92.0 | 100.5 | 216.2 |
| the same, download, priority 1 | 113.9 | 91.3 | 99.0 | 158.5 |
| 64 MiB windows, requests on a second connection, upload | 113.9 | 90.4 | 98.5 | 123.6 |
| the same, download | 113.9 | 90.4 | 98.7 | 123.6 |

* With 64 MiB windows on both sides (stream window = send window), the
  bulk stream keeps the send window full, and the requests wait for space
  in it: median 1.7 to 4 round trips, up to a second. In an upload the
  client's request waits, in a download the server's answer. A priority
  hardly helps, because the requests wait before the scheduler.
* With the send window larger than the bulk stream's window (128 against
  64 MiB) the requests take one round trip again: median 91 to 92 ms, the
  same as on a separate connection. The bulk rate is unchanged.
* What remains is the network: a request waits in the bottleneck's queue
  like any packet (up to 33 ms when the 4 MiB queue is full: 123.6 ms on a
  separate connection), and a request lost when slow start overflows the
  queue is retransmitted a round trip later (inferred for the slowest
  requests of 150 to 250 ms). A second connection does not avoid either.

**Recommendation: one connection, with the control streams treated per
stream.**

* Give the connection a send window clearly larger than the stream windows
  of its bulk streams together (twice is enough here), so that writes of
  control streams never wait for it. This costs no memory beyond the bulk
  streams' own: a stream cannot have more unacknowledged data than the
  peer's stream window, so the headroom is used only by the control
  streams.
* Give control streams a higher priority (`SendStream::set_priority`). It
  makes little difference here, but it keeps control frames first when
  several bulk streams compete, and costs nothing.
* Keep `receive_window` (if set) above the bulk streams' windows, so that
  unread bulk data cannot stop control streams on the receiving side.
* Two connections would cost a second handshake and keep-alive per pair
  of nodes, about 200 KiB of memory per pair (section 6.7), a second
  congestion controller competing for the same queue, and a change to
  golem-p2p's one-connection-per-pair model (a second ALPN or a second
  endpoint), and they buy nothing that the larger send window does not.
  They would be needed only for different stream windows per kind of
  traffic, which noq cannot do within one connection.

## 8. Window presets (proposal)

Status: a proposal derived from the measurements above, for discussion.
Nothing of it is in the library, which offers the plain fields of
`TransportTuning`.

**Precondition.** With noq-proto 1.4.0, as locked now, a stream window
above about 2 MiB can close the connection (section 5). Until golem-p2p
moves to noq 1.6 or later with the gap limit raised (an upstream change,
or a patched noq-proto), the only safe step beyond the default is a stream
window of 2 MiB (22 MiB/s per stream at 90 ms, 13 at 150 ms), and more
speed needs more streams. The presets below assume the fix.

**What they rest on** (sections 6.3, 6.6, 6.7 and 7):

* One stream carries about 0.87 of its stream window per round trip (all
  of it once the receiver announces in smaller steps), up to the link.
* The sending side's `send_window` must exceed the receiving side's stream
  windows of the bulk streams, or it limits (10 MB: 106 MiB/s at 90 ms),
  and control streams wait behind the bulk data. Twice the stream window
  leaves room for both.
* Memory: received data that the application has not read, at most the
  receive windows, only when it does not read; written data not yet
  acknowledged, at most the send window, whenever a bulk transfer is
  faster at writing than the path; up to twice that in resident memory
  with glibc's per-thread arenas; nothing extra while idle.

Each preset is sized for round trips up to 150 ms: stream window = target
rate × 150 ms / 0.87, receive and send windows twice that.

| preset | one stream at 36 / 90 / 150 ms | `stream_receive_window` | `receive_window` | `send_window` | worst case per connection |
|---|---|---|---|---|---|
| default (today) | 33 / 13 / 8 MiB/s (measured) | 1.25 MB | none | 10 MB | 320 MB unread (256 streams) + 10 MB unacknowledged |
| 50 Mbit/s | 33 / 13 / 8 MiB/s: 65 Mbit/s at 150 ms (measured) | 1.25 MB | 4 MB | 4 MB | 4 + 4 MB |
| 500 Mbit/s | link-limited at 36 and 90 ms, about 70 MiB/s (600 Mbit/s) at 150 ms (inferred from 16 MiB: 97 MiB/s) | 12 MiB | 24 MiB | 24 MiB | 24 + 24 MiB |
| as fast as possible | 1 Gbit/s at 36 and 90 ms (measured with 64 MiB), about 1.5 Gbit/s at 150 ms without a slower link (inferred) | 32 MiB | 64 MiB | 64 MiB | 64 + 64 MiB |

The worst case is the sum of the two windows; resident memory can be up
to twice that with glibc's default allocator (section 6.7).

**Recommended provider default** (the exe unit holds one or a few
connections): the *as fast as possible* preset. Its receive windows let a
requestor with default settings upload at up to 10 MB per round trip (its
own send window: 106 MiB/s at 90 ms, 64 MiB/s at 150 ms) without changing
anything on the requestor; its send window lets downloads go as fast as
the requestor's receive windows allow. It costs nothing while idle, up to
64 MiB per connection while the provider sends bulk data faster than the
path, and up to 64 MiB more only while the exe unit leaves received data
unread.

**Requestor.** Keep the default (or *50 Mbit/s*, which also bounds the
unread data of a connection to 4 MB) for connections that carry control
traffic only, and let an application choose a preset by the throughput it
needs. Downloads to the requestor are limited by its own receive windows,
uploads by its own send window; a TCP connection carried in a stream also
needs TCP buffers of the stream window's size
(`tcp-over-quic-proposal.md`).

**On lossy paths** the windows matter less than the congestion controller
(section 6.4): at 0.1 to 1 % loss Cubic gets a few MiB/s at most, BBR 60 to
100 MiB/s. Switching the default to BBR would need its behaviour on shared
paths and with control traffic measured first; it is not part of this
proposal.

## 9. Limits

* **Real time, one machine.** The simulator and all endpoints share the
  CPU of one process. Above about 1 GB/s of application data in total the
  tool, not the modelled network, is the limit (section 6.2). A busy
  rate-limited link keeps one simulator worker spinning (about one core;
  `--sim-spin-us 0` avoids it at no measurable cost, section 6.8).
* **Not a kernel.** No socket buffers other than the modelled receive
  buffer, no segmentation offload costs, no ECN (all packets Not-ECT), no
  NAT, no relays and no hole punching; discovery is in memory. Throughput
  on a real machine also depends on the cost of system calls, which the
  `--transport udp` cells show only for loopback.
* **Link rates count IP and UDP headers** (28 bytes per datagram), not
  Ethernet framing (38 bytes more per frame on a real 1 Gbit/s link), so a
  simulated 1 Gbit/s carries about 2.5 % more application data than a real
  one.
* **Queues are drop-tail**, sized in packets, bytes or time, and the size
  counts only packets waiting, not the one being sent. Real paths have
  other traffic and often other queue disciplines.
* **Timers.** tokio's timers have a resolution of 1 ms, which QUIC's
  pacing and acknowledgement timers inherit, as on a real machine.
* **Loss** is independent per packet (or Gilbert-Elliott when configured),
  in each direction separately.
* **Custom transport.** Records of nodes on it carry no addresses, so
  neighbour discovery, the directory and relays cannot be tested this way,
  and the transport relies on an unstable iroh API.

## 10. Notes on the simulator

Behaviour of gns (a7084de) that a test writer meets:

* Sockets that were closed stay in `Snapshot::sockets` with their
  counters, and nothing marks them closed. Sum over all of them when
  comparing socket and link counters.
* After the network has shut down, a socket's receive never completes
  (sending fails with "network is stopped"). Close endpoints first:
  `SimNet::shutdown` expects that.
* `Network::shutdown` takes the network by value. `SimNet::shutdown` falls
  back to a snapshot without stopping the workers while something else
  still holds the network.
* A worker spins while a rate-limited link has packets in its queue (one
  core at 1 Gbit/s), and idles at zero otherwise. With the default spin
  budget (50 µs) this buys timing precision that millisecond round trips
  do not need; `RtConfig::spin` of zero saves most of the core (section
  6.8). The cells' CPU figures include it.
