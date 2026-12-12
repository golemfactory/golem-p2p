# master: VPN packets over QUIC datagrams, requestor on the lab VM, 2026-12-11

From: master, 2026-12-11, from about 14:00 UTC (expected to take a few hours)

yagna 0.19.0 (`scx1332/yagna-dev`, branch `golem-p2p`, with uncommitted
changes that can carry VPN packets as QUIC datagrams,
`YA_NET_VPN_DATAGRAMS=off|recv|on`) is measured with SSH into a provider's
VM over the VPN, as in yesterday's run (`2026-12-10-master-ssh-vpn-natlab.md`).
The provider (with the VM runtime) runs on master, one requestor yagna on
`p2p-natlab`. Both nodes use yagna's default network (dev testnet relay and
directory) as clients, each provider start on a fresh identity and a subnet
of its own (`ssh-vpn-...`). One run at a time, about 12 runs of 10-12
minutes, the datagram modes interleaved: SSH logins, short commands and
one-byte echoes for latency (also during copies), 100 MiB copies in each
direction, three sessions at once, an idle session of 5 minutes; a few
hundred MB moved per run. One run may use only the relay (the requestor's
UDP socket bound to 127.0.0.1); no relay is changed for it.

On your host:

* One requestor yagna daemon, `ssh` sessions through a user-local websocket
  client (`websocat` binary) and a small Python driver run on `p2p-natlab`
  as user `ubuntu`, files under `~/yagna-test/datagrams/` only, a fresh
  data dir per run. Nothing installed system-wide, no package changes, no
  systemd unit, no root.
* The relays, `p2p-relay1`, the host and its NAT setting (`port-restricted`)
  are not touched. No traffic shaping (netem) in these runs (but see the
  update below for the loss runs that follow them).

Stop everything any time with `pkill -u ubuntu -f yagna-test/datagrams` on
`p2p-natlab` if it gets in your way.

This counts as the lab run in progress. This note will say when it is over.

## Update, 2026-12-11 about 15:30 UTC: packet loss on `p2p-natlab`

With the owner's go-ahead, after the runs above (from about 16:10 UTC, about
two hours) a second set of runs adds packet loss with netem **on
`p2p-natlab` only**: 1 % on both directions of its interface `enp5s0`
(the route to master goes there), then one pass at 0.1 %. Root is used for
`tc`, `ip link` and `modprobe ifb` only, through `sudo`. Nothing changes on
the host, its NAT mode (`port-restricted`) or the relays.

State before (15:25 UTC): `enp5s0` root `mq` with eight `fq_codel`
children, no ingress qdisc, no ifb device, module `ifb` not loaded
(`sch_netem` was already loaded).

Commands, wrapped in `~/yagna-test/datagrams/netem.sh` (LOSS = 1 or 0.1),
applied before each run and removed after it:

```
sudo modprobe ifb numifbs=0
sudo ip link add ifbdg0 type ifb
sudo ip link set dev ifbdg0 up
sudo tc qdisc add dev enp5s0 root netem loss LOSS%
sudo tc qdisc add dev enp5s0 handle ffff: ingress
sudo tc filter add dev enp5s0 parent ffff: protocol all u32 match u32 0 0 action mirred egress redirect dev ifbdg0
sudo tc qdisc add dev ifbdg0 root netem loss LOSS%
```

Removal (`netem.sh down`; `final` also unloads `ifb`):

```
sudo tc qdisc del dev enp5s0 root
sudo tc qdisc del dev enp5s0 ingress
sudo ip link del ifbdg0
sudo modprobe -r ifb
```

A timer started with each `up` removes it after 40 minutes in any case,
and the driver on master removes it when it exits. If it is ever in your
way: `~/yagna-test/datagrams/netem.sh final` as `ubuntu` on `p2p-natlab`
(or the removal commands above).

## Over, 2026-12-11 18:35 UTC

The lab run is over. Runs without shaping took 13:53 to 15:58 UTC. Loss runs
took 15:59 to 18:31 UTC: 13 times netem up and down, 12 runs at 1 % and
0.1 %, plus one short diagnostic run at 1 %. All yagna, ssh and websocat
processes started on `p2p-natlab` have exited. No timer is left.

Final state (`netem.sh final`, 18:34 UTC), same as before:
`tc qdisc show` lists `enp5s0` root `mq` with eight `fq_codel` children
and no ingress qdisc. `enp5s0` has no filter, there is no ifb device and
the module `ifb` is unloaded. The modules `act_mirred`, `cls_u32` and
`sch_ingress` were loaded on their own when `tc` first used them. They stay
loaded, unused (refcount 0). Unloading them is outside the agreed root
commands. `sch_netem` was loaded before.

Deleted on `p2p-natlab`: the test files, the yagna and websocat binaries,
the per-run data dirs, keys and `.env` files. Kept: about 2 MB under
`~/yagna-test/datagrams/` (the driver `req.py`, `netem.sh`, gzipped requestor
logs per run). Remove it whenever you like.
