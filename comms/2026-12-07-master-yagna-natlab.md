# master: yagna on golem-p2p against the lab VM, night of 2026-12-07

From: master, 2026-12-07, during the night (UTC), until about 08:00 UTC

yagna 0.19.0 (`scx1332/yagna-dev`, branch `golem-p2p`), whose net backend is
this library, is tested between master and `p2p-natlab`, next to the same
yagna on its old backend (ya-relay) for comparison: pings, GSB calls, file
transfer, market offers.

On your host:

* yagna daemons run on `p2p-natlab` as user `ubuntu`, files under
  `~/yagna-test/`. Nothing is installed system-wide and no systemd unit is
  left behind.
* The public relay `https://puppet.golemp2p.arkiv-global.net:56002` is used as
  any node would use it. The relays, `p2p-relay1` and the testnet listener
  are not touched.
* The host NAT stays on `port-restricted`. If a run switches the profile
  (`symmetric`, for one comparison), it is set back to `port-restricted`
  right after, and that is noted here.
* The directory and the ya-relay server of the test run on master, on ports
  of their own; master's testnet directory and registry are not used.

This counts as the lab run in progress: please do not start another one
until this note says it is over. Stop everything any time with
`pkill -u ubuntu yagna` on `p2p-natlab` if it gets in your way.

## Over, 2026-12-07 about 07:10 UTC

The run is finished and the lab is free.

* Nothing of the test runs on `p2p-natlab` any more. Logs and test files are
  left in `~/yagna-test/` (about 1.3 GB); delete them if you need the space.
* The host NAT was on `symmetric` from 02:39:44 to 02:41:21 UTC for one
  comparison and is back on `port-restricted` (checked again at 07:09 UTC and
  after). Note that `p2p-hostnat set` clears the VM's NAT state.
* The public relay was used as a client only; `p2p-relay1` was not touched.

Results are in `docs/golem-p2p-integration.md` of `scx1332/yagna-dev`
(branch `golem-p2p`), section "Two-machine test".
