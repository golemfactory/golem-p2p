#!/usr/bin/env bash
# Builds smoltcp-experiments (release) for the relay test and writes what
# was built to OUT_DIR/build.json.
#
# Usage: harness/relay-test/build.sh shipped|patched|patched-driver OUT_DIR
#
#   shipped  the QUIC library as in Cargo.lock (noq-proto 1.4.0). Its stream
#            reassembly closes a connection whose stream window is above
#            about 2 MiB when the reader falls behind (docs/simulated-
#            network.md, section 5).
#   patched  noq and noq-proto 1.6.0 with the gap limit raised
#            (smoltcp-experiments/patches/noq-proto-1.6.0-max-chunks.diff),
#            the build of the large-window measurements in
#            docs/tcp-over-quic-results.md. Changes Cargo.lock in this
#            checkout: run it in a throwaway checkout (CI) or a copy.
#   patched-driver
#            patched, and noq's connection driver handles at most 64
#            received datagrams per poll, so that tokio's cooperative
#            budget leaves room for its transmits
#            (smoltcp-experiments/patches/noq-1.6.0-driver-budget.diff).
set -euo pipefail

if [ $# -ne 2 ]; then
  echo "usage: $0 shipped|patched|patched-driver OUT_DIR" >&2
  exit 2
fi
variant=$1 out=$2
mkdir -p "$out"
# Extra cargo options of the build (the patch); later cargo calls use them
# with --locked, so that they cannot resolve the dependencies anew.
cfg=()
package() { # NAME FIELD
  cargo metadata --format-version 1 --locked "${cfg[@]}" |
    jq -r --arg n "$1" --arg f "$2" '[.packages[] | select(.name == $n) | .[$f] // "none"] | join(",")'
}

case $variant in
  shipped)
    cargo build --release --locked -p smoltcp-experiments
    ;;
  patched | patched-driver)
    # noq 1.6.0 needs noq-proto and noq-udp 1.6 or later: all three at 1.6.0.
    cargo update -p noq --precise 1.6.0
    cargo update -p noq-proto --precise 1.6.0
    cargo update -p noq-udp --precise 1.6.0
    for p in noq noq-proto noq-udp; do
      [ "$(package "$p" version)" = 1.6.0 ] || {
        echo "$p is not 1.6.0 after the update" >&2
        exit 1
      }
    done
    # The registry's sources (checked against Cargo.lock's checksum), copied
    # and patched.
    src=$(dirname "$(package noq-proto manifest_path)")
    noq_src=$(dirname "$(package noq manifest_path)")
    dir=$(mktemp -d)/noq-proto-1.6.0
    cp -r "$src" "$dir"
    patch -d "$dir" -p0 --forward < smoltcp-experiments/patches/noq-proto-1.6.0-max-chunks.diff
    grep -q 'const MAX_CHUNKS: usize = 1 << 16;' "$dir/src/connection/assembler.rs"
    cfg=(--config "patch.crates-io.noq-proto.path=\"$dir\"")
    if [ "$variant" = patched-driver ]; then
      dir=$(mktemp -d)/noq-1.6.0
      cp -r "$noq_src" "$dir"
      patch -d "$dir" -p0 --forward < smoltcp-experiments/patches/noq-1.6.0-driver-budget.diff
      grep -q 'const MAX_EVENTS_PER_POLL: usize = 64;' "$dir/src/connection.rs"
      cfg+=(--config "patch.crates-io.noq.path=\"$dir\"")
    fi
    cargo build --release -p smoltcp-experiments "${cfg[@]}"
    # The build used the patched copies (a path dependency has no source).
    [ "$(package noq-proto source)" = none ] || {
      echo "noq-proto is not the patched copy" >&2
      exit 1
    }
    if [ "$variant" = patched-driver ] && [ "$(package noq source)" != none ]; then
      echo "noq is not the patched copy" >&2
      exit 1
    fi
    ;;
  *)
    echo "unknown variant: $variant" >&2
    exit 2
    ;;
esac

cp "${CARGO_TARGET_DIR:-target}/release/smoltcp-experiments" "$out/"
jq -n --arg variant "$variant" --arg noq "$(package noq version)" \
  --arg noq_proto "$(package noq-proto version)" \
  --arg commit "$(git rev-parse --short HEAD 2> /dev/null || echo unknown)" \
  --arg rustc "$(rustc --version)" \
  '{variant: $variant, noq: $noq, noq_proto: $noq_proto, commit: $commit, rustc: $rustc}' \
  > "$out/build.json"
cat "$out/build.json"
