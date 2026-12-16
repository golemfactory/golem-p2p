# Patches of the measurement builds

`docs/tcp-over-quic-results.md` and `docs/simulated-network.md` mark some
cells *patched* or name a variant of smoltcp. Those builds are not part of
the workspace; they are made from a copy of the repository with the files
here. Nothing here is used by a normal build.

* `noq-proto-1.6.0-max-chunks.diff`: noq-proto 1.6.0 with the gap limit of
  the stream reassembly raised (`MAX_CHUNKS`, 1024 to 65536). Needed for
  QUIC stream windows above about 2 MiB (`docs/simulated-network.md`,
  section 5). Apply it to the sources of noq-proto 1.6.0 (`patch -p0` in the
  crate's directory), move the workspace to noq 1.6.0, and point the copy's
  `Cargo.toml` at the result:

      [patch.crates-io]
      noq-proto = { path = "/path/to/noq-proto-1.6.0" }

* `noq-1.6.0-driver-budget.diff`: noq 1.6.0 whose connection driver
  handles at most 64 events (mostly received datagrams) per poll and then
  transmits. Each event costs a unit of tokio's cooperative budget (128 per
  poll of a task); with more waiting, the unpatched driver spends the whole
  budget on them, its transmits then find the socket "not ready", and a
  busy receiver sends its acknowledgements and stream data late or, through
  iroh, not at all (iroh drops a transmit its socket is not ready for). Used
  with the patch above by `harness/relay-test/build.sh patched-driver`;
  applied the same way to the sources of noq 1.6.0, with
  `noq = { path = "/path/to/noq-1.6.0" }` added to `[patch.crates-io]`.

* `smoltcp-0.14.0-sack-recovery.diff`: smoltcp 0.14.0 with SACK-based loss
  recovery (`Socket::set_sack_recovery`), a settable minimum retransmission
  timeout (`Socket::set_min_rto`) and a refused fast retransmit kept
  pending. `src/socket/tcp.rs` only; apply with `git apply` (or `patch
  -p1`) to the sources of smoltcp 0.14.0 as released on crates.io, the
  version the tool pins. Then, in the copy's `[patch.crates-io]` (the
  workspace has that section already; a second one is an error):

      smoltcp = { path = "/path/to/smoltcp" }

  and add the feature `assembler-max-segment-count-32` to the smoltcp
  dependency of `smoltcp-experiments`.

* `smoltcp-0.14.0-sack-recovery-2.diff`: the same, reviewed and corrected
  (`docs/datagram-carrier.md`, section 9): the reported ranges are
  forgotten when the receiver discards data it reported (reneging), a
  refused fast retransmit is dropped once the ACK passes it and the
  retransmission timer re-armed, retransmitted segments stop where
  reported data starts, retransmitted holes give no RTT sample, ranges
  beyond the sent data are cut, a hole is resent once per recovery, and a
  lost retransmission of the first missing segment is resent when data
  sent after it is reported. Nine tests added; applied the same way, to
  the same release, instead of the first version. The D tables of
  `matrix.py` and the smoltcp ends called *chosen* in table KD use it
  (build `smol`); table `DO` the first version (build `smolorig`).

* `smoltcp-0.14.0-recv-limit.diff`: smoltcp 0.14.0 with a limit on the
  receive window (`Socket::set_recv_limit`): unread data plus the window
  the socket advertises stay within the limit, as if the receive buffer had
  that capacity, while the buffer and the window scale keep theirs; the
  right edge of a window already advertised does not move back, so a lower
  limit takes effect as data arrives. Without a limit nothing changes. One
  test added; `git apply` (or `patch -p1`) to smoltcp 0.14.0 as released,
  alone or after `smoltcp-0.14.0-sack-recovery-2.diff`. The tool's
  `tcp.buffers = "shared"` needs it (`docs/multi-connection.md`).

* `add-smoltcp-settings.py TREE [--recv-limit] [--no-sack]`: switches on
  the settings `tcp.sack-recovery` and `tcp.min-rto` of the tool in the
  copy `TREE` (they exist in every build but are refused unless the build
  has the patched smoltcp), for the build with the patched smoltcp;
  `--recv-limit` also `tcp.buffers = "shared"` (smoltcp with the
  receive-limit patch), `--no-sack` without the first two (smoltcp with
  only the receive limit).

* `../build-measurement.sh OUT` makes the builds of
  `docs/multi-connection.md` from a checkout (`patched`, `patched-rl`:
  smoltcp with the receive limit, `smol`: SACK recovery, the receive limit
  and 32 assembler segments, `raw-patched`), as the workflow
  `.github/workflows/measure.yml` does, and `stock`, `patched` with 32
  assembler segments and smoltcp as released, no patch (the relay
  comparison's row `proposed-stock`).

* `ya-smoltcp-0.1.0-timer-fix.diff`: `ya-smoltcp` 0.1.0 (smoltcp 0.8.1, the
  fork yagna's VPN links) with the retransmission timer kept running until
  everything sent is acknowledged, ported from upstream smoltcp 0.9 to 0.13
  (branch `ya-smoltcp-timer-fix` of the fork, version 0.1.1;
  `docs/smoltcp-versions.md`). `git apply --include='src/*'` applies it to
  the crates.io sources of 0.1.0 (the `Cargo.toml` part, the version, only
  to the fork's commit d0d62f9 they were published from); set the version
  to 0.1.1, then, in the copy:

      [patch.crates-io]
      ya-smoltcp = { path = "/path/to/ya-smoltcp" }

  with the `smoltcp-081` dependency of `smoltcp-experiments` relaxed from
  `=0.1.0` to `0.1` and the crates.io `ya-smoltcp` entry removed from the
  copy's `Cargo.lock`.

* `ya-smoltcp-0.1.0-assembler-fix.diff`: `ya-smoltcp` 0.1.0 with the next
  expected segment always accepted, even when the receiver already holds
  its maximum of out-of-order ranges (a port of upstream smoltcp 8bd28ab,
  v0.9.0; `docs/smoltcp-versions.md`). `git apply --include='src/*'` on the
  crates.io sources of 0.1.0; the version stays 0.1.0, so the copy needs
  only

      [patch.crates-io]
      ya-smoltcp = { path = "/path/to/ya-smoltcp" }

  and the crates.io `ya-smoltcp` entry removed from its `Cargo.lock`.

* `ya-smoltcp-0.1.0-retransmit-fix.diff`: `ya-smoltcp` 0.1.0 acting on an
  expired retransmission timer, and on a fast retransmit, even when new
  data could be sent (before, both waited until nothing new could be sent;
  upstream changed this in smoltcp 0.14.0, d84a898). Applied like the
  assembler fix. The *fixes* build of `docs/smoltcp-versions.md` has all
  three `ya-smoltcp` diffs, applied in the order timer fix, assembler fix,
  retransmit fix, at version 0.1.0.

Pass the binaries of the copies to `matrix.py` as `--bin patched=...`,
`--bin asm32=...` (only the 32-segment feature), `--bin smol=...`, `--bin
smolorig=...` (the first version of the SACK patch), `--bin
shipped-timerfix=...` and `--bin patched-timerfix=...` (the timer fix
without and with the noq-proto patch), `--bin shipped-asmfix=...` and
`--bin patched-asmfix=...` (the assembler fix), `--bin shipped-fixes=...`
and `--bin patched-fixes=...` (all three).
