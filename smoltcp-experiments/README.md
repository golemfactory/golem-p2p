# smoltcp-experiments

Throughput experiments with a user-space TCP stack,
[smoltcp](https://github.com/smoltcp-rs/smoltcp) 0.14 (the crates.io
release 0.14.0, pinned in `Cargo.toml`; the measurement builds patch a copy
of it, `patches/`), whose IP packets are carried by golem-p2p. Not part of
the library and not published.

Each run of `local`, `listen` and `dial` sets up two smoltcp interfaces
(`Medium::Ip`, one IPv4 address each, `10.0.0.1` for the dialer and
`10.0.0.2` for the listener), opens TCP connections between them, moves data
one way and prints the result. `sim` runs a whole scenario instead: several
nodes on a simulated network, each with one smoltcp interface, and TCP
transfers between them (section [`sim`](#sim-a-scenario-on-a-simulated-network)).

## Carriers

* `stream`: every IP packet, with a 4-byte length prefix, on **one**
  golem-p2p bidirectional stream; each direction of the stream carries the
  packets of one stack. TCP runs inside QUIC: reliable over reliable.
* `raw`: no smoltcp. The same workload written straight to golem-p2p
  streams, one stream per connection. This is the baseline.
* `pipe` (the `local` command): as `stream`, but both stacks run in one
  process and the packets cross an in-memory pipe, optionally with a one-way
  delay. No golem-p2p.
* `router` (`listen` and `dial`): the stacks and carriers of `sim` (its
  stream, stream-drop and datagram carriers, smoltcp 0.14 or 0.8.1 per end,
  a poll tick, buffer budgets) on the golem-p2p connection of the two
  processes, set with `sim`'s scenario keys (`--set`; see below).

## How the stacks are driven

Nothing is dropped between the two stacks. Between each stack and its
carrier there is a queue per direction (`--queue`, 256 KiB by default).
When the outgoing queue is full, the stack's device refuses transmit tokens,
so smoltcp keeps the data in its socket buffers and sends it later; the
carrier task writes the queue to the stream (or pipe) and wakes the stack
when there is room again. The reader task stops reading the stream while
the incoming queue is full, so the carrier's own flow control pushes back
on the other end. Memory stays bounded: socket buffers plus two queues per
end.

Each stack is one task. It processes every packet that arrived, lets the
workload move data into and out of the sockets, then sends; while that
makes progress it goes round again at once (yielding to the runtime when
its cooperative budget is used up). Otherwise it sleeps until a packet
arrives, the outgoing queue drains (if the device refused a token), smoltcp's
next timer (`Interface::poll_delay`: delayed ACK, retransmission) is due,
or a sender's deadline passes. It never spins and adds no delay of its own.

The runtime has one worker thread by default (`--threads`): on loopback,
more threads mainly add cross-thread wakeups and cost more CPU per byte.

TCP settings: congestion control `none` by default (`--cc reno|cubic`),
Nagle on and delayed ACK 10 ms (smoltcp's defaults, `--nagle off`,
`--ack-delay off`), window scaling as smoltcp derives it from the receive
buffer (shift = bits of the buffer size - 16), no timestamps, minimum RTO
1 s (smoltcp's constant). MSS = MTU - 40. smoltcp's receiver sends one SACK
block with each ACK when it holds data out of order, but its sender does not
use SACK: after three duplicate ACKs it resends the first unacknowledged
segment, and after a retransmission timeout everything from there on.

## Commands

### `local`: both ends in one process

    cargo run --release -p smoltcp-experiments -- local \
        --duration 10s --mtu 1500 --buffer 4MiB --delay 18ms

`--verify` sends a known pattern and checks every byte at the receiver.
`cargo test -p smoltcp-experiments` runs such transfers (several MTUs,
buffers, delays and connections) and fails if a byte is wrong or missing.

### `listen` and `dial`: two processes over golem-p2p

The listener prints a `ready` line (JSON) with its node record and keeps the
latest record in `--record-file`. The dialer is given that record
(`--peer-record HEX` or `--peer-record @FILE`), so no directory is needed;
with a directory, use `--directory URL` on both and `--to NODE_ID` on the
dialer. Each process uses a fresh, throwaway identity that is never
written to disk, unless `--key` gives it one (see below).

On one machine (loopback, no relay, direct UDP only):

    B=target/release/smoltcp-experiments
    $B listen --bind 127.0.0.1:0 --record-file listener.record &
    $B dial --bind 127.0.0.1:0 --peer-record @listener.record \
        --carrier stream --mtu 1500 --buffer 4MiB --direction both

Between two machines, both with the same relay (it coordinates hole
punching and carries the traffic until a direct path exists):

    RELAY='https://relay.example:443,quic=7842'
    # on the listening machine
    $B listen --relay "$RELAY" --record-file listener.record --duration 240m
    # on the dialing machine, with listener.record copied over
    $B dial --relay "$RELAY" --peer-record @listener.record --require-direct \
        --carrier stream --mtu 9000 --buffer 4MiB --cc none \
        --direction both --duration 12s --amount 256MiB --repeat 3

The dialer waits up to `--direct-timeout` (20 s) for a direct path, then runs
anyway and reports the path, or fails with `--require-direct`. If the dialing
machine has a firewall that drops unsolicited UDP, bind it to a port the
firewall leaves open (`--bind 0.0.0.0:PORT`): a peer behind a NAT that
changes its source port can only be reached that way.

A listener serves one run at a time and refuses a second dialer while busy.
Both ends exchange their results over a control stream, so the dialer prints
complete results, including the listener's CPU time.

For a fixed set of runs between two machines, open to no one else (as in
`.github/workflows/relay-test.yml`):

    W=(--quic-stream-window 32MiB --quic-conn-window 32MiB --quic-send-window 64MiB)
    $B keygen --out dialer.key        # on the dialing machine; prints its node ID
    $B listen --relay "$RELAY" "${W[@]}" --record-file listener.record \
        --runs 2 --accept-from NODE_ID --duration 420s
    $B dial --relay "$RELAY" "${W[@]}" --key dialer.key --peer-record @listener.record \
        --carrier raw,stream --buffer 32MiB --duration 15s --relay-amount 16MiB

`keygen` writes a new secret key to a file that must not exist (mode 0600);
`--key` gives a node that identity instead of a temporary one.
`--accept-from` makes the listener refuse streams of any other node, and
`--runs N` ends it after N runs: exit code 0 if all of them completed at
both ends, 3 if not or if fewer came before `--duration`. Several carriers
(`--carrier raw,stream`) make the dialer run each in turn on the same
connection. `--relay-only` (on both ends) uses the relays only, no direct
UDP. `--relay-amount` caps the amount of a run that does not start on a
direct path, so that a shared relay carries a bounded amount.

`--requests` measures request latency beside the workload: the dialer
opens a new stream per request, as yagna's golem-p2p branch does for each
GSB call, writes `--request-size` bytes (100) and finishes it, and the
listener answers with `--response-size` bytes (1000). One request at a
time, a new one every `--request-interval` (20ms), or at once if the
answer came later. With `--conns 0` there is no workload, only the
requests. `ya-relay-measure` makes the same measurement for yagna's old
network library (`docs/ya-relay-comparison.md`).

`--carrier router` runs the TCP connections of the scenario of a pair
with `sim`'s stacks and carriers (`src/routed.rs`): node 0 is the dialer,
node 1 the listener, and one bulk transfer of `--conns` connections whose
client is the dialer, for `--duration`, in `--direction`. `--set KEY=VALUE`
(repeatable) takes the `[tcp]`, `[carrier]`, `[run]` and `node.N.tcp` keys
of a scenario (section [Scenario format](#scenario-format)); the other TCP
options (`--mtu`, `--buffer`, ...) do not apply to it, and the QUIC
settings and threads are the processes' own. A node may have its own
`node.N.tcp.mtu`: each end's interface keeps it (within the largest
datagram, with datagrams), and each end's segments fit the smaller of its
own and the peer's MSS. The VPN as yagna's `golem-p2p` branch ships it,
against a VM that runs smoltcp 0.14 with Cubic and has the VPN interface
ya-runtime-vm gives a VM, an IP MTU of 1220:

    $B dial --bind 127.0.0.1:0 --peer-record @listener.record \
        --carrier router --conns 5 --direction download --duration 30s \
        --set carrier.kind=stream-drop --set tcp.stack=0.8.1 --set tcp.cc=none \
        --set tcp.mtu=1386 --set tcp.nagle=false --set tcp.ack-delay=40ms \
        --set tcp.poll-tick=250ms --set tcp.buffers=shared-send \
        --set tcp.budget=512KiB --set tcp.rx-buffer=4MiB \
        --set node.1.tcp.stack=0.14 --set node.1.tcp.cc=cubic \
        --set node.1.tcp.buffers=own --set node.1.tcp.poll-tick=off \
        --set node.1.tcp.mtu=1220

Each end starts its stack on its own clock, the listener before it
accepts the run, the dialer when it is accepted, and both stop once both
are done (or `run.grace`, 10 s, after the transfer's end). The report has,
per connection, when it was established, the receiver's first and last
byte, its longest gap without data (`stall_max_ms`) and the bytes it read
in each second (`per_second`), and `router`: each end's settings, loop,
lanes (with the packets a stream-drop queue dropped) and carriers.
`ya-relay-measure/vpn_compare.py` runs it beside yagna's old VPN stack.

`--quic-stream-window`, `--quic-conn-window` and `--quic-send-window` set
the endpoint's QUIC windows (golem-p2p's `TransportTuning`; the receiving
end's receive windows and the sending end's send window limit a transfer,
so give both ends the same). With the noq-proto 1.4.0 of `Cargo.lock` a
stream window above about 2 MiB can close the connection
(`docs/simulated-network.md`, section 5); larger windows need the patched
build (`patches/README.md`, or `harness/relay-test/build.sh patched`).

## Output

One JSON line per run on stdout, one human-readable line per run on stderr.
The main fields:

* `carrier`, `direction`, `connections`, `duration_s`, `amount`, `label`, `tcp`
  (the settings above);
* `conns`: per connection, bytes, seconds and MiB/s and Gbit/s at the
  receiver, and what the stack's packets show (`sender_tcp`,
  `receiver_tcp`: segments, retransmissions, largest data in flight,
  largest window the peer advertised, zero windows);
* `total`: all connections, from the receiver's first byte to its last,
  and the steady rate (`steady_mib_s`, `steady_gbit_s`) over the second
  half of that time; `ttfb_ms`, the receiver's first byte from its start of
  the run;
* `link`: per end, packets and bytes on the carrier, refused transmit tokens,
  largest queue depths, polls, waits and the poll loop's busy and idle time;
* `cpu`: per end, user and system seconds, the average cores used, and the
  cores the busiest thread used (`busiest_thread`);
* `quic` and `quic_listener` (`dial` only): each end's QUIC counters over
  the run: RTT and congestion window of the selected path, packets sent and
  lost, UDP bytes;
* `path` (`dial` only): whether the path was direct or relayed at the start
  and the end, the time to bind the endpoint and then to connect
  (`bind_ms`, `connect_ms`), and QUIC's RTT when the run started (`rtt_ms`);
* `memory` (`dial` only): each end's peak and current resident memory at
  the end of the run (`peak_kib`, `rss_kib`; a process's peak covers its
  whole life);
* `socket_drops` (`dial` only): datagrams the kernel dropped on each end's
  UDP sockets during the run (Linux, `/proc/net/udp`);
* `router` (the router carrier): the `--set` settings and each end's node;
* `requests` (with `--requests`): requests sent and answered, errors, and
  the answer times (min, p50, p90, p99, max, mean, milliseconds);
* `complete` and `error`.

The exit code is 0 when every run completed, 3 when a run was incomplete and
1 on an error.

The congestion window of a smoltcp socket is not public; the largest data in
flight stands in for it.

## `sim`: a scenario on a simulated network

    cargo run --release -p smoltcp-experiments -- sim \
        --scenario smoltcp-experiments/scenarios/mixed.toml

runs every node of a scenario in this process. Each node is a golem-p2p
endpoint bound on one host of a network simulated by
[global-net-simulator](https://github.com/scx1332/global-net-simulator)
through `golem-p2p-sim` (links with rate, queue, delay, jitter and loss, in
real time; see `docs/simulated-network.md`), and has **one** smoltcp
interface with one IPv4 address. The routing step sends each IP packet to
the node owning its destination address, over the golem-p2p connection of
the pair, by the scenario's carrier. The scenario lists TCP transfers between
the nodes; each runs one or more TCP connections, and the run reports every
connection, every pair and the whole process.

Run the commands from the repository root (scenario files name other files
relative to themselves).

### Carriers

One carrier per pair of nodes (per *lane*, see `lanes`), created on demand by
the first packet either node sends to the other.

* `stream`: every IP packet with a 4-byte length prefix on one bidirectional
  QUIC stream of the pair. Between the stack and the stream there is a queue
  per direction (`carrier.queue`, 256 KiB by default); while it is full, the
  stack's device refuses transmit tokens, so smoltcp keeps the data in its
  socket buffers. Nothing is dropped. The writer takes everything queued
  and writes it to the stream as one chunk (one chunk per packet makes
  QUIC's send buffer slow with large windows; see the results document).
* `stream-drop`: the same stream, but the queue drops the newest packet when
  it is full (`carrier.queue`, 1024 packets by default) and the stack is
  never refused. TCP sees those drops as loss.
* `datagram`: every IP packet in one unreliable QUIC datagram, on the
  connection iroh exposes (golem-p2p has no datagram API of its own;
  `Connection::iroh_connection` gives access). A datagram must fit into one
  QUIC packet: the interface MTU is set one byte below the largest datagram
  the connection accepts at QUIC's initial path MTU (1200 bytes of UDP
  payload), 1161 bytes on the simulator, so the MSS is 1121. Path MTU
  discovery may raise the limit later, but black-hole detection may lower it
  again to that floor, never below, so no packet the stack sends is too
  large; a packet that still is (`too_large`) is dropped and counted. (The
  byte less: when black-hole detection lowers the limit, noq-proto drops
  every queued datagram that is not strictly smaller than the new limit,
  which would be every full-size one.) Datagrams wait for room
  in QUIC's datagram send buffer (1 MiB), so the queue in front of it pushes
  back on the stack as for `stream`. QUIC does not retransmit datagrams and
  drops the oldest received ones when its receive buffer (1.25 MB) is full;
  TCP repairs all loss. QUIC's congestion control applies to datagrams too.
* `datagram-drop`: the same datagrams without waiting. A packet that finds
  `carrier.queue` packets handed to QUIC and not yet sent (64 by default; a
  byte limit counts packets of the MTU), or no room for itself in QUIC's
  datagram send buffer, is dropped, as by a device queue, and the stack is
  never refused. TCP sees those drops as loss. With the default send
  buffer (1 MiB) a limit above about 880 packets of 1 161 bytes is never
  reached: the full buffer drops first.

Settings of the datagram carriers (`docs/datagram-carrier.md` measures
them):

* `carrier.mtu = "initial"` (the default) sizes the interface as above;
  `"path"` waits after the handshake until QUIC's path MTU discovery has
  settled (no change for 1 s or ten round trips, at most 20 s) and sets the
  MTU one byte below the largest datagram then accepted. Black-hole
  detection can later lower QUIC's limit below that MTU.
* `carrier.oversized = "drop"` (the default) drops a packet larger than the
  current datagram limit (`too_large`); `"stream"` sends it on a QUIC stream
  of the same connection instead (length-prefixed, opened on demand,
  `streamed`), so that TCP's segments still arrive after the limit fell. A
  send QUIC refuses as too large because the limit fell while the packet
  waited for room is counted in `mtu_falls` and handled the same way.
* `carrier.read-rate = "200mbit"`: the receiving carrier reads datagrams
  from QUIC no faster than this, a slow consumer, so that QUIC's receive
  buffer (`quic.datagram-receive-buffer`) fills and drops.
* `network.mtu` sets the links' IP MTU (larger packets are dropped,
  `mtu_exceeded`), `network.mtu-step = { at = "8s", mtu = 1400 }` (`pair`
  only) changes it during the run, counted from the start of the
  simulator.

Both datagram carriers sample their counters every millisecond and report
how long the packets waited: in the carrier (its queue, and the writer
waiting for room in QUIC's send buffer) and in QUIC's send buffer until
QUIC sent them in a DATAGRAM frame (`datagram_wait` of each carrier, see
Output).

With `carrier.lanes = N` (stream carriers only) each pair has N streams, and
a TCP connection's stream is fixed by its position among the pair's
connections (round robin); `lanes = "per-connection"` gives every TCP
connection its own stream.

Both nodes may open a lane's stream at the same moment. The stream opened by
the node with the lower index then carries the lane both ways: each node
sends on that one and finishes the other. With `run.preconnect` (the
default) every pair with a transfer is connected (QUIC handshake, the lower
index dials) before the clock starts, which also avoids two connections per
pair; the datagram carrier always does this, to learn the datagram size.

### Inside a node

The node's sockets are kept in one smoltcp `SocketSet` per peer and lane, and
each set is polled with a device that writes to that peer's carrier: smoltcp
asks the device for a transmit token before it builds a packet, so a single
device could not refuse by destination; this way a full carrier to one peer
stops only the connections to that peer. Packets arriving from a peer are
processed with that peer's set. Server sockets listen in the set of the
client the scenario says will connect.

All nodes share one tokio runtime (`run.threads`, 4 by default; the global
`--threads` overrides it); each node's stack is one task, driven as described
above. The simulator runs on its own threads (`network.workers`, 2).

### Two versions of smoltcp

A `sim` node runs smoltcp 0.14 (the default) or smoltcp 0.8.1 (`tcp.stack =
"0.8.1"`, or `tcp-stack` of one `[[node]]`, so that a 0.14 node can talk to a
0.8.1 node; `local`, `listen` and `dial` run 0.14 only). 0.8.1 is the
crates.io package `ya-smoltcp` 0.1.0, the fork yagna's VPN links (0.8.1 with
one fix in the reassembly iterator), linked into the same binary under the
name `smoltcp_081`. `docs/smoltcp-versions.md`
compares the two.

smoltcp 0.8.1's `Interface` owns its device and its sockets, so a 0.8.1 node
has one interface per peer and lane, which keeps back-pressure per peer as
above. The loop and the workload are the same code for both versions
(`router.rs`, over a small trait; `router081.rs` implements it for 0.8.1):
each round takes in every packet that arrived, then lets the workload move
data, then sends. 0.8.1 has one `poll` that does both; for the first step it
is polled with a device that hands out the packets and the reply token that
comes with each, and refuses every other transmit token. 0.8.1 has no
congestion control: a scenario with `tcp.cc` other than `none` on a 0.8.1
node is refused (a `[[node]]`'s `tcp-cc` sets one node apart), as are the
settings of the patched 0.14 build (`patches/`). 0.8.1 receives each packet in a mutable buffer, so the node
copies it once.

### Linux's TCP as a node

`tcp.stack = "kernel"` (or `tcp-stack = "kernel"` of one `[[node]]`) runs
the Linux kernel's TCP instead of smoltcp on that node: the run's
connections are ordinary kernel sockets, and their IP packets cross a TUN
device. It needs Linux, a build with the `kernel` feature (off by default)
and network namespaces made by `kernel-netns.sh`; a build without the
feature refuses such a scenario with a message saying so.

    cargo build --release -p smoltcp-experiments --features kernel
    export GP2PK_DIR=$PWD/gp2pk TMPDIR=...   # a directory for the agents
    smoltcp-experiments/kernel-netns.sh up 2 \
        --bin target/release/smoltcp-experiments --cpus 0,2,4,6,8,10,12,14
    target/release/smoltcp-experiments sim \
        --scenario smoltcp-experiments/scenarios/pair.toml --set tcp.stack=kernel
    smoltcp-experiments/kernel-netns.sh down

`kernel-netns.sh` is the only part that needs root (it uses `sudo`; the
tool never does). `up N` makes the namespaces `gp2pk0` to `gp2pkN-1`. In
namespace K it makes a persistent TUN device `gp2pkK` (in the namespace,
owned by the calling user, without packet information or virtio header,
no offloads), gives it node K's default address (`10.99.0.K+1/16`) and
brings it up, turns IPv6 off and sets `net.ipv4.tcp_no_metrics_save = 1`
(each run starts without what earlier connections left); nothing else
differs from the kernel's defaults. Then it starts `smoltcp-experiments
kernel-agent` in the namespace as the calling user. The agent finds its
device through netlink (`ip -d -j link show`) and `/proc/net/dev`, never
sysfs, whose `/sys/class/net` lists the namespace of whoever mounted it:
so it may join the namespace with `nsenter --net` alone, as the shaped
network of `harness/relay-test` starts it. At its start it logs its user
and namespaces and opens its device once; if it cannot, it exits before
it listens. `set K|all KEY=VALUE`
changes the device's MTU, its queue length (`txqueuelen`), its queue
discipline (`qdisc`: built in or already loaded; the script never loads a
module), `tcp_rmem`, `tcp_wmem` and the congestion control (one the kernel
has); `set all defaults` restores what `up` found. `down` stops the
agents, deletes the devices and namespaces, and shows that none is left.

A run with kernel nodes, for each of them:

1. `sim` connects to the agent's Unix socket in `$GP2PK_DIR` and sends the
   node's plan (address, MTU, its connections, Nagle, and the congestion
   control of `tcp.cc` or `tcp-cc`: `reno` or `cubic`; `none`, the
   default, leaves the namespace's own, Cubic unless `set cc=` changed it);
2. the agent checks the device's MTU (a smaller one is an error; with a
   larger one the sockets' MSS is clamped to the run's MTU, so a datagram
   carrier works on a device of 1500) and address, listens on the servers'
   ports, opens the TUN device (the device exists, is up and has its
   address before any process attaches to it; the agent attaches after its
   listeners exist), and passes the descriptor to `sim` (`SCM_RIGHTS`),
   closing its own copy;
3. at the start the agent runs the workload (the same bulk and request
   semantics as a smoltcp node; with `run.verify` every byte is checked)
   on tokio sockets in its own process and reports the bytes received
   every 10 ms; `sim` moves the packets between the descriptor and the
   carriers: a packet read from the device goes to the node owning its
   destination address, on the lane of its connection, and packets from
   the carriers are written to the device. With a carrier that pushes back
   (`stream`, `datagram`), a packet that finds its queue full is held and
   the device is not read until there is room: the back-pressure is per
   device, not per peer. Between the packets it writes, `sim` reads what
   the kernel sent in answer;
4. a sender stops writing at the end of its transfer, waits until its
   socket's send queue is empty (the kernel's figures are taken then),
   closes its side and waits for the FIN to be acknowledged; a receiver
   reads to the end. Sockets still open at the stop are reset.

A kernel connection reports what a smoltcp one does (the packets are read at
the device as for smoltcp: retransmissions are counted, but not classified
as fast or timeout, and no RTO is emulated) and adds the kernel's own
figures, `sender_kernel` and `receiver_kernel`: TCP_INFO from sock_diag
(retransmissions, timeouts and their time, D-SACK duplicates, reordering,
congestion control, congestion window, RTT, delivery and pacing rate, the
time limited by the receive window and by the send buffer, windows,
autotuned buffers), sampled every `run.sample` for maxima and a `series`.
The node's `kernel` field has the agent's report: the device's settings,
the namespace's TCP settings, the difference of `/proc/net/netstat` and
`/proc/net/snmp` over the run (e.g. `TcpExt.TCPLossProbes`,
`TcpExt.TCPSpuriousRTOs`), the device's counters (`tx_dropped`: packets the
device dropped because its queue was full) and the queue discipline's,
the agent's CPU time and memory, and `pump`, the packets `sim` moved and
how long it held the device. `cpu.agents_cpu_s` and
`cpu.cpu_s_per_gib_with_agents` add the agents to the process's CPU time;
the kernel's work for the packets `sim` writes into a device is already in
`sim`'s.

Ports: with a kernel node, client ports start at a random number per run,
so a new run does not meet the previous run's connections in TIME_WAIT.

**The far end of `listen`.** The router carrier's listener can have a
kernel node too: `listen --kernel-agent SOCKET` and, from the dialer,
`--set node.1.tcp.stack='"kernel"'` (node 0, the dialer, cannot be one).
The listener hands the run's plan to the agent at `SOCKET` and moves the
packets as `sim` does; both ends draw the client ports from the run's
seed. An agent on a TAP device (`kernel-agent --device` names a TAP
device, which `ip tuntap add ... mode tap` makes; the agent tells TUN
from TAP itself) works the same way: the node puts the 14-byte Ethernet
header on what it writes (to the device's address, from a fixed address
of its own), takes it off what it reads, and answers the kernel's
address resolution for the run's other addresses. The shaped network of
`harness/relay-test` uses this for the VM of its VPN rows
(`docs/ya-relay-comparison.md`, section 10), where the agent serves
`ya-relay-measure`'s listener as well (`--vm-agent`; it then takes
whatever client port the requestor's stack picks, `accept_any`).

`tcp.poll-tick` (both versions) replaces smoltcp's timers by a fixed tick:
the stack is polled when packets arrive or the workload moves data, and
every tick, as yagna's VPN does (250 ms), so a retransmission or a delayed
ACK waits for the next packet or tick.

### Scenario format

TOML. Every value has a default except `[network]` and at least one
`[[transfer]]`. Sizes are bytes or take units (`"4MiB"`, `"1250kB"`),
durations take units (`"45ms"`, `"22500us"`), loss is a percentage.

```toml
description = "free text"

[network]
topology = "pair"     # "pair" (hosts a, b), "dumbbell" (c1.., s1.. across
                      # one bottleneck), "star" (h1.. each on its own link)
# file = "net.toml"   # or a topology in the simulator's own format
delay = "45ms"        # one-way delay of the link / bottleneck / each access link
rate = "1gbit"        # or "unlimited"
queue = "4MiB"        # drop-tail queue limit: "1000p", "4MiB" or "50ms"
loss = "0.1%"         # or { model = "gilbert-elliott", p = "0.01%", r = "10%" }
jitter = "0ms"
hosts = 2             # star; dumbbell: clients = 1, servers = 1
workers = 2           # simulator threads
spin-us = 0           # simulator spin before a packet is due (0: sleep only)
mtu = 1500            # IP MTU of the links
# mtu-step = { at = "8s", mtu = 1400 }   # pair: the MTU changes at 8 s

[tcp]                 # all nodes
stack = "0.14"        # "0.14", "0.8.1" (smoltcp) or "kernel" (Linux)
mtu = 1500            # IP MTU (MSS = MTU - 40); datagram carrier: lowered
buffer = "4MiB"       # receive and transmit buffer of every socket
# rx-buffer, tx-buffer to set them separately
cc = "none"           # "none", "reno", "cubic" (0.14 and kernel)
nagle = true
ack-delay = "10ms"    # or "off"
# poll-tick = "250ms" # poll on packets and this tick, not smoltcp's timers
                      # ("off", the default: smoltcp's timers)
checksums = true
# sack-recovery = true  # the patched build only (patches/); kernel nodes ignore it
# min-rto = "200ms"     # the patched build only: smoltcp's minimum RTO (ditto)
buffers = "own"       # smoltcp nodes: how the sockets to one peer share memory:
                      # "own" (each its buffer), "split" (budget / connections
                      # of the pair), "shared-send" (each socket keeps at most
                      # max(budget-floor, budget / n) unacknowledged, n the
                      # connections with data to send; receive buffers of
                      # the budget, or of rx-buffer if set), "shared" (also the
                      # receive window: unread data plus the window within
                      # the share of the receiving connections; smoltcp with
                      # the receive-limit patch, patches/)
# budget = "8MiB"     # per pair and node, for every arrangement but "own"
budget-floor = "4KiB" # the least share

[carrier]
kind = "stream"       # "stream", "stream-drop", "datagram", "datagram-drop"
queue = "256KiB"      # per pair and direction: bytes or packets ("1024p")
lanes = 1             # streams per pair, or "per-connection"
mtu = "initial"       # datagram carriers: or "path"
oversized = "drop"    # datagram carriers: or "stream"
# read-rate = "200mbit" # datagram carriers: a slow reader

[quic]                # golem-p2p TransportTuning of all nodes
stream-window = "1250kB"
conn-window = "16MiB"   # default: no connection limit
send-window = "10MB"
cc = "cubic"            # "cubic", "new-reno", "bbr"
initial-window = 12000
datagram-send-buffer = "1MiB"        # QUIC's datagram buffers
datagram-receive-buffer = "1250000"
initial-mtu = 1200      # QUIC's MTU: the first, the least (also turns
min-mtu = 1200          # black-hole detection off up to this size) and
mtu-upper-bound = 1452  # the most path MTU discovery tries

[run]
threads = 4           # tokio worker threads
steady-from = 0.5     # steady rate: from this fraction of a transfer to its end
grace = "30s"         # how long past the last transfer's end to wait
verify = false        # send a known pattern and check every byte
sample = "100ms"      # sampling of the received bytes
stall = "200ms"       # gaps without data longer than this are stalls
preconnect = true
series = false        # record the run second by second (`series`)
sniffer = true        # classify the TCP packets (off: no TCP counters)

[[node]]              # default: one node per host, named after it
name = "requestor"
host = "h1"           # default: the name
addr = "10.99.0.1"    # default: 10.99.0.<position + 1>
quic = { stream-window = "16MiB" }   # over [quic] for this node
tcp-buffer = "8MiB"                  # over [tcp] for this node's sockets
tcp-stack = "0.8.1"                  # over tcp.stack for this node
tcp-cc = "none"                      # over tcp.cc for this node
tcp = { poll-tick = "off" }          # any [tcp] key over [tcp] for this node
                                     # (before tcp-buffer, tcp-stack, tcp-cc)

[[transfer]]
name = "upload"       # default "client->server"
client = "requestor"  # connects
server = "p1"         # listens
kind = "bulk"         # or "requests", or "idle" (open, no data, closed at the end)
direction = "upload"  # bulk: "upload" (the client sends) or "download"
connections = 1       # parallel TCP connections
start = "0s"          # when the client connects
stagger = "0s"        # connection k connects k * stagger after start
duration = "10s"      # how long data is sent or requests are made
amount = "256MiB"     # bulk: stop earlier after this much (all connections)
every = "200ms"       # requests: one request every ...
request = 100         # ... of this many bytes, answered with
response = 100        # this many bytes
# read-rate = "200mbit" # bulk: the receiving application reads no faster
                        # until the end (a slow reader; TCP's flow control);
                        # "0": it reads nothing until the end (stalled)
```

`scenarios/` has examples: `pair.toml` (one upload over one link; its nodes
are named, so `--set node.1.tcp-stack=0.8.1` sets the receiver apart),
`mixed.toml` (a requestor uploading to four providers while two of them
exchange data), `fan-out.toml`, `fan-in.toml`, `exchange.toml` and
`interactive.toml` (small requests beside a bulk upload).

Any value can be changed on the command line with `--set KEY=VALUE` (dotted
keys, a number selects an element of a list; the value is read as TOML, or
taken as a string), e.g.

    B=target/release/smoltcp-experiments
    $B sim --scenario smoltcp-experiments/scenarios/pair.toml \
        --set carrier.kind=datagram --set network.loss=0.1% \
        --set quic.cc=bbr --set tcp.cc=reno --set transfer.0.connections=4 \
        --repeat 3 --label datagram-loss

`--repeat N` runs the scenario N times, each on a new simulated network;
`--label` is copied into the output. `--check` only checks the scenario and
the settings and prints it as a run would use it.

### Output

One JSON line per run on stdout and a summary for people on stderr; the exit
code is 3 if a run was not complete or the simulator could not keep up. The
main fields:

* `complete` (every connection delivered everything it sent), `failed` (a
  connection had an error other than data still on its way at the deadline),
  `valid` (the simulator kept up: no overload drops), `mtu`, `datagram` (the
  datagram size per pair);
* `total`: all bulk transfers, steady and average MiB/s, Jain's index over
  connections and over transfers, and `common`: the second half of the time
  in which every bulk connection was there (after the last one joined), the
  MiB/s of all of them then, Jain's index of their rates and the lowest and
  highest rate;
* `transfers`: per transfer, bytes, steady and average MiB/s, Jain's index of
  its connections, retransmissions, timeouts, stalls, MiB/s in each second;
  for requests, the answer time percentiles;
* `connections`: per TCP connection, bytes sent and received, the steady
  rate (from `run.steady-from` of the transfer to its end) and the average
  (from the connect), the time from the connect to the first byte, the
  ramp-up time (until a 0.5 s window reaches 90 % of the steady rate), the
  longest gap without data and the gaps over `run.stall`, and what the
  packets show at both ends (`sender`, `receiver`): segments, retransmitted
  segments and bytes, duplicate ACKs, fast retransmits, fast retransmits
  that never came (`fast_retransmits_missed`), retransmission timeouts,
  out-of-order and duplicate segments received, zero windows,
  largest data in flight (overall and per second), round-trip times of the
  data, and smoltcp's RTO as it computes it; for bulk connections also the
  MiB/s in the first 2 s after the connect, in each second of the run, and
  the time from the connect until a 1 s window gave the connection half of
  its fair share (`fair_share_s`: the bulk connections' rate in that window
  over the number that were there all of it);
* `pairs`: per node and peer, QUIC's view of the connection (RTT, congestion
  window, packets sent and lost; RTT and window sampled during the run),
  DATAGRAM frames sent and received, the datagrams dropped (`unsent`: QUIC's
  send buffer dropped them or still held them at the end; `lost`: sent but
  not received by the peer's QUIC; `receiver`: dropped from the peer's full
  receive buffer or still there at the end; `discarded`: read but empty or
  larger than the MTU), and the carrier of each lane (packets, queue
  high-water marks, drops, packets too large for a datagram, packets
  `datagram-drop` dropped (`send_dropped`), and for the datagram carriers
  `datagram_wait`: the samples, and per queue (`carrier`, `quic`) the
  packets with a measured wait, those still waiting at the end and the
  mean, median, 90th and 99th percentile and largest wait, to the
  millisecond; also the most and mean packets QUIC held unsent and the
  least room it reported);
* `nodes`: per node, its smoltcp version (`tcp_stack`), socket buffer
  bytes allocated and how much of them was in memory (Linux
  `/proc/self/pagemap`): right after each socket was made (summed), the
  most in any second and at the end (`buffers_resident_*`), the most data
  the sockets held at once (`held_max`: unacknowledged plus unread, every
  round of the loop), the poll loop's busy and idle time (busy includes the
  time the task waited for a worker thread), and per lane the packets,
  refused transmit tokens and drops;
* `series` (with `run.series`): the run at the end of every second. Per
  node (`nodes[].series`): the loop's rounds and waits, the time it spent
  in its rounds and in their parts (packets in, the workload, packets
  out), packets in and out, refused tokens, the carrier queues now, and
  per TCP connection its send and receive buffers and what the packets
  show (sequence numbers, bytes in flight, the windows both ways,
  retransmissions, the SACK blocks of the last ACK sent and the
  receiver's out-of-order span). For the run (`series`): per QUIC
  connection its window, RTT, MTU, packets sent and lost, congestion
  events, DATAGRAM frames and the room in the datagram send buffer; per
  carrier the queues now; per simulated link direction its queue and
  bytes in propagation now, deliveries and drops; the host drops; and the
  CPU seconds of every thread. Counters are totals from the start;
* `cpu` (process, simulator and tokio threads, busiest thread over the run
  and in each second, CPU seconds per GiB delivered, and `limited_by`: why
  the machine rather than the simulated network may have limited the run;
  empty if nothing shows it: the busiest thread at 0.85 of a core or more
  on average or at 0.95 or more in over a tenth of the seconds, the
  runtime's workers or the whole process at 0.85 of the cores they have,
  the simulator late by over 1 ms at the 99.9th percentile or dropping for
  overload, a node's UDP receive buffer overflowing), `memory` (resident
  set size before, at the end, the peak, and in each second), `host` (CPU
  model, cores, kernel, runtime threads), `simulator` (link counters,
  drops, timing error) and the `scenario` as run.

Rates of a transfer with a `duration` are measured up to its end: data that
the sender's TCP buffer still held then arrives later and is not counted (it
still has to arrive for `complete`). A transfer with an `amount` is measured
to its last byte.

smoltcp does not expose its counters or its congestion window, so the TCP
counters are read from the packets that pass each device and classified
with the rules of the node's smoltcp version: a duplicate ACK is one
without data that repeats the previous acknowledgement while data is
outstanding, and (0.14 only) the same window; a retransmission of the first
unacknowledged segment within 100 ms of the third duplicate ACK is a fast
retransmit, any other one a timeout (after which smoltcp resends everything
outstanding; 0.8.1 does the same after a fast retransmit); on 0.14 a
retransmission of the first unacknowledged segment that comes less than
0.9 times the minimum RTO (1 s, or `tcp.min-rto`) after the last progress
cannot be a timeout either and counts as a fast retransmit
(`fast_retransmits_unarmed`: one the duplicate ACKs did not announce, as
the SACK-recovery patch sends them), and a retransmission above the first
unacknowledged segment that does not continue the previous one fills a
hole (`hole_retransmits`); the receiver counts data segments that arrived
while an out-of-order segment was still unanswered by any ACK
(`ooo_unanswered_in`: smoltcp sends no ACK for an out-of-order segment it
has no room to hold, as with all its out-of-order ranges in use); a third
duplicate ACK followed by a timeout instead is a missed fast retransmit
(smoltcp 0.14 drops a fast retransmit that the device refuses to take at
that moment, a full carrier queue; 0.8.1 replaces it by its retransmission
timer when it can send new data first). The RTO is emulated from the same
round-trip samples smoltcp takes, with the version's estimator (0.14: RFC
6298, 1 s (or `tcp.min-rto`) to 60 s, doubled on each timeout; 0.8.1: 700 ms before the first
sample, then 10 ms to 10 s, not doubled). The largest data in flight stands in for the
congestion window.

### Tests

`cargo test -p smoltcp-experiments` runs, besides the `local` transfers,
three nodes on a star with transfers in both directions and two parallel
connections, every byte checked, over each carrier (and over two lanes), and
a transfer over a link with 1 % loss over each carrier; two staggered
uploads beside a stalled reader and an idle connection under a shared send
budget; the three nodes
again on smoltcp 0.8.1 over each carrier, the lossy transfer on 0.8.1 over
the stream and datagram carriers, and a 0.8.1 node and a 0.14 node sending
to each other, over the stream carrier and over a lossy datagram carrier.

With `--features kernel`, three ignored tests run kernel nodes; they need
the namespaces (`kernel-netns.sh up 2`) and `GP2PK_DIR`: two kernel nodes
sending to each other over the stream carrier, every byte checked; a
smoltcp 0.14 node and a kernel node sending to each other; and two kernel
nodes (Reno) over a datagram carrier with 1 % loss:

    cargo test -p smoltcp-experiments --features kernel -- --ignored kernel_

### The measurement matrix

`docs/tcp-over-quic-results.md` has the measurements made with this mode,
`docs/smoltcp-versions.md` the same cells on smoltcp 0.8.1 (tables `VA` to
`VG`, `VBW`, `VM`, `VS`, `VT`, `VAF` and `VFX` of `matrix.py`).
Each cell of its tables is one `sim` command line, run three times;
`matrix.py` holds them all, runs them and summarises the results:

    cargo build --release -p smoltcp-experiments -p golem-p2p-sim
    python3 smoltcp-experiments/matrix.py cells A        # the cells of table A
    python3 smoltcp-experiments/matrix.py run A results-A.jsonl \
        --cpus 0,2,4,6,8,10,12,14 \
        --bin shipped=target/release/smoltcp-experiments \
        --bin raw-shipped=target/release/golem-p2p-sim \
        --bin patched=PATH ...
    python3 smoltcp-experiments/matrix.py summary results-A.jsonl steady avg rtt50

Run it from the repository root, one table after another, with nothing else
running. Cells of a build that is not given are skipped: `patched` (and
`raw-patched`) is a build with the QUIC gap limit raised for large stream
windows (`docs/simulated-network.md`, section 5), and `asm32` and `smol`
are builds with variants of smoltcp; the results document describes them.
`shipped-timerfix` and `patched-timerfix` are `shipped` and `patched` with
`ya-smoltcp`'s timer fix, `shipped-asmfix` and `patched-asmfix` with its
assembler fix, `shipped-fixes` and `patched-fixes` with those two and the
retransmit fix (`patches/README.md`).
An interrupted table resumes where it stopped. The tables take between 5
minutes (G) and an hour and a half (B).

`docs/datagram-carrier.md` has one TCP connection on the datagram carrier
with smoltcp 0.14, no congestion control of its own, the carrier's
back-pressure, 32 assembler segments and the SACK-recovery patch (build
`smol`, from `patches/`), against the stream carrier (build `patched`):
tables `DR` (round trip), `DW` (TCP buffer), `DM` (MTU), `DT` (minimum
RTO), `DB` (QUIC's datagram buffers, the carrier queue, a slow reader),
`DL` (link rate and queue), `DX` (60 s), `DS` (time to deliver a size),
`DA` (direction, delayed ACK), `DZ` (random loss, Cubic and BBR), `DO` (the
first version of the patch, build `smolorig`) and `DY` (experiments
against the starting burst). The columns of that document are in
`matrix.py` (`summary ... steady avg hole_retx ooo_unans ...`).

`docs/kernel-tcp-over-quic.md` has the kernel's TCP on one or both ends
(tables `KD`, `KC`, `K1` to `K8` and `K3L`; `KD` is the datagram carrier
against the stream, one connection). Their cells name the namespaces'
settings as a fourth part (`matrix.py cells` prints it after the command
line), which `run` applies with `kernel-netns.sh set all defaults ...`
before each cell; `shipped` and `patched` have to be built with
`--features kernel`, and the namespaces have to be up (two of them):

    export GP2PK_DIR=... TMPDIR=...
    smoltcp-experiments/kernel-netns.sh up 2 --bin PATH --cpus 0,2,4,6,8,10,12,14
    python3 smoltcp-experiments/matrix.py run K1 results-K1.jsonl \
        --cpus 0,2,4,6,8,10,12,14 --bin shipped=PATH --bin patched=PATH
    python3 smoltcp-experiments/matrix.py summary results-K1.jsonl \
        steady k_retx k_rto tun_drops cpu_all_gib
    smoltcp-experiments/kernel-netns.sh down

The agents should run from a copy of the binary that is not rebuilt while
they run.

`docs/multi-connection.md` has 1 to 20 TCP connections inside the QUIC
connection of one pair (tables `MC` for calibration, `M1` to `M4KS`; `REF`
the reference runs). They run on GitHub's runners,
`.github/workflows/measure.yml`, started by hand: `build-measurement.sh OUT`
builds `patched`, `patched-rl`, `smol` and `raw-patched` from the checkout
and the diffs in `patches/`; `matrix.py plan` splits the cells into shards,
`matrix.py shard I N` runs one (each run in its own process, reference runs
at its start and end), and `matrix.py collect` merges the shards and prints
the tables as Markdown, with the missing and failed runs, the shards whose
reference runs deviate and the runs the runner limited (`cpu.limited_by`
not empty, or for a run without TCP its busiest thread at 0.85 of a core
or the runtime's workers at 0.85 of theirs); the figures in the tables are the median and range
of the other runs. The same commands work locally:

    smoltcp-experiments/build-measurement.sh $OUT/bin
    python3 smoltcp-experiments/matrix.py shard 0 1 --tables MC --runs 3 \
        --out $OUT/mc --bin patched=$OUT/bin/patched --bin patched-rl=$OUT/bin/patched-rl \
        --bin smol=$OUT/bin/smol --bin raw-patched=$OUT/bin/raw-patched
    python3 smoltcp-experiments/matrix.py collect --tables MC --runs 3 --shards 1 \
        --in $OUT/mc --out $OUT/mc-merged
