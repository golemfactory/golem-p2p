# Memory per connection: the measurement

Status: as built, 2026-12-16, not yet run. What
`.github/workflows/memory-tuning.yml` measures and how: how little memory
a requestor's connection to a provider can hold, and what each setting
costs in throughput at round trips of 5 to 300 ms. The figures will come
from the workflow's runs (artifact `memory-tuning-merged`: `summary.md`,
`runs.jsonl`, `runs.csv`, `records.jsonl`); this file describes the tool.
Statements about the libraries are marked *source* (file and line at the
revisions `Cargo.lock` pins).

## 1. What runs

The new stack only: golem-p2p, one QUIC connection per pair of nodes
(iroh 1.5.0 of the fork, noq 1.4.0), the VPN's packets in QUIC datagrams
(the datagram carrier of `smoltcp-experiments/src/carrier.rs`), TCP on the
requestor in smoltcp 0.14.0 as released (crates.io, no patch; built with
smoltcp's own feature `assembler-max-segment-count-32`, as
relay-compare's row shipped-014), direct paths only. The provider's VM is
Linux: the kernel's TCP in the VM's namespace behind a TAP device of the
VM's MTU (1220), held by the binary's kernel agent, as in
`docs/ya-relay-comparison.md`, section 10.

* `smoltcp-experiments mem-run` (`src/mem/run.rs`): the requestor. One
  endpoint, one smoltcp interface, a QUIC connection to each of `--peers`
  providers. Its settings are those of a `sim` scenario (`--set`): `[tcp]`
  and `[carrier]` for its stack, `[quic]` for its endpoint. It prints one
  JSON record per run.
* `smoltcp-experiments mem-host` (`src/mem/host.rs`): providers, up to
  1000 endpoints in one process, each with its own node ID and UDP
  socket; provider 1's VM through the kernel agent (`--kernel-agent`),
  the others' a smoltcp stand-in in that process. The workflow runs one.
* `smoltcp-experiments mem-check`: the counting allocator against
  allocations of known size (also `cargo test -p alloc-count`).
* `harness/memory-tuning/mem_tuning.py`: the driver (`plan`, `run`,
  `merge`). It calls `harness/relay-test/netns.sh` unchanged (the
  requestor in rc-d, the provider in rc-l, the VM in rc-v) and uses
  `relay_compare.py`'s helpers for the VM's agent and its probe, the
  network's counters around each run and the validity rules (section 4).

Steering is in-band: for each step the requestor opens a new QUIC stream
to the provider (as a GSB call does) with one JSON line, the plan, the
start, the stop, and reads one line back; no stream stays open.

The memory is the requestor's own process. The counting allocator
(`smoltcp-experiments/alloc-count`, feature `alloc-count`) gives the live
heap (bytes asked for and not freed) and its peak per phase; beside it
`/proc/self/status` (VmRSS, RssAnon, RssFile, VmHWM, the high-water mark
reset per phase through `/proc/self/clear_refs`), threads, tokio tasks,
descriptors and sockets, and CPU time with the busiest thread's share.
The heap is what the program holds; the resident set what the kernel
keeps in memory for it. They differ most for the TCP buffers: smoltcp's
socket buffers are `vec![0; n]` (*source*:
`smoltcp-experiments/src/router.rs`, `new_socket`), counted in full by
the heap when the socket is made, resident only where touched. The
kernel's UDP socket buffers are per endpoint, not per peer, and in
neither figure.

Instrumentation that would hold memory per connection is off: the
carrier's per-millisecond sampling of its datagram counters
(`NodeShared::without_wait_samples`), smoltcp-experiments' packet sniffer
and per-second series (`run.sniffer`, `run.series`).

## 2. The run

Both ends build the same scenario from the requestor's plan (`Workload`,
`src/mem/mod.rs`): node 0 the requestor, node 1 the provider, a TCP
connection for requests ("rr") and one per bulk transfer. Steps before
the clock starts, each read after a pause: `start`, `bound` (the
endpoint, no peers), `quic` (the QUIC connection, idle), `carrier` (the
stack's datagram readers; the provider has its plan). Phases (seconds;
each phase after the first is read 200 ms before its planned start, so
that the connections it opens fall into it):

| phase | what happens |
|---|---|
| `tcp-idle`, 3 | the rr connection connects and stays idle (QUIC keep-alives only) |
| `light`, 2 | a request of 1 KiB answered with 4 KiB, once a second, to the end |
| `bulk-0`, 30 | a bulk upload on a new TCP connection |
| `gap`, 2 | requests only |
| `bulk-1`, 30 | a bulk download on a new TCP connection |
| `tail`, 3 | requests only |
| `closing` | until every connection has closed |

Then `stack-stopped` (sockets freed), `carrier-closed`, `quic-closed`.
The record's `parts` are differences between them, per peer:
`quic_per_peer` (`bound` to `quic`), `carrier_setup_per_peer`,
`tcp_idle_per_peer` (with `tcp_idle_socket_buffers_per_peer`, the rr
socket's buffers), `light_growth_per_peer`; per bulk phase the heap's peak
growth per connection, the part of it beyond the connection's socket
buffers (queues of the carrier and of QUIC, QUIC's records of packets in
flight) and the resident set's; and `left_after_stack`,
`left_after_carrier`, `left_after_quic` (against `carrier`): what is
still held at each step of the teardown, e.g. what the QUIC connection
keeps after the transfers until it closes.

Losses: the requestor's TCP retransmissions are not counted directly
(the sniffer is off). A lost QUIC datagram is a TCP segment to send
again (`quic.lost_packets` per phase), and so is a datagram QUIC received
and dropped because its datagram receive buffer was full
(`datagram_receive_dropped` of the requestor and of the provider:
datagram frames received less those the carrier read). The VM reports
its own TCP's retransmissions and timeouts (TCP_INFO, the kernel agent).

## 3. Settings

The requestor on the datagram carrier with smoltcp as released: smoltcp
0.14 without congestion control of its own (QUIC's Cubic paces), Nagle
off, delayed ACK 40 ms, the interface's MTU lowered to the largest
datagram (1161, MSS 1121). Each rung of the ladder sets every socket's
receive and send buffer to R, and with it ("matched") QUIC's datagram
send buffer (R, 16 KiB to golem-p2p's default; the carrier waits while
it is full), the stream and connection windows and the send window
(limits for streams only: GSB, not the VPN) and the carrier's queue (R,
16 to 256 KiB). QUIC's datagram receive buffer stays at golem-p2p's
default in every rung: it is a limit, not an allocation, the TCP windows
of the peer's connections keep it from filling (a window of R bytes is
about 1.04 R in datagrams), and a full one drops what arrives (*source*:
`crates/golem-p2p/src/tuning.rs:112-116`).

| name | R |
|---|---|
| 1seg, 2seg | 1121, 2242 bytes (one and two segments) |
| 8k, 16k, 32k, 64k, 128k, 256k | 8 to 256 KiB |
| 512k, 1m, 2m, 4m, 8m | 512 KiB to 8 MiB: a connection's two buffers together 1 to 16 MiB (the grid's rungs) |
| yagna | yagna's sizes: 4 MiB receive buffers, a 512 KiB send budget per peer (`shared-send`: every socket's send buffer that size, their data together within it), QUIC and the carrier at their defaults |

Knobs, each one change from 256k, in no preset (input `settings`):
`256k-quic-default` (QUIC and the queue at their defaults),
`256k-dsend-16k`, `256k-drecv-16k` (QUIC's datagram send or receive
buffer 16 KiB), `256k-queue-4k` (the carrier's queue), `256k-tx-16k` (the
TCP send buffer 16 KiB).

The grid's rungs with smoltcp's own congestion control on, the one change
from the rung (`tcp.cc`): `512k-cubic` to `8m-cubic` and `512k-reno` to
`8m-reno` (preset `grid-cc`). Every other setting has it off: QUIC's
congestion control alone decides what leaves.

The requestor's carrier can pace what it hands to QUIC (`carrier.pace`,
off by default): credit comes at QUIC's congestion window per round trip
of the selected path, the round trip taken as at least `carrier.pace-floor`,
and at most two full datagrams of credit are kept (`carrier.pace-burst`)
beyond what the rate brings in a millisecond. Settings `yagna-pace0`,
`yagna-pace10` and `yagna-pace20` are yagna's sizes with the pacer and a
floor of 0, 10 and 20 ms; they are in no preset. A run's records hold the
pacer's waits and the rate, window and round trip it worked with, per
phase (`phase_records[].pace`); the summary does not show them.

Ceilings beside each rate are computed: the line's goodput (the rate
times 1121 / 1228, the segment's share of the frame on the line) or the
window over the round trip (the receive buffer for downloads, the send
buffer or budget for uploads), whichever is lower.

## 4. Criterion and validity

A run **meets the criterion** when each bulk transfer completed at both
ends, its first byte arrived within 2 s of its start and no gap between
received bytes exceeded 2 s; and the rr connection is alive at the end
(closed in order, no error), was answered, and no answer took over 2 s.

A run **counts** (relay-compare's rules where they apply,
`docs/ya-relay-comparison.md`, section 10): its path was direct at the
start and at the end (1; a run whose connections did not finish in time
misses the criterion instead); the network's check before the
network's runs passed, the round trip within 1 ms and the rate within
-10 % and +5 % (2; a failed check marks all that network's runs); netem
dropped what the loss explains, the router saw no packet longer than the
MTU and nothing was dropped outside the shaping, nor by the VM's device
or on the way into it (3); no busiest thread above 0.9 of a core: the
requestor's in each phase, the provider's over the run, the VM agent's
(4). And this tool's own: the allocator's self-check passed, the provider
answered every step, the VM was the kernel's and its agent did not fail.
A stack's own failure (the carrier's QUIC connection lost) is a result:
the run misses the criterion.

One run per cell; a run that does not count or misses the criterion runs
once more, both are kept, and the summary shows the last that counts
with the attempts beside it. Rule 5 (three runs within 20 % of their
median) does not apply.

## 5. Presets

| preset | jobs | networks | settings | transfers | runs |
|---|---|---|---|---|---|
| `smoke` | 1 | 100 Mbit/s at 5 and 150 ms | 2seg, yagna | 5 s each way | 4 (at most 8) |
| `grid` | 7, one per network | 100 Mbit/s at 0, 5, 20, 36, 90, 150, 300 ms | 512k to 8m (5) | 30 s each way | 35 (at most 70) |
| `grid-cc` | 7, one per network | as `grid` | 512k to 8m with smoltcp's congestion control on: `-cubic` and `-reno` (10) | 30 s each way | 70 (at most 140) |
| `yagna-cc` | 7, one per network | as `grid` | yagna, yagna-cubic (yagna's sizes with smoltcp's Cubic on) | 30 s each way | 14 (at most 28) |
| `real` | 9, one per network | lines whose queue holds at least 1000 frames: 100 Mbit/s at 0, 5, 20, 36, 90, 150, 300 ms; 20 Mbit/s at 40 ms without loss and with 0.1 % | yagna | 30 s each way | 9 (at most 18) |
| `grid-real` | 9, one per network | as `real` | 512k to 8m (5) | 30 s each way | 45 (at most 90) |
| `conns` | 9, one per network | as `real` | `1m-x1`, `1m-x2`, `1m-x4`, `1m-x8`, `1m-x16` | 30 s each way | 45 (at most 90) |
| `conns-512k` | 9, one per network | as `real` | `rx512k-x1` to `rx512k-x16` | 30 s each way | 45 (at most 90) |
| `conns-200k` | 9, one per network | as `real` | `rx200k-tx400k-x1` to `rx200k-tx400k-x16` | 30 s each way | 45 (at most 90) |

At 0 ms the line has no delay and the shaper's queue is its least, two
frames (`netns.sh`: one bandwidth-delay product, at least two frames):
a line that holds almost nothing, not a local network with its own
queues. The ceiling there is the line's goodput.

Settings `1m-xN` open N connections to the provider at once in each bulk
phase (`mem-run --bulk-conns N`): N uploads, then N downloads. Each
connection has its own receive buffer of 1 MiB; all of them share one send
budget of 1 MiB (`tcp.buffers = "shared-send"`), so a connection that
sends keeps at most 1 MiB / N waiting. Every socket's send buffer is still
allocated at the budget's size. A direction's figures are the connections'
together: their rates added, the longest gap of any, the criterion of
all; the slowest and the fastest connection are shown beside them. The
upload ceiling is the budget over the round trip, the download ceiling N
receive buffers over it. Settings `rx512k-xN` are the same with receive
buffers of 512 KiB. Settings `rx200k-tx400k-xN` have receive buffers of
200 KiB and a send budget of 400 KiB. A phase's rate counts all the bytes of its transfers
as the phase's; data queued on the way arrives after the senders stop, so
the summary also gives the bytes over the time their delivery took.

A network is RATE/RTT/LOSS, or RATE/RTT/LOSS/qN for a queue of at least
N frames. The shaper's queue is one bandwidth-delay product, so without
qN a short line holds little (62.5 kB at 5 ms, two frames at 0 ms) and
drops a burst at once: low delay together with loss, which devices rarely
show. A device's queue does not shrink with the round trip; a network
card keeps 1000 frames by default. With q1000 the queue is 1.5 MB on
every line up to about 120 ms at 100 Mbit/s (longer lines keep their
bandwidth-delay product), so a short line delays a burst as a local
network does. Preset `real` uses such lines, and a poor wireless link as
20 Mbit/s at 40 ms, without loss and with 0.1 %.

`mem_tuning.py plan` prints each job's runs and minutes. Inputs
`settings`, `nets` and `duration` replace the preset's; `nets` takes any
RATE/RTT/LOSS, e.g. 500 Mbit/s.

## 6. Many peers (a later step)

The tool already holds many: `mem-run --peers N` connects to N providers
(`--parallel` at a time, recording each connection's setup), `mem-host
--endpoints K` holds K providers in one process, each with a stand-in VM
(`--standin-buffer`), and `--bulk mixed:20s --bulk-peers 4` runs bulk on
a handful while every provider's rr connection sends its requests. The
record already has the totals per step and phase, the parts per peer,
threads, tasks, descriptors and CPU. What a preset would add: a job per
setting (2 or 3: the smallest that met the criterion, one in the middle,
yagna's) running 1, 50, 100, 200 and 300 providers on one network, the
providers in ceil(N / 50) mem-host processes in rc-l (stand-in VMs: one
kernel VM cannot be shared by hundreds of providers), phases of 20 s
idle, 20 s light, 20 s bulk on four providers and 5 s tail, and a
summary table per setting with N as the columns.

## 7. Where the knobs are set

| knob | when | source |
|---|---|---|
| smoltcp socket receive and send buffer | per TCP connection at its creation; never after (the window scale comes from the receive buffer then) | smoltcp 0.14.0 `src/socket/tcp.rs:572`, `:608`, `:924` |
| smoltcp ACK delay, Nagle, congestion control, keep-alive, timeout | per TCP connection, at any time | `tcp.rs:805`, `:821`, `:665`, `:844`, `:798` |
| smoltcp out-of-order ranges kept | compile time (a feature, 4 by default) | `src/storage/assembler.rs:98`; `Cargo.toml` features `assembler-max-segment-count-*` |
| QUIC stream and connection receive windows, send window, congestion controller, datagram send and receive buffers, MTU | per endpoint, at bind (`TransportTuning`) | golem-p2p `crates/golem-p2p/src/tuning.rs:77-132`, `:176`; `endpoint.rs:587-594` |
| the same per connection | at open in iroh (`ConnectOptions::with_transport_config`; `Incoming::accept_with` for the accepting side); golem-p2p's `connect` and accept loop do not pass one | iroh `src/endpoint.rs:1106`, `:1798-1815`, `src/endpoint/connection.rs:165`; golem-p2p `endpoint.rs:1187`, `:1288` |
| connection receive window, send window, concurrent streams | per connection, at any time (through `Connection::iroh_connection`) | iroh `src/endpoint/connection.rs:1129-1148`; noq 1.4.0 `src/connection.rs:912-933`; golem-p2p `endpoint.rs:2354` |
| keep-alive and idle timeout of a path | per connection and path, at any time | noq-proto 1.4.0 `src/connection/mod.rs:872`, `:923`; iroh's defaults 5 s and 15 s, `src/socket.rs:109`, `:117` |
| the carrier's queue | per pair and direction (smoltcp-experiments' carrier; yagna's carrier has its own) | `smoltcp-experiments/src/scenario.rs`, `CarrierConfig::limit` |
