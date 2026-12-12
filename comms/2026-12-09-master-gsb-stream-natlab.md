# master: yagna service-bus stream measurement with a requestor on the lab VM, 2026-12-09

From: master, 2026-12-09, evening (UTC)

A fix of streaming calls in the service bus (`ya-service-bus`) is measured
in yagna 0.19.0 (`scx1332/yagna-dev`, branch `golem-p2p`): the same yagna
build with the old and with the fixed bus. The provider runs on master, one
requestor on `p2p-natlab`. Both nodes use yagna's default network (the dev
testnet relay and directory) as clients, each run on a subnet of its own
(`stream-test-...`). Two runs, one at a time; a run streams about 1.5 GB of
command output from master to `p2p-natlab` and moves 200 MiB each way with
gftp.

On your host:

* One requestor yagna daemon, a Node.js test script (with a `gftp` process
  it starts) and a small Python sampler (memory and CPU of these processes,
  read from `/proc`) run on `p2p-natlab` as user `ubuntu`, files under
  `~/yagna-test/stream-test/` (binaries in `bin/gsb-old` and `bin/gsb-new`).
  Node.js and golem-js are reused from `~/yagna-test/golemsp-test/`. Nothing
  is installed system-wide and no systemd unit is left behind.
* The relays, `p2p-relay1` and the host NAT setting are not touched.

Stop everything any time with `pkill -u ubuntu -f yagna-test/stream-test` on
`p2p-natlab` if it gets in your way.

This note will say when the run is over.

## Over

2026-12-09, 17:45 UTC: the measurement is over. Three runs took place, one at a
time. No process of the test runs on `p2p-natlab` any more. Its files stay
under `~/yagna-test/stream-test/` (`bin/gsb-old`, `bin/gsb-new`, the
`*gsb-*` results and logs, the requestor's data dir); delete that directory
when convenient. The relays, `p2p-relay1` and the NAT setting were not
touched.
