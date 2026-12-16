#!/usr/bin/env bash
# The sweep behind RESULTS.md and docs/ya-relay-comparison.md, section 10.2:
# every setting with ten seeds, each with the old stack as it is, with its
# fixes switched on one by one and together, and with smoltcp 0.14 as the
# receiver instead.
#
# Usage: vpn-download-sim/sweep.sh [-b BIN] [-o DIR] [-c CORES] [-j JOBS] [GROUP...]
#   -b BIN    the simulation's binary (default: built here with cargo,
#             `cargo build --release --locked`, after vendor/fetch.sh)
#   -o DIR    where the result files go (default: results beside this script)
#   -c CORES  run every simulation on these cores (taskset -c CORES)
#   -j JOBS   lines computed at once (default 1); each line is ten runs
#   GROUP     lines, frag, conns5, deep-queue (default: all four)
#
# Groups and files (one line per setting and variant):
#   lines       line-RATExRTT.txt for the five lines without loss of the
#               shaped network (20 x 36, 100 x 36, 100 x 90, 100 x 150,
#               500 x 36; Mbit/s x ms), one connection, the two ends' MSS
#               as in CI (VM 1180, requestor 1346) and both at 1180
#   frag        frag.txt: 100 x 36 with both ends' MSS at 1346
#   conns5      conns5.txt: 100 x 36 and 100 x 90 with five connections
#   deep-queue  deep-queue.txt: 20 x 36, 100 x 36 and 100 x 90 with a
#               bottleneck queue of 1 300 000 bytes, the old stack as it is
#
# Variants: base (as it is), front, overlap, remove (one fix each), both
# (front and overlap), all3 (all three fixes), rx014 (smoltcp 0.14 as the
# requestor's TCP). Every run: 30 s, both nodes' processing time per packet
# (requestor 15 us, VM 10 us, each varied by +-50 %), seeds 1 to 10.
#
# A line: the setting, the variant, its options; how many of the ten runs
# stalled (seconds 16 to 30 delivered less than 5 % of what seconds 1 to 15
# did), removed a range from a full assembler (defect 3's code ran) and
# read a byte that differs from what was sent; then each run's MiB/s over
# the 30 s.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
bin=""
out="$here/results"
cores=""
jobs=1
while getopts "b:o:c:j:h" opt; do
  case $opt in
    b) bin=$OPTARG ;;
    o) out=$OPTARG ;;
    c) cores=$OPTARG ;;
    j) jobs=$OPTARG ;;
    *)
      sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'
      exit 2
      ;;
  esac
done
shift $((OPTIND - 1))
groups=("$@")
[ ${#groups[@]} -gt 0 ] || groups=(lines frag conns5 deep-queue)
[[ $jobs =~ ^[1-9][0-9]*$ ]] || { echo "sweep.sh: -j needs a number" >&2; exit 2; }

if [ -z "$bin" ]; then
  # The old stack's source, fetched and patched once.
  [ -d "$here/vendor/ya-smoltcp" ] || "$here/vendor/fetch.sh" >&2
  bin=$(cargo build --release --locked --manifest-path "$here/Cargo.toml" \
    --message-format=json | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -n 1)
fi
[ -x "$bin" ] || { echo "sweep.sh: no binary ${bin:-built}" >&2; exit 1; }
pin=()
[ -z "$cores" ] || pin=(taskset -c "$cores")
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

common=(--req-proc-us 15 --vm-proc-us 10 --jitter 0.5)

# variant_args VARIANT: the options that make the variant.
variant_args() {
  case $1 in
    base) ;;
    front) echo "--fix front" ;;
    overlap) echo "--fix overlap" ;;
    remove) echo "--fix remove" ;;
    both) echo "--fix front,overlap" ;;
    all3) echo "--fix front,overlap,remove" ;;
    rx014) echo "--receiver 014" ;;
    *)
      echo "sweep.sh: no variant $1" >&2
      exit 2
      ;;
  esac
}

# one_line FILE RATE RTT VARIANT OPTIONS...: ten seeds of one setting.
one_line() {
  local file=$1 rate=$2 rtt=$3 variant=$4
  shift 4
  local extra s r v stalls=0 full=0 bad=0 runs=""
  read -r -a extra <<< "$(variant_args "$variant")"
  for s in 1 2 3 4 5 6 7 8 9 10; do
    r=$("${pin[@]}" "$bin" --rate-mbit "$rate" --rtt-ms "$rtt" "${common[@]}" \
      --seed "$s" "$@" "${extra[@]}" 2>&1)
    v=$(sed -n 's/^delivered .* = \([0-9.]*\) MiB\/s.*/\1/p' <<< "$r")
    stalls=$((stalls + $(awk '/^per second MiB:/ {
        a = 0; b = 0
        for (i = 4; i <= NF; i++) { if (i - 3 <= 15) a += $i; else b += $i }
        print (b < 0.05 * (a > 1e-9 ? a : 1e-9)) ? 1 : 0 }' <<< "$r")))
    [ "$(sed -n 's/.*every slot full \([0-9]*\).*/\1/p' <<< "$r")" -gt 0 ] && full=$((full + 1))
    [ "$(sed -n 's/^bytes read that differ from what was sent: \([0-9]*\).*/\1/p' <<< "$r")" -gt 0 ] \
      && bad=$((bad + 1))
    runs="$runs $v"
  done
  printf '%-8s %-8s %-30s stalls %2d/10 fullremove %2d/10 corrupt %2d/10:%s\n' \
    "${rate}x${rtt}" "$variant" "$*${extra[*]:+ ${extra[*]}}" "$stalls" "$full" "$bad" "$runs" > "$file"
}

# The lines to compute: FILE RATE RTT VARIANT OPTIONS...
plan=()
variants=(base front overlap remove both all3 rx014)
add() { plan+=("$*"); }
for g in "${groups[@]}"; do
  case $g in
    lines)
      for line in 20x36 100x36 100x90 100x150 500x36; do
        for mss in "--vm-mtu 1220" "--vm-mtu 1220 --req-mtu 1220"; do
          for v in "${variants[@]}"; do
            add "line-$line.txt ${line%x*} ${line#*x} $v $mss"
          done
        done
      done
      ;;
    frag)
      for v in "${variants[@]}"; do add "frag.txt 100 36 $v --vm-mtu 1386"; done
      ;;
    conns5)
      for rtt in 36 90; do
        for v in "${variants[@]}"; do add "conns5.txt 100 $rtt $v --vm-mtu 1220 --conns 5"; done
      done
      ;;
    deep-queue)
      for line in 20x36 100x36 100x90; do
        add "deep-queue.txt ${line%x*} ${line#*x} base --vm-mtu 1220 --queue 1300000"
      done
      ;;
    *)
      echo "sweep.sh: no group $g (lines, frag, conns5, deep-queue)" >&2
      exit 2
      ;;
  esac
done

# Each line into a file of its own, JOBS at once; then the files in order.
running=0
for i in "${!plan[@]}"; do
  read -r -a p <<< "${plan[$i]}"
  one_line "$tmp/$i" "${p[@]:1}" &
  running=$((running + 1))
  if [ "$running" -ge "$jobs" ]; then
    wait -n
    running=$((running - 1))
  fi
done
wait
declare -A started=()
for i in "${!plan[@]}"; do
  read -r -a p <<< "${plan[$i]}"
  f="$out/${p[0]}"
  if [ -z "${started[$f]:-}" ]; then
    : > "$f"
    started[$f]=1
  fi
  cat "$tmp/$i" >> "$f"
  cat "$tmp/$i"
done
