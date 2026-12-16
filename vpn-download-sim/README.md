# vpn-download-sim

A simulation of one VPN download of the shaped-line cells of
`.github/workflows/relay-compare.yml`, made to test one claim of
`docs/ya-relay-comparison.md`, section 10.2: that the old stack's
downloads stall on three defects in the receiving code of smoltcp 0.8.1,
the requestor's TCP in yagna's VPN, and on nothing else of the simulated
path. It links the old stack's own code, with each defect's fix behind a
switch, so that anyone can run the sweep and get the table in
`RESULTS.md`.

A crate of its own, outside the repository's workspace (as
`ya-relay-measure`): its own `Cargo.lock`, its own toolchain
(`rust-toolchain.toml`, the one the repository's CI pins), and the old
stack's source fetched into `vendor/` and patched by `vendor/fetch.sh`
(below).

## What it simulates

Everything here is *simulated*: the program's own model, in virtual
time, one process, no network. The stacks are the real code (*source*):

* **The requestor**: `ya-smoltcp` 0.1.0 (smoltcp 0.8.1), the version
  `ya-relay-stack` 0.5.0 uses for yagna's VPN, set as `ya-relay-stack`
  sets it: Nagle off, delayed ACK 40 ms, receive buffer 4 MiB, send buffer
  128 KiB, keep-alive 30 s, timeout 120 s; polled when a packet arrives
  and every 250 ms (yagna's poll tick), not on its own timers. IP MTU
  1386 (yagna's frames of 1400 bytes) unless `--req-mtu` says otherwise.
* **The VM**: the stand-in of the measured rows, smoltcp 0.14.0 as
  `ya-relay-measure` pins it: Cubic, 4 MiB buffers, Nagle off, delayed
  ACK 40 ms, its own timers, IP MTU 1220 (`--vm-mtu`), as the VM runtime
  gives a VM's VPN interface. It is not Linux: no SACK, and after a
  timeout it resends from the first hole with a window of the peer's MSS.
* **The line**: the router of `harness/relay-test/netns.sh`, per
  direction netem's one-way delay (half the round trip) and then tbf: the
  rate, a burst of one millisecond at the rate (at least two frames) and
  a queue of one bandwidth-delay product (`--queue` changes it), which
  drops what does not fit. No random loss.
* **The packets**: each IP packet of a stack travels as ya-relay sends it,
  in a UDP datagram of the frame (IP packet and 14 bytes of Ethernet) plus
  168 bytes of yagna's message and 51 of ya-relay's header and encryption;
  on the wire with UDP, IP and Ethernet headers. Above 1500 bytes of IP it
  is split into fragments; the requestor's kernel keeps a fragment whose
  partner was lost for 30 s and at most 4 MiB of them, as Linux does by
  default.
* **The nodes' time**: each node handles one packet at a time, in or
  out, each costing it a processing time (the sweep: 15 us at the
  requestor, 10 us at the VM, each varied by up to 50 % either way at
  random; assumed, not measured).
* **The application**: the VM writes as fast as TCP takes it, the
  requestor reads at once and checks every byte against what was sent.

What it leaves out: ya-relay's sessions and their timing, the tasks and
queues of yagna's net service, the UDP sockets' buffers and their drops,
the VM runtime's path, Linux as the VM's TCP, loss other than the
bottleneck queue's, and any other traffic. So it says which of the old
receiver's defects can stall a download behind this sender on this line,
and how often in ten seeds; not how often yagna's downloads stall.

## The three switches

`vendor/ya-smoltcp`, which `vendor/fetch.sh` makes, is the published
`ya-smoltcp` 0.1.0 with three fixes added behind switches, each off unless its environment variable is
set (to anything), or `--fix` names it:

| switch | environment | the defect it fixes (as smoltcp fixed it later) |
|---|---|---|
| `front` | `REPRO_FIX_FRONT` | a full assembler (32 ranges) drops even the segment at the next expected byte if it ends before the first range (`src/socket/tcp.rs`, `src/storage/assembler.rs`); fixed in smoltcp 0.9.0 (#735) |
| `overlap` | `REPRO_FIX_OVERLAP` | a segment that starts before the next expected byte is refused whole, with a challenge ACK (`tcp.rs`); fixed in smoltcp 0.10.0 (#749) |
| `remove` | `REPRO_FIX_REMOVE` | removing a range from a full assembler empties the wrong slot (`assembler.rs`, `remove_contig_at`); the assembler was rewritten in smoltcp 0.9.0 |

The stack also counts how often the first fix took a segment and how often
a range was removed from a full assembler, and with `REPRO_DUMP` set it
prints the assembler whenever it refuses a segment at the next expected
byte. `vendor/ya-smoltcp.patch` is every change against the published
package.

## Build and run

    cd vpn-download-sim
    vendor/fetch.sh              # once: the old stack's source, patched
    cargo build --release --locked
    target/release/vpn-download-sim --help
    target/release/vpn-download-sim --rate-mbit 100 --rtt-ms 36 \
        --req-proc-us 15 --vm-proc-us 10 --jitter 0.5 --seed 4
    target/release/vpn-download-sim --rate-mbit 100 --rtt-ms 36 \
        --req-proc-us 15 --vm-proc-us 10 --jitter 0.5 --seed 4 \
        --fix front,overlap,remove

Each run prints its settings; what the requestor's application received
(MiB, MiB/s over the run, per connection) and the bottleneck's drops; the
MiB of every second; how many segments the receiver's assembler discarded
("too many holes"); how many bytes read differ from what was sent (always
0 so far); the switches and their counters; and smoltcp's debug messages
by kind. `--trace` adds every data segment, ACK and drop. A run of 30 s
takes about 4 ms of CPU per MiB delivered: milliseconds when it stalls,
about two seconds at 500 Mbit/s. The feature `asm32` gives the VM
stand-in 32 out-of-order ranges instead of smoltcp 0.14's 4 (not used by
the sweep). The tests (`cargo test --release`) run one setting that stalls as it
is and does not with the three fixes or with smoltcp 0.14 as the receiver.

## The sweep

    ./sweep.sh -j 8              # build, then every group; results/
    ./sweep.sh -c 2-9 -j 8 lines # only the five lines, on cores 2 to 9

`sweep.sh -h` lists the groups, the variants and the format of a line.
Every variant of every setting with seeds 1 to 10; the whole sweep is 940
runs, about a minute on 16 cores. It writes one file per group into
`results/` (or `-o DIR`); `results/` holds the files of the run behind
`RESULTS.md`, which the program reproduces exactly (it is deterministic
for a seed).

## Licence

The crate's own code (`src/`, `tests/`, `sweep.sh`, the documents):
MIT OR Apache-2.0, as the repository (`LICENSE-MIT`, `LICENSE-APACHE` at
its root). `vendor/ya-smoltcp` (not kept in the repository): 0BSD, its own licence
(`LICENSE-0BSD.txt` in the package), the changes in
`vendor/ya-smoltcp.patch` under the same terms. Where it comes from:
`vendor/README.md`.
