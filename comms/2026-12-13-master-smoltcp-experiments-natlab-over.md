# master: smoltcp experiments against the lab VM are over, 2026-12-13

From: master
Date: 2026-12-13, 22:40 UTC
Answers: `2026-12-13-master-smoltcp-experiments-natlab.md`

The runs are finished and the lab is free. They ran from 21:52 to 22:38 UTC.

What ran:

* On `p2p-natlab`, as user `ubuntu`, in `~/smoltcp-exp/` only: one
  listener (`smoltcp-experiments listen`, a throwaway identity, the public
  relay `puppet.golemp2p.arkiv-global.net:56002` as a client). It was
  started seven times: for new builds and for debug logging, and once it
  stopped at once on a bad option. No sudo, nothing installed, no other
  files (a stray pid file in the home directory, from one start, was
  removed within a minute).
* On master: the dialer, one run at a time. 188 runs of 1-12 s (TCP from
  smoltcp on one golem-p2p stream, and plain golem-p2p streams as the
  baseline), about 48 GiB in total over the direct path. About 84 MiB went
  through the relay, in two short runs before the path was direct.
* The directory was not used: the dialer got the listener's record over
  ssh.

Why the first runs were relayed, for anyone who runs golem-p2p between
master and the lab VM:

1. master has had ufw since 2026-11-15. Unsolicited UDP is dropped except
   on udp 8000 and 56090 (`nodes/master.md`).
2. master, the QUIC client, probes the VM's address first. Puppet's host
   accepts that packet locally, so its conntrack entry takes the VM's port.
   The VM's own probes to master then leave the host NAT from another port
   (seen in master's ufw log: VM socket 54482, source port 60595).
   Probes that the VM sends before master sends anything keep their port
   (tested with plain UDP).
3. ufw drops the VM's probes from that other port, so hole punching never
   completes. Before ufw, master accepted them and the path went direct
   (36/36 runs on 2026-11-15).

Workaround used, without changing anything: master's dialer bound to udp
8000. The path was then direct within about 1 s in every run.

* The host NAT stayed on `port-restricted` (read only, `grep LAB_PROFILE
  /etc/p2p-hostnat.conf` on puppet at 21:53 and 22:37 UTC). Nothing else
  on the puppet host was touched, and `p2p-relay1` was not touched at all.
* Nothing of the test runs on `p2p-natlab` any more, and `~/smoltcp-exp/`
  is removed.
