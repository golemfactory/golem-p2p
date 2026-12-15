#!/usr/bin/env bash
# One node of the relay test (.github/workflows/relay-test.yml): a listener
# and a dialer, smoltcp-experiments on two machines, find each other through
# a relay and measure the throughput of their connection: first one raw
# golem-p2p stream (the reference: what the path and QUIC carry), then one
# TCP connection (smoltcp) on one QUIC stream; uploads, and optionally
# downloads.
#
# Usage: harness/relay-test/node.sh COMMAND [ROLE]
#   check          check the settings below
#   runner ROLE    write this machine's CPU model and core count to
#                  $RT_OUT/runner.json
#   dial-id        create the dialer's identity: the key stays in $RT_WORK,
#                  the node ID goes to $RT_SHARE/dialer-id
#   listen-start   start the listener in the background for the dialer whose
#                  node ID is in $RT_PEER/dialer-id, wait for its ready line
#                  and copy its record to $RT_SHARE/listener.record
#   listen-wait    wait until the listener has exited
#   dial           connect to the listener of $RT_PEER/listener.record and
#                  run the test; one JSON line per run goes to
#                  $RT_OUT/result.jsonl
#
# Settings (environment):
#   RT_BIN           the smoltcp-experiments binary
#   RT_RELAY         relay URL (https), optionally with ,quic=PORT
#   RT_PATH          auto (direct after hole punching if it works, otherwise
#                    the relay) or relay (relay only, no direct UDP)
#   RT_DURATION      length of each run: 1s to 30s
#   RT_DIRECTION     upload (the dialer sends), or both (each upload is
#                    followed by a download)
#   RT_WINDOW        QUIC stream and connection windows and TCP buffers of
#                    both ends (the QUIC send window is twice that): 1MiB to
#                    64MiB; 2MiB at most with the shipped QUIC library
#   RT_QUIC_LIBRARY  patched, patched-driver or shipped
#                    (harness/relay-test/build.sh)
#   RT_RELAY_AMOUNT  most data a run sends if it starts on the relay:
#                    1MiB to 256MiB
#   RT_CONNECTION    shared (all runs on one connection: a run starts with
#                    the congestion window the previous one left) or fresh
#                    (one dialer process, so one connection, per carrier)
#   RT_SOCKET_BUFFERS
#                    default, or 8MiB: the limits of the kernel's socket
#                    buffers (set by netem.sh; checked here)
#   RT_WORK          private files (the dialer's key, raw output); not uploaded
#   RT_SHARE         what the other node gets (uploaded as an artifact)
#   RT_PEER          what the other node sent (downloaded)
#   RT_OUT           results and logs (uploaded as an artifact); failures are
#                    appended to $RT_OUT/errors.txt
#
# Every wait has a deadline:
#   listener  ready line within READY_S of its start; it exits after the
#             dialer's runs, or LISTEN_S after its start without all of
#             them (SIGTERM 30 s later, SIGKILL 10 s after that);
#             listen-wait gives up LISTEN_S + 60 s after the start
#   dialer    connection attempts for CONNECT_WINDOW_S; one attempt with all
#             its runs takes at most DIAL_S (SIGTERM, SIGKILL 10 s later);
#             with fresh connections, so for each carrier
# Up to four runs of 30 s, with the wait for a direct path (20 s), fit into
# both.
set -euo pipefail

READY_S=30
LISTEN_S=420
CONNECT_WINDOW_S=90
DIAL_S=360

# The runs: one raw stream, then one TCP connection (smoltcp 0.14, no
# congestion control of its own, MTU 1500) on one QUIC stream.
CARRIERS=raw,stream

fail() {
  echo "::error::$1"
  if [ -n "${RT_OUT:-}" ]; then
    mkdir -p "$RT_OUT"
    echo "$1" >> "$RT_OUT/errors.txt"
  fi
  exit 1
}

check() {
  local n
  [[ ${RT_RELAY:-} =~ ^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?/?(,quic=[0-9]{1,5})?$ ]] ||
    fail "relay must be https://HOST[:PORT][,quic=PORT]"
  [[ ${RT_PATH:-} =~ ^(auto|relay)$ ]] || fail "path must be auto or relay"
  [[ ${RT_DURATION:-} =~ ^([0-9]{1,2})s$ ]] || fail "duration must be 1s to 30s"
  n=${BASH_REMATCH[1]}
  ((10#$n >= 1 && 10#$n <= 30)) || fail "duration must be 1s to 30s"
  [[ ${RT_RELAY_AMOUNT:-} =~ ^([0-9]{1,3})MiB$ ]] || fail "relay amount must be 1MiB to 256MiB"
  n=${BASH_REMATCH[1]}
  ((10#$n >= 1 && 10#$n <= 256)) || fail "relay amount must be 1MiB to 256MiB"
  [[ ${RT_DIRECTION:-} =~ ^(upload|both)$ ]] || fail "direction must be upload or both"
  [[ ${RT_QUIC_LIBRARY:-} =~ ^(patched|patched-driver|shipped)$ ]] ||
    fail "QUIC library must be patched, patched-driver or shipped"
  [[ ${RT_WINDOW:-} =~ ^([0-9]{1,2})MiB$ ]] || fail "window must be 1MiB to 64MiB"
  WINDOW_MIB=$((10#${BASH_REMATCH[1]}))
  ((WINDOW_MIB >= 1 && WINDOW_MIB <= 64)) || fail "window must be 1MiB to 64MiB"
  if [ "$RT_QUIC_LIBRARY" = shipped ] && ((WINDOW_MIB > 2)); then
    fail "the shipped QUIC library closes connections with stream windows above about 2 MiB (docs/simulated-network.md, section 5): use window 2MiB or the patched library"
  fi
  [[ ${RT_CONNECTION:=shared} =~ ^(shared|fresh)$ ]] || fail "connection must be shared or fresh"
  [[ ${RT_SOCKET_BUFFERS:=default} =~ ^(default|8MiB)$ ]] || fail "socket buffers must be default or 8MiB"
}

# The node's network and QUIC settings, the same on both ends.
node_args() {
  NODE_ARGS=(--relay "$RT_RELAY" --quic-stream-window "${WINDOW_MIB}MiB"
    --quic-conn-window "${WINDOW_MIB}MiB" --quic-send-window "$((2 * WINDOW_MIB))MiB")
  if [ "$RT_PATH" = relay ]; then
    NODE_ARGS+=(--relay-only)
  fi
  # The listener serves this many runs.
  RUNS=2
  if [ "$RT_DIRECTION" = both ]; then
    RUNS=4
  fi
}

setup() {
  check
  : "${RT_BIN:?}" "${RT_WORK:?}" "${RT_SHARE:?}" "${RT_PEER:?}" "${RT_OUT:?}"
  mkdir -p "$RT_WORK" "$RT_SHARE" "$RT_OUT"
  node_args
}

runner() {
  local model
  model=$(awk -F': ' '/^model name/ {print $2; exit}' /proc/cpuinfo)
  jq -n --arg role "$1" --arg model "$model" --argjson cores "$(nproc)" \
    --arg image "${ImageOS:-} ${ImageVersion:-}" \
    '{role: $role, cpu_model: $model, cores: $cores, image: $image}' > "$RT_OUT/runner.json"
  cat "$RT_OUT/runner.json"
  # What was built (build.sh), next to the binary.
  if [ -s "$(dirname "$RT_BIN")/build.json" ]; then
    cp "$(dirname "$RT_BIN")/build.json" "$RT_OUT/build.json"
  fi
}

dial_id() {
  "$RT_BIN" keygen --out "$RT_WORK/dialer.key" > "$RT_SHARE/dialer-id" ||
    fail "dialer: could not create its identity"
  cp "$RT_SHARE/dialer-id" "$RT_OUT/dialer-id"
  echo "dialer node ID: $(cat "$RT_SHARE/dialer-id")"
}

# Stops the listener (its `timeout` wrapper passes the signal on).
stop_listener() {
  if [ -s "$RT_WORK/listener.tpid" ]; then
    kill -"$1" -- "-$(cat "$RT_WORK/listener.tpid")" 2> /dev/null || true
  fi
}

listen_start() {
  local id deadline ready
  id=$(tr -d '[:space:]' < "$RT_PEER/dialer-id") || fail "listener: no dialer node ID"
  [[ $id =~ ^0x[0-9a-f]{40}$ ]] || fail "listener: invalid dialer node ID"
  echo "expected dialer: $id"
  date +%s > "$RT_WORK/listener.start"
  # In the background, beyond this step: `timeout` (in a process group of
  # its own, PID in listener.tpid) runs the listener; the exit code goes to
  # listener.exit when it ends.
  (
    timeout -k 10 $((LISTEN_S + 30)) "$RT_BIN" listen "${NODE_ARGS[@]}" \
      --record-file "$RT_WORK/listener.record" --runs "$RUNS" --accept-from "$id" \
      --duration "${LISTEN_S}s" > "$RT_WORK/listener.out" 2> "$RT_OUT/listener.log" &
    echo "$!" > "$RT_WORK/listener.tpid"
    rc=0
    wait "$!" || rc=$?
    echo "$rc" > "$RT_WORK/listener.exit.tmp"
    mv "$RT_WORK/listener.exit.tmp" "$RT_WORK/listener.exit"
  ) < /dev/null > /dev/null 2>&1 &
  echo "$!" > "$RT_WORK/listener.pid"
  deadline=$((SECONDS + READY_S))
  until grep -q '"event":"ready"' "$RT_WORK/listener.out" 2> /dev/null; do
    if [ -e "$RT_WORK/listener.exit" ]; then
      fail "listener: exited before it was ready (exit code $(cat "$RT_WORK/listener.exit")): $(tail -n 1 "$RT_OUT/listener.log")"
    fi
    if [ "$SECONDS" -ge "$deadline" ]; then
      stop_listener TERM
      fail "listener: not ready within $READY_S s"
    fi
    sleep 0.5
  done
  ready=$(grep -m 1 '"event":"ready"' "$RT_WORK/listener.out")
  # Kept without the direct addresses and the record.
  jq -c '{node_id, endpoint_id, relays}' <<< "$ready" > "$RT_OUT/listener-ready.json"
  echo "listener node ID: $(jq -r .node_id <<< "$ready")"
  if [ "$(jq '.relays | length' <<< "$ready")" -eq 0 ]; then
    stop_listener TERM
    fail "listener: no relay connection when it was ready (its record names no relay)"
  fi
  cp "$RT_WORK/listener.record" "$RT_SHARE/listener.record"
}

listen_wait() {
  local deadline rc
  deadline=$(($(cat "$RT_WORK/listener.start") + LISTEN_S + 60))
  while [ ! -e "$RT_WORK/listener.exit" ]; do
    if ! kill -0 "$(cat "$RT_WORK/listener.pid")" 2> /dev/null; then
      sleep 1
      [ -e "$RT_WORK/listener.exit" ] && break
      fail "listener: its process ended without an exit code"
    fi
    if [ "$(date +%s)" -ge "$deadline" ]; then
      stop_listener KILL
      fail "listener: still running $((LISTEN_S + 60)) s after its start"
    fi
    sleep 1
  done
  rc=$(cat "$RT_WORK/listener.exit")
  case $rc in
    0) echo "listener: $RUNS runs, complete at both ends" ;;
    3)
      if grep -q "runs from a dialer before the listener stopped" "$RT_OUT/listener.log"; then
        fail "listener: fewer than $RUNS runs from the dialer within $LISTEN_S s"
      fi
      fail "listener: a run did not complete at both ends"
      ;;
    124 | 137) fail "listener: stopped by a signal or its deadline ($((LISTEN_S + 30)) s; exit code $rc)" ;;
    *) fail "listener: exit code $rc: $(tail -n 1 "$RT_OUT/listener.log")" ;;
  esac
}

# One dialer process: connects (retrying for CONNECT_WINDOW_S) and runs
# CARRIERS; its result lines are added to $RT_OUT/result.jsonl. Returns the
# process's exit code once it has made runs.
dial_one() { # CARRIERS LOG_PREFIX
  local record=$RT_PEER/listener.record deadline attempt=0 rc out last log
  local args=(dial "${NODE_ARGS[@]}" --key "$RT_WORK/dialer.key" --peer-record "@$record"
    --carrier "$1" --conns 1 --mtu 1500 --buffer "${WINDOW_MIB}MiB" --cc none
    --direction "$RT_DIRECTION" --duration "$RT_DURATION"
    --relay-amount "$RT_RELAY_AMOUNT" --label relay-test)
  if [ "$RT_PATH" = relay ]; then
    # No direct path can come: do not wait for one.
    args+=(--direct-timeout 0s)
  fi
  deadline=$((SECONDS + CONNECT_WINDOW_S))
  while :; do
    attempt=$((attempt + 1))
    out=$RT_WORK/dial-$2$attempt.out
    log=$RT_OUT/dialer-$2$attempt.log
    rc=0
    timeout -k 10 "$DIAL_S" "$RT_BIN" "${args[@]}" > "$out" 2> "$log" || rc=$?
    # A run line means the connection was made and the listener served
    # runs: the outcome is final.
    if grep -q '"event":"run"' "$out"; then
      break
    fi
    if [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
      fail "dialer: attempt $attempt ($1) did not end within $DIAL_S s"
    fi
    last=$(grep -m 1 '^Error:' "$log" || tail -n 1 "$log")
    echo "attempt $attempt ($1): exit code $rc: $last"
    if [ "$SECONDS" -ge "$deadline" ]; then
      fail "dialer: no connection to the listener within $CONNECT_WINDOW_S s ($attempt attempts): $last"
    fi
    sleep 5
  done
  # The results without the peers' addresses: `remote` keeps its kind only
  # (ip or relay).
  jq -c 'def kind: if type == "string" then sub(":.*"; "") else . end;
    (if .quic then .quic.remote |= kind else . end)
    | (if .quic_listener then .quic_listener.remote |= kind else . end)' \
    "$out" >> "$RT_OUT/result.jsonl"
  cat "$log"
  return "$rc"
}

dial() {
  local rc=0 r c
  local -a carriers
  [ -s "$RT_PEER/listener.record" ] || fail "dialer: no listener record"
  : > "$RT_OUT/result.jsonl"
  if [ "${RT_CONNECTION:-shared}" = fresh ]; then
    IFS=, read -ra carriers <<< "$CARRIERS"
    for c in "${carriers[@]}"; do
      # The first failure counts; the other carriers still run.
      dial_one "$c" "$c-" || {
        r=$?
        ((rc)) || rc=$r
      }
    done
  else
    dial_one "$CARRIERS" "" || rc=$?
  fi
  case $rc in
    0) echo "dialer: all runs completed" ;;
    3) fail "dialer: a run did not complete: $(jq -r 'select(.complete != true) | "\(.carrier) \(.direction): \(.error // "incomplete")"' "$RT_OUT/result.jsonl" | paste -sd ';')" ;;
    *) fail "dialer: exit code $rc" ;;
  esac
}

case ${1:-} in
  check) check ;;
  runner) : "${RT_OUT:?}" && mkdir -p "$RT_OUT" && runner "${2:?role}" ;;
  dial-id) setup && dial_id ;;
  listen-start) setup && listen_start ;;
  listen-wait) setup && listen_wait ;;
  dial) setup && dial ;;
  *)
    echo "usage: $0 check|runner ROLE|dial-id|listen-start|listen-wait|dial" >&2
    exit 2
    ;;
esac
