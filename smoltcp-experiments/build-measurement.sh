#!/usr/bin/env bash
# Builds the binaries of the multi-connection measurements
# (docs/multi-connection.md, .github/workflows/measure.yml) from this
# checkout, which stays as it is: smoltcp-experiments in a copy of the
# workspace changed with the files of patches/, all with the `kernel`
# feature, and golem-p2p-sim. The upstream sources (smoltcp 0.14.0 and
# noq-proto 1.6.0, the crates.io releases) come from cargo; the patches are
# applied to copies of them, which the copy's [patch.crates-io] names.
#
#   OUT/patched      noq 1.6.0 with noq-proto's gap limit raised (large QUIC
#                    stream windows); smoltcp as pinned
#   OUT/stock        as patched, with 32 assembler segments (a feature of
#                    smoltcp's own); smoltcp's source as released, no patch
#                    (the relay comparison's row proposed-stock)
#   OUT/patched-rl   as patched, smoltcp with the receive limit
#                    (tcp.buffers = "shared")
#   OUT/smol         as patched, smoltcp with SACK recovery (-2.diff), the
#                    receive limit and 32 assembler segments ("chosen")
#   OUT/raw-patched  golem-p2p-sim of the patched workspace (plain QUIC
#                    streams)
#   OUT/BUILD-INFO   what was built, from what
#   OUT/Cargo.lock   the copy's lock file
#
# Usage: build-measurement.sh OUT
# Environment: BUILD_DIR (the copies and the target directory; default
# OUT/build), RUST_TOOLCHAIN (runs cargo +RUST_TOOLCHAIN if set),
# CARGO_FLAGS (e.g. --offline).
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 OUT" >&2; exit 2; }
mkdir -p "$1"
out=$(cd "$1" && pwd)
root=$(cd "$(dirname "$0")/.." && pwd)
patches=$root/smoltcp-experiments/patches
work=${BUILD_DIR:-$out/build}
mkdir -p "$work"
work=$(cd "$work" && pwd)
cargo=(cargo)
[ -n "${RUST_TOOLCHAIN:-}" ] && cargo+=("+$RUST_TOOLCHAIN")
read -r -a flags <<< "${CARGO_FLAGS:-}"
export CARGO_TARGET_DIR=$work/target

# The copy: the files git knows of (tracked or not ignored).
tree=$work/tree
rm -rf "$tree"
mkdir -p "$tree"
git -C "$root" ls-files -z --cached --others --exclude-standard \
  | (cd "$root" && tar --null --ignore-failed-read -T - -cf -) | tar -xf - -C "$tree"
cd "$tree"

# noq 1.6.0, its noq-proto with the gap limit raised.
"${cargo[@]}" update "${flags[@]}" -p noq@1.4.0 --precise 1.6.0
"${cargo[@]}" update "${flags[@]}" -p noq-proto --precise 1.6.0
"${cargo[@]}" update "${flags[@]}" -p noq-udp --precise 1.6.0
source_of() { # NAME VERSION: the directory of the package's sources
  "${cargo[@]}" metadata "${flags[@]}" --format-version 1 \
    | python3 -c '
import json, os, sys
m = json.load(sys.stdin)
print(os.path.dirname(next(p["manifest_path"] for p in m["packages"]
                           if p["name"] == sys.argv[1] and p["version"] == sys.argv[2])))' "$1" "$2"
}
noq=$(source_of noq-proto 1.6.0)
smol=$(source_of smoltcp 0.14.0)
smoltcp_source() { # where the copy's smoltcp comes from: "registry+..." or "path"
  "${cargo[@]}" metadata "${flags[@]}" --format-version 1 \
    | python3 -c '
import json, sys
m = json.load(sys.stdin)
print(next(p["source"] or "path" for p in m["packages"]
           if p["name"] == "smoltcp" and p["version"] == "0.14.0"))'
}
rm -rf "$work/noq-proto" "$work/smoltcp-rl" "$work/smoltcp-chosen"
cp -r "$noq" "$work/noq-proto"
(cd "$work/noq-proto" && patch -p0 --batch --forward < "$patches/noq-proto-1.6.0-max-chunks.diff")
cp -r "$smol" "$work/smoltcp-rl"
(cd "$work/smoltcp-rl" && patch -p1 --batch --forward < "$patches/smoltcp-0.14.0-recv-limit.diff")
cp -r "$smol" "$work/smoltcp-chosen"
(cd "$work/smoltcp-chosen" && patch -p1 --batch --forward < "$patches/smoltcp-0.14.0-sack-recovery-2.diff" \
  && patch -p1 --batch --forward < "$patches/smoltcp-0.14.0-recv-limit.diff")
python3 - "$work/noq-proto" <<'PY'
import sys
s = open('Cargo.toml').read()
assert s.count('[patch.crates-io]\n') == 1
s = s.replace('[patch.crates-io]\n', '[patch.crates-io]\n# Measurement only: noq-proto 1.6.0 with MAX_CHUNKS raised.\n'
              f'noq-proto = {{ path = "{sys.argv[1]}" }}\n')
open('Cargo.toml', 'w').write(s)
PY
cp Cargo.toml "$work/Cargo.toml.patched"
cp smoltcp-experiments/Cargo.toml "$work/experiments-Cargo.toml"
cp smoltcp-experiments/src/router.rs "$work/router.rs"

build() { # NAME: builds smoltcp-experiments into OUT/NAME
  "${cargo[@]}" build "${flags[@]}" --release -p smoltcp-experiments --features kernel
  cp "$CARGO_TARGET_DIR/release/smoltcp-experiments" "$out/$1"
}
smoltcp_at() { # DIR: the copy's smoltcp, a patched copy of the release
  cp "$work/Cargo.toml.patched" Cargo.toml
  python3 - "$1" <<'PY'
import sys
s = open('Cargo.toml').read()
assert s.count('[patch.crates-io]\n') == 1
s = s.replace('[patch.crates-io]\n', '[patch.crates-io]\n# Measurement only: smoltcp 0.14.0 patched.\n'
              f'smoltcp = {{ path = "{sys.argv[1]}" }}\n')
open('Cargo.toml', 'w').write(s)
PY
  cp "$work/experiments-Cargo.toml" smoltcp-experiments/Cargo.toml
  cp "$work/router.rs" smoltcp-experiments/src/router.rs
}
asm32() { # smoltcp-experiments' smoltcp with 32 out-of-order ranges
  python3 - <<'PY'
p = 'smoltcp-experiments/Cargo.toml'
s = open(p).read()
old = '    "socket-tcp-cubic",\n'
assert s.count(old) == 1
open(p, 'w').write(s.replace(old, old + '    "assembler-max-segment-count-32",\n'))
PY
}
expect_smoltcp() { # registry|path: fails unless the copy's smoltcp comes from there
  local got
  got=$(smoltcp_source)
  case $1:$got in
    registry:registry+https://github.com/rust-lang/crates.io-index | path:path) ;;
    *) echo "smoltcp should come from $1, comes from $got" >&2; exit 1 ;;
  esac
}

expect_smoltcp registry
build patched
"${cargo[@]}" build "${flags[@]}" --release -p golem-p2p-sim
cp "$CARGO_TARGET_DIR/release/golem-p2p-sim" "$out/raw-patched"

# smoltcp as released, with the feature for 32 out-of-order ranges; the
# tool's patched-smoltcp switches stay off (router.rs as it is).
asm32
expect_smoltcp registry
build stock

smoltcp_at "$work/smoltcp-rl"
expect_smoltcp path
python3 "$patches/add-smoltcp-settings.py" "$tree" --recv-limit --no-sack
build patched-rl

smoltcp_at "$work/smoltcp-chosen"
expect_smoltcp path
asm32
python3 "$patches/add-smoltcp-settings.py" "$tree" --recv-limit
build smol

{
  echo "source: $(git -C "$root" rev-parse HEAD 2>/dev/null || echo unknown)$(git -C "$root" diff --quiet HEAD 2>/dev/null || echo ' (with changes)')"
  echo "rustc: $("${cargo[@]}" --version) / $(rustc ${RUST_TOOLCHAIN:+"+$RUST_TOOLCHAIN"} --version)"
  echo "noq: $(grep -A1 '^name = "noq' Cargo.lock | grep -o '"[^"]*"' | tr -d '"' | paste -sd' ')"
  echo "smoltcp: $smol (crates.io 0.14.0; patched copies for patched-rl and smol)"
  for b in patched stock patched-rl smol raw-patched; do
    echo "$b: $(sha256sum < "$out/$b" | cut -c1-16)"
  done
} > "$out/BUILD-INFO"
cp Cargo.lock "$out/Cargo.lock"
cat "$out/BUILD-INFO"
