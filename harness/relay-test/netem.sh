#!/usr/bin/env bash
# Delay profiles of the relay test (.github/workflows/relay-test.yml): each
# pair of nodes runs with one profile, set with tc netem in its runners'
# kernels.
#
# Usage: harness/relay-test/netem.sh COMMAND
#   matrix DELAYS OUTPUT
#                  append the pairs for DELAYS (profiles separated by commas,
#                  at most MAX_PAIRS) to OUTPUT as `pairs=JSON` (for
#                  $GITHUB_OUTPUT) and list them
#   plan PROFILE IFACE
#                  print the commands `set` runs for PROFILE on IFACE
#   selftest       check the profile parsing, the queue limit and the
#                  matrix
#   preflight      describe the runner's kernel and network interface
#                  (no addresses) in $RT_OUT/environment.json
#   set            apply $RT_PROFILE to this runner (sudo); what was done
#                  goes to $RT_OUT/netem.json
#   stats          add the qdisc statistics after the runs to
#                  $RT_OUT/netem.json; fails if netem dropped packets
#   clear          remove the qdisc that `set` installed
#
# A profile is DELAY[/FIELD]...
#   DELAY   the round trip added between the two nodes, 0ms to 400ms in
#           whole milliseconds. Each node delays the UDP packets it sends by
#           half of it, so the two directions together add DELAY to the
#           round trip. The base round trip between the two runners comes on
#           top and is whatever the runners have.
#   0ms     leaves the runner's qdisc untouched.
#   netem   (field) install the qdisc even for 0ms: the control that shows
#           what the qdisc alone costs.
# More netem settings (loss, a rate limit) would be further fields.
#
# The qdisc: a prio root with two bands. Everything goes to band 1 (the
# kernel's default FIFO), except UDP, which filters send to band 2: netem
# with the delay. TCP, which carries the runner's own traffic to GitHub and
# the relay's HTTPS connection, is not delayed; the UDP on a runner is the
# node's QUIC and DNS lookups.
#
# The netem queue limit: netem keeps every delayed packet in its queue and
# drops packets once it holds `limit` of them (the default of tc is 1000).
# The limit allows LIMIT_GBIT of 1200-byte packets (the smallest full QUIC
# packet) for the one-way delay plus LIMIT_SLACK_US. `stats` checks that
# netem dropped nothing.
#
# UDP segmentation offload: the QUIC library hands the kernel buffers of
# several packets, which pass the qdisc as one and are split after it (by
# the kernel or the network card). netem delays such a buffer as a whole,
# which delays each of its packets by the same time, and counts it as one
# packet against its limit, so the limit above has more margin still. netem
# splits buffers only to corrupt packets, which no profile does. Switching
# the card's offloads off would not change what netem sees, so they stay as
# they are; preflight records them. With a delay, netem also releases each
# packet from the sending socket's buffer when it queues it, so that buffer
# does not cap the rate at its size per delay.
#
# Settings (environment): RT_OUT (results), RT_PROFILE (set), and
# RT_NETEM_DRY_RUN=1 to print the commands of `set` and `clear` instead of
# running them.
set -euo pipefail

MAX_PAIRS=8
MAX_DELAY_MS=400
LIMIT_GBIT=25
LIMIT_SLACK_US=20000
LIMIT_PACKET=1200
# The kernel's handles of the qdiscs that `set` installs.
ROOT=1:
BAND=1:2
NETEM=20:

fail() {
  echo "::error::$1"
  if [ -n "${RT_OUT:-}" ]; then
    mkdir -p "$RT_OUT"
    echo "$1" >> "$RT_OUT/errors.txt"
  fi
  exit 1
}

# netem's queue limit for a one-way delay in microseconds.
limit_for() {
  local us=$1 bytes_per_us=$((LIMIT_GBIT * 1000 / 8))
  echo $(((bytes_per_us * (us + LIMIT_SLACK_US) + LIMIT_PACKET - 1) / LIMIT_PACKET))
}

# Parses a profile into P_DELAY_MS, P_ONE_WAY_US, P_NETEM (true/false),
# P_LIMIT and P_SLUG (for artifact names). Returns 1 with P_ERROR set if the
# profile is not valid.
parse_profile() {
  local p=$1 field rest
  local -a fields
  P_ERROR=
  if ! [[ $p =~ ^([0-9]{1,3})ms(/.*)?$ ]]; then
    P_ERROR="profile '$p': must start with a delay of 0ms to ${MAX_DELAY_MS}ms"
    return 1
  fi
  P_DELAY_MS=$((10#${BASH_REMATCH[1]}))
  rest=${BASH_REMATCH[2]:-}
  if ((P_DELAY_MS > MAX_DELAY_MS)); then
    P_ERROR="profile '$p': delay above ${MAX_DELAY_MS}ms"
    return 1
  fi
  P_NETEM=false
  ((P_DELAY_MS > 0)) && P_NETEM=true
  if [[ $rest =~ (^/|/)$|// ]]; then
    P_ERROR="profile '$p': empty field"
    return 1
  fi
  IFS=/ read -ra fields <<< "${rest#/}"
  for field in "${fields[@]}"; do
    case $field in
      netem) P_NETEM=true ;;
      *)
        P_ERROR="profile '$p': unknown field '$field' (only netem)"
        return 1
        ;;
    esac
  done
  P_ONE_WAY_US=$((P_DELAY_MS * 1000 / 2))
  P_LIMIT=0
  if [ "$P_NETEM" = true ]; then
    P_LIMIT=$(limit_for "$P_ONE_WAY_US")
  fi
  P_SLUG=${p//\//-}
}

# The pairs of a profile list as `pairs=JSON`: a key (for job and artifact
# names), the profile and what it means.
pairs_line() {
  local list=$1 p i=0 pairs=
  local -a profiles
  IFS=, read -ra profiles <<< "${list// /}"
  ((${#profiles[@]} >= 1)) || fail "delays: no profile"
  ((${#profiles[@]} <= MAX_PAIRS)) || fail "delays: ${#profiles[@]} profiles, at most $MAX_PAIRS"
  for p in "${profiles[@]}"; do
    i=$((i + 1))
    parse_profile "$p" || fail "delays: $P_ERROR"
    pairs+=$(jq -nc --arg key "p$i-$P_SLUG" --arg profile "$p" --argjson delay_ms "$P_DELAY_MS" \
      --argjson one_way_us "$P_ONE_WAY_US" --argjson netem "$P_NETEM" --argjson limit "$P_LIMIT" \
      '{key: $key, profile: $profile, delay_ms: $delay_ms, one_way_us: $one_way_us,
        netem: $netem, limit: $limit}')
  done
  jq -sc '"pairs=" + tojson' -r <<< "$pairs"
}

matrix() {
  local line
  if ! line=$(pairs_line "$1"); then
    echo "$line"
    exit 1
  fi
  echo "$line" >> "$2"
  jq -r '.[] | "\(.key): \(.profile), added round trip \(.delay_ms) ms, "
    + (if .netem then "netem \(.one_way_us) us one way, limit \(.limit) packets" else "qdisc untouched" end)' \
    <<< "${line#pairs=}"
}

# The commands that install the qdisc of a profile on an interface, one per
# line (none for a profile without netem).
commands() {
  local iface=$2
  parse_profile "$1" || fail "$P_ERROR"
  [ "$P_NETEM" = true ] || return 0
  echo "sudo tc qdisc replace dev $iface root handle $ROOT prio bands 2 priomap 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0"
  echo "sudo tc qdisc replace dev $iface parent $BAND handle $NETEM netem delay ${P_ONE_WAY_US}us limit $P_LIMIT"
  echo "sudo tc filter add dev $iface parent $ROOT protocol ip prio 1 u32 match ip protocol 17 0xff flowid $BAND"
  echo "sudo tc filter add dev $iface parent $ROOT protocol ipv6 prio 2 u32 match ip6 protocol 17 0xff flowid $BAND"
}

# The interface of the default route (its name only).
default_iface() {
  ip -j route show default 2> /dev/null | jq -r '[.[].dev // empty][0] // empty'
}

module_state() {
  if [ -d /sys/module/sch_netem ]; then
    echo loaded
  elif modinfo -n sch_netem > /dev/null 2>&1; then
    echo available
  else
    echo missing
  fi
}

preflight() {
  local iface offloads qdisc
  : "${RT_OUT:?}"
  mkdir -p "$RT_OUT"
  iface=$(default_iface)
  [ -n "$iface" ] || fail "no default route: cannot tell which interface to delay"
  offloads=$(ethtool -k "$iface" 2> /dev/null |
    awk -F': ' '/^(tx-udp-segmentation|generic-segmentation-offload|tcp-segmentation-offload|generic-receive-offload|rx-udp-gro-forwarding|rx-gro-list):/ {print $1 "\t" $2}' |
    jq -Rn '[inputs | split("\t") | {(.[0]): .[1]}] | add // {}')
  qdisc=$(tc -s -j qdisc show dev "$iface")
  jq -n --arg kernel "$(uname -r)" --arg iface "$iface" \
    --argjson mtu "$(cat "/sys/class/net/$iface/mtu")" \
    --argjson tx_queues "$(find "/sys/class/net/$iface/queues" -maxdepth 1 -name 'tx-*' | wc -l)" \
    --arg driver "$(ethtool -i "$iface" 2> /dev/null | awk '/^driver:/ {print $2}')" \
    --argjson offloads "$offloads" \
    --arg default_qdisc "$(cat /proc/sys/net/core/default_qdisc 2> /dev/null)" \
    --argjson wmem_max "$(cat /proc/sys/net/core/wmem_max)" \
    --argjson rmem_max "$(cat /proc/sys/net/core/rmem_max)" \
    --arg module "$(module_state)" --argjson qdisc "$qdisc" \
    '{kernel: $kernel, interface: $iface, mtu: $mtu, tx_queues: $tx_queues,
      driver: $driver, offloads: $offloads, default_qdisc: $default_qdisc,
      wmem_max: $wmem_max, rmem_max: $rmem_max, netem_module: $module,
      qdisc_before: $qdisc}' > "$RT_OUT/environment.json"
  jq 'del(.qdisc_before)' "$RT_OUT/environment.json"
  echo "qdisc of $iface:"
  tc -s qdisc show dev "$iface" || true
}

# Loads sch_netem, installing the kernel's extra modules if it is not there.
# Prints how it was found.
load_module() {
  local pkg
  pkg=linux-modules-extra-$(uname -r)
  if [ -d /sys/module/sch_netem ]; then
    echo loaded
  elif sudo modprobe sch_netem > /dev/null 2>&1; then
    echo modprobe
  elif timeout 120 sudo apt-get update -qq > /dev/null 2>&1 &&
    timeout 240 sudo env DEBIAN_FRONTEND=noninteractive \
      apt-get install -y -qq --no-install-recommends "$pkg" > /dev/null 2>&1 &&
    sudo modprobe sch_netem > /dev/null 2>&1; then
    echo "installed $pkg"
  else
    return 1
  fi
}

set_profile() {
  local iface cmds module=none line dry=false
  local -a cmd
  : "${RT_OUT:?}" "${RT_PROFILE:?}"
  mkdir -p "$RT_OUT"
  [ "${RT_NETEM_DRY_RUN:-}" = 1 ] && dry=true
  parse_profile "$RT_PROFILE" || fail "$P_ERROR"
  iface=$(default_iface)
  [ -n "$iface" ] || fail "no default route: cannot tell which interface to delay"
  cmds=$(commands "$RT_PROFILE" "$iface")
  if [ -z "$cmds" ]; then
    echo "profile $RT_PROFILE: no qdisc change"
  elif [ "$dry" = true ]; then
    echo "profile $RT_PROFILE (dry run): would run"
    while IFS= read -r line; do echo "  $line"; done <<< "$cmds"
  else
    module=$(load_module) ||
      fail "sch_netem is not available in kernel $(uname -r): modprobe failed and linux-modules-extra-$(uname -r) could not be installed"
    echo "sch_netem: $module"
    while IFS= read -r line; do
      echo "+ $line"
      read -ra cmd <<< "$line"
      "${cmd[@]}" || fail "profile $RT_PROFILE: failed: $line"
    done <<< "$cmds"
  fi
  jq -n --arg profile "$RT_PROFILE" --argjson delay_ms "$P_DELAY_MS" \
    --argjson one_way_us "$P_ONE_WAY_US" --argjson netem "$P_NETEM" --argjson limit "$P_LIMIT" \
    --arg iface "$iface" --argjson dry_run "$dry" --arg module "$module" \
    --argjson applied "$([ -n "$cmds" ] && [ "$dry" = false ] && echo true || echo false)" \
    --arg commands "$cmds" \
    '{profile: $profile, delay_ms: $delay_ms, one_way_us: $one_way_us, netem: $netem,
      limit: $limit, interface: $iface, applied: $applied, dry_run: $dry_run,
      module: $module, commands: ($commands | split("\n") | map(select(. != "")))}' \
    > "$RT_OUT/netem.json"
  # For the log only.
  echo "qdisc of $iface:"
  tc -s qdisc show dev "$iface" || true
  tc filter show dev "$iface" || true
}

stats() {
  local iface after netem drops
  : "${RT_OUT:?}"
  if [ ! -s "$RT_OUT/netem.json" ]; then
    echo "no delay was set: nothing to check"
    return 0
  fi
  iface=$(jq -r .interface "$RT_OUT/netem.json")
  echo "qdisc of $iface after the runs:"
  tc -s qdisc show dev "$iface" || true
  tc -s filter show dev "$iface" || true
  after=$(tc -s -j qdisc show dev "$iface")
  netem=$(jq -c --arg h "$NETEM" '[.[] | select(.kind == "netem" and .handle == $h)][0]
    | if . then {bytes, packets, drops, overlimits, requeues, backlog, qlen} else null end' <<< "$after")
  jq --argjson after "$after" --argjson netem "$netem" \
    '.qdisc_after = $after | .netem_stats = $netem' "$RT_OUT/netem.json" > "$RT_OUT/netem.json.tmp"
  mv "$RT_OUT/netem.json.tmp" "$RT_OUT/netem.json"
  if [ "$(jq -r .applied "$RT_OUT/netem.json")" != true ]; then
    if [ "$netem" != null ]; then
      fail "a netem qdisc is on $iface, but this profile set none"
    fi
    echo "profile $(jq -r .profile "$RT_OUT/netem.json"): no qdisc was set"
    return 0
  fi
  [ "$netem" != null ] || fail "the netem qdisc of this profile is no longer on $iface"
  drops=$(jq -r .drops <<< "$netem")
  echo "netem: $(jq -r '"\(.packets) packets, \(.bytes) bytes, \(.drops) dropped, \(.backlog) bytes still queued"' <<< "$netem")"
  if [ "$drops" != 0 ]; then
    fail "netem dropped $drops packets on this runner (queue limit $(jq -r .limit "$RT_OUT/netem.json")): the delay queue overflowed, so this pair's result is not valid"
  fi
}

clear_profile() {
  local iface
  : "${RT_OUT:?}"
  if [ ! -s "$RT_OUT/netem.json" ] || [ "$(jq -r .applied "$RT_OUT/netem.json")" != true ]; then
    if [ -s "$RT_OUT/netem.json" ] && [ "$(jq -r '.dry_run and .netem' "$RT_OUT/netem.json")" = true ]; then
      echo "dry run: would run: sudo tc qdisc del dev $(jq -r .interface "$RT_OUT/netem.json") root"
    fi
    echo "nothing to remove"
    return 0
  fi
  iface=$(jq -r .interface "$RT_OUT/netem.json")
  echo "+ sudo tc qdisc del dev $iface root"
  sudo tc qdisc del dev "$iface" root
  tc qdisc show dev "$iface" || true
}

selftest() {
  local n=0 bad=0 got
  expect() { # DESCRIPTION EXPECTED ACTUAL
    n=$((n + 1))
    if [ "$2" != "$3" ]; then
      echo "FAIL: $1: expected '$2', got '$3'"
      bad=$((bad + 1))
    fi
  }
  # 25 Gbit/s is 3125 bytes per microsecond; (one way + 20 ms) / 1200 bytes.
  expect "limit, no delay" 52084 "$(limit_for 0)"
  expect "limit, 5 ms" 65105 "$(limit_for 5000)"
  expect "limit, 12.5 ms" 84636 "$(limit_for 12500)"
  expect "limit, 50 ms" 182292 "$(limit_for 50000)"
  expect "limit, 200 ms" 572917 "$(limit_for 200000)"
  parse_profile 0ms
  expect "0ms" "0 0 false 0 0ms" "$P_DELAY_MS $P_ONE_WAY_US $P_NETEM $P_LIMIT $P_SLUG"
  parse_profile 0ms/netem
  expect "0ms/netem" "0 0 true 52084 0ms-netem" "$P_DELAY_MS $P_ONE_WAY_US $P_NETEM $P_LIMIT $P_SLUG"
  parse_profile 25ms
  expect "25ms" "25 12500 true 84636 25ms" "$P_DELAY_MS $P_ONE_WAY_US $P_NETEM $P_LIMIT $P_SLUG"
  parse_profile 100ms
  expect "100ms" "100 50000 true 182292 100ms" "$P_DELAY_MS $P_ONE_WAY_US $P_NETEM $P_LIMIT $P_SLUG"
  parse_profile 007ms
  expect "leading zeros" "7 3500" "$P_DELAY_MS $P_ONE_WAY_US"
  for p in 10 10s 1.5ms -5ms 401ms 1000ms 10ms/loss=1% 10ms/ 10ms//netem 10ms/netem/ /netem ""; do
    got=ok
    parse_profile "$p" || got=refused
    expect "refuses '$p'" refused "$got"
  done
  got=$(pairs_line "0ms, 0ms/netem,10ms,25ms")
  expect "matrix keys" "p1-0ms p2-0ms-netem p3-10ms p4-25ms" \
    "$(jq -r '[.[].key] | join(" ")' <<< "${got#pairs=}")"
  expect "matrix entry" '{"key":"p4-25ms","profile":"25ms","delay_ms":25,"one_way_us":12500,"netem":true,"limit":84636}' \
    "$(jq -c '.[3]' <<< "${got#pairs=}")"
  got=$( (RT_OUT='' pairs_line "1ms,2ms,3ms,4ms,5ms,6ms,7ms,8ms,9ms") 2>&1 || true)
  expect "matrix, too many" "::error::delays: 9 profiles, at most 8" "$got"
  got=$( (RT_OUT='' pairs_line "") 2>&1 || true)
  expect "matrix, empty" "::error::delays: no profile" "$got"
  got=$( (RT_OUT='' pairs_line "10ms,abc") 2>&1 || true)
  expect "matrix, bad profile" "::error::delays: profile 'abc': must start with a delay of 0ms to 400ms" "$got"
  expect "commands, 0ms" "" "$(commands 0ms eth0)"
  expect "commands, 25ms" 4 "$(commands 25ms eth0 | wc -l)"
  expect "commands, 25ms netem" \
    "sudo tc qdisc replace dev eth0 parent 1:2 handle 20: netem delay 12500us limit 84636" \
    "$(commands 25ms eth0 | sed -n 2p)"
  echo "$n checks, $bad failed"
  [ "$bad" -eq 0 ]
}

case ${1:-} in
  matrix) matrix "${2?delays}" "${3:?output file}" ;;
  plan) commands "${2:?profile}" "${3:?interface}" ;;
  selftest) selftest ;;
  preflight) preflight ;;
  set) set_profile ;;
  stats) stats ;;
  clear) clear_profile ;;
  *)
    echo "usage: $0 matrix DELAYS OUTPUT|plan PROFILE IFACE|selftest|preflight|set|stats|clear" >&2
    exit 2
    ;;
esac
