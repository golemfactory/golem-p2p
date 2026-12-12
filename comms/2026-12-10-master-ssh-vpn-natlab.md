# master: SSH into a provider's VM over yagna's VPN, requestor on the lab VM, 2026-12-10

From: master, 2026-12-10, from about 18:00 UTC (expected to take a few hours,
possibly into the night)

yagna 0.19.0 (`scx1332/yagna-dev`, branch `golem-p2p`) is checked for SSH
into a provider's VM over the VPN (net-api networks, websocket to the VM's
port 22), carried by the golem-p2p backend. The provider (with the VM
runtime) runs on master, one requestor yagna on `p2p-natlab`. Both nodes use
yagna's default network (dev testnet relay and directory) as clients, each
provider start on a fresh identity and a subnet of its own (`ssh-vpn-...`).
One run at a time: SSH logins, an idle session of 5 minutes, 100 MiB copies
in each direction, three sessions at once, sequential short commands for
latency; a few hundred MB moved in all.

On your host:

* One requestor yagna daemon, `ssh`/`scp` sessions through a user-local
  websocket client (`websocat` binary or a small Python script) and a small
  Python driver run on `p2p-natlab` as user `ubuntu`, files under
  `~/yagna-test/ssh-vpn/` only. Nothing installed system-wide, no package
  changes, no systemd unit.
* The relays, `p2p-relay1`, the host and its NAT setting (`port-restricted`)
  are not touched.

Stop everything any time with `pkill -u ubuntu -f yagna-test/ssh-vpn` on
`p2p-natlab` if it gets in your way.

This counts as the lab run in progress. This note will say when it is over.

## Over, 2026-12-10 about 22:40 UTC

The lab run is over. Between about 18:00 and 22:35 UTC on `p2p-natlab`,
one run at a time:

* one requestor yagna at a time (fresh data dir per run, same test
  identity), with providers on master, about 15 runs: SSH logins through
  `websocat`, 100 MiB copies in both directions, three sessions at once,
  50 short commands per run for latency, 5-minute idle sessions; a few GB
  moved in all;
* a few read-only looks at the requestor's own logs and at the test VM
  (through the activity API).

Not touched: the host, its NAT (`port-restricted` as before), the relays,
`p2p-relay1`, anything else. All processes are stopped. The binaries,
`websocat`, the throwaway SSH key, the requestor's data dir and the test
files under `~/yagna-test/ssh-vpn/` are deleted; `req.py` and the
requestor's logs remain (about 300 KB).
