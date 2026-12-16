#!/usr/bin/env python3
"""Parallel TCP connections inside one direct peer-to-peer connection, the
case of yagna's VPN: the same transfer for the old stack and for golem-p2p,
swept over the connection count, and summarized per cell.

Rows:

  old            ya-relay-measure --channel vpn: yagna main's VPN stack
                 (ya-relay-stack at c92a75b, smoltcp 0.8.1, the settings
                 of yagna main) on the unreliable channel of a direct
                 ya-relay session, packets as yagna's net service sends
                 them.
  old-tx         the same with the requestor's TCP send buffer raised
                 (--old-tx-buffer; as shipped 128 KiB).
  old-udp        the same with both nodes' UDP socket buffers raised
                 (--old-udp-buffer; as shipped the system's default).
  old-log        old with ya-relay's warning for every packet above its
                 soft maximum written to the log, as yagna's default log
                 level (info) writes it; the other old rows drop them.
  shipped        smoltcp-experiments, router carrier: the VPN as yagna's
                 golem-p2p branch ships it (stream-drop carrier, smoltcp
                 0.8.1, the 250 ms poll tick, a send budget of 512 KiB per
                 peer, receive buffers of 4 MiB, the requestor's IP MTU
                 1386).
  proposed       smoltcp-experiments (build `smol`), router carrier: the
                 datagram carrier with back-pressure, smoltcp 0.14.0 with
                 SACK recovery and 32 assembler segments, no congestion
                 control in TCP (QUIC's Cubic), a shared budget per pair
                 (--budget), smoltcp's own timers.

The rows of the TCP library alone, smoltcp 0.14.0 exactly as released
on crates.io (no patch; 32 assembler segments, a feature of smoltcp's
own, as yagna's smoltcp 0.8.1 has 32):

  shipped-014    shipped with the requestor's TCP smoltcp 0.14.0
                 (--shipped-014: smoltcp-experiments as the lock file pins
                 it, built with that feature): the stream-drop carrier,
                 the 250 ms poll tick, the send budget, the 4 MiB receive
                 buffers, the MTU, all as in shipped; no congestion
                 control in TCP, as in shipped.
  proposed-stock proposed without the smoltcp patches (--proposed-stock:
                 build `stock`, the noq of build `smol`): the datagram
                 carrier, the send side of the shared budget (the tool's,
                 not smoltcp's), no SACK recovery, and receive buffers of
                 the budget's size each, since sharing the receive side
                 needs the receive-limit patch.

The VM in these rows is Linux: the kernel's TCP of a network namespace
of its own, behind a TAP device with the IP MTU of 1220 that
ya-runtime-vm gives the VM's VPN interface (--vm-agent: the socket of
`smoltcp-experiments kernel-agent`, which runs there; the listener
writes the frames that reach the VM into the device and sends what it
reads from it). The namespace keeps Linux's TCP defaults (Cubic, SACK,
buffer autotuning, Nagle on); in the proposed row its sockets' MSS is
1121, what yagna's branch clamps every SYN to.

The rows with the VM stand-in instead, as the runs before had them:
smoltcp 0.14.0 with Cubic, 4 MiB buffers, Nagle off, delayed ACK 40 ms,
its own timers, in the listener's process:

  old-standin, shipped-standin, proposed-standin
                 old, shipped and proposed with the stand-in.
  old-frag       old-standin with the VM's interface at the requestor's
                 IP MTU, 1386 (--vm-mtu; the old row's VM in the first
                 full run of the shaped network): full frames of 1400
                 bytes both ways, 1619 bytes of UDP payload, which IP
                 splits into two fragments on a path with an MTU of 1500.
                 Real VMs have 1220; the TAP device has 1220, so this row
                 has only the stand-in.

In every row the dialer is the requestor (it connects) and the listener
is the VM's side; each end's segments fit the MSS the other advertises.
Upload: the requestor sends.

Every run starts its processes fresh (for the old rows a ya-relay server
too). Runs are interleaved: each repetition goes through all cells and
rows before the next one starts. A run that stalls or does not complete
is kept and counted, never dropped.

    vpn_compare.py --ya-relay-measure BIN --shipped BIN --proposed BIN \\
        [--shipped-014 BIN] [--proposed-stock BIN] \\
        --vm-agent SOCKET --out DIR [--runs 3] [--duration 30s] \\
        [--conns 1,2,5,10,20] [--directions upload,download] \\
        [--rows old,shipped,proposed]

Results: DIR/results.jsonl (one line per run: the dialer's report and the
driver's fields `row`, `direction_wanted`, `conns_wanted`, `index`) and
DIR/summary.md. Each role's
command may be prefixed (--wrap-dialer "ip netns exec d", ...) and bound
to an address (--dialer-ip, ...), for runs in network namespaces.
"""

import argparse
import json
import math
import os
import re
import shlex
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

MIB = float(1 << 20)
GIB = float(1 << 30)
# yagna's connect timeout of a VPN connection (ya-relay-stack socket.rs:17).
CONNECT_LIMIT_S = 5.0
# The IP MTU of the VM's VPN interface as ya-runtime-vm sets it (MTU_VPN,
# runtime/init-container/src/init.c). A full frame of the VM's is then
# 1234 bytes; yagna's message around it adds 168 bytes and the session's
# packet 51 more: 1453 bytes of UDP payload, one IP packet on a path with
# an MTU of 1500.
VM_IP_MTU = 1220
# The old-frag row's VM: the requestor's own IP MTU (frames of 1400 bytes,
# 1619 bytes of UDP payload, two IP fragments on a 1500-byte path).
OLD_FRAG_VM_MTU = 1386
# How long a router-carrier run may take beyond its duration to deliver
# what the senders had written by its end (run.grace; smoltcp-experiments'
# default is 10 s). The VM's send buffers hold up to 4 MiB per connection:
# 20 connections draining at 0.5 MiB/s (the slowest rows of the first set)
# take about 160 s. A run waits only until it is done.
ROUTER_GRACE = "300s"


# The rows whose VM is the stand-in; the others have the kernel's TCP.
STANDIN_ROWS = ("old-standin", "old-frag", "shipped-standin", "proposed-standin")


def kernel_vm(row):
    return row not in STANDIN_ROWS


def base_row(row):
    """The row's requestor: old, old-tx, ..., shipped or proposed."""
    return "old" if row == "old-frag" else row.removesuffix("-standin")


def shipped_sets(kernel=True, stack="0.8.1"):
    """The VPN of yagna's golem-p2p branch, and the VM beside it; with
    stack "0.14" the row shipped-014 (only the requestor's TCP changes:
    the VM is node 1, whose own settings follow)."""
    return [
        'carrier.kind="stream-drop"', "carrier.queue=1024p",
        f"tcp.stack={stack}", "tcp.cc=none", "tcp.mtu=1386",
        "tcp.nagle=false", "tcp.ack-delay=40ms", "tcp.poll-tick=250ms",
        'tcp.buffers="shared-send"', "tcp.budget=512KiB",
        "tcp.rx-buffer=4MiB",
    ] + vm_sets(kernel) + run_sets()


def proposed_sets(budget, kernel=True):
    return [
        'carrier.kind="datagram"',
        "tcp.stack=0.14", "tcp.cc=none", "tcp.mtu=1386",
        "tcp.nagle=false", "tcp.ack-delay=40ms",
        "tcp.sack-recovery=true",
        'tcp.buffers="shared"', f"tcp.budget={budget}",
    ] + vm_sets(kernel) + run_sets()


def proposed_stock_sets(budget, kernel=True):
    """proposed with smoltcp as released: no SACK recovery (the default),
    and "shared-send" for "shared": the send side shared as in proposed,
    every socket's receive buffer the budget's size."""
    return [
        'carrier.kind="datagram"',
        "tcp.stack=0.14", "tcp.cc=none", "tcp.mtu=1386",
        "tcp.nagle=false", "tcp.ack-delay=40ms",
        'tcp.buffers="shared-send"', f"tcp.budget={budget}",
    ] + vm_sets(kernel) + run_sets()


# The binary and settings of each golem-p2p row (by base_row): the
# attribute of the driver's arguments that names the binary.
NEW_ROWS = {
    "shipped": ("shipped", lambda a, k: shipped_sets(k)),
    "shipped-014": ("shipped_014", lambda a, k: shipped_sets(k, "0.14")),
    "proposed": ("proposed", lambda a, k: proposed_sets(a.budget, k)),
    "proposed-stock": ("proposed_stock",
                       lambda a, k: proposed_stock_sets(a.budget, k)),
}


def run_sets():
    return [f"run.grace={ROUTER_GRACE}"]


def vm_sets(kernel=True):
    """The VM (node 1, the listener): the kernel's TCP behind the agent's
    TAP device with the namespace's defaults (tcp.cc none: the
    namespace's controller; Nagle on), or the stand-in as in
    ya-relay-measure. The datagram carrier's interfaces have an MTU of
    1161 (its floor), below the device's: the agent clamps its sockets'
    MSS to 1121."""
    if kernel:
        return [
            'node.1.tcp.stack="kernel"', "node.1.tcp.cc=none",
            'node.1.tcp.buffers="own"', "node.1.tcp.nagle=true",
            "node.1.tcp.poll-tick=off", "node.1.tcp.sack-recovery=false",
            f"node.1.tcp.mtu={VM_IP_MTU}",
        ]
    return [
        "node.1.tcp.stack=0.14", "node.1.tcp.cc=cubic",
        'node.1.tcp.buffers="own"', "node.1.tcp.buffer=4MiB",
        "node.1.tcp.rx-buffer=4MiB", "node.1.tcp.tx-buffer=4MiB",
        "node.1.tcp.nagle=false", "node.1.tcp.ack-delay=40ms",
        "node.1.tcp.poll-tick=off", "node.1.tcp.sack-recovery=false",
        f"node.1.tcp.mtu={VM_IP_MTU}",
    ]


class Proc:
    """A started process; stdout to a file, stderr to a log."""

    def __init__(self, args, out, log):
        self.out_path = out
        self.out = open(out, "w")
        self.log = open(log, "w")
        self.p = subprocess.Popen(args, stdout=self.out, stderr=self.log,
                                  text=True)
        self.pid = self.p.pid

    def first_line(self, timeout=30):
        end = time.time() + timeout
        while time.time() < end:
            lines = Path(self.out_path).read_text().splitlines()
            if lines:
                return json.loads(lines[0])
            if self.p.poll() is not None:
                break
            time.sleep(0.05)
        raise RuntimeError(f"no ready line from {self.p.args}")

    def wait(self, timeout):
        try:
            self.p.wait(timeout)
        except subprocess.TimeoutExpired:
            pass

    def stop(self):
        if self.p.poll() is None:
            self.p.send_signal(signal.SIGTERM)
            try:
                self.p.wait(5)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()
        self.out.close()
        self.log.close()


def cmd(a, role, args):
    return shlex.split(getattr(a, f"wrap_{role}") or "") + \
        ["taskset", "-c", a.cpus] + args


def last_json(path):
    for line in reversed(Path(path).read_text().splitlines()):
        line = line.strip()
        if line.startswith("{"):
            return json.loads(line)
    return None


def run_old(a, row, direction, conns, work):
    B = a.ya_relay_measure
    srv = f"{a.server_ip}:{a.port_base}"
    log = ["--log", "warn" if row == "old-log" else
           "warn,ya_relay_core::udp_stream=error"]
    started = []
    try:
        server = Proc(cmd(a, "server", [B, "server", "--", "--listen-on", srv]),
                      work / "server.out", work / "server.log")
        started.append(server)
        server.first_line()
        relay = ["--relay", f"udp://{srv}"]
        udp = ["--udp-buffer", a.old_udp_buffer] if row == "old-udp" else []
        kernel = kernel_vm(row)
        agent = ["--vm-agent", a.vm_agent] if kernel else []
        listener = Proc(
            cmd(a, "listener", [B] + log + ["listen"] + relay + udp + agent
                + ["--bind", f"udp://{a.listener_ip}:0", "--runs", "1"]),
            work / "listener.out", work / "listener.log")
        started.append(listener)
        ready = listener.first_line()
        extra = ["--vm", "kernel" if kernel else "stand-in"]
        if row == "old-tx":
            extra += ["--vpn-tx-buffer", a.old_tx_buffer]
        if row == "old-udp":
            extra += ["--udp-buffer", a.old_udp_buffer]
        if row == "old-frag":
            extra += ["--vm-mtu", str(OLD_FRAG_VM_MTU)]
        dial = cmd(a, "dialer", [B] + log + ["dial"] + relay + [
            "--bind", f"udp://{a.dialer_ip}:0", "--to", ready["node_id"],
            "--channel", "vpn", "--connections", str(conns),
            "--direction", direction, "--duration", a.duration,
            "--label", f"{row}/{direction}/{conns}"] + extra)
        v = dial_and_collect(a, dial, work, listener)
        # The direct session needs the listener reachable unsolicited.
        v["listener_public"] = ready.get("public")
    finally:
        for p in reversed(started):
            p.stop()
    if row == "old-log":
        v["log_lines"] = {r: shrink_log(work / f"{r}.log")
                          for r in ("dialer", "listener")}
    return v


def shrink_log(path, keep=200):
    """The lines of a log, which is then cut to its last `keep` lines."""
    with open(path, "rb") as f:
        lines = f.read().splitlines()
    path.write_bytes(b"\n".join(lines[-keep:]) + b"\n")
    return len(lines)


def run_new(a, row, direction, conns, work):
    kernel = kernel_vm(row)
    binary, sets_of = NEW_ROWS[base_row(row)]
    B = getattr(a, binary)
    sets = sets_of(a, kernel)
    agent = ["--kernel-agent", a.vm_agent] if kernel else []
    record = work / "listener.record"
    started = []
    try:
        listener = Proc(
            cmd(a, "listener", [B, "listen", "--bind", f"{a.listener_ip}:0",
                                "--record-file", str(record), "--runs", "1"]
                + agent),
            work / "listener.out", work / "listener.log")
        started.append(listener)
        listener.first_line()
        dial = cmd(a, "dialer", [
            B, "dial", "--bind", f"{a.dialer_ip}:0",
            "--peer-record", f"@{record}", "--require-direct",
            "--carrier", "router", "--conns", str(conns),
            "--direction", direction, "--duration", a.duration,
            "--label", f"{row}/{direction}/{conns}",
        ] + [x for s in sets for x in ("--set", s)])
        return dial_and_collect(a, dial, work, listener)
    finally:
        for p in reversed(started):
            p.stop()


def udp_sockets(a, pids):
    """`ss` on the UDP sockets of the processes: {pid: (rb, tb, drops)}
    (rb, tb: the buffers as the kernel reports them)."""
    out = {}
    for role, pid in pids.items():
        args = shlex.split(getattr(a, f"wrap_{role}") or "") + ["ss", "-uampn"]
        try:
            text = subprocess.run(args, capture_output=True, text=True,
                                  timeout=10).stdout
        except (OSError, subprocess.TimeoutExpired):
            continue
        lines = text.splitlines()
        for i, line in enumerate(lines):
            if f"pid={pid}," not in line or i + 1 >= len(lines):
                continue
            # skmem:(r0,rb212992,t0,tb212992,f0,w0,o0,bl0,d0)
            f = dict(re.findall(r"([a-z]+)(\d+)", lines[i + 1]))
            out[role] = {"local": line.split()[3], "rb": int(f.get("rb", 0)),
                         "tb": int(f.get("tb", 0)), "d": int(f.get("d", 0))}
    return out


def dial_and_collect(a, dial, work, listener):
    (work / "dialer.cmd").write_text(shlex.join(dial) + "\n")
    with open(work / "dialer.out", "w") as out, \
            open(work / "dialer.log", "w") as err:
        p = subprocess.Popen(dial, stdout=out, stderr=err, text=True)
        # The UDP sockets' buffers, once both ends are up.
        time.sleep(min(2.0, seconds_of(a.duration) / 2))
        socks = udp_sockets(a, {"dialer": p.pid, "listener": listener.pid})
        try:
            code = p.wait(seconds_of(a.duration) + 600)
        except subprocess.TimeoutExpired:
            p.kill()
            code = p.wait()
    listener.wait(15)
    v = last_json(work / "dialer.out")
    if v is None:
        # Its own error line if it has one (on one line: the summaries
        # list the first), else its log's end.
        log = (work / "dialer.log").read_text()
        errors = [x for x in log.splitlines() if x.startswith("error:")]
        why = errors[-1] if errors else " | ".join(log[-400:].splitlines())
        raise RuntimeError(f"dialer exit {code}: {why}")
    v["dialer_exit"] = code
    v["udp_sockets"] = socks
    return v


def seconds_of(duration):
    s = duration.strip()
    for unit, f in (("ms", 1e-3), ("s", 1.0), ("m", 60.0)):
        if s.endswith(unit):
            return float(s[: -len(unit)]) * f
    return float(s)


# The kernel's counters (nstat's names) that a run of a kernel VM keeps in
# its figures: its retransmissions and how it recovered, and what tells of
# the far end: SACK blocks it refused or that the receiver took back
# (reneging), D-SACKs, zero windows; as receiver, segments out of order
# and those it dropped.
VM_COUNTERS = (
    "Tcp.RetransSegs", "TcpExt.TCPTimeouts", "TcpExt.TCPLossProbes",
    "TcpExt.TCPLossProbeRecovery", "TcpExt.TCPSackRecovery",
    "TcpExt.TCPRenoRecovery", "TcpExt.TCPSackFailures",
    "TcpExt.TCPLossFailures", "TcpExt.TCPSpuriousRTOs",
    "TcpExt.TCPLostRetransmit", "TcpExt.TCPSACKReneging",
    "TcpExt.TCPSACKDiscard", "TcpExt.TCPDSACKRecv",
    "TcpExt.TCPDSACKIgnoredOld", "TcpExt.TCPDSACKIgnoredNoUndo",
    "TcpExt.TCPWinProbe", "TcpExt.TCPOFOQueue", "TcpExt.TCPOFODrop",
    "TcpExt.TCPRcvQDrop", "TcpExt.TCPBacklogDrop",
    "TcpExt.TCPZeroWindowDrop", "TcpExt.TCPChallengeACK",
    "TcpExt.TCPAbortOnData", "Tcp.InErrs", "Tcp.OutRsts")


def vm_kernel(v):
    """The kernel VM's records in a run's report: {"ready", "report",
    "pump"} (ya-relay-measure: vpn.vm; smoltcp-experiments: the listener
    node's kernel), or None for a stand-in."""
    vm = (v.get("vpn") or {}).get("vm") or {}
    if vm.get("kernel_vm"):
        agent = vm.get("agent") or {}
        return {"ready": agent.get("ready"), "report": agent.get("report"),
                "pump": vm.get("pump")}
    k = ((v.get("router") or {}).get("listener") or {}).get("kernel")
    if k:
        return {"ready": k.get("ready"), "report": k.get("agent"),
                "pump": k.get("pump")}
    return None


def vm_facts(v):
    """A kernel VM's facts of one run: its TCP's settings, the counters of
    VM_COUNTERS (the run's delta in the VM's namespace), what its device
    dropped, the agent's busiest thread, how many connections agreed on
    SACK, and the most timeouts of one connection (TCP_INFO). None for a
    stand-in."""
    k = vm_kernel(v)
    if k is None:
        return None
    ready, rep = k.get("ready") or {}, k.get("report") or {}
    sysctl = ready.get("sysctl") or {}
    counters = rep.get("counters") or {}
    # The agent reports what changed (a counter that did not is left out);
    # without its device record, the drops are unknown.
    dev = rep.get("device")

    def drops(name):
        return dev.get(name, 0) if isinstance(dev, dict) else None

    conns = [c.get("kernel") or c.get("vm_kernel") or c.get("receiver_kernel")
             or c.get("sender_kernel") for c in v.get("conns") or []]
    conns = [c for c in conns if c]
    return {
        "cc": sysctl.get("net.ipv4.tcp_congestion_control"),
        "sack": sysctl.get("net.ipv4.tcp_sack"),
        "sack_agreed": sum(1 for c in conns if c.get("sack")),
        "conns_seen": len(conns),
        "mss_clamp": ready.get("mss_clamp"),
        "mtu": ready.get("mtu"),
        "tx_queue_len": ready.get("tx_queue_len"),
        "counters": {x.split(".", 1)[1]: counters.get(x, 0) for x in VM_COUNTERS}
        if rep else None,
        "rto_max": max((c.get("rto_timeouts") or 0 for c in conns),
                       default=None),
        "tap_tx_dropped": drops("tx_dropped"),
        "tap_rx_dropped": drops("rx_dropped"),
        "qdisc_drops": (rep.get("qdisc") or {}).get("drops"),
        "agent_busiest": rep.get("max_thread_cores"),
    }


# The sniffer's counts of a sending smoltcp (smoltcp-experiments'
# sniffer.rs, FlowStats; ya-relay-measure's has the same) that the table of
# the requestor's TCP shows, beside retransmits and timeouts.
SENDER_FIELDS = ("fast_retransmits", "fast_retransmits_unarmed",
                 "fast_retransmits_missed", "hole_retransmits", "dup_acks_in")


def figures(v):
    """The cell's figures of one run, from the dialer's report."""
    if not v.get("conns"):
        return {"complete": False, "error": v.get("error")}
    D = v.get("duration_s") or 0.0
    W = max(1, int(math.floor(D + 1e-9)))
    half = W // 2
    rates, gaps, silent, late = [], [], 0, 0
    totals = [0] * W
    retrans = rto = resent = 0
    # The sender's TCP as the sniffer reads its packets (smoltcp's rules):
    # fast retransmits (and of them those that went out late), missed
    # ones, holes resent, duplicate ACKs received.
    snd = dict.fromkeys(SENDER_FIELDS, 0)
    for c in v["conns"]:
        ps = list(c.get("per_second") or [])
        ps += [0] * max(0, W - len(ps))
        for s in range(W):
            totals[s] += ps[s]
        rates.append(sum(ps[:W]) / W / MIB)
        if sum(ps[half:W]) == 0:
            silent += 1
        est = c.get("established_s")
        if est is None or est > CONNECT_LIMIT_S:
            late += 1
        first, last = c.get("first_s"), c.get("last_s")
        if first is None or last is None:
            gaps.append(D)
        else:
            gaps.append(max(min(first, D), (c.get("stall_max_ms") or 0) / 1e3,
                            max(0.0, D - last)))
        t = c.get("sender_tcp") or c.get("tcp") or {}
        retrans += t.get("retransmits") or 0
        rto += t.get("rto_events") or 0
        resent += t.get("retransmitted_bytes") or 0
        for k in SENDER_FIELDS:
            snd[k] += t.get(k) or 0
    total = sum(rates)
    n = len(rates)
    jain = (total * total / (n * sum(r * r for r in rates))
            if total > 0 else None)
    cpu = v.get("cpu") or {}
    mem = v.get("memory") or {}
    drops = v.get("socket_drops") or {}
    # Everything received, also after the duration (the CPU time is the
    # whole run's).
    moved = sum(c.get("bytes") or 0 for c in v["conns"]) / GIB

    def cpu_s(side):
        c = cpu.get(side) or {}
        return None if not c else c.get("user_s", 0) + c.get("sys_s", 0)

    def per_gib(x):
        return None if x is None or moved < 0.01 else x / moved

    def peak(side):
        k = (mem.get(side) or {}).get("peak_kib")
        return None if k is None else k / 1024

    # Where packets wait or are dropped on the way: the old stack's queues
    # (messages waiting to reach the stack, send tasks not finished), the
    # stream-drop queues of the golem-p2p branch's VPN.
    vpn = v.get("vpn") or {}
    req_path = (vpn.get("requestor") or {}).get("path") or {}
    vm_path = (vpn.get("vm") or {}).get("path") or {}
    router = v.get("router") or {}
    lanes = [l for side in ("dialer", "listener")
             for l in ((router.get(side) or {}).get("lanes") or [])]

    written = sum(c.get("sent_bytes") or 0 for c in v["conns"])
    vm = vm_facts(v) or {}
    vc_ = vm.get("counters") or {}
    if vm and v.get("direction") == "download":
        # The sniffer classifies no retransmission of Linux's as a timeout:
        # the kernel's own count.
        rto = vc_.get("TCPTimeouts")
    return {
        "total": total,
        # What the sending application wrote, per second of the run: above
        # the total when data waits between the stack and the receiving
        # application.
        "written": written / max(D, 1e-9) / MIB if written else None,
        "conn_min": min(rates), "conn_median": statistics.median(rates),
        "conn_max": max(rates), "jain": jain,
        "gap_max_s": max(gaps), "zero_seconds": sum(1 for x in totals if x == 0),
        "silent_half": silent, "not_connected_5s": late,
        "retransmits": retrans, "timeouts": rto, "resent_mib": resent / MIB,
        **{f"sender_{k}": x for k, x in snd.items()},
        "drops_requestor": drops.get("dialer"),
        "drops_vm": drops.get("listener"),
        "cpu_requestor_s_gib": per_gib(cpu_s("dialer")),
        "cpu_vm_s_gib": per_gib(cpu_s("listener")),
        "busiest_requestor": (cpu.get("dialer") or {}).get("busiest_thread"),
        "busiest_vm": (cpu.get("listener") or {}).get("busiest_thread"),
        "peak_requestor_mib": peak("dialer"),
        "arriving_max_req": req_path.get("arriving_max"),
        "arriving_max_vm": vm_path.get("arriving_max"),
        "sending_max_req": req_path.get("sending_max"),
        "sending_max_vm": vm_path.get("sending_max"),
        "over_soft_max": (sum(p.get("over_soft_max") or 0 for p in (req_path, vm_path))
                          if req_path or vm_path else None),
        # The largest datagram each end sent, and those above 1472 bytes,
        # which IP splits into fragments on a path with an MTU of 1500.
        "mtu_req": (v.get("requestor_ip_mtu")
                    or (router.get("dialer") or {}).get("mtu")),
        "mtu_vm": v.get("vm_ip_mtu") or (router.get("listener") or {}).get("mtu"),
        "udp_max_req": req_path.get("udp_payload_max"),
        "udp_max_vm": vm_path.get("udp_payload_max"),
        "over_1472": (sum(p.get("over_1472") or 0 for p in (req_path, vm_path))
                      if req_path or vm_path else None),
        "queue_drops_req": sum(l.get("dropped") or 0 for l in
                               (router.get("dialer") or {}).get("lanes") or [])
        if lanes else None,
        "queue_drops_vm": sum(l.get("dropped") or 0 for l in
                              (router.get("listener") or {}).get("lanes") or [])
        if lanes else None,
        "vm_kernel": bool(vm),
        "vm_sack": (f"{vm.get('sack_agreed')}/{vm.get('conns_seen')}"
                    if vm else None),
        "vm_cc": vm.get("cc"),
        "vm_retrans": vc_.get("RetransSegs"),
        "vm_timeouts": vc_.get("TCPTimeouts"),
        "vm_rto_max": vm.get("rto_max"),
        "vm_loss_probes": vc_.get("TCPLossProbes"),
        "vm_sack_recoveries": vc_.get("TCPSackRecovery"),
        "vm_reno_recoveries": vc_.get("TCPRenoRecovery"),
        "vm_spurious_rtos": vc_.get("TCPSpuriousRTOs"),
        "vm_reneging": vc_.get("TCPSACKReneging"),
        "vm_sack_discard": vc_.get("TCPSACKDiscard"),
        "vm_dsack_recv": vc_.get("TCPDSACKRecv"),
        "vm_ofo_queue": vc_.get("TCPOFOQueue"),
        "vm_ofo_drop": (None if not vc_ else vc_.get("TCPOFODrop", 0)
                        + vc_.get("TCPRcvQDrop", 0) + vc_.get("TCPBacklogDrop", 0)
                        + vc_.get("TCPZeroWindowDrop", 0)),
        "vm_tap_drops": (None if vm.get("tap_tx_dropped") is None and
                         vm.get("tap_rx_dropped") is None
                         else (vm.get("tap_tx_dropped") or 0)
                         + (vm.get("tap_rx_dropped") or 0)),
        "vm_agent_busiest": vm.get("agent_busiest"),
        "complete": bool(v.get("complete")),
        "error": v.get("error"),
    }


def fmt(xs, digits=3):
    xs = [x for x in xs if isinstance(x, (int, float)) and not isinstance(x, bool)]
    if not xs:
        return "-"
    m, lo, hi = statistics.median(xs), min(xs), max(xs)

    def r(x):
        if x == int(x) and abs(x) >= 1:
            return f"{int(x)}"
        return f"{x:.{digits}g}" if abs(x) < 1000 else f"{x:.0f}"

    return r(m) if lo == hi else f"{r(m)} ({r(lo)}-{r(hi)})"


ROW_ORDER = {"old": 0, "old-tx": 1, "old-udp": 2, "old-log": 3,
             "shipped": 4, "shipped-014": 5, "proposed": 6,
             "proposed-stock": 7, "old-standin": 8, "old-frag": 9,
             "shipped-standin": 10, "proposed-standin": 11}


def summarize(results, out):
    text = summary_text(results)
    (out / "summary.md").write_text(text)
    print(text)


def summary_text(results):
    """Two tables, rates and fairness, then losses and cost; a row per
    row, direction and connection count."""
    groups = {}
    for v in results:
        groups.setdefault((v["row"], v["direction_wanted"], v["conns_wanted"]),
                          []).append(figures(v))
    base = {}
    for (row, d, n), fs in groups.items():
        if n == 1:
            base[(row, d)] = statistics.median(
                [f.get("total", 0.0) for f in fs])
    keys = sorted(groups, key=lambda k: (k[1], ROW_ORDER.get(k[0], 9), k[2]))
    rate = ["| direction | row | conns | runs | complete | total MiB/s | "
            "vs 1 conn | per conn min | median | max | Jain | longest gap s | "
            "zero s | silent 2nd half | not up in 5 s |",
            "|" + "---|" * 15]
    cost = ["| direction | row | conns | written MiB/s | retransmits | "
            "timeouts | resent MiB | socket drops req / VM | CPU s/GiB req / "
            "VM | busiest thread req / VM | peak MiB req |",
            "|" + "---|" * 11]
    for k in keys:
        row, d, n = k
        fs = groups[k]
        ok = [f for f in fs if "total" in f]
        col = lambda name: [f.get(name) for f in ok]  # noqa: E731
        ratio = "-"
        b = base.get((row, d))
        if b:
            ratio = fmt([t / b for t in col("total")], 2)
        rate.append(
            f"| {d} | {row} | {n} | {len(fs)} | "
            f"{sum(1 for f in fs if f['complete'])} | {fmt(col('total'))} | "
            f"{ratio} | {fmt(col('conn_min'))} | {fmt(col('conn_median'))} | "
            f"{fmt(col('conn_max'))} | {fmt(col('jain'), 2)} | "
            f"{fmt(col('gap_max_s'), 2)} | {fmt(col('zero_seconds'))} | "
            f"{fmt(col('silent_half'))} | {fmt(col('not_connected_5s'))} |")
        cost.append(
            f"| {d} | {row} | {n} | {fmt(col('written'))} | "
            f"{fmt(col('retransmits'))} | "
            f"{fmt(col('timeouts'))} | {fmt(col('resent_mib'))} | "
            f"{fmt(col('drops_requestor'))} / {fmt(col('drops_vm'))} | "
            f"{fmt(col('cpu_requestor_s_gib'))} / {fmt(col('cpu_vm_s_gib'))} | "
            f"{fmt(col('busiest_requestor'), 2)} / "
            f"{fmt(col('busiest_vm'), 2)} | "
            f"{fmt(col('peak_requestor_mib'))} |")
    where = ["| direction | row | conns | waiting to reach the stack, most, "
             "req / VM | send tasks, most, req / VM | packets over the soft "
             "maximum | IP MTU req / VM | largest UDP payload req / VM | "
             "packets over 1472 | stream-drop queue drops req / VM |",
             "|" + "---|" * 10]
    for k in keys:
        row, d, n = k
        ok = [f for f in groups[k] if "total" in f]
        col = lambda name: [f.get(name) for f in ok]  # noqa: E731
        where.append(
            f"| {d} | {row} | {n} | {fmt(col('arriving_max_req'))} / "
            f"{fmt(col('arriving_max_vm'))} | {fmt(col('sending_max_req'))} / "
            f"{fmt(col('sending_max_vm'))} | {fmt(col('over_soft_max'))} | "
            f"{fmt(col('mtu_req'))} / {fmt(col('mtu_vm'))} | "
            f"{fmt(col('udp_max_req'))} / {fmt(col('udp_max_vm'))} | "
            f"{fmt(col('over_1472'))} | "
            f"{fmt(col('queue_drops_req'))} / {fmt(col('queue_drops_vm'))} |")
    kern = ["The VM's kernel (rows with Linux as the VM; per run, the "
            "counters of the VM's namespace: retransmitted segments, "
            "timeouts, the most of one connection, tail loss probes, "
            "recoveries with SACK and without, spurious timeouts, SACK "
            "reneging, SACK blocks discarded, D-SACKs received, segments "
            "queued out of order, segments dropped on receipt; frames the "
            "TAP device dropped; the agent's busiest thread, cores):", "",
            "| direction | row | conns | cc | SACK agreed | retransmits | "
            "timeouts | most of one conn | loss probes | SACK / Reno "
            "recoveries | spurious timeouts | reneging | SACK discarded | "
            "D-SACKs | out of order | dropped | TAP drops | agent thread |",
            "|" + "---|" * 18]
    for k in keys:
        row, d, n = k
        ok = [f for f in groups[k] if f.get("vm_kernel")]
        if not ok:
            continue
        col = lambda name: [f.get(name) for f in ok]  # noqa: E731
        kern.append(
            f"| {d} | {row} | {n} | "
            f"{', '.join(sorted({str(x) for x in col('vm_cc')}))} | "
            f"{', '.join(sorted({str(x) for x in col('vm_sack')}))} | "
            f"{fmt(col('vm_retrans'))} | {fmt(col('vm_timeouts'))} | "
            f"{fmt(col('vm_rto_max'))} | {fmt(col('vm_loss_probes'))} | "
            f"{fmt(col('vm_sack_recoveries'))} / "
            f"{fmt(col('vm_reno_recoveries'))} | "
            f"{fmt(col('vm_spurious_rtos'))} | {fmt(col('vm_reneging'))} | "
            f"{fmt(col('vm_sack_discard'))} | {fmt(col('vm_dsack_recv'))} | "
            f"{fmt(col('vm_ofo_queue'))} | {fmt(col('vm_ofo_drop'))} | "
            f"{fmt(col('vm_tap_drops'))} | "
            f"{fmt(col('vm_agent_busiest'), 2)} |")
    sender = ["The requestor's TCP as the sender (uploads; per run, summed "
              "over the connections, read from its packets with smoltcp's "
              "rules, sniffer.rs: segments sent again, fast retransmits "
              "after the third duplicate ACK and of them those that went "
              "out late or were SACK recovery's, timeouts, third duplicate "
              "ACKs that no fast retransmit followed, holes resent above "
              "the first unacknowledged segment, duplicate ACKs received, "
              "MiB sent again):", "",
              "| row | conns | retransmits | fast retransmits | of them late | "
              "timeouts | fast retransmits missed | holes resent | "
              "duplicate ACKs in | resent MiB |",
              "|" + "---|" * 10]
    for k in keys:
        row, d, n = k
        ok = [f for f in groups[k] if "total" in f]
        if d != "upload" or not ok:
            continue
        col = lambda name: [f.get(name) for f in ok]  # noqa: E731
        sender.append(
            f"| {row} | {n} | {fmt(col('retransmits'))} | "
            f"{fmt(col('sender_fast_retransmits'))} | "
            f"{fmt(col('sender_fast_retransmits_unarmed'))} | "
            f"{fmt(col('timeouts'))} | "
            f"{fmt(col('sender_fast_retransmits_missed'))} | "
            f"{fmt(col('sender_hole_retransmits'))} | "
            f"{fmt(col('sender_dup_acks_in'))} | {fmt(col('resent_mib'))} |")
    errors = sorted({(k[0], k[1], k[2], f["error"]) for k, fs in groups.items()
                     for f in fs if f.get("error")})
    text = ("\n".join(rate) + "\n\n" + "\n".join(cost) + "\n\n"
            + "\n".join(where) + "\n")
    if len(kern) > 3:
        text += "\n" + "\n".join(kern) + "\n"
    if len(sender) > 4:
        text += "\n" + "\n".join(sender) + "\n"
    if errors:
        text += "\nErrors:\n\n" + "\n".join(
            f"* {r}/{d}/{n}: {e}" for r, d, n, e in errors) + "\n"
    return text


def main():
    ap = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ya-relay-measure")
    ap.add_argument("--shipped", help="smoltcp-experiments as the lock file pins")
    ap.add_argument("--proposed", help="smoltcp-experiments, build smol")
    ap.add_argument("--shipped-014",
                    help="smoltcp-experiments as the lock file pins it, with "
                    "smoltcp's feature assembler-max-segment-count-32")
    ap.add_argument("--proposed-stock",
                    help="smoltcp-experiments, build stock")
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--duration", default="30s")
    ap.add_argument("--conns", default="1,2,5,10,20")
    ap.add_argument("--directions", default="upload,download")
    ap.add_argument("--rows", default="old,shipped,proposed")
    ap.add_argument("--vm-agent",
                    help="the socket of the VM's kernel agent (smoltcp-"
                    "experiments kernel-agent on a TAP device), for every "
                    "row but the stand-in's")
    ap.add_argument("--budget", default="4MiB",
                    help="the proposed row's budget per pair (the path's "
                    "rate times its round trip plus its queue)")
    ap.add_argument("--old-tx-buffer", default="4MiB",
                    help="the old-tx row's send buffer")
    ap.add_argument("--old-udp-buffer", default="4MiB",
                    help="the old-udp row's UDP socket buffers (both nodes)")
    ap.add_argument("--cpus", default="0,2,4,6,8,10,12,14")
    ap.add_argument("--port-base", type=int, default=47470,
                    help="the ya-relay server's UDP port")
    for role in ("dialer", "listener", "server"):
        ap.add_argument(f"--wrap-{role}", default="",
                        help=f"prefix of the {role}'s command")
        ap.add_argument(f"--{role}-ip", default="127.0.0.1")
    ap.add_argument("--summarize", action="store_true",
                    help="only summarize OUT/results.jsonl")
    a = ap.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    res_file = a.out / "results.jsonl"
    if a.summarize:
        summarize([json.loads(x) for x in res_file.read_text().splitlines()],
                  a.out)
        return
    rows = a.rows.split(",")
    for r in rows:
        if r not in ROW_ORDER:
            sys.exit(f"unknown row {r}")
        b = base_row(r)
        need = "ya_relay_measure" if b.startswith("old") else NEW_ROWS[b][0]
        if not getattr(a, need):
            sys.exit(f"row {r} needs --{need.replace('_', '-')}")
        if kernel_vm(r) and not a.vm_agent:
            sys.exit(f"row {r} needs --vm-agent")
    conns = [int(x) for x in a.conns.split(",")]
    directions = a.directions.split(",")
    (a.out / "driver.json").write_text(json.dumps(
        {**{k: str(x) for k, x in vars(a).items()},
         "shipped_sets": shipped_sets(),
         "shipped_014_sets": shipped_sets(True, "0.14"),
         "proposed_sets": proposed_sets(a.budget),
         "proposed_stock_sets": proposed_stock_sets(a.budget),
         "standin_vm_sets": vm_sets(False)}, indent=1) + "\n")
    with open(res_file, "a") as rf:
        for i in range(a.runs):
            for d in directions:
                for n in conns:
                    for row in rows:
                        work = a.out / "work" / f"{row}-{d}-{n}-{i}"
                        work.mkdir(parents=True, exist_ok=True)
                        run = (run_old if base_row(row).startswith("old")
                               else run_new)
                        t0 = time.time()
                        try:
                            v = run(a, row, d, n, work)
                        except Exception as e:  # noqa: BLE001 - a result too
                            v = {"complete": False, "error": f"driver: {e}"}
                        v.update({"row": row, "direction_wanted": d,
                                  "conns_wanted": n, "index": i,
                                  "wall_s": round(time.time() - t0, 1)})
                        rf.write(json.dumps(v) + "\n")
                        rf.flush()
                        f = figures(v)
                        print(f"{row}/{d}/{n} run {i}: "
                              f"{fmt([f.get('total')])} MiB/s, "
                              f"Jain {fmt([f.get('jain')], 2)}, "
                              f"gap {fmt([f.get('gap_max_s')], 2)} s, "
                              f"complete {f['complete']}, "
                              f"{v['wall_s']} s", file=sys.stderr, flush=True)
    summarize([json.loads(x) for x in res_file.read_text().splitlines()],
              a.out)


if __name__ == "__main__":
    os.umask(0o022)
    main()
