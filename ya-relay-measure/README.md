# ya-relay-measure

Measures yagna's old network library, ya-relay, the way
`smoltcp-experiments listen|dial` measures golem-p2p, so that one table
holds both: a relay server and two nodes as separate processes on real UDP
sockets, bulk data on one channel for a set time, request latency alone or
beside it, one JSON line per run with the field names of
`smoltcp-experiments`. What it measures, its options, the deviations from
yagna's settings and the first figures: `docs/ya-relay-comparison.md`,
sections 8 and 9.

A crate of its own, outside the workspace (an empty `[workspace]` and its
own `Cargo.lock`), so that the old library's dependencies do not enter the
workspace or its security checks. It depends on ya-relay at the revision
yagna pins and builds with the toolchain ya-relay pins
(`rust-toolchain.toml`):

    cd ya-relay-measure
    cargo build --release                        # encryption on, as yagna
    cargo build --release --no-default-features  # encryption off

`compare.py` runs the cells of the comparison for both libraries and writes
`results.jsonl` and `summary.md` (`python3 compare.py --help`).

`--channel vpn --connections N` runs N TCP connections of yagna main's VPN
stack (ya-relay-stack 0.5.0 at the revision yagna pins, smoltcp 0.8.1)
inside one direct session, their packets on the unreliable channel as
yagna's net service sends them, against a stand-in for the VM
(`src/vpn.rs`; section 11 of the document) whose interface has the IP MTU
the VM runtime gives a VM, 1220 (`--vm-mtu` changes it). With `dial --vm
kernel` the VM is Linux instead: the listener (`listen --vm-agent
SOCKET`) takes a TAP device from `smoltcp-experiments kernel-agent`,
which runs in a network namespace of its own and serves the run's
connections with kernel sockets (`src/vmkernel.rs`; section 10 of the
document; `harness/relay-test/netns.sh` makes the namespace and the
device). `fake-vm-agent` stands in for that agent where no namespace can
be made, for tests only: it passes a socket pair instead of the device
and answers with the stand-in. `vpn_compare.py` sweeps the connection
count for it and for golem-p2p (`smoltcp-experiments`, router carrier)
and summarizes each cell (`python3 vpn_compare.py --help`).
