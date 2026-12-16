#!/usr/bin/env bash
# Fetch ya-smoltcp 0.1.0 as published on crates.io, check it against the
# checksum in ya-relay-measure/Cargo.lock, unpack it into ya-smoltcp/ beside
# this script and apply ya-smoltcp.patch (the three switches). Run once
# before building vpn-download-sim; the unpacked source is not kept in the
# repository.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
name=ya-smoltcp-0.1.0
sum=2d3d0272d5c8132a645101c104d4eebde3cc12f28e5803229c94642bc6a08d63
url=https://static.crates.io/crates/ya-smoltcp/$name.crate

if [ -e "$here/ya-smoltcp" ]; then
  echo "$here/ya-smoltcp exists; remove it to fetch again" >&2
  exit 1
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/$name.crate" "$url"
echo "$sum  $tmp/$name.crate" | sha256sum -c - > /dev/null
tar -xzf "$tmp/$name.crate" -C "$tmp"
# Not part of the source: the upstream repository's CI configuration, a lock
# file that is never used for a dependency, cargo's extraction marker.
rm -rf "$tmp/$name/.github" "$tmp/$name/Cargo.lock" "$tmp/$name/.cargo-ok"
patch -s -p1 -d "$tmp/$name" < "$here/ya-smoltcp.patch"
mv "$tmp/$name" "$here/ya-smoltcp"
echo "ya-smoltcp 0.1.0 with the switches is in $here/ya-smoltcp"
