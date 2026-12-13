# smoltcp-experiments

Throughput experiments with a user-space TCP stack,
[smoltcp](https://github.com/smoltcp-rs/smoltcp) 0.14 (from
`scx1332/smoltcp`, pinned in `Cargo.toml`), whose IP packets are carried by
golem-p2p. Not part of the library and not published.

Each run sets up two smoltcp interfaces (`Medium::Ip`, one IPv4 address
each, `10.0.0.1` for the dialer and `10.0.0.2` for the listener), opens TCP
connections between them, moves data one way and prints the result.

## Carriers

* `stream`: every IP packet, with a 4-byte length prefix, on **one**
  golem-p2p bidirectional stream; each direction of the stream carries the
  packets of one stack. TCP runs inside QUIC: reliable over reliable.
* `raw`: no smoltcp. The same workload written straight to golem-p2p
  streams, one stream per connection. This is the baseline.
* `pipe` (the `local` command): as `stream`, but both stacks run in one
  process and the packets cross an in-memory pipe, optionally with a one-way
  delay. No golem-p2p.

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
buffer (shift = bits of the buffer size - 16), no timestamps and no SACK
(smoltcp has none), minimum RTO 1 s (smoltcp's constant). MSS = MTU - 40.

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
written to disk.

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

## Output

One JSON line per run on stdout, one human-readable line per run on stderr.
The main fields:

* `carrier`, `direction`, `connections`, `duration_s`, `amount`, `label`, `tcp`
  (the settings above);
* `conns`: per connection, bytes, seconds and MiB/s and Gbit/s at the
  receiver, and what the stack's packets show (`sender_tcp`,
  `receiver_tcp`: segments, retransmissions, largest data in flight,
  largest window the peer advertised, zero windows);
* `total`: all connections, from the receiver's first byte to its last;
* `link`: per end, packets and bytes on the carrier, refused transmit tokens,
  largest queue depths, polls, waits and the poll loop's busy and idle time;
* `cpu`: per end, user and system seconds and the average cores used;
* `quic` and `quic_listener` (`dial` only): each end's QUIC counters over
  the run: RTT and congestion window of the selected path, packets sent and
  lost, UDP bytes;
* `path` (`dial` only): whether the path was direct or relayed at the start
  and the end;
* `complete` and `error`.

The exit code is 0 when every run completed, 3 when a run was incomplete and
1 on an error.

The congestion window of a smoltcp socket is not public; the largest data in
flight stands in for it.
