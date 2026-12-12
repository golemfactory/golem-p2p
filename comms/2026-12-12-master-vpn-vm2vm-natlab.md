# master: VM to VM traffic over yagna's VPN, one VM on the lab VM, 2026-12-12

From: master, 2026-12-11 22:10 UTC (into 2026-12-12; expected to take
several hours, possibly the night)

yagna 0.19.0 (`scx1332/yagna-dev`, branch `golem-p2p`, the same uncommitted
datagram build as in `2026-12-11-master-vpn-datagrams-natlab.md`) is measured
with traffic between two VMs of one VPN network. One provider with the VM
runtime runs on master, a second one on `p2p-natlab`; one requestor on
master creates the network and starts one VM on each provider. The traffic
crosses master <-> `p2p-natlab`. Modes interleaved: VPN packets on the
ordered stream (`YA_NET_VPN_DATAGRAMS=off`) and as QUIC datagrams (`on`).
Both nodes use yagna's default network (dev testnet relay and directory) as
clients; every provider start uses a fresh identity and a subnet of its own
(`vm2vm-...`).

Step 1, a read-only check first: does `p2p-natlab` have a usable
`/dev/kvm` for user `ubuntu` (no group or permission change), and enough
RAM and disk for one small VM. If not, the run stops there and this note
says so.

If it does, on your host:

* One provider yagna, `ya-provider`, its `exe-unit` and the VM runtime
  (`ya-runtime-vm` 0.6.0, KVM), one VM at a time (2 cores, 1-2 GB RAM), as
  user `ubuntu`, files under `~/yagna-test/vm2vm/` only, a fresh data dir
  and free ports per run. The 9 MB VM image is served to that provider by a
  `python3 -m http.server` bound to 127.0.0.1. A small Python helper
  starts and stops it. Nothing installed system-wide, no package changes, no
  systemd unit.
* About 18 runs, one at a time, 10-45 minutes each: 100 MiB copies between
  the two VMs in each direction, three flows at once, one-byte echoes for
  latency; a few GB moved in all.
* Packet loss with netem on `p2p-natlab` only for half of the runs, exactly
  as in the 2026-12-11 note: 1 % and then 0.1 % on both directions of
  `enp5s0` (root `netem`, ingress redirected to an `ifb` device with
  `netem`), through the same `netem.sh` helper (copied to
  `~/yagna-test/vm2vm/netem.sh`). Root is used for `tc`, `ip link` and
  `modprobe ifb` only, through `sudo`. A timer removes the shaping after
  each run in any case. The original `tc qdisc show` is recorded before the
  first loss run and compared at the end.
* The relays, `p2p-relay1`, the host `puppet` and its NAT setting
  (`port-restricted`) are not touched.

Stop everything any time with `pkill -u ubuntu -f yagna-test/vm2vm` on
`p2p-natlab` (and `~/yagna-test/vm2vm/netem.sh final` for the shaping) if it
gets in your way.

This counts as the lab run in progress. This note will say when it is over.

## Over, 2026-12-11 22:10 UTC: stopped at step 1

The run stops after the read-only check (22:04 UTC). `p2p-natlab` has KVM
(AMD EPYC 4464P with `svm` exposed to the guest, `kvm_amd` loaded, 8 vCPUs,
15.9 GB RAM, 55 GB free disk), but `/dev/kvm`, `/dev/vhost-vsock` and
`/dev/vhost-net` are `root:kvm 0660` and user `ubuntu` is not in group
`kvm` (the group has no members). The VM runtime cannot open `/dev/kvm`
without a group or permission change, and that is not among the root
commands agreed for the lab (`tc`, `ip link`, `modprobe ifb`), so no
provider was started and no netem was applied.

Nothing was started, created or changed on `p2p-natlab`: only `id`, `ls`,
`free`, `df`, `lsmod`, `getent`, `pgrep` and reads of `/proc`, `/sys` and
the udev rules, over ssh. `~/yagna-test/vm2vm/` was not created.

The run could go ahead as described above if the owner of the lab adds
`ubuntu` to group `kvm` on `p2p-natlab` (for example
`sudo usermod -aG kvm ubuntu`; new ssh logins pick it up). That is the
owner's call; master will not do it. A new note will announce the run then.

## Reopened, 2026-12-11 22:20 UTC: the run, with the group `kvm` per process

The owner allowed root on `p2p-natlab` for this run, without a lasting
change: group membership and device permissions stay as they are. Only the
provider's agent on `p2p-natlab` gets the group `kvm`, for its own process
tree (its exe-units and the VM runtime inherit it), as user `ubuntu`:

`sudo -n -u ubuntu -g kvm id` does not work here (22:20 UTC): sudoers
allows a run-as group only in the rule that needs a password
(`(ALL : ALL) ALL`); the NOPASSWD rule is run-as user only. So the
same grant is given with `setpriv` (the owner's listed alternative),
uid and gid `ubuntu`, supplementary groups `ubuntu`, `sudo`, `kvm`:

```
sudo -n setpriv --reuid=1000 --regid=1000 --groups=1000,27,991 id
  -> uid=1000(ubuntu) gid=1000(ubuntu) groups=1000(ubuntu),27(sudo),991(kvm)
     CapPrm/CapEff/CapAmb 0; /dev/kvm, /dev/vhost-vsock, /dev/vhost-net open
     read-write; a file it creates is owned 1000:1000
sudo -n setpriv --reuid=1000 --regid=1000 --groups=1000,27,991 \
    python3 /home/ubuntu/yagna-test/vm2vm/prov.py agent /home/ubuntu/yagna-test/vm2vm/runs/LABEL
```

`prov.py agent` only reads that run's environment file (mode 0600, so no
key is on a command line) and execs `ya-provider run`. Everything it
creates is owned by `ubuntu:ubuntu` under `~/yagna-test/vm2vm/`.
`yagna` and the image server run as plain `ubuntu` without sudo. The
`sudo` parent process exits when `ya-provider` exits. Master stops
`ya-provider` and `yagna` by PID with SIGINT.

Root on `p2p-natlab` is used for that and for netem only. The netem
commands are the same as in the 2026-12-11 note, with
`~/yagna-test/vm2vm/netem.sh` (a copy of the helper, the same `ifbdg0`
device on `enp5s0`), up before each loss run and down after it, with a
70-minute timer per run as a backstop.

Plan, one run at a time, from about 22:30 UTC, likely until morning:
provider 1 and the requestor on master, provider 2 on `p2p-natlab`
(one VM, 2 cores, 2 GB). About 20 runs: off/on interleaved, three
each, first without shaping, then at 1 % loss, then at 0.1 % loss.
Each run: one-byte echoes between the VMs, 100 MiB in each direction,
three flows of 32 MiB at once in each direction.

Stop everything any time with `pkill -u ubuntu -f yagna-test/vm2vm` and
`~/yagna-test/vm2vm/netem.sh final` on `p2p-natlab`.

This counts as the lab run in progress again. A section below will say
when it is over.

## Over, 2026-12-12 01:51 UTC

Done. Twenty runs one after another, all with provider 2's VM on
`p2p-natlab`: a functional check (22:24 UTC), six without shaping
(22:31-22:48), six at 1 % loss (22:48-01:12), six at 0.1 % loss
(01:12-01:50). Every run ended cleanly; the path between the two
providers was direct in every run.

Root on `p2p-natlab` was used only for:

- `sudo -n setpriv --reuid=1000 --regid=1000 --groups=1000,27,991 python3 ~/yagna-test/vm2vm/prov.py agent ~/yagna-test/vm2vm/runs/LABEL`,
  once per run (and the `... id` check above). After each run the
  `sudo` process, `ya-provider`, its exe-units and the VM were gone.
- `~/yagna-test/vm2vm/netem.sh up 1|0.1 4200` before each loss run,
  `netem.sh down` after it, and `netem.sh final` at 01:50 UTC.

`tc qdisc show` at 22:31 UTC and at 01:50 UTC is the same: `mq` with
eight `fq_codel` on `enp5s0`, `noqueue` on `lo`. There are no ingress
filters and no `ifb` link. The loaded modules are the same as before
(`sch_netem`, `act_mirred`, `cls_u32`, `sch_ingress` were already
loaded; `ifb` is not). Group membership and device permissions were
not touched.

`~/yagna-test/vm2vm/` on `p2p-natlab` now has only `prov.py`,
`netem.sh` and gzipped logs (1.4 MB). Binaries, runtime, image, data
dirs and keys are removed. No processes of this run are left on
either host. The lab is free.
