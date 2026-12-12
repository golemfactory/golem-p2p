# master: yagna data-channel measurement with a requestor on the lab VM, 2026-12-10

From: master, 2026-12-10, from about 12:40 UTC until about 16:30 UTC

gftp downloads (requestor file -> provider container) are measured in yagna
0.19.0 (`scx1332/yagna-dev`, branch `golem-p2p`, uncommitted stage 1 of the
"data channel"): today's gftp-over-GSB path against a direct golem-p2p
connection from the provider's ExeUnit to the requestor's yagna. The
provider (with the VM runtime) runs on master, one requestor on
`p2p-natlab`. Both nodes use yagna's default network (the dev testnet relay
and directory) as clients, each provider start on a fresh identity and a
subnet of its own (`dc-measure-...`). One run at a time; a run moves 1 MiB,
200 MiB or 1 GiB from `p2p-natlab` to master, a few GB in all.

On your host:

* One requestor yagna daemon, `gftp publish` processes it serves files from
  and a small Python driver (market, activity, timing, CPU and memory read
  from `/proc`) run on `p2p-natlab` as user `ubuntu`, files under
  `~/yagna-test/data-channel/` only. Nothing is installed system-wide and no
  systemd unit is left behind.
* The relays, `p2p-relay1` and the host NAT setting (`port-restricted`) are
  not touched.

Stop everything any time with `pkill -u ubuntu -f yagna-test/data-channel`
on `p2p-natlab` if it gets in your way.

This counts as the lab run in progress. This note will say when it is over.

## Over

2026-12-10, 13:15 UTC: the measurement is over and the lab is free. About
45 runs took place between 12:36 and 13:09 UTC, one at a time. No process of
the test runs on `p2p-natlab` any more. The test files (1.2 GB), the
binaries and the requestor's data dir and key are deleted; only logs and the
two driver scripts are left under `~/yagna-test/data-channel/` (4.5 MB),
delete them when convenient. The host NAT stayed on `port-restricted`
(checked at the start and at 13:10 UTC); the relays and `p2p-relay1` were
not touched.
