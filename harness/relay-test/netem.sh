#!/usr/bin/env bash
# The runner's kernel in the relay test (.github/workflows/relay-test.yml):
# the delay profiles, each pair of nodes with one, set with tc netem; the
# kernel's socket buffer limits; and the kernel's counters around a node's
# runs, to tell where packets were lost.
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
#   set            apply $RT_PROFILE and $RT_SOCKET_BUFFERS to this runner
#                  (sudo); what was done goes to $RT_OUT/netem.json
#   watch-start    before the node starts: keep the kernel's counters and
#                  sample the node's UDP sockets (ss) once a second
#   stats          after the node ended: the counters' differences and the
#                  sockets go to $RT_OUT/kernel.json, the qdisc statistics to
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
# Socket buffers: the node's UDP sockets ask for 7 MiB of receive and send
# buffer (netwatch, the socket layer of iroh). Linux grants at most
# net.core.rmem_max and wmem_max, then doubles it for its own bookkeeping.
# RT_SOCKET_BUFFERS=8MiB raises both limits to 8 MiB, enough for the whole
# request; larger limits would change nothing, as the request is fixed.
# `default` leaves the runner's limits alone. `clear` does not restore
# them: the runner is not used again.
#
# The counters (watch-start, stats): the kernel's UDP counters
# (/proc/net/snmp and snmp6), the interface's own counters (sysfs), those of
# the network card that count drops, discards, misses, errors or exceeded
# limits (ethtool -S), for the interface and the devices below it, and the
# root qdisc's drops. They cover the whole runner, but the node's traffic is
# almost all of its UDP.
#
# Settings (environment): RT_OUT (results), RT_WORK (private files),
# RT_PROFILE and RT_SOCKET_BUFFERS (set), and RT_NETEM_DRY_RUN=1 to print the
# commands of `set` and `clear` instead of running them.
set -euo pipefail

MAX_PAIRS=8
MAX_DELAY_MS=400
LIMIT_GBIT=25
LIMIT_SLACK_US=20000
LIMIT_PACKET=1200
SOCKET_LIMIT=8388608
# The node's process name as the kernel shows it (15 characters).
NODE_COMM=smoltcp-experim
WATCH_S=900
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
    --argjson wmem_max "$(sysctl -n net.core.wmem_max)" \
    --argjson rmem_max "$(sysctl -n net.core.rmem_max)" \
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

# Sets the socket buffer limits of RT_SOCKET_BUFFERS; prints them as JSON
# (messages go to stderr: the caller keeps the output).
socket_limits() { # DRY_RUN
  local before after cmd=""
  before=$(jq -n --argjson r "$(sysctl -n net.core.rmem_max)" --argjson w "$(sysctl -n net.core.wmem_max)" \
    '{rmem_max: $r, wmem_max: $w}')
  case ${RT_SOCKET_BUFFERS:-default} in
    default) echo "socket buffer limits: as they are: $(jq -c . <<< "$before")" >&2 ;;
    8MiB)
      cmd="sudo sysctl -w net.core.rmem_max=$SOCKET_LIMIT net.core.wmem_max=$SOCKET_LIMIT"
      if [ "$1" = true ]; then
        echo "socket buffer limits (dry run): would run: $cmd" >&2
      else
        echo "+ $cmd" >&2
        $cmd > /dev/null || fail "could not set the socket buffer limits: $cmd" >&2
      fi
      ;;
    *) fail "socket buffers must be default or 8MiB" >&2 ;;
  esac
  after=$(jq -n --argjson r "$(sysctl -n net.core.rmem_max)" --argjson w "$(sysctl -n net.core.wmem_max)" \
    '{rmem_max: $r, wmem_max: $w}')
  if [ -n "$cmd" ] && [ "$1" = false ] &&
    [ "$(jq -c . <<< "$after")" != "{\"rmem_max\":$SOCKET_LIMIT,\"wmem_max\":$SOCKET_LIMIT}" ]; then
    fail "the socket buffer limits are not $SOCKET_LIMIT after: $cmd" >&2
  fi
  jq -nc --arg setting "${RT_SOCKET_BUFFERS:-default}" --arg command "$cmd" \
    --argjson before "$before" --argjson after "$after" \
    '{setting: $setting, command: $command, before: $before, after: $after}'
}

set_profile() {
  local iface cmds module=none line dry=false limits
  local -a cmd
  : "${RT_OUT:?}" "${RT_PROFILE:?}"
  mkdir -p "$RT_OUT"
  [ "${RT_NETEM_DRY_RUN:-}" = 1 ] && dry=true
  parse_profile "$RT_PROFILE" || fail "$P_ERROR"
  iface=$(default_iface)
  [ -n "$iface" ] || fail "no default route: cannot tell which interface to delay"
  limits=$(socket_limits "$dry")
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
    --arg commands "$cmds" --argjson socket_buffers "$limits" \
    '{profile: $profile, delay_ms: $delay_ms, one_way_us: $one_way_us, netem: $netem,
      limit: $limit, interface: $iface, applied: $applied, dry_run: $dry_run,
      module: $module, commands: ($commands | split("\n") | map(select(. != ""))),
      socket_buffers: $socket_buffers}' \
    > "$RT_OUT/netem.json"
  # For the log only.
  echo "qdisc of $iface:"
  tc -s qdisc show dev "$iface" || true
  tc filter show dev "$iface" || true
}

stats() {
  local iface after netem drops
  : "${RT_OUT:?}"
  watch_stop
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

# The UDP counters of /proc/net/snmp and snmp6 as GROUP<TAB>NAME<TAB>VALUE.
snmp_lines() { # SNMP SNMP6
  awk '$1 == "Udp:" { if (!h) { for (i = 2; i <= NF; i++) k[i] = $i; h = 1 }
    else for (i = 2; i <= NF; i++) print "udp\t" k[i] "\t" $i }' "$1"
  awk '$1 ~ /^Udp6/ { print "udp6\t" substr($1, 5) "\t" $2 }' "$2" 2> /dev/null
}

# The kernel's counters, as {group: {counter: value}}: udp and udp6, the
# interface (if:NAME) and the devices below it, their card counters
# (card:NAME), and the root qdisc.
counters() {
  local iface d f
  local -a devs
  iface=$(default_iface)
  devs=("$iface")
  for f in /sys/class/net/"$iface"/lower_*; do
    [ -e "$f" ] && devs+=("${f##*/lower_}")
  done
  {
    snmp_lines /proc/net/snmp /proc/net/snmp6
    for d in "${devs[@]}"; do
      for f in /sys/class/net/"$d"/statistics/*; do
        printf 'if:%s\t%s\t%s\n' "$d" "${f##*/}" "$(cat "$f" 2> /dev/null)"
      done
      ethtool -S "$d" 2> /dev/null | awk -v d="$d" -F': *' 'NR > 1 {
        sub(/^ +/, "", $1)
        if (tolower($1) ~ /drop|discard|exceed|miss|out_of_buffer|no_mem|no_space|err|full|busy/)
          print "card:" d "\t" $1 "\t" $2 }'
    done
    tc -s -j qdisc show dev "$iface" 2> /dev/null |
      jq -r '.[] | select(.root) | "qdisc\tdrops\t\(.drops)", "qdisc\trequeues\t\(.requeues)"'
  } | jq -Rn 'reduce (inputs | split("\t") | select(length == 3 and (.[2] | test("^[0-9]+$"))))
      as [$g, $k, $v] ({}; .[$g][$k] = ($v | tonumber))'
}

# The sockets of process COMM in the output of `ss -u -m -p` (one family),
# one JSON line each: family, the process and descriptor that tell sockets
# apart, and ss's memory figures (r: queued to read, rb: receive buffer,
# t: queued to send, tb: send buffer, d: datagrams dropped). No addresses.
ss_parse() { # FAMILY COMM
  awk -v fam="$1" -v comm="\"$2\"" '
    index($0, "users:((" comm ",") {
      want = 1; id = ""
      if (match($0, /pid=[0-9]+,fd=[0-9]+/)) id = substr($0, RSTART, RLENGTH)
      next
    }
    want && match($0, /skmem:\([^)]*\)/) {
      n = split(substr($0, RSTART + 7, RLENGTH - 8), f, ",")
      out = "{\"family\":\"ipv" fam "\",\"socket\":\"" id "\""
      for (i = 1; i <= n; i++) {
        k = f[i]; sub(/[0-9]+$/, "", k)
        if (k ~ /^[a-z]+$/) out = out ",\"" k "\":" (substr(f[i], length(k) + 1) + 0)
      }
      print out "}"
    }
    { want = 0 }'
}

# One sample of the node's UDP sockets.
sockets_sample() {
  local fam
  for fam in 4 6; do
    ss -H -u -a -m -p -n "-$fam" 2> /dev/null | ss_parse "$fam" "$NODE_COMM"
  done
}

# kernel.json from the counters before and after (JSON files), the socket
# samples (JSON lines with t, the sample's time) and the limits during the
# runs. Per family: the sockets the node had, the largest buffers they got,
# their drops (summed over the sockets) and the most data that waited.
kernel_summary() { # BEFORE AFTER SAMPLES RMEM_MAX WMEM_MAX
  jq -n --slurpfile a "$1" --slurpfile b "$2" --slurpfile s "$3" \
    --argjson r "$4" --argjson w "$5" '
    ($a[0] // {}) as $x | ($b[0] // {}) as $y
    | {counters: (reduce ($y | keys[]) as $g ({};
        .[$g] = (reduce ($y[$g] | keys[]) as $k ({}; .[$k] = ($y[$g][$k] - ($x[$g][$k] // 0)))))),
       sockets: ($s | group_by(.family) | map(
         {family: .[0].family, samples: (map(.t) | unique | length)} as $f
         | (group_by(.socket) | map({rb: (map(.rb) | max), tb: (map(.tb) | max), d: (map(.d) | max),
             r: (map(.r) | max), t: (map(.t_q // 0) | max)})) as $socks
         | $f + {sockets: ($socks | length), rb: ($socks | map(.rb) | max), tb: ($socks | map(.tb) | max),
             drops: ($socks | map(.d) | add), read_queue_max: ($socks | map(.r) | max),
             send_queue_max: ($socks | map(.t) | max)})),
       limits: {rmem_max: $r, wmem_max: $w}}'
}

watch_start() {
  : "${RT_WORK:?}" "${RT_OUT:?}"
  mkdir -p "$RT_WORK" "$RT_OUT"
  counters > "$RT_WORK/counters-before.json" || echo "could not read the kernel's counters"
  rm -f "$RT_WORK/watch.stop" "$RT_WORK/sockets.jsonl"
  # In the background, beyond this step, until `stats` or WATCH_S.
  (
    end=$((SECONDS + WATCH_S))
    while [ "$SECONDS" -lt "$end" ] && [ ! -e "$RT_WORK/watch.stop" ]; do
      sockets_sample | jq -c --argjson t "$SECONDS" '.t_q = .t | .t = $t' >> "$RT_WORK/sockets.jsonl"
      sleep 1
    done
  ) < /dev/null > /dev/null 2>&1 &
  echo "$!" > "$RT_WORK/watch.pid"
  echo "kernel counters kept; sampling the node's UDP sockets once a second"
}

# Ends the socket sampling and writes $RT_OUT/kernel.json.
watch_stop() {
  local pid
  [ -s "${RT_WORK:-}/watch.pid" ] || return 0
  pid=$(cat "$RT_WORK/watch.pid")
  # The sampler ends at its next round; it started in another step, so this
  # shell cannot wait for it: watch its PID for up to 3 s.
  touch "$RT_WORK/watch.stop"
  for _ in $(seq 30); do
    kill -0 "$pid" 2> /dev/null || break
    sleep 0.1
  done
  kill "$pid" 2> /dev/null || true
  rm -f "$RT_WORK/watch.pid"
  counters > "$RT_WORK/counters-after.json" || echo "{}" > "$RT_WORK/counters-after.json"
  # Complete lines only, in case the sampler was stopped while writing.
  touch "$RT_WORK/sockets.jsonl"
  jq -cR 'fromjson? | objects' "$RT_WORK/sockets.jsonl" > "$RT_WORK/sockets.clean.jsonl"
  if ! kernel_summary "$RT_WORK/counters-before.json" "$RT_WORK/counters-after.json" \
    "$RT_WORK/sockets.clean.jsonl" "$(sysctl -n net.core.rmem_max)" "$(sysctl -n net.core.wmem_max)" \
    > "$RT_OUT/kernel.json"; then
    rm -f "$RT_OUT/kernel.json"
    echo "could not summarize the kernel's counters"
    return 0
  fi
  echo "the kernel's counters over the node's runs (differences that are not zero):"
  jq -c '.counters | map_values(with_entries(select(.value != 0)))' "$RT_OUT/kernel.json"
  echo "the node's UDP sockets:"
  jq -c '.sockets[]' "$RT_OUT/kernel.json"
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
  local tmp
  tmp=$(mktemp -d)
  printf '%s\n' "Ip: Forwarding DefaultTTL" "Ip: 1 64" \
    "Udp: InDatagrams NoPorts InErrors OutDatagrams RcvbufErrors SndbufErrors InCsumErrors" \
    "Udp: 100 1 7 90 5 2 0" "UdpLite: InDatagrams NoPorts" "UdpLite: 0 0" > "$tmp/snmp"
  printf '%s\n' "Ip6InReceives 5" "Udp6InDatagrams 40" "Udp6RcvbufErrors 3" "UdpLite6InDatagrams 0" > "$tmp/snmp6"
  expect "snmp counters" "udp InDatagrams 100|udp RcvbufErrors 5|udp SndbufErrors 2|udp6 InDatagrams 40|udp6 RcvbufErrors 3" \
    "$(snmp_lines "$tmp/snmp" "$tmp/snmp6" | grep -E 'InDatagrams|RcvbufErrors|SndbufErrors' | tr '\t' ' ' | paste -sd '|')"
  got=$(printf '%s\n' \
    'UNCONN 0 0 0.0.0.0:1234 0.0.0.0:* users:(("smoltcp-experim",pid=42,fd=9))' \
    $'\t skmem:(r0,rb8388608,t4096,tb14680064,f0,w0,o0,bl0,d3)' \
    'UNCONN 0 0 0.0.0.0:53 0.0.0.0:* users:(("other",pid=7,fd=3))' \
    $'\t skmem:(r0,rb212992,t0,tb212992,f0,w0,o0,bl0,d0)' |
    ss_parse 4 smoltcp-experim)
  expect "ss line" '{"family":"ipv4","socket":"pid=42,fd=9","r":0,"rb":8388608,"t":4096,"tb":14680064,"f":0,"w":0,"o":0,"bl":0,"d":3}' "$got"
  echo '{"udp":{"RcvbufErrors":5,"InDatagrams":10},"if:eth0":{"rx_dropped":1}}' > "$tmp/a"
  echo '{"udp":{"RcvbufErrors":9,"InDatagrams":110},"if:eth0":{"rx_dropped":1},"card:eth0":{"x":4}}' > "$tmp/b"
  printf '%s\n' '{"family":"ipv4","socket":"p1","r":10,"rb":8,"t":1,"t_q":5,"tb":8,"d":2}' \
    '{"family":"ipv4","socket":"p1","r":0,"rb":8,"t":2,"t_q":0,"tb":8,"d":4}' \
    '{"family":"ipv4","socket":"p2","r":3,"rb":16,"t":3,"t_q":7,"tb":16,"d":1}' > "$tmp/s"
  got=$(kernel_summary "$tmp/a" "$tmp/b" "$tmp/s" 1 2 | jq -c .)
  expect "kernel summary" '{"counters":{"card:eth0":{"x":4},"if:eth0":{"rx_dropped":0},"udp":{"InDatagrams":100,"RcvbufErrors":4}},"sockets":[{"family":"ipv4","samples":3,"sockets":2,"rb":16,"tb":16,"drops":5,"read_queue_max":10,"send_queue_max":7}],"limits":{"rmem_max":1,"wmem_max":2}}' "$got"
  : > "$tmp/s"
  expect "kernel summary, no sockets" '[]' "$(kernel_summary "$tmp/a" "$tmp/b" "$tmp/s" 1 2 | jq -c .sockets)"
  for v in default 8MiB 32MiB 8mib ""; do
    got=ok
    (RT_SOCKET_BUFFERS=$v socket_limits true > /dev/null 2>&1) || got=refused
    case $v in default | 8MiB | "") expect "socket buffers '$v'" ok "$got" ;; *) expect "socket buffers '$v'" refused "$got" ;; esac
  done
  expect "socket buffers, dry run" "" "$(RT_SOCKET_BUFFERS=8MiB socket_limits true 2> /dev/null | jq -r '.command | select(test("rmem_max=8388608 net.core.wmem_max=8388608") | not)')"
  rm -rf "$tmp"
  echo "$n checks, $bad failed"
  [ "$bad" -eq 0 ]
}

case ${1:-} in
  matrix) matrix "${2?delays}" "${3:?output file}" ;;
  plan) commands "${2:?profile}" "${3:?interface}" ;;
  selftest) selftest ;;
  preflight) preflight ;;
  set) set_profile ;;
  watch-start) watch_start ;;
  stats) stats ;;
  clear) clear_profile ;;
  *)
    echo "usage: $0 matrix DELAYS OUTPUT|plan PROFILE IFACE|selftest|preflight|set|watch-start|stats|clear" >&2
    exit 2
    ;;
esac
