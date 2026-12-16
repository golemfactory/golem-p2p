# The old stack's source: ya-smoltcp 0.1.0

`fetch.sh` makes `ya-smoltcp/` here: the crate `ya-smoltcp` 0.1.0 as
published on crates.io, with `ya-smoltcp.patch` applied. It is the TCP/IP
stack of `ya-relay-stack` 0.5.0 (its `Cargo.toml` asks for
`ya-smoltcp = "0.1"`), which is yagna's VPN stack at the revision yagna
pins (ya-relay `c92a75b0cf062fcc9dbb3ea2a034d913e5fad8e5`). It is
smoltcp 0.8.1 under another name. The unpacked source is not kept in this
repository; run `./fetch.sh` once before building.

Where it comes from:

* package: `ya-smoltcp` 0.1.0 on crates.io, `.crate` SHA-256
  `2d3d0272d5c8132a645101c104d4eebde3cc12f28e5803229c94642bc6a08d63`
  (the checksum in `ya-relay-measure/Cargo.lock`; `fetch.sh` checks it);
* repository (its `Cargo.toml`): https://github.com/golemfactory/smoltcp;
* revision (its `.cargo_vcs_info.json`):
  `d0d62f92936854fde40b5e52168399c75f314259`, the crate at the root of
  the repository;
* licence: 0BSD (its `Cargo.toml` and `LICENSE-0BSD.txt`).

Changed by the patch: three files, `src/lib.rs` (the module `repro`: the
switches and counters), `src/storage/assembler.rs` and
`src/socket/tcp.rs` (the three fixes behind the switches, the counters
and the `REPRO_DUMP` print). `ya-smoltcp.patch` is a unified diff against
the published package. Removed by `fetch.sh`: `.github/` (the upstream
repository's CI configuration), `Cargo.lock` (never used for a
dependency) and cargo's extraction marker `.cargo-ok`. Everything else is
as published.
