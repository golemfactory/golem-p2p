# TCP over QUIC: goal and proposal

Status: proposal, 2026-12-14. Nothing here changes yagna or the exe unit. It
says what we want to achieve with TCP carried over golem-p2p, what the first
measurements showed, what we still have to learn, and how the network
simulator is used to learn it.

## 1. Goal

A TCP connection that crosses the golem network (requestor to a VM, or VM to
VM through the VPN) should be limited by the link between the two machines,
not by our own software. In numbers: on a 1 Gbit/s path with a round trip of
100 ms or more, one TCP connection should come close to the link's rate, with
memory use that the operator can predict and choose.

Constraints that shape the solution:

* One golem-p2p connection per pair of nodes. Opening several connections or
  several streams to get more speed is not the way we want to go.
* A requestor holds many connections (to many providers). An exe unit holds
  one, or a few when it is part of a VPN. Memory per connection matters on
  the requestor and hardly at all on the exe unit.
* Not every application needs high throughput. For some, low memory is worth
  more.
* Two kinds of traffic exist between the same nodes: control traffic to
  yagna, which is small and must be reliable and prompt, and data traffic to
  the exe unit, which is where throughput is wanted.

Out of scope here: discovery, relays, NAT traversal and hole punching. They
are a separate subject and are tested on production-like setups. This work
takes an established connection as given and looks at its mechanics.

## 2. What we know so far

Measured on 2026-12-13 between two servers (33 to 36 ms round trip, about
1 Gbit/s between the data centres) and on one machine.

| What | Result |
|---|---|
| VPN as shipped (frames of smoltcp 0.8.1 through the service bus and one golem-p2p stream) | 14 MiB/s up, 6 to 8 MiB/s down |
| smoltcp 0.14.0 alone, to itself in one process | 25 Gbit/s |
| smoltcp 0.14.0 against the Linux kernel over a tap device | 4 Gbit/s sending, 10 to 11 Gbit/s receiving |
| One golem-p2p stream, no TCP, between the servers | 29.6 to 32.4 MiB/s |
| Eight golem-p2p streams, no TCP, between the servers | 92 to 108 MiB/s (the link) |
| smoltcp 0.14.0 over one golem-p2p stream, 64 KiB TCP buffers | 1.7 MiB/s |
| the same, 512 KiB buffers | 13.5 MiB/s |
| the same, 4 MiB buffers | 28 to 32 MiB/s (equal to the stream alone) |
| One golem-p2p stream on one machine over loopback | 9.3 Gbit/s |
| smoltcp 0.14.0 over that stream | 7.7 Gbit/s |

The tool and the method are in `smoltcp-experiments/`.

What these numbers say:

1. The TCP stack is not the limit. It runs 30 to 200 times faster than the
   VPN delivers.
2. Windows are the limit. A sender can have at most one window of data in
   flight per round trip, so throughput is at most window divided by round
   trip time. Every measured value above matches that rule:
   * a 64 KiB TCP buffer over 36 ms gives 1.7 MiB/s;
   * a 512 KiB buffer gives 13.5 MiB/s. The requestor's send buffer in the
     shipped VPN is 512 KiB and its upload measured 14 MiB/s, which fits,
     though the cause has not been confirmed in yagna itself;
   * with 4 MiB the TCP window no longer limits, and the QUIC stream window
     does: golem-p2p uses the QUIC library's default of 1.25 MB per stream,
     which is 33 MiB/s at 36 ms.
3. The same rule gets worse with distance. The default stream window gives
   13 MiB/s at 90 ms and 8 MiB/s at 150 ms, whatever the link can carry.
   Filling 1 Gbit/s needs a window of about 4.5 MB at 36 ms, 11 MB at 90 ms
   and 19 MB at 150 ms, in the QUIC stream and in both TCP buffers.
4. Packet size does not change throughput on such a path, but it changes CPU
   use: with 4 MiB buffers the sender spent 6.0 CPU seconds per GiB with
   1220-byte packets and 4.7 with 65535-byte packets.
5. With nothing dropped between the two TCP stacks, TCP's own congestion
   control has nothing to react to: Reno, Cubic and none gave the same
   result. Several TCP connections over one stream share that stream's rate.

## 3. What we do not know yet

* How one stream behaves when its windows are large enough: what limits it
  then (the growth of the QUIC congestion window, CPU, the link), and how
  long it takes to reach full speed.
* What loss does. With TCP inside a reliable stream, QUIC repairs the loss
  and TCP only sees a delay. Whether that delay triggers TCP's own
  retransmission timer and what that costs is not measured. smoltcp 0.14 has
  a fixed minimum retransmission timeout of one second.
* Whether carrying TCP in unreliable QUIC datagrams, so that only TCP repairs
  loss, is better than carrying it in a stream, and under which conditions.
* How several flows share one link: one requestor sending to several
  providers, several requestors sending to one provider, and VMs talking to
  each other, each through its own golem-p2p connection.
* What large windows cost in memory: whether a large window is a standing
  cost per connection or only a ceiling that is reached when the application
  stops reading. This decides what a requestor with hundreds of connections
  can afford.
* Whether a bulk transfer delays small control messages on the same
  connection, and whether QUIC lets us treat the two kinds of traffic
  differently inside one connection or only by using two connections.
* Which behaviours of smoltcp 0.14 need attention for this use: the fixed
  one-second minimum retransmission timeout is known; window scaling, the
  congestion controllers and the delayed acknowledgement are to be checked
  under loss and long round trips.
* What the queue between the TCP stack and the stream should do when the
  stream is busy. The shipped VPN drops frames when its queue is full. The
  experiment tool refuses to take more from TCP instead. The two differ in
  speed and in stalls, and the second was only measured without loss.

## 4. Method

Real machines give one path (36 ms, 1 Gbit/s). The questions above need many:
fast links with long round trips, shared bottlenecks, lossy links, several
nodes at once. For that there is now a network simulator in user space,
[global-net-simulator](https://github.com/scx1332/global-net-simulator)
(`gns`). It models hosts, routers and links with bandwidth, queue, delay,
jitter and loss, carries real UDP datagrams in real time, and needs neither
root nor the kernel's network configuration.

golem-p2p nodes run on it in one process: their QUIC packets go to the
simulator's sockets instead of UDP sockets, through a switch in the library
that is off by default (`docs/simulated-network.md`, once it is merged). A
first probe of this arrangement reproduced the real path: 32.6 MiB/s for one
stream at 36 ms round trip, and 116 MiB/s for eight streams through a
simulated 1 Gbit/s link.

The steps, each ending in a table of results:

1. golem-p2p streams alone on simulated paths of 36, 90 and 150 ms at
   1 Gbit/s, 10 Gbit/s and unlimited rate, with default and with large QUIC
   windows; the same with 0.01 %, 0.1 % and 1 % loss.
2. Windows set differently on the two ends, in both directions, and the
   memory each setting uses, including one node with hundreds of idle
   connections.
3. Several nodes sharing a link: four clients and four servers through one
   1 Gbit/s link, one to one, one to many and many to one, with a fairness
   figure.
4. Small request and response exchanges next to a bulk transfer on the same
   connection.
5. TCP (smoltcp 0.14.0) on top: one connection per pair of nodes, the cases
   of steps 1 to 4 again, with TCP buffers sized to match the QUIC windows.
   First in a stream, then in datagrams.
6. The queue between TCP and the carrier: back-pressure against dropping,
   under loss.
7. Steps 5 and 6 again with the smoltcp 0.8.1 fork that the VPN ships, for
   the comparison of the two versions.

## 5. Proposal

These are directions that follow from the measurements so far. They become
decisions only after the steps above give numbers.

1. **Size windows by role.** The exe unit gets large windows by default
   (QUIC stream and connection windows and the TCP buffers of its VPN
   stack), because it has one or a few connections and the memory is
   bounded. The requestor gets them configurable per application, from a
   small set of presets chosen by target throughput, each with a stated
   worst-case memory per connection.

   A receive window limits what the other side may send. A large window on
   the exe unit therefore speeds up uploads to it. Downloads to the
   requestor are limited by the requestor's own window, so a requestor that
   wants fast downloads has to raise its own setting.

2. **Keep the three windows consistent.** The TCP send buffer, the TCP
   receive buffer and the QUIC stream window each cap the same transfer.
   Raising one without the others buys nothing. Whatever sets them should
   set them together.

3. **Treat control and data traffic differently.** Control traffic to yagna
   keeps small windows and must not wait behind bulk data. Data traffic to
   the exe unit gets the large ones. Whether this is done inside one
   connection or with two is open (section 3).

4. **Do not drop between the TCP stack and a reliable carrier.** Where the
   carrier is a stream, the layer above should wait instead of dropping,
   because every drop there is repaired by TCP's retransmission timer.

5. **Decide the carrier by measurement.** Stream or datagrams, per the
   results of steps 5 and 6.

6. **Weigh the move of the VPN to current smoltcp.** The shipped VPN uses a
   fork of smoltcp 0.8.1. The experiments here use smoltcp 0.14.0 first, to
   understand the current version. When they are finished, the same cases
   are repeated on 0.8.1 (step 7), and the two are compared: throughput,
   behaviour under loss, CPU and memory. Together with a list of the changes
   carried in the old fork, and whether 0.14 still needs each of them, that
   gives the pros and cons of upgrading and of removing the legacy code
   around the old fork.

Not proposed: more connections or more streams per pair of nodes to gain
speed, and any change to yagna or the exe unit before the measurements are
in.
