#!/usr/bin/env bash
# Network namespaces for the kernel nodes of `smoltcp-experiments sim`
# (`tcp.stack = "kernel"`, a build with the `kernel` feature). Every action
# that needs root is in this file; the tool itself never uses sudo.
#
#   kernel-netns.sh up N --bin PATH [--cpus LIST] [--threads T]
#       creates the namespaces gp2pk0 .. gp2pk(N-1). Namespace K gets a
#       persistent TUN device named like it, owned by the calling user,
#       with the address 10.99.0.(K+1)/16 (the scenario's default address
#       of node K), and runs the tool's `kernel-agent` in it as the calling
#       user (T worker threads, default 2; pinned with taskset when --cpus
#       is given). IPv6 is off in the
#       namespace and the kernel does not keep TCP metrics between
#       connections (`net.ipv4.tcp_no_metrics_save = 1`); nothing else is
#       changed from the kernel's defaults.
#   kernel-netns.sh set K|all KEY=VALUE ...
#       changes a setting of namespace K (or all):
#         mtu=N            MTU of the TUN device
#         txqueuelen=N     its transmit queue length (the TUN's own queue)
#         qdisc=KIND[:LIMIT]  root queue discipline of the TUN: fq_codel,
#                          pfifo, pfifo_fast or noqueue (fq only if the
#                          sch_fq module is already loaded; this script
#                          never loads a module)
#         rmem=MIN,DEF,MAX net.ipv4.tcp_rmem
#         wmem=MIN,DEF,MAX net.ipv4.tcp_wmem
#         cc=NAME          net.ipv4.tcp_congestion_control, only a
#                          controller the kernel already has
#         defaults         all of the above back to what `up` found
#   kernel-netns.sh status
#   kernel-netns.sh down
#       stops the agents, deletes the TUN devices and the namespaces, and
#       shows that none is left.
#
# GP2PK_DIR (required) is a directory for the agents' sockets, pid files,
# logs and this script's state; the tool finds the agents there.
#
# The root commands: `ip netns add|del`; inside a gp2pk namespace `ip link`,
# `ip addr`, `ip tuntap`, `tc qdisc`, `sysctl -w net.*`, and starting the
# agent as the calling user (`sudo -u`). Nothing outside these namespaces is
# changed.
set -euo pipefail

PREFIX=gp2pk
: "${GP2PK_DIR:?set GP2PK_DIR to a directory for the agents (sockets, logs)}"
DIR=$GP2PK_DIR
ME=$(id -un)
UID_=$(id -u)
GID_=$(id -g)

die() { echo "kernel-netns.sh: $*" >&2; exit 1; }
inns() { local ns=$1; shift; sudo ip netns exec "$ns" "$@"; }
namespaces() { ip netns list | awk '{print $1}' | grep -E "^${PREFIX}[0-9]+$" || true; }

check_index() { [[ $1 =~ ^[0-9]+$ ]] && [ "$1" -lt 250 ] || die "bad namespace index $1"; }

up() {
  local n=$1; shift
  local bin='' cpus='' threads=2
  while [ $# -gt 0 ]; do
    case $1 in
      --bin) bin=$2; shift 2 ;;
      --cpus) cpus=$2; shift 2 ;;
      --threads) threads=$2; shift 2 ;;
      *) die "up: unknown option $1" ;;
    esac
  done
  check_index "$n"
  [ -x "$bin" ] || die "up: --bin must name the smoltcp-experiments binary (built with --features kernel)"
  bin=$(readlink -f "$bin")
  mkdir -p "$DIR"
  local k
  for ((k = 0; k < n; k++)); do
    local ns=$PREFIX$k dev=$PREFIX$k addr="10.99.0.$((k + 1))/16"
    if ip netns list | awk '{print $1}' | grep -qx "$ns"; then
      die "$ns exists already; run down first"
    fi
    sudo ip netns add "$ns"
    inns "$ns" ip link set lo up
    # No IPv6 on the TUN (no router solicitations or MLD reports to carry).
    inns "$ns" sysctl -qw net.ipv6.conf.all.disable_ipv6=1 net.ipv6.conf.default.disable_ipv6=1
    # Each run starts without what earlier connections left (ssthresh, RTT).
    inns "$ns" sysctl -qw net.ipv4.tcp_no_metrics_save=1
    inns "$ns" ip tuntap add dev "$dev" mode tun user "$UID_" group "$GID_"
    inns "$ns" ip addr add "$addr" dev "$dev"
    inns "$ns" ip link set dev "$dev" up
    # What `set K defaults` restores: a new namespace starts with these
    # three as the initial namespace has them (read there, without root).
    { tr '\t' ',' < /proc/sys/net/ipv4/tcp_rmem; tr '\t' ',' < /proc/sys/net/ipv4/tcp_wmem;
      cat /proc/sys/net/ipv4/tcp_congestion_control; } > "$DIR/$ns.defaults"
    rm -f "$DIR/$ns.sock" "$DIR/$ns.pid"
    local run=("$bin" --threads "$threads" kernel-agent --device "$dev" --socket "$DIR/$ns.sock" --pid-file "$DIR/$ns.pid")
    if [ -n "$cpus" ]; then run=(taskset -c "$cpus" "${run[@]}"); fi
    # The agent runs as the calling user, in the namespace.
    inns "$ns" sudo -u "$ME" -- env TMPDIR="${TMPDIR:-/tmp}" "${run[@]}" >> "$DIR/$ns.log" 2>&1 &
    local i
    for ((i = 0; i < 100; i++)); do
      [ -S "$DIR/$ns.sock" ] && [ -s "$DIR/$ns.pid" ] && break
      sleep 0.1
    done
    [ -S "$DIR/$ns.sock" ] || die "the agent of $ns did not start; see $DIR/$ns.log"
    echo "$ns: $dev $addr, agent pid $(cat "$DIR/$ns.pid")"
  done
}

builtin_qdisc() { case $1 in pfifo|bfifo|pfifo_fast|noqueue) return 0 ;; *) return 1 ;; esac; }

set_one() {
  local ns=$1 dev=$1 kv=$2 key val
  key=${kv%%=*}; val=${kv#*=}
  case $key in
    mtu)
      [[ $val =~ ^[0-9]+$ ]] || die "mtu: a number"
      inns "$ns" ip link set dev "$dev" mtu "$val" ;;
    txqueuelen)
      [[ $val =~ ^[0-9]+$ ]] || die "txqueuelen: a number"
      inns "$ns" ip link set dev "$dev" txqueuelen "$val" ;;
    qdisc)
      local kind=${val%%:*} limit=''
      [[ $val == *:* ]] && limit=${val#*:}
      [[ -z $limit || $limit =~ ^[0-9]+$ ]] || die "qdisc limit: a number"
      # Only a queue discipline that is built in or already loaded: a
      # missing one would make the kernel load its module.
      if ! builtin_qdisc "$kind"; then
        [[ $kind =~ ^[a-z_]+$ ]] || die "qdisc: a name"
        [ -d "/sys/module/sch_$kind" ] || die "qdisc $kind: module sch_$kind is not loaded (not loading it)"
      fi
      if [ "$kind" = noqueue ] || [ "$kind" = pfifo_fast ]; then
        [ -z "$limit" ] || die "qdisc $kind takes no limit"
        inns "$ns" tc qdisc replace dev "$dev" root "$kind"
      elif [ -n "$limit" ]; then
        inns "$ns" tc qdisc replace dev "$dev" root "$kind" limit "$limit"
      else
        inns "$ns" tc qdisc replace dev "$dev" root "$kind"
      fi ;;
    rmem|wmem)
      [[ $val =~ ^[0-9]+,[0-9]+,[0-9]+$ ]] || die "$key: MIN,DEF,MAX"
      inns "$ns" sysctl -qw "net.ipv4.tcp_$key=${val//,/ }" ;;
    cc)
      # Only a controller the kernel has now (built in or loaded).
      grep -qw -- "$val" /proc/sys/net/ipv4/tcp_available_congestion_control \
        || die "cc $val: not available (only: $(cat /proc/sys/net/ipv4/tcp_available_congestion_control)); not loading a module"
      inns "$ns" sysctl -qw "net.ipv4.tcp_congestion_control=$val" ;;
    defaults)
      local d; d=$(cat "$DIR/$ns.defaults")
      local rmem wmem cc
      rmem=$(sed -n 1p <<< "$d"); wmem=$(sed -n 2p <<< "$d"); cc=$(sed -n 3p <<< "$d")
      inns "$ns" ip link set dev "$dev" mtu 1500 txqueuelen 500
      # Deleting the root qdisc gives the device the default one again.
      inns "$ns" tc qdisc del dev "$dev" root 2> /dev/null || true
      set_one "$ns" "rmem=$rmem"
      set_one "$ns" "wmem=$wmem"
      set_one "$ns" "cc=$cc" ;;
    *) die "unknown setting $key" ;;
  esac
}

set_cmd() {
  local which=$1; shift
  local targets
  if [ "$which" = all ]; then
    targets=$(namespaces)
    [ -n "$targets" ] || die "no namespace; run up first"
  else
    check_index "$which"
    targets=$PREFIX$which
  fi
  local ns kv
  for ns in $targets; do
    for kv in "$@"; do set_one "$ns" "$kv"; done
  done
  echo "$*" > "$DIR/applied"
}

status() {
  local ns
  for ns in $(namespaces); do
    echo "== $ns (agent pid $(cat "$DIR/$ns.pid" 2> /dev/null || echo none))"
    inns "$ns" ip -d link show dev "$ns" | sed -n '1,3p'
    inns "$ns" ip -4 -br addr show dev "$ns"
    inns "$ns" tc -s qdisc show dev "$ns"
  done
  echo "applied: $(cat "$DIR/applied" 2> /dev/null || echo defaults)"
}

down() {
  local ns pid
  for ns in $(namespaces); do
    pid=$(cat "$DIR/$ns.pid" 2> /dev/null || true)
    # The agent runs as this user: stopped by its own pid.
    if [ -n "$pid" ] && [ -r "/proc/$pid/cmdline" ] && tr '\0' ' ' < "/proc/$pid/cmdline" | grep -q kernel-agent; then
      kill "$pid" 2> /dev/null || true
      for _ in $(seq 50); do [ -d "/proc/$pid" ] || break; sleep 0.1; done
    fi
    rm -f "$DIR/$ns.sock" "$DIR/$ns.pid"
    inns "$ns" ip tuntap del dev "$ns" mode tun 2> /dev/null || true
    sudo ip netns del "$ns"
  done
  rm -f "$DIR/applied"
  echo "namespaces left: $(namespaces | tr '\n' ' ')"
  ip netns list | grep "$PREFIX" || echo "ip netns list: no $PREFIX namespace"
  ip -br link | grep "$PREFIX" || echo "ip -br link: no $PREFIX device"
}

cmd=${1:-}
shift || true
case $cmd in
  up) [ $# -ge 1 ] || die "up N --bin PATH"; up "$@" ;;
  set) [ $# -ge 2 ] || die "set K|all KEY=VALUE ..."; set_cmd "$@" ;;
  status) status ;;
  down) down ;;
  *) sed -n '2,40p' "$0"; exit 2 ;;
esac
