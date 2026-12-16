#!/usr/bin/env bash
# The shaped network of .github/workflows/relay-compare.yml: both network
# libraries on real UDP sockets in network namespaces joined by veth pairs
# through a router namespace, shaped with tc (docs/ya-relay-comparison.md,
# section 10). Needs root (run through sudo -n), iproute2, ethtool,
# iperf3 and the kernel modules sch_netem, sch_tbf, cls_basic, em_meta and
# tun.
#
# Usage: harness/relay-test/netns.sh COMMAND [ARGS]
#   up            the namespaces, links, addresses and routes; every veth
#                 end's offloads off; the socket buffer limits
#                 ($RC_SOCKET_BUFFERS); on every veth end, filters that
#                 count the packets longer than 1514, 3000 and 10000 bytes;
#                 the VM's namespace and its TAP device (below), which the
#                 calling user must find and open through the helper
#   shape RATE RTT LOSS
#                 shape the path between the two nodes for a cell, e.g.
#                 `shape 100mbit 36ms 0.1%`
#   check RATE RTT LOSS [DIR]
#                 the shaped path: the round trip (ping); what the line
#                 carries each way (iperf3, UDP offered at 110 % of the
#                 rate, 10 s); kernel TCP beside it (iperf3, Cubic, 30 s
#                 each way, windows up to 64 MiB in the nodes' namespaces;
#                 not a gate). JSON on stdout, iperf3's own records in DIR
#                 if given; exit 3 if the shaping is not what it says (the
#                 median round trip off by more than 1 ms, or the line's
#                 rate either way not within -10 % and +5 % of the rate)
#   stats         the raw counters, for relay_compare.py: per veth end
#                 the qdiscs (JSON and text), the filters (text: tc's JSON
#                 is not valid with an ematch) and the link (JSON), per
#                 node /proc/net/snmp, and /proc/net/softnet_stat; the
#                 VM's TAP device's qdisc and link; each part after a line
#                 `@@ NS DEV PART`
#   show          the addresses, routes, qdiscs, filters and offloads as
#                 text (for the logs); the VM's device, and its namespace
#                 as a process started through the helper sees it
#   down          remove the namespaces and the helper
#
# The measuring processes run as the calling user, not as root: `up`
# installs a copy of nsenter that may enter network namespaces
# ($RC_NSENTER, with the capability CAP_SYS_ADMIN and nothing else); a
# process started through it (`$RC_NSENTER --net=/run/netns/rc-d -- CMD`)
# joins the namespace and runs CMD with the user's own rights, as its own
# process, so that the caller can stop it by its PID. It joins the
# network namespace only: CMD keeps the caller's mount namespace, and with
# it a sysfs whose /sys/class/net lists the root namespace's devices, not
# the node's. Netlink (ip), /proc/net, /proc/sys/net and ioctls show the
# node's namespace; a process started through the helper must find its
# devices there (`show` prints both views of the VM's namespace).
#
# The network (all addresses private to the runner):
#
#   rc-d (dialer, the requestor)  10.81.1.2 --+
#   rc-l (listener, the VM's side) 10.81.2.2 -+-- rc-r (router)
#   rc-s (ya-relay server)        10.81.3.2 --+
#
#   rc-v (the VM's kernel): a TAP device, vm0, and no link to the others
#
# The VM (docs/ya-relay-comparison.md, section 10): Linux's TCP in a
# namespace of its own, behind a TAP device owned by the calling user
# with the IP MTU of a VM's VPN interface (1220), the VM's addresses in
# ya-relay-measure (192.168.8.2/24) and in smoltcp-experiments' router
# scenario (node 1, 10.99.0.2/16), every offload off and IPv6 off. Its
# TCP keeps the namespace's defaults (Cubic, SACK, RACK, tail loss
# probes, buffer autotuning) except one: it keeps no metrics between
# connections (net.ipv4.tcp_no_metrics_save = 1), so that a run does not
# start with what the run before left (ssthresh, RTT). Its queue holds
# the largest number of frames (txqueuelen) the kernel takes of
# VM_QUEUES below (`up` prints it; 10 000 up to the third run, which
# never filled it): a TAP device never stops its queue and
# drops what does not fit (tx_dropped), where a VM's frames wait in the
# VM runtime's queue, which has no limit (docs/kernel-tcp-over-quic.md,
# sections 6 and 12); a drop there makes a run not count. relay_compare.py
# starts the agent that holds the device (smoltcp-experiments
# kernel-agent) through the helper below, as the calling user, and stops
# it by its PID; the listener's process takes the device from it for
# each run. `up` fails unless the calling user, through the helper, finds
# the device in the VM's namespace and can open it as a TAP device.
#
# All shaping is in the router, on its link towards the receiving node:
# netem (half the round trip and the loss; its limit large enough that it
# never drops by itself) with tbf under it (the rate, a queue of one
# bandwidth-delay product or RC_QUEUE_MIN_FRAMES frames if that is more,
# which drops when full). So a packet from one
# node to the other passes, in this order, the delay, the loss, the queue
# and the rate of its direction, and the bottleneck's drops are not seen
# by the sender's sockets. The nodes' own links have no qdisc.
#
# Why not at the nodes: a node's kernel hands its link's qdisc whole
# segmentation batches (GSO), which it splits into packets only after the
# qdisc, on the way into the veth. Kernel TCP always builds them, and
# recent kernels take QUIC's UDP batches (UDP_SEGMENT) without checksum
# offload too, so switching the offloads off does not prevent them. A
# qdisc there would delay and drop a batch as one packet. The router
# receives every packet on its own.
#
# Offloads: every feature that is on and can be switched off is switched
# off on every veth end; `up` fails if any of gso, tso, gro or
# tx-udp-segmentation stays on. The counting filters (clsact, egress,
# `meta(pkt_len gt N)`, N = 1514, 3000 and 10000) see a packet before the
# qdisc of their link: those on the router's links prove that the shaping
# sees no packet longer than the MTU (they must count none); those on the
# nodes' links count the batches the senders build (allowed there). tc
# counts a batch as its packets, with their bytes (about 1514 per packet).
#
# Socket buffers: RC_SOCKET_BUFFERS=stock pins net.core.rmem_max,
# wmem_max, rmem_default and wmem_default to 212992 (Linux's usual
# default); 8MiB sets all four to 8 MiB. ya-relay leaves its socket at the
# default; golem-p2p asks for more and gets up to the maximum (Linux
# doubles both for its bookkeeping). Set in the root namespace and, where
# the kernel keeps them per namespace, in each node's; read back where a
# node's sockets find them.
#
# Settings (environment): RC_SOCKET_BUFFERS (up), RC_NSENTER (default
# /usr/local/sbin/rc-nsenter), RC_DRY_RUN=1 prints the commands of up,
# shape and down instead of running them.
set -euo pipefail

NODES=(d l s)
ALL=(rc-d rc-l rc-s rc-r rc-v)
# The VM's namespace and its TAP device.
VM_NS=rc-v
VM_DEV=vm0
VM_MTU=1220
VM_ADDRS=(192.168.8.2/24 10.99.0.2/16)
VM_QUEUES=(100000 65535 50000 32768 20000 10000)
MTU=1500
# The largest frame on a veth: the MTU and the Ethernet header.
FRAME=$((MTU + 14))
# The counting filters' sizes: longer than a frame (a batch of at least
# two packets), than two frames (at least three) and than 10000 bytes (at
# least seven).
SIZES=("$FRAME" 3000 10000)
# netem's limit in packets: never reached. It holds what arrives in half
# a round trip and the queue under it; a node has at most 20 connections
# of 4 MiB in flight, about 60 000 full packets.
NETEM_LIMIT=100000
IPERF_PORT=5201
# The check's UDP datagrams (a frame of 1442 bytes) and kernel TCP's
# largest windows (64 MiB: twice the path and its queue at 500 Mbit/s and
# 150 ms, with room for the kernel's bookkeeping).
UDP_LEN=1400
TCP_WINDOW_MAX=67108864
NSENTER=${RC_NSENTER:-/usr/local/sbin/rc-nsenter}

fail() {
  echo "netns.sh: $*" >&2
  exit 1
}

run() {
  if [ "${RC_DRY_RUN:-0}" = 1 ]; then
    echo "$*"
  else
    "$@"
  fi
}

# as_root CMD...: CMD as root (sudo -n unless already root).
as_root() {
  if [ "$(id -u)" = 0 ]; then
    run "$@"
  else
    run sudo -n "$@"
  fi
}

in_ns() { # NS CMD...
  local ns=$1
  shift
  as_root ip netns exec "$ns" "$@"
}

addr_of() { # NODE: the node's address
  case $1 in
    d) echo 10.81.1.2 ;;
    l) echo 10.81.2.2 ;;
    s) echo 10.81.3.2 ;;
    *) fail "no node $1" ;;
  esac
}

subnet_of() { # NODE: the third octet
  case $1 in
    d) echo 1 ;;
    l) echo 2 ;;
    s) echo 3 ;;
  esac
}

# The two ends of every veth pair: NS DEV.
ends() {
  local n
  for n in "${NODES[@]}"; do
    echo "rc-$n eth0"
    echo "rc-r to-$n"
  done
}

parse_rate() { # 100mbit -> bits per second
  local r=$1
  [[ $r =~ ^([0-9]+)(kbit|mbit|gbit)$ ]] || fail "rate: NUMBER and kbit, mbit or gbit, not $r"
  local n=${BASH_REMATCH[1]}
  case ${BASH_REMATCH[2]} in
    kbit) echo $((n * 1000)) ;;
    mbit) echo $((n * 1000000)) ;;
    gbit) echo $((n * 1000000000)) ;;
  esac
}

parse_rtt() { # 36ms -> microseconds
  [[ $1 =~ ^([0-9]+)ms$ ]] || fail "round trip: whole milliseconds, e.g. 36ms, not $1"
  local ms=${BASH_REMATCH[1]}
  [ "$ms" -le 1000 ] || fail "round trip at most 1000ms"
  echo $((ms * 1000))
}

parse_loss() { # 0.1% -> 0.1
  [[ $1 =~ ^([0-9]+(\.[0-9]+)?)%$ ]] || fail "loss: a percentage, e.g. 0% or 0.1%, not $1"
  echo "${BASH_REMATCH[1]}"
}

# The bottleneck's queue: one bandwidth-delay product in bytes, at least
# RC_QUEUE_MIN_FRAMES frames (default 2); tbf's burst: a millisecond at
# the rate, at least two frames. A device's queue does not shrink with the
# round trip: a network card keeps 1000 frames by default, so a short line
# with RC_QUEUE_MIN_FRAMES=1000 delays a burst as a local network does,
# where two frames drop it.
queue_min_frames() {
  local n=${RC_QUEUE_MIN_FRAMES:-2}
  [[ $n =~ ^[0-9]+$ ]] && [ "$n" -ge 2 ] && [ "$n" -le 100000 ] ||
    fail "RC_QUEUE_MIN_FRAMES: 2 to 100000 frames, not $n"
  echo "$n"
}

bdp_bytes() { # BPS RTT_US
  local q=$(($1 * $2 / 8 / 1000000)) n min
  n=$(queue_min_frames) || return 1
  min=$((n * FRAME))
  [ "$q" -ge "$min" ] || q=$min
  echo "$q"
}

burst_bytes() { # BPS
  local b=$(($1 / 8 / 1000))
  [ "$b" -ge $((2 * FRAME)) ] || b=$((2 * FRAME))
  echo "$b"
}

buffers_value() {
  case ${RC_SOCKET_BUFFERS:-stock} in
    stock) echo 212992 ;;
    8MiB) echo 8388608 ;;
    *) fail "RC_SOCKET_BUFFERS: stock or 8MiB, not $RC_SOCKET_BUFFERS" ;;
  esac
}

need_tools() {
  local t
  for t in ip tc ethtool iperf3 ping ss python3 nsenter setcap id; do
    command -v "$t" > /dev/null || fail "no $t on this runner"
  done
}

offloads_off() { # NS DEV
  local ns=$1 dev=$2 f
  # Features that are on and not fixed.
  local on
  on=$(in_ns "$ns" ethtool -k "$dev" | awk -F': ' '/: on$/ { sub(/^[ \t]+/, "", $1); print $1 }')
  for f in $on; do
    in_ns "$ns" ethtool -K "$dev" "$f" off 2> /dev/null || true
  done
  [ "${RC_DRY_RUN:-0}" = 1 ] && return
  local left
  left=$(in_ns "$ns" ethtool -k "$dev" | awk -F': ' '/: on$/ { sub(/^[ \t]+/, "", $1); print $1 }' \
    | grep -E '^(generic-segmentation-offload|tcp-segmentation-offload|generic-receive-offload|tx-udp-segmentation|rx-gro-list|rx-udp-gro-forwarding)$' || true)
  [ -z "$left" ] || fail "$ns $dev: still on after switching off: $left"
}

up() {
  need_tools
  local v ns n a sub
  v=$(buffers_value)
  for m in sch_netem sch_tbf cls_basic em_meta tun; do
    as_root modprobe "$m" 2> /dev/null || true
  done
  for ns in "${ALL[@]}"; do
    as_root ip netns add "$ns"
    in_ns "$ns" ip link set lo up
    in_ns "$ns" sysctl -qw net.ipv6.conf.all.disable_ipv6=1
    in_ns "$ns" sysctl -qw net.ipv6.conf.default.disable_ipv6=1
  done
  in_ns rc-r sysctl -qw net.ipv4.ip_forward=1
  for n in "${NODES[@]}"; do
    a=$(addr_of "$n")
    sub=$(subnet_of "$n")
    # Made in the root namespace under names of their own, then moved and
    # renamed, so that no name meets one of the runner's own interfaces.
    as_root ip link add "rc-$n-a" type veth peer name "rc-$n-b"
    as_root ip link set "rc-$n-a" netns "rc-$n"
    as_root ip link set "rc-$n-b" netns rc-r
    in_ns "rc-$n" ip link set "rc-$n-a" name eth0 mtu "$MTU"
    in_ns rc-r ip link set "rc-$n-b" name "to-$n" mtu "$MTU"
    in_ns "rc-$n" ip addr add "$a/24" dev eth0
    in_ns "rc-$n" ip link set eth0 up
    in_ns rc-r ip addr add "10.81.$sub.1/24" dev "to-$n"
    in_ns rc-r ip link set "to-$n" up
    in_ns "rc-$n" ip route add default via "10.81.$sub.1"
  done
  vm_up
  local i
  while read -r ns dev; do
    offloads_off "$ns" "$dev"
    in_ns "$ns" tc qdisc add dev "$dev" clsact
    # One filter per size, each counting and passing the packet on to the
    # next (`continue`). Without them the runs go on, but their packet
    # sizes are not proven.
    for i in "${!SIZES[@]}"; do
      in_ns "$ns" tc filter add dev "$dev" egress prio $((i + 1)) protocol all \
        basic match "meta(pkt_len gt ${SIZES[$i]})" action continue \
        || echo "netns.sh: WARNING: no counting filter (${SIZES[$i]}) on $ns $dev (cls_basic, em_meta)" >&2
    done
  done < <(ends)
  # Socket buffer limits: in the root namespace and, where the kernel keeps
  # them per namespace, in each.
  for k in rmem_max wmem_max rmem_default wmem_default; do
    as_root sysctl -qw "net.core.$k=$v"
    for ns in "${ALL[@]}"; do
      in_ns "$ns" sysctl -qw "net.core.$k=$v" 2> /dev/null || true
    done
  done
  [ "${RC_DRY_RUN:-0}" = 1 ] && return
  # Read back where a socket of a node finds them: in its namespace if the
  # kernel keeps them per namespace there, else in the root namespace.
  local got where
  for n in "${NODES[@]}"; do
    for k in rmem_max wmem_max rmem_default wmem_default; do
      if got=$(in_ns "rc-$n" cat "/proc/sys/net/core/$k" 2> /dev/null); then
        where="rc-$n"
      else
        got=$(cat "/proc/sys/net/core/$k")
        where="the root namespace (global)"
      fi
      [ "$got" = "$v" ] || fail "net.core.$k is $got in $where, not $v"
      echo "net.core.$k = $got ($where)"
    done
  done
  # The helper that lets the user's processes join a namespace.
  as_root install -m 0755 "$(command -v nsenter)" "$NSENTER"
  as_root setcap cap_sys_admin+ep "$NSENTER"
  run "$NSENTER" --net=/run/netns/rc-d -- ip -br addr show dev eth0 \
    | grep -q 10.81.1.2 || fail "$NSENTER cannot enter rc-d"
  vm_check
  echo "namespaces up; socket buffer limits $v in every node's namespace"
}

# The VM's device as its agent will need it: the calling user, through the
# helper, finds it in the VM's namespace (netlink) and opens it as a TAP
# device (TUNSETIFF, IFF_TAP | IFF_NO_PI; it stays when closed, as it
# persists). Without both no kernel row can run: `up` fails here.
vm_check() {
  local enter=("$NSENTER" "--net=/run/netns/$VM_NS" --)
  run "${enter[@]}" ip -d link show dev "$VM_DEV" \
    || fail "the calling user does not find $VM_DEV in $VM_NS through $NSENTER"
  run "${enter[@]}" python3 -c '
import fcntl, os, struct, sys
fd = os.open("/dev/net/tun", os.O_RDWR)
fcntl.ioctl(fd, 0x400454CA, struct.pack("16sH22x", sys.argv[1].encode(), 0x1002))
os.close(fd)
' "$VM_DEV" || fail "the calling user cannot open $VM_DEV in $VM_NS through $NSENTER"
  echo "$VM_NS: $VM_DEV found and opened as a TAP device by $(id -un) through $NSENTER"
}

# The VM's TAP device in its namespace, owned by the calling user (who
# opens it there through the helper); no link to the other namespaces.
vm_up() {
  local a
  in_ns "$VM_NS" sysctl -qw net.ipv4.tcp_no_metrics_save=1
  in_ns "$VM_NS" ip tuntap add dev "$VM_DEV" mode tap user "$(id -u)" group "$(id -g)"
  in_ns "$VM_NS" ip link set dev "$VM_DEV" mtu "$VM_MTU"
  # A kernel may refuse a long queue ("integer out of range").
  local q set=
  for q in "${VM_QUEUES[@]}"; do
    if in_ns "$VM_NS" ip link set dev "$VM_DEV" txqueuelen "$q" 2> /dev/null; then
      set=$q
      break
    fi
  done
  [ -n "$set" ] || fail "$VM_DEV in $VM_NS takes none of the queue lengths ${VM_QUEUES[*]}"
  echo "$VM_NS: $VM_DEV holds $set frames (txqueuelen)"
  for a in "${VM_ADDRS[@]}"; do
    in_ns "$VM_NS" ip addr add "$a" dev "$VM_DEV"
  done
  in_ns "$VM_NS" ip link set dev "$VM_DEV" up
  offloads_off "$VM_NS" "$VM_DEV"
}

shape() { # RATE RTT LOSS
  local bps rtt loss half q qmin b n
  bps=$(parse_rate "$1")
  rtt=$(parse_rtt "$2")
  loss=$(parse_loss "$3")
  half=$((rtt / 2))
  q=$(bdp_bytes "$bps" "$rtt")
  qmin=$(queue_min_frames)
  b=$(burst_bytes "$bps")
  local lossarg=()
  [ "$loss" = 0 ] || lossarg=(loss "$loss%")
  # On the router's link towards each node: netem, and tbf as its child
  # (netem hands a packet to tbf when its delay is over).
  for n in d l; do
    in_ns rc-r tc qdisc del dev "to-$n" root 2> /dev/null || true
    in_ns rc-r tc qdisc add dev "to-$n" root handle 1: netem \
      delay "${half}us" "${lossarg[@]}" limit "$NETEM_LIMIT"
    in_ns rc-r tc qdisc add dev "to-$n" parent 1:1 handle 10: tbf \
      rate "${bps}bit" burst "$b" limit "$q"
  done
  echo "{\"rate_bps\": $bps, \"rtt_us\": $rtt, \"loss_pct\": $loss, \"one_way_us\": $half, \"queue_bytes\": $q, \"queue_min_frames\": $qmin, \"burst_bytes\": $b, \"netem_limit\": $NETEM_LIMIT, \"shaped_at\": [\"rc-r to-d\", \"rc-r to-l\"]}"
}

# iperf3 between the nodes, the listener serving: OUT ARGS... (the
# client's arguments; JSON into OUT).
iperf_pair() {
  local out=$1
  shift
  in_ns rc-l iperf3 -s -1 -B "$(addr_of l)" -p "$IPERF_PORT" > /dev/null 2>&1 &
  local srv=$!
  sleep 1
  in_ns rc-d iperf3 -c "$(addr_of l)" -p "$IPERF_PORT" -J "$@" > "$out" || true
  wait "$srv" || true
}

check() { # RATE RTT LOSS [DIR]
  local bps rtt loss dir=${4:-}
  bps=$(parse_rate "$1")
  rtt=$(parse_rtt "$2")
  loss=$(parse_loss "$3")
  if [ -z "$dir" ]; then
    dir=$(mktemp -d)
    # shellcheck disable=SC2064 # expand now: the directory is this call's
    trap "rm -rf '$dir'" RETURN
  else
    mkdir -p "$dir"
  fi
  # The first packet waits for address resolution: one ping before, not
  # counted, and the median of the 20 after it as the gate.
  in_ns rc-d ping -c 1 -W 2 "$(addr_of l)" > "$dir/ping-first.txt" || true
  in_ns rc-d ping -c 20 -i 0.2 "$(addr_of l)" > "$dir/ping.txt" || true
  # The line: UDP offered at 110 % of the rate (four streams, so that no
  # one socket has to take it all), datagrams that fill no more than a
  # frame. The shaper's queue fills and what arrives is what the line
  # carries; netem's loss comes before the queue and takes nothing from it.
  local each=$((bps * 11 / 40))
  iperf_pair "$dir/line-up.json" -u -b "$each" -l "$UDP_LEN" -P 4 -t 10
  iperf_pair "$dir/line-down.json" -u -b "$each" -l "$UDP_LEN" -P 4 -t 10 -R
  # Kernel TCP beside the runs, not a gate: Cubic for as long as a run,
  # with windows that do not limit it (the runner's default maxima, 4 to 6
  # MiB, hold less than the path and its queue at 500 Mbit/s and 90 ms).
  local n
  for n in d l; do
    in_ns "rc-$n" sysctl -qw net.ipv4.tcp_rmem="4096 131072 $TCP_WINDOW_MAX"
    in_ns "rc-$n" sysctl -qw net.ipv4.tcp_wmem="4096 16384 $TCP_WINDOW_MAX"
  done
  iperf_pair "$dir/tcp-up.json" -C cubic -t 30
  iperf_pair "$dir/tcp-down.json" -C cubic -t 30 -R
  python3 - "$dir" "$bps" "$rtt" "$loss" "$UDP_LEN" "$TCP_WINDOW_MAX" << 'PY'
import json, re, statistics, sys
d, bps, rtt_us, loss = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
udp_len, window = int(sys.argv[5]), int(sys.argv[6])
# A datagram's frame: its payload and the UDP, IP and Ethernet headers.
frame = udp_len + 8 + 20 + 14
def times(name):
    try:
        return [float(x) for x in re.findall(r"time=([\d.]+) ms", open(f"{d}/{name}").read())]
    except OSError:
        return []
def end_of(name):
    try:
        return json.load(open(f"{d}/{name}"))
    except (OSError, ValueError) as err:
        return {"error": str(err)}
first, ts = times("ping-first.txt"), times("ping.txt")
rtt = {"replies": len(ts), "min": min(ts), "median": round(statistics.median(ts), 3),
       "avg": round(statistics.mean(ts), 3), "max": max(ts),
       "first": first[0] if first else None} if ts else None
out = {"rate_bps": bps, "rtt_ms": rtt_us / 1000, "loss_pct": loss, "ping_ms": rtt,
       "line": {}, "tcp": {}, "tcp_window_max": window}
problems = []
if not rtt or abs(rtt["median"] - rtt_us / 1000) > 1.0:
    problems.append(f"round trip (median) {rtt and rtt['median']} ms, not {rtt_us / 1000} ms within 1 ms")
for way in ("up", "down"):
    j = end_of(f"line-{way}.json")
    try:
        r = j["end"]["sum_received"]
        # What the line carried, in its own bits (frames).
        wire = r["bits_per_second"] * frame / udp_len
        out["line"][way] = {"bits_per_second": round(wire), "share": round(wire / bps, 3),
                            "payload_bits_per_second": round(r["bits_per_second"]),
                            "lost_percent": r.get("lost_percent")}
    except (KeyError, TypeError) as err:
        out["line"][way] = {"error": j.get("error") or f"{type(err).__name__}: {err}"}
        wire = 0
    if not 0.9 * bps <= wire <= 1.05 * bps:
        problems.append(f"the line {way} carried {wire / 1e6:.1f} Mbit/s, "
                        f"not {bps / 1e6:g} within -10 % and +5 %")
    j = end_of(f"tcp-{way}.json")
    try:
        e = j["end"]
        ivs = [i["sum"]["bits_per_second"] for i in j.get("intervals") or []]
        out["tcp"][way] = {
            "bits_per_second": round(e["sum_received"]["bits_per_second"]),
            "share": round(e["sum_received"]["bits_per_second"] / bps, 3),
            # The last 20 one-second intervals: after the ramp.
            "late_bits_per_second": round(statistics.mean(ivs[10:])) if len(ivs) > 10 else None,
            "retransmits": e["sum_sent"].get("retransmits"),
            "cc": e.get("receiver_tcp_congestion") or e.get("sender_tcp_congestion")}
    except (KeyError, TypeError) as err:
        out["tcp"][way] = {"error": j.get("error") or f"{type(err).__name__}: {err}"}
out["gate"] = "line"
out["valid"] = not problems
out["problems"] = problems
print(json.dumps(out))
sys.exit(0 if not problems else 3)
PY
}

stats() {
  # Each part on its own, so that one that fails or cannot be read leaves
  # the others; relay_compare.py reads them (parse_stats).
  local ns dev n
  while read -r ns dev; do
    echo "@@ $ns $dev qdisc"
    in_ns "$ns" tc -s -j qdisc show dev "$dev" 2>&1 || true
    echo "@@ $ns $dev qdisc-text"
    in_ns "$ns" tc -s qdisc show dev "$dev" 2>&1 || true
    echo "@@ $ns $dev filter"
    in_ns "$ns" tc -s filter show dev "$dev" egress 2>&1 || true
    echo "@@ $ns $dev link"
    in_ns "$ns" ip -s -j link show dev "$dev" 2>&1 || true
  done < <(ends)
  for n in "${NODES[@]}"; do
    echo "@@ rc-$n - snmp"
    in_ns "rc-$n" cat /proc/net/snmp 2>&1 || true
  done
  # The VM's TAP device: its queue's drops (tx_dropped) are the agent's to
  # judge per run; here they include what the device drops between runs,
  # while no process has it open.
  echo "@@ $VM_NS $VM_DEV qdisc"
  in_ns "$VM_NS" tc -s -j qdisc show dev "$VM_DEV" 2>&1 || true
  echo "@@ $VM_NS $VM_DEV qdisc-text"
  in_ns "$VM_NS" tc -s qdisc show dev "$VM_DEV" 2>&1 || true
  echo "@@ $VM_NS $VM_DEV link"
  in_ns "$VM_NS" ip -s -j link show dev "$VM_DEV" 2>&1 || true
  # The kernel's per-CPU input queues (global): their drops are drops
  # outside the shaping.
  echo "@@ - - softnet"
  cat /proc/net/softnet_stat 2>&1 || true
}

show() {
  local ns dev
  for ns in "${ALL[@]}"; do
    echo "== $ns"
    in_ns "$ns" ip -br addr
    in_ns "$ns" ip route
  done
  while read -r ns dev; do
    echo "== $ns $dev"
    in_ns "$ns" tc -s qdisc show dev "$dev"
    in_ns "$ns" tc -s filter show dev "$dev" egress
    in_ns "$ns" ethtool -k "$dev" | grep -E ': on' || true
  done < <(ends)
  echo "== $VM_NS $VM_DEV"
  in_ns "$VM_NS" ip -d -s link show dev "$VM_DEV"
  in_ns "$VM_NS" tc -s qdisc show dev "$VM_DEV"
  in_ns "$VM_NS" ethtool -k "$VM_DEV" | grep -E ': on' || true
  in_ns "$VM_NS" sysctl net.ipv4.tcp_congestion_control net.ipv4.tcp_sack \
    net.ipv4.tcp_recovery net.ipv4.tcp_no_metrics_save net.ipv4.tcp_rmem net.ipv4.tcp_wmem
  # Where the VM's agent runs: the namespaces as root sees them, then what a
  # process started through the helper sees (as the calling user): its
  # namespaces, the devices netlink shows it and those sysfs shows it.
  echo "== $VM_NS: namespaces"
  echo "$VM_NS: $(in_ns "$VM_NS" readlink /proc/self/ns/net)"
  echo "this script: $(readlink /proc/self/ns/net) $(readlink /proc/self/ns/mnt)"
  if [ -x "$NSENTER" ]; then
    echo "== $VM_NS through $NSENTER, as $(id -un)"
    # shellcheck disable=SC2016 # expanded by the shell in the namespace
    run "$NSENTER" --net="/run/netns/$VM_NS" -- sh -c '
      echo "user: $(id)"
      echo "namespaces: $(readlink /proc/self/ns/net) $(readlink /proc/self/ns/mnt)"
      echo "netlink: $(ip -o link show | cut -d: -f2 | tr -d " " | tr "\n" " ")"
      echo "/sys/class/net: $(ls /sys/class/net | tr "\n" " ")"' || true
  fi
}

down() {
  local ns
  # The TAP device (it would go with its namespace, once no process holds
  # it: relay_compare.py stops the agent at the end of each job).
  in_ns "$VM_NS" ip tuntap del dev "$VM_DEV" mode tap 2> /dev/null || true
  for ns in "${ALL[@]}"; do
    as_root ip netns del "$ns" 2> /dev/null || true
  done
  as_root rm -f "$NSENTER"
}

case ${1:-} in
  up) up ;;
  shape) shape "${2:?rate}" "${3:?round trip}" "${4:?loss}" ;;
  check) check "${2:?rate}" "${3:?round trip}" "${4:?loss}" "${5:-}" ;;
  stats) stats ;;
  show) show ;;
  down) down ;;
  *)
    sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'
    exit 2
    ;;
esac
