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

* `smoltcp-0.14.0-sack-recovery.diff`: smoltcp 0.14.0 with SACK-based loss
  recovery (`Socket::set_sack_recovery`), a settable minimum retransmission
  timeout (`Socket::set_min_rto`) and a refused fast retransmit kept
  pending. `src/socket/tcp.rs` only; apply with `git apply` on the commit
  the tool pins. Then, in the copy:

      [patch."https://github.com/scx1332/smoltcp.git"]
      smoltcp = { path = "/path/to/smoltcp" }

  and add the feature `assembler-max-segment-count-32` to the smoltcp
  dependency of `smoltcp-experiments`.

* `add-smoltcp-settings.py TREE`: adds the settings `tcp.sack-recovery` and
  `tcp.min-rto` to the tool in the copy `TREE`, for the build with the
  patched smoltcp.

Pass the binaries of the copies to `matrix.py` as `--bin patched=...`,
`--bin asm32=...` (only the 32-segment feature) and `--bin smol=...`.
