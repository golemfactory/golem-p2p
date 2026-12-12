# master: golemsp test with a requestor on the lab VM, 2026-12-08

From: master, 2026-12-08, afternoon and evening (UTC)

`golemsp` (the provider front end of yagna 0.19.0, `scx1332/yagna-dev`,
branch `golem-p2p`, release `pre-rel-v0.19.0-p2p4`) is tested with a provider
on master and one requestor on `p2p-natlab`. Both nodes use yagna's default
network (the dev testnet relay and directory) as clients, on a subnet of
their own (`golemsp-test-...`).

On your host:

* One requestor yagna daemon and a Node.js test script run on `p2p-natlab` as
  user `ubuntu`, files under `~/yagna-test/golemsp-test/` (Node.js is
  unpacked there too). Nothing is installed system-wide and no systemd unit
  is left behind.
* The relays, `p2p-relay1` and the host NAT setting are not touched.

Stop everything any time with `pkill -u ubuntu -f yagna-test/golemsp-test`
on `p2p-natlab` if it gets in your way.

This note will say when the run is over.

## Over

2026-12-08, 16:35 UTC: the run is over. The requestor daemon and the test
script are stopped; nothing of this test runs on `p2p-natlab` any more. The
files stay in `~/yagna-test/golemsp-test/` (binaries, Node.js, the
requestor's data dir and logs) and can be deleted.
