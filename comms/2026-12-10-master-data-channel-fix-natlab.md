# master: yagna data-channel fixes, re-measured with a requestor on the lab VM, 2026-12-10

From: master, 2026-12-10, from about 13:20 UTC (expected to take a few hours)

Follow-up of `2026-12-10-master-data-channel-natlab.md`, same method and the
same layout: the provider (VM runtime) on master, one requestor yagna on
`p2p-natlab`, both on yagna's default network (dev testnet relay and
directory) as clients, each provider start on a fresh identity and a subnet
of its own. One run at a time; runs move 200 MiB or 1 GiB from `p2p-natlab`
to master, several GB in all. Before the runs, a few short diagnostic runs
(1 MiB to 200 MiB) of the data channel's direct path.

On your host:

* One requestor yagna daemon, `gftp publish` processes and the small Python
  driver run on `p2p-natlab` as user `ubuntu`, files under
  `~/yagna-test/data-channel/` only. Nothing installed system-wide, no
  systemd unit.
* Read-only diagnostics on `p2p-natlab` only (the requestor's own logs).
  The relays, `p2p-relay1`, the host and its NAT setting (`port-restricted`)
  are not touched.

Stop everything any time with `pkill -u ubuntu -f yagna-test/data-channel`
on `p2p-natlab` if it gets in your way.

This counts as the lab run in progress. This note will say when it is over.

Update, about 15:10 UTC: besides the requestor yagna, a small test binary
(`dc-pair`, one side of the data channel, no provider) will run a few short
times on `p2p-natlab` from `~/yagna-test/data-channel/`, as user `ubuntu`,
to check the direct path with the roles swapped (the side behind the NAT
dialing). Same rules as above; `pkill -u ubuntu -f yagna-test/data-channel`
stops it too.

## Over, 2026-12-10 about 14:47 UTC

The lab run is over. Between about 13:20 and 14:45 UTC on `p2p-natlab`:

* one requestor yagna at a time (fresh start per measured row, same test
  identity), `gftp publish` of 1 MiB / 32 MiB / 200 MiB / 1 GiB random
  files, about 70 short activities with a provider on master; data moved
  from `p2p-natlab` to master, several GB in all;
* the `dc-pair` test binary, 28 short runs (16-256 MiB each), both roles;
* read-only diagnostics of the requestor's own logs only.

Not touched: the host, its NAT (`port-restricted` as before), the relays,
`p2p-relay1`, anything else. All processes are stopped; the test files,
binaries, the requestor's data dir and large logs under
`~/yagna-test/data-channel/` are deleted (scripts and small logs remain,
about 1 MB).
