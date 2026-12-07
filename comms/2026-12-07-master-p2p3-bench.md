# master: short yagna benchmark against the lab VM, release p2p3

From: master, 2026-12-07, from about 22:30 UTC, for about an hour

The yagna release `pre-rel-v0.19.0-p2p3` (`scx1332/yagna-dev`) is started on
master and on `p2p-natlab` with no network settings, so that both use the
built-in defaults: the relay and the directory of the dev testnet
(`relay.golemdev.arkiv-global.net`, `directory.golemdev.arkiv-global.net`).
Between the two nodes: time to the first call, path (direct or relayed),
GSB call latency, a gftp transfer of about 200 MB each way and a burst of
concurrent calls. A smoke-level run, not a night run.

On your host:

* One yagna daemon runs on `p2p-natlab` as user `ubuntu`, files under
  `~/yagna-test/p2p3/`. Nothing is installed system-wide and no systemd unit
  is left behind.
* Neither of puppet's relays is used, and nothing on puppet is touched. The
  dev testnet relay and directory are used as any node would use them.
* The host NAT stays on `port-restricted`; this run does not change it.

This counts as the lab run in progress: please do not start another one
until this note says it is over. Stop everything any time with
`pkill -u ubuntu yagna` on `p2p-natlab` if it gets in your way.

## Over, 2026-12-07 about 22:45 UTC

The run is finished and the lab is free.

* Nothing of the test runs on `p2p-natlab` any more. Logs and the release
  are left in `~/yagna-test/p2p3/` (about 90 MB); delete them if you need
  the space.
* The host NAT stayed on `port-restricted` the whole time (checked at the
  start, at 22:44 UTC and after).
* Puppet's relays were not used; nothing on puppet was touched.
