#!/usr/bin/env python3
"""Job summary of the relay test (.github/workflows/relay-test.yml).

Usage: report.py RESULTS_DIR RUN_ATTEMPT > summary.md

RESULTS_DIR holds the nodes' results artifacts, one directory each, named
relay-test-results-ROLE-KEY-RUN_ATTEMPT (written by node.sh and netem.sh;
any may be missing): runner.json, build.json, environment.json, netem.json,
kernel.json (the kernel's counters over the node's runs and its sockets),
status.json (the job's step outcomes), job.json (the job's status),
errors.txt, and from the dialer result.jsonl (one JSON line per run). The
pairs come from the environment (PAIRS, the build job's output of
netem.sh matrix), as do the build job's result (BUILD_RESULT) and the run's
settings (the RT_* inputs).

Prints Markdown: one table over the pairs, then each pair in detail. The
exit code is 0 only if the build and every pair passed. A pair fails if one
of its jobs failed or a run did not complete. It is invalid if its delay
was not what the profile says: netem dropped packets, the qdisc was missing,
the round trip was shorter than the added delay, or netem did not carry the
node's packets. A run on the relay path completes like any other, but the
report marks it as not a throughput measurement.
"""

import json
import os
import sys
from pathlib import Path

# The steps of each node job (ids in the workflow), in order.
STEPS = {
    "listener": [
        ("binary", "get the binary"),
        ("runner", "describe the runner"),
        ("preflight", "describe the kernel and the network interface"),
        ("delay", "set the delay and the socket buffer limits"),
        ("peer", "wait for the dialer's node ID"),
        ("start", "start the listener"),
        ("publish", "publish the listener's record"),
        ("test", "wait for the runs"),
        ("stats", "check the delay queue and the kernel's counters"),
    ],
    "dialer": [
        ("binary", "get the binary"),
        ("runner", "describe the runner"),
        ("preflight", "describe the kernel and the network interface"),
        ("delay", "set the delay and the socket buffer limits"),
        ("identity", "create the dialer's identity"),
        ("publish", "publish the dialer's node ID"),
        ("peer", "wait for the listener's record"),
        ("test", "run the test"),
        ("stats", "check the delay queue and the kernel's counters"),
    ],
}
ROLES = ("listener", "dialer")
CARRIER = {"raw": "raw QUIC stream", "stream": "TCP on a QUIC stream"}
# The round trip a delayed pair measures is at least this share of the
# added delay, and netem carries at least this share of what the node sent.
RTT_SHARE = 0.9
BYTES_SHARE = 0.95


def load_json(path):
    try:
        return json.loads(Path(path).read_text())
    except (OSError, ValueError):
        return None


def load_lines(path):
    try:
        text = Path(path).read_text()
    except OSError:
        return []
    out = []
    for line in text.splitlines():
        try:
            out.append(json.loads(line))
        except ValueError:
            pass
    return out


def read_lines(path):
    try:
        return [x for x in Path(path).read_text().splitlines() if x.strip()]
    except OSError:
        return []


def cell(v):
    """Text that cannot leave a Markdown table cell or code span."""
    return "".join(c for c in str(v) if c.isprintable() and c not in "`|")[:200]


def num(v, unit="", digits=None):
    if v is None:
        return "-"
    if digits is not None:
        v = round(v, digits)
    return f"{v}{unit}"


def mib(b):
    return "-" if b is None else f"{b / (1 << 20):.1f} MiB"


def size(b):
    """Bytes in the largest unit that keeps a number of at least 1."""
    if b is None:
        return "-"
    for unit, n in (("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)):
        if b >= n:
            return f"{b / n:.1f} {unit}"
    return f"{b} B"


def count(n):
    """A packet count, short."""
    if n is None:
        return "-"
    if n >= 1_000_000:
        return f"{n / 1_000_000:.2f}M"
    if n >= 10_000:
        return f"{n / 1000:.0f}k"
    return str(n)


def cloud(env):
    """The cloud a runner is in, from its kernel's flavour or its network
    card's driver (preflight)."""
    if not env:
        return "-"
    kernel, driver = str(env.get("kernel", "")), str(env.get("driver", ""))
    if kernel.endswith("-azure") or driver == "hv_netvsc":
        return "Azure"
    if kernel.endswith("-aws") or driver == "ena":
        return "AWS"
    if kernel.endswith("-gcp") or driver == "gve":
        return "GCP"
    return "unknown"


def kinds_text(kinds):
    """Address kinds and their counts, e.g. "1 ipv4 public, 2 ipv4 private"."""
    if kinds is None:
        return "-"
    if not kinds:
        return "none"
    return ", ".join(f"{n} {cell(k)}" for k, n in sorted(kinds.items()))


def window_rate(window, rtt_ms):
    """MiB/s that a full window per idle round trip allows, or None. A run
    well below it was not limited by the window (queues under load lengthen
    the round trip, so that rate is an upper bound)."""
    try:
        w = int(str(window).removesuffix("MiB"))
    except ValueError:
        return None
    if not rtt_ms:
        return None
    return w / (rtt_ms / 1000)


def failed_step(role, status):
    """The first step of the job that failed, from its step outcomes."""
    for step, name in STEPS[role]:
        if (status or {}).get(step, {}).get("outcome") == "failure":
            return name
    return None


def cpu_text(c):
    if not c:
        return "-"
    return f"{c.get('cores')} cores, busiest thread {c.get('busiest_thread')}"


def quic_text(q):
    if not q:
        return "-"
    return (
        f"RTT {num(q.get('rtt_ms'), ' ms')}, cwnd {size(q.get('cwnd'))}, "
        f"{num(q.get('congestion_events'))} congestion events, "
        f"{num(q.get('lost_packets'))} of {num(q.get('sent_packets'))} packets lost"
    )


def sending_quic(r):
    """The QUIC counters of the run's sending end."""
    return r.get("quic") if r.get("direction") == "upload" else r.get("quic_listener")


def receiving_quic(r):
    """The QUIC counters of the run's receiving end."""
    return r.get("quic_listener") if r.get("direction") == "upload" else r.get("quic")


def per_packet_received(r):
    """How many packets the receiving end got per packet it sent (the
    sending end's packets stand for those it got), or None."""
    snd, rcv = sending_quic(r) or {}, receiving_quic(r) or {}
    got, sent = snd.get("sent_packets"), rcv.get("sent_packets")
    if not got or not sent:
        return None
    return got / sent


def tcp_rtt_factor(r):
    """TCP's median round trip of the data, and it as a multiple of the
    sending end's QUIC round trip; None without TCP."""
    tcp = ((r.get("conns") or [{}])[0]).get("sender_tcp") or {}
    p50 = (tcp.get("rtt_ms") or {}).get("p50")
    path = (sending_quic(r) or {}).get("rtt_ms")
    if p50 is None:
        return None
    return p50, (p50 / path if path else None)


def reverse_text(r):
    """The receiving end's sending: packets, what they carried, its
    congestion window."""
    rcv = receiving_quic(r)
    if not rcv:
        return "-"
    ratio = per_packet_received(r)
    text = f"{count(rcv.get('sent_packets'))} packets"
    if ratio is not None:
        text += f", 1 per {ratio:.0f} received"
    acks = (((r.get("conns") or [{}])[0]).get("receiver_tcp") or {}).get("acks_out")
    if acks is not None and rcv.get("sent_packets"):
        text += f"; {count(acks)} TCP acknowledgements in them ({acks / rcv['sent_packets']:.1f} per packet)"
    return text + f"; window {size(rcv.get('cwnd_start'))} → {size(rcv.get('cwnd'))}"


def run_column(r):
    """The rows of one run, as text."""
    p = r.get("path") or {}
    t = r.get("total") or {}
    upload = r.get("direction") == "upload"
    sender, receiver = ("dialer", "listener") if upload else ("listener", "dialer")
    quic = {"dialer": r.get("quic"), "listener": r.get("quic_listener")}
    cpu = r.get("cpu") or {}
    conn = (r.get("conns") or [{}])[0]
    tcp = conn.get("sender_tcp")
    rtt = (tcp or {}).get("rtt_ms") or {}
    relayed = p.get("start") != "direct"
    factor = tcp_rtt_factor(r)
    rate = f"{num(t.get('steady_mib_s'), ' MiB/s')} ({num(t.get('steady_gbit_s'), ' Gbit/s')})"
    if relayed:
        rate += " relay path, not a throughput measurement"
    return {
        "path (start, end)": f"{p.get('start', '-')}, {p.get('end', '-')}",
        "steady rate (second half)": rate,
        "average rate": f"{num(t.get('mib_s'), ' MiB/s')} ({num(t.get('gbit_s'), ' Gbit/s')})",
        "data, time": f"{mib(t.get('bytes'))} in {num(t.get('seconds'), ' s')}"
        + (f" (capped at {mib(r.get('amount'))}: relay)" if r.get("amount") else ""),
        "complete": "yes" if r.get("complete") is True else f"no: {cell(r.get('error'))}",
        "CPU, dialer": cpu_text(cpu.get("dialer")),
        "CPU, listener": cpu_text(cpu.get("listener")),
        "QUIC, sending end": f"{sender}: {quic_text(quic[sender])}",
        "congestion window of the sending end, start → end": "-"
        if not quic[sender]
        else f"{size(quic[sender].get('cwnd_start'))} → {size(quic[sender].get('cwnd'))}",
        "QUIC, receiving end": f"{receiver}: {quic_text(quic[receiver])}",
        "receiving end's own sending": f"{receiver}: {reverse_text(r)}",
        "TCP resent (segments, bytes)": "-"
        if tcp is None
        else f"{tcp.get('retransmits')}, {tcp.get('retransmitted_bytes')}",
        "TCP timeouts, fast retransmits": "-"
        if tcp is None
        else f"{tcp.get('rto_events')}, {tcp.get('fast_retransmits')}",
        "TCP RTT of the data (min, median, p90)": "-"
        if tcp is None
        else f"{num(rtt.get('min'))}, {num(rtt.get('p50'))}, {num(rtt.get('p90'))} ms",
        "TCP's median RTT, times QUIC's": "-" if not factor or factor[1] is None else f"{factor[1]:.1f}",
    }


class Pair:
    """One pair's results and what they show."""

    def __init__(self, pair, results, attempt):
        self.pair = pair
        self.key = str(pair.get("key", "?"))
        self.profile = str(pair.get("profile", "?"))
        self.dirs = {
            role: Path(results) / f"relay-test-results-{role}-{self.key}-{attempt}" for role in ROLES
        }
        self.runs = load_lines(self.dirs["dialer"] / "result.jsonl")
        self.netem = {role: load_json(self.dirs[role] / "netem.json") for role in ROLES}
        self.environment = {role: load_json(self.dirs[role] / "environment.json") for role in ROLES}
        self.kernel = {role: load_json(self.dirs[role] / "kernel.json") for role in ROLES}
        self.job = {
            role: (load_json(self.dirs[role] / "job.json") or {}).get("status", "no results")
            for role in ROLES
        }
        first = (self.runs[0].get("path") or {}) if self.runs else {}
        self.rtt_ms = first.get("rtt_ms")
        self.relayed = any((r.get("path") or {}).get("start") != "direct" for r in self.runs)
        self.failures = self._failures()
        self.invalid = self._invalid()

    def _failures(self):
        out = []
        for role in ROLES:
            if self.job[role] != "success":
                out.append(f"{role}: {self.node_outcome(role)}")
        if not self.runs:
            out.append("no results of runs")
        for r in self.runs:
            if r.get("complete") is not True:
                out.append(f"{r.get('carrier')} {r.get('direction')} did not complete")
        return out

    def _invalid(self):
        """Why the delay was not what the profile says, if it was not."""
        out = []
        if not self.pair.get("netem"):
            for role in ROLES:
                stats = (self.netem[role] or {}).get("netem_stats")
                if stats:
                    out.append(f"a netem qdisc was on the {role}'s runner")
            return out
        for role in ROLES:
            n = self.netem[role]
            if n is None:
                if self.dirs[role].is_dir():
                    out.append(f"no delay was set on the {role}'s runner")
                continue
            if n.get("dry_run"):
                out.append(f"dry run: no delay on the {role}'s runner")
                continue
            stats = n.get("netem_stats")
            if not n.get("applied") or not stats:
                out.append(f"the delay was not in place on the {role}'s runner after the runs")
                continue
            if stats.get("drops"):
                out.append(f"netem dropped {stats['drops']} packets on the {role}'s runner")
            # netem carried at least the UDP the node sent in its runs, unless
            # the data went through the relay (TCP, not delayed).
            sent = self.udp_sent(role)
            if sent and not self.relayed and stats.get("bytes", 0) < BYTES_SHARE * sent:
                out.append(
                    f"netem on the {role}'s runner carried {size(stats.get('bytes'))} "
                    f"of the {size(sent)} the node sent: the delay missed its packets"
                )
        delay = self.pair.get("delay_ms") or 0
        if delay and self.rtt_ms is not None and not self.relayed and self.rtt_ms < RTT_SHARE * delay:
            out.append(
                f"round trip {self.rtt_ms} ms, below the added {delay} ms: the delay was not in effect"
            )
        return out

    def clouds(self):
        return {role: cloud(self.environment[role]) for role in ROLES}

    def losses(self, sender):
        """Where the packets that `sender` sent were lost, from QUIC's count
        and both runners' kernels; None without runs."""
        if not self.runs:
            return None
        receiver = "listener" if sender == "dialer" else "dialer"
        side = "quic" if sender == "dialer" else "quic_listener"
        lost = sum((r.get(side) or {}).get("lost_packets") or 0 for r in self.runs)
        sent = sum((r.get(side) or {}).get("sent_packets") or 0 for r in self.runs)

        def counters(role):
            return ((self.kernel[role] or {}).get("counters")) or {}

        def total(role, group_prefix, names):
            n = 0
            for g, values in counters(role).items():
                if g == group_prefix or g.startswith(group_prefix + ":"):
                    n += sum(values.get(k) or 0 for k in names)
            return n

        known = bool(self.kernel[sender]) and bool(self.kernel[receiver])
        snd = counters(sender)
        sender_drops = {
            "socket send buffer": total(sender, "udp", ["SndbufErrors"]) + total(sender, "udp6", ["SndbufErrors"]),
            "qdisc": (snd.get("qdisc") or {}).get("drops") or 0,
            "interface": total(sender, "if", ["tx_dropped", "tx_fifo_errors"]),
        }
        receiver_drops = {
            "socket receive buffer": total(receiver, "udp", ["RcvbufErrors"])
            + total(receiver, "udp6", ["RcvbufErrors"]),
            "checksum": total(receiver, "udp", ["InCsumErrors"]) + total(receiver, "udp6", ["InCsumErrors"]),
            "interface": total(receiver, "if", ["rx_dropped", "rx_missed_errors", "rx_fifo_errors"]),
        }
        seen = sum(sender_drops.values()) + sum(receiver_drops.values())
        return {
            "lost": lost,
            "sent": sent,
            "known": known,
            "sender": sender_drops,
            "receiver": receiver_drops,
            "unseen": max(0, lost - seen),
        }

    def udp_sent(self, role):
        """UDP bytes the node sent in its runs (QUIC's counters)."""
        side = "quic" if role == "dialer" else "quic_listener"
        total = sum((r.get(side) or {}).get("udp_tx_bytes") or 0 for r in self.runs)
        return total or None

    def node_outcome(self, role):
        d = self.dirs[role]
        errors = read_lines(d / "errors.txt")
        if self.job[role] == "success" and not errors:
            return "ok"
        if not d.is_dir():
            return "no results (the job ended before it uploaded them)"
        step = failed_step(role, load_json(d / "status.json"))
        s = "failed" + (f" at: {step}" if step else "")
        return s + (": " + "; ".join(cell(e) for e in errors) if errors else "")

    @property
    def passed(self):
        return not self.failures and not self.invalid

    def result(self):
        if self.invalid:
            return "INVALID: " + "; ".join(self.invalid)
        if self.failures:
            return "FAILED: " + "; ".join(cell(f) for f in self.failures)
        if self.relayed:
            return "passed, relay path: not a throughput measurement"
        return "passed"

    def run(self, carrier, direction="upload"):
        for r in self.runs:
            if r.get("carrier") == carrier and r.get("direction") == direction:
                return r
        return None


def rates(r):
    if not r:
        return "-"
    t = r.get("total") or {}
    return " / ".join("-" if v is None else f"{v:.0f}" for v in (t.get("steady_mib_s"), t.get("mib_s")))


def busiest(r):
    if not r:
        return "-"
    cpu = r.get("cpu") or {}
    return " / ".join(num((cpu.get(role) or {}).get("busiest_thread")) for role in ("dialer", "listener"))


def loss(r):
    q = sending_quic(r) if r else None
    if not q:
        return "-"
    return f"{count(q.get('lost_packets'))} of {count(q.get('sent_packets'))}, {num(q.get('congestion_events'))}"


def tcp_resent(r):
    tcp = ((r or {}).get("conns") or [{}])[0].get("sender_tcp") if r else None
    if not tcp:
        return "-"
    return f"{tcp.get('retransmits')}, {tcp.get('rto_events')}"


def losses_short(p, sender="dialer"):
    ls = p.losses(sender)
    if not ls:
        return "-"
    if not ls["known"]:
        return f"{count(ls['lost'])}: no kernel counters"
    return (
        f"{count(ls['lost'])}: receiver {count(sum(ls['receiver'].values()))}, "
        f"sender {count(sum(ls['sender'].values()))}, not seen {count(ls['unseen'])}"
    )


def reverse_short(r):
    """The receiving end's sending in a run, short: 1 packet per N it
    received, its window at the end, and TCP's median RTT as a multiple of
    QUIC's."""
    if not r:
        return "-"
    ratio = per_packet_received(r)
    rcv = receiving_quic(r) or {}
    factor = tcp_rtt_factor(r)
    parts = [
        "-" if ratio is None else f"1 per {ratio:.0f}",
        size(rcv.get("cwnd")),
    ]
    if factor and factor[1] is not None:
        parts.append(f"{factor[1]:.1f}×")
    return ", ".join(parts)


def netem_drops(p):
    if not p.pair.get("netem"):
        return "no qdisc"
    out = []
    for role in ("dialer", "listener"):
        stats = (p.netem[role] or {}).get("netem_stats")
        out.append("-" if not stats else str(stats.get("drops")))
    return " / ".join(out)


def qdisc_text(entries):
    """A qdisc list (tc -j) in short: the root's kind and its children's."""
    if not entries:
        return "-"
    root = next((e for e in entries if e.get("root")), entries[0])
    kids = {}
    for e in entries:
        if e is not root:
            kids[e.get("kind")] = kids.get(e.get("kind"), 0) + 1
    rest = ", ".join(f"{n} {k}" for k, n in kids.items())
    return cell(root.get("kind", "?") + (f" ({rest})" if rest else ""))


def environment_rows(p):
    """The pair's runners: kernel, interface and the delay, per node."""
    rows = []

    def row(name, f):
        rows.append(f"| {name} | " + " | ".join(f(role) for role in ROLES) + " |")

    env = {role: p.environment[role] or {} for role in ROLES}
    net = {role: p.netem[role] or {} for role in ROLES}
    row("kernel", lambda r: cell(env[r].get("kernel", "-")))
    row(
        "interface: driver, MTU, TX queues",
        lambda r: cell(
            f"{env[r].get('interface', '-')}: {env[r].get('driver') or '-'}, "
            f"{env[r].get('mtu', '-')}, {env[r].get('tx_queues', '-')}"
        ),
    )
    row(
        "offloads: UDP segmentation, GSO, GRO",
        lambda r: cell(
            ", ".join(
                (env[r].get("offloads") or {}).get(k, "-")
                for k in ("tx-udp-segmentation", "generic-segmentation-offload", "generic-receive-offload")
            )
        ),
    )
    row(
        "socket buffers: wmem_max, rmem_max",
        lambda r: f"{size(env[r].get('wmem_max'))}, {size(env[r].get('rmem_max'))}",
    )
    row("qdisc before", lambda r: qdisc_text(env[r].get("qdisc_before")))
    row(
        "sch_netem: before, how loaded",
        lambda r: cell(f"{env[r].get('netem_module', '-')}, {net[r].get('module', '-')}"),
    )
    row(
        "netem: one-way delay, queue limit",
        lambda r: "-"
        if not net[r].get("netem")
        else f"{net[r].get('one_way_us', 0) / 1000:g} ms, {net[r].get('limit')} packets",
    )
    row("qdisc after the runs", lambda r: qdisc_text(net[r].get("qdisc_after")))

    def stats(r):
        s = net[r].get("netem_stats")
        if not s:
            return "-"
        return (
            f"{s.get('packets')} packets, {size(s.get('bytes'))}, {s.get('drops')} dropped, "
            f"{s.get('backlog')} bytes left"
        )

    row("netem after the runs", stats)
    row("the node's UDP in its runs (QUIC)", lambda r: size(p.udp_sent(r)))
    kern = {role: p.kernel[role] or {} for role in ROLES}
    row("cloud", lambda r: p.clouds()[r])

    def limits(r):
        sb = net[r].get("socket_buffers") or {}
        lim = kern[r].get("limits") or sb.get("after")
        if not lim:
            return "-"
        how = cell(sb.get("setting", "-"))
        return f"{size(lim.get('rmem_max'))} / {size(lim.get('wmem_max'))} ({how})"

    row("socket buffer limits during the runs: rmem_max / wmem_max", limits)

    def sockets(r):
        socks = kern[r].get("sockets")
        if socks is None:
            return "-"
        if not socks:
            return "not seen"
        return "; ".join(
            f"{cell(x.get('family'))}: {size(x.get('rb'))} / {size(x.get('tb'))}, "
            f"{x.get('drops')} dropped, at most {size(x.get('read_queue_max'))} waiting to be read"
            for x in socks
        )

    row("the node's UDP sockets: receive / send buffer (ss: twice the smaller of the 7 MiB asked for and the limit), drops", sockets)

    def udp(r):
        c = (kern[r].get("counters") or {})
        u, u6 = c.get("udp") or {}, c.get("udp6") or {}
        if not u:
            return "-"
        return (
            f"in {count((u.get('InDatagrams') or 0) + (u6.get('InDatagrams') or 0))}, "
            f"out {count((u.get('OutDatagrams') or 0) + (u6.get('OutDatagrams') or 0))}; errors: "
            f"receive buffer {(u.get('RcvbufErrors') or 0) + (u6.get('RcvbufErrors') or 0)}, "
            f"send buffer {(u.get('SndbufErrors') or 0) + (u6.get('SndbufErrors') or 0)}, "
            f"in {(u.get('InErrors') or 0) + (u6.get('InErrors') or 0)}, "
            f"checksum {(u.get('InCsumErrors') or 0) + (u6.get('InCsumErrors') or 0)}"
        )

    row("kernel's UDP datagrams over the runs", udp)

    def dropped(r):
        c = kern[r].get("counters") or {}
        if not c:
            return "-"
        parts = [f"qdisc {(c.get('qdisc') or {}).get('drops', '-')}"]
        for g, v in sorted(c.items()):
            if g.startswith("if:"):
                parts.append(
                    f"{cell(g[3:])}: rx {v.get('rx_dropped', 0)} dropped, {v.get('rx_missed_errors', 0)} missed; "
                    f"tx {v.get('tx_dropped', 0)} dropped"
                )
        return "; ".join(parts)

    row("qdisc and interface drops over the runs", dropped)

    def card(r):
        c = kern[r].get("counters") or {}
        if not c:
            return "-"
        moved = [
            f"{cell(g[5:])} {cell(k)} +{v}"
            for g, vals in sorted(c.items())
            if g.startswith("card:")
            for k, v in sorted(vals.items())
            if v
        ]
        if not moved:
            return "none moved"
        return ", ".join(moved[:12]) + (f" (and {len(moved) - 12} more)" if len(moved) > 12 else "")

    row("network card's drop, discard, miss, error and limit counters that moved", card)
    return rows


def direct_text(path):
    """Why a direct path came or not: the wait, and what each side
    published (address kinds only)."""
    ttd = path.get("time_to_direct_ms")
    wait = path.get("direct_wait_ms")
    head = f"after {ttd} ms" if ttd is not None else "none"
    if wait is not None:
        head += f" (the dialer waits up to {wait / 1000:g} s)"
    kinds = path.get("addr_kinds") or {}
    paths = path.get("paths")
    parts = [
        head,
        f"listener published {kinds_text(kinds.get('listener'))}",
        f"dialer published {kinds_text(kinds.get('dialer'))}",
    ]
    if paths is not None:
        parts.append(
            "paths of the connection at the first run: "
            + (", ".join(cell(x.get("kind")) + (" (selected)" if x.get("selected") else "") for x in paths) or "none")
        )
    return "; ".join(parts)


def loss_rows(p):
    """Where the packets QUIC declared lost were lost, per direction."""
    cols = {s: p.losses(s) for s in ("dialer", "listener")}
    if not any(cols.values()):
        return []

    def fmt(ls, f):
        return "-" if not ls else f(ls)

    def drops(d):
        return ", ".join(f"{k} {v}" for k, v in d.items())

    rows = [
        "| where packets were lost | dialer → listener | listener → dialer |",
        "| --- | --- | --- |",
    ]

    def row(name, f):
        rows.append(f"| {name} | " + " | ".join(fmt(cols[s], f) for s in ("dialer", "listener")) + " |")

    row("QUIC: declared lost of sent, by the sending end", lambda ls: f"{ls['lost']} of {ls['sent']}")
    row("dropped on the sender's runner", lambda ls: drops(ls["sender"]) if ls["known"] else "-")
    row("dropped on the receiver's runner", lambda ls: drops(ls["receiver"]) if ls["known"] else "-")
    row("not seen on either runner", lambda ls: str(ls["unseen"]) if ls["known"] else "-")
    rows += [
        "",
        "Lost but not seen on either runner: lost between the two runners (in the "
        "clouds' networks, or at limits of the virtual machines that the card counters "
        "above may show), or declared lost by QUIC although it arrived late. The "
        "kernel's counters cover each whole runner over all runs, QUIC's all runs of "
        "the pair.",
        "",
    ]
    return rows


def pair_detail(p, env):
    out = [f"### {cell(p.key)}: {cell(p.profile)}", "", f"Result: {p.result()}", ""]
    if p.relayed:
        out += [
            "The nodes did not have a direct path when a run started, so the data "
            "went through the shared relay (over TCP, which is not delayed), capped at "
            f"{cell(env.get('RT_RELAY_AMOUNT', '-'))} per run. Those rates describe the "
            "relay, not the two machines.",
            "",
        ]
    out += ["| | listener's runner | dialer's runner |", "| --- | --- | --- |"]
    out += environment_rows(p)
    out.append("")
    if p.runs:
        first = p.runs[0].get("path") or {}
        ttd = first.get("time_to_direct_ms")
        w = window_rate(env.get("RT_WINDOW"), p.rtt_ms)
        out += [
            "| connection | |",
            "| --- | --- |",
            f"| path at the first run | {first.get('start', '-')}"
            + (f"; direct {ttd} ms after the dialer started" if ttd is not None else "; never direct")
            + " |",
            f"| round trip before the first run (QUIC) | {num(p.rtt_ms, ' ms')} |",
            "| most one window carries per round trip | "
            + ("-" if w is None else f"{w:.0f} MiB/s") + " |",
            f"| setup | endpoint bound in {num(first.get('bind_ms'), ' ms')}, "
            f"connected {num(first.get('connect_ms'), ' ms')} later |",
            f"| direct path | {direct_text(first)} |",
            "",
        ]
        cols = [run_column(r) for r in p.runs]
        heads = [f"{CARRIER.get(r.get('carrier'), r.get('carrier'))}, {r.get('direction')}" for r in p.runs]
        out.append("| run, in this order | " + " | ".join(heads) + " |")
        out.append("| --- " * (len(p.runs) + 1) + "|")
        for key in cols[0]:
            out.append(f"| {key} | " + " | ".join(c[key] for c in cols) + " |")
        out.append("")
        if env.get("RT_CONNECTION", "shared") == "shared" and len(p.runs) > 1:
            out += [
                "All runs used one connection: each started with the congestion window "
                "the run before it left (the start figures above), so a run's rate "
                "depends on the one before it.",
                "",
            ]
        out += loss_rows(p)
    out += ["| node | job | runner CPU | cores | image | outcome |", "| --- | --- | --- | --- | --- | --- |"]
    for role in ROLES:
        runner = load_json(p.dirs[role] / "runner.json") or {}
        out.append(
            f"| {role} | {cell(p.job[role])} | {cell(runner.get('cpu_model', '-'))} | "
            f"{cell(runner.get('cores', '-'))} | {cell(runner.get('image', '-').strip() or '-')} | "
            f"{p.node_outcome(role)} |"
        )
    out.append("")
    return out


def relay_headline(ps):
    """How many pairs had no direct path, and the clouds they share."""
    ran = [p for p in ps if p.runs]
    relayed = [p for p in ran if p.relayed]
    if not relayed:
        return None
    text = (
        f"{len(relayed)} of {len(ps)} pairs had no direct path: their runs went through "
        "the relay and are not throughput measurements"
    )
    common = set.intersection(*(set(p.clouds().values()) for p in relayed)) - {"-", "unknown"}
    for c in sorted(common):
        article = "an" if c[0] in "AEIOU" else "a"
        text += f"; all of them with {article} {c}-hosted runner"
        others = [p for p in ran if not p.relayed and c in p.clouds().values()]
        if not others:
            text += f", and no pair with {article} {c}-hosted runner had a direct path"
    return text + "."


def render(env, results, attempt):
    build_result = env.get("BUILD_RESULT", "unknown")
    try:
        pairs = json.loads(env.get("PAIRS") or "[]")
    except ValueError:
        pairs = []
    ps = [Pair(pair, results, attempt) for pair in pairs if isinstance(pair, dict)]
    passed = build_result == "success" and bool(ps) and all(p.passed for p in ps)
    bad = [p for p in ps if not p.passed]
    title = "passed" if passed else "FAILED"
    if bad:
        title += f" ({len(bad)} of {len(ps)} pairs: " + ", ".join(cell(p.key) for p in bad) + ")"
    out = [f"## Relay test: {title}", ""]
    relayed = relay_headline(ps)
    if relayed:
        out += [relayed, ""]

    build = {}
    for p in ps:
        for role in ROLES:
            build = build or load_json(p.dirs[role] / "build.json") or {}
    lib = cell(build.get("variant", env.get("RT_QUIC_LIBRARY", "-")))
    if build:
        lib += f" (noq {build.get('noq')}, noq-proto {build.get('noq_proto')})"
    out += [
        "| setting | value |",
        "| --- | --- |",
        # The inputs are checked by the build job; whatever they hold, they
        # stay inside their table cell.
        f"| relay | `{cell(env.get('RT_RELAY', '-'))}` |",
        f"| path | {cell(env.get('RT_PATH', '-'))} |",
        f"| runs | {cell(env.get('RT_DURATION', '-'))} each, {cell(env.get('RT_DIRECTION', '-'))} |",
        f"| windows | QUIC stream and connection {cell(env.get('RT_WINDOW', '-'))}, send twice that; "
        f"TCP buffers {cell(env.get('RT_WINDOW', '-'))}, MTU 1500 |",
        f"| QUIC library | {lib} |",
        f"| delay profiles | `{cell(env.get('RT_DELAYS', '-'))}` |",
        f"| connection | {cell(env.get('RT_CONNECTION', 'shared'))} |",
        f"| socket buffer limits | {cell(env.get('RT_SOCKET_BUFFERS', 'default'))} "
        "(the nodes ask for 7 MiB; the kernel grants up to rmem_max / wmem_max, doubled) |",
        "",
        "Delay: the round trip a profile adds between the two nodes. Each node's runner "
        "delays the UDP it sends by half of it (tc netem), so the two directions together "
        "add the profile's delay to the base round trip of the two runners, which is "
        "whatever GitHub gives the pair: each pair has two runners of its own. "
        "`0ms` leaves the qdisc untouched; `/netem` installs it without delay. The base "
        "below is the measured round trip less the added delay.",
        "",
    ]
    if build_result != "success":
        out += [f"The build job ended with `{cell(build_result)}`: no node ran.", ""]
    if not ps:
        out += ["No pairs.", ""]
        return "\n".join(out), passed

    out += [
        "| pair | clouds, listener / dialer | added RTT | RTT (base) | path | raw: steady / avg MiB/s "
        "| TCP: steady / avg MiB/s | window per RTT, MiB/s | busiest thread, dialer / listener: raw; TCP "
        "| QUIC lost of sent, congestion events: raw; TCP | dialer → listener losses: where "
        "| receiving end: packets per packet received, window; TCP RTT × QUIC's: raw; TCP "
        "| TCP resent, timeouts | netem drops, dialer / listener | result |",
        "| --- " * 15 + "|",
    ]
    for p in ps:
        raw, tcp = p.run("raw"), p.run("stream")
        delay = p.pair.get("delay_ms") or 0
        rtt = "-"
        if p.rtt_ms is not None:
            rtt = f"{p.rtt_ms} ms ({p.rtt_ms - delay:.1f})"
        first = (p.runs[0].get("path") or {}) if p.runs else {}
        w = window_rate(env.get("RT_WINDOW"), p.rtt_ms)
        clouds = p.clouds()
        out.append(
            f"| {cell(p.key)} | {clouds['listener']} / {clouds['dialer']} "
            f"| {delay} ms{' (netem)' if p.pair.get('netem') and not delay else ''} "
            f"| {rtt} | {first.get('start', '-')} | {rates(raw)} | {rates(tcp)} "
            f"| {'-' if w is None else f'{w:.0f}'} | {busiest(raw)}; {busiest(tcp)} "
            f"| {loss(raw)}; {loss(tcp)} | {losses_short(p)} | {reverse_short(raw)}; {reverse_short(tcp)} "
            f"| {tcp_resent(tcp)} | {netem_drops(p)} "
            f"| {p.result()} |"
        )
    out += [
        "",
        "Rates: uploads, steady over the second half of a run and the average over all "
        "of it. Window per RTT: the most one QUIC window carries per measured round trip; "
        "a rate near it was limited by the window. CPU: cores used by the node's busiest "
        "thread (each node runs one worker thread): near 1.0, that node's CPU was the "
        "limit, not the network; time the kernel spends in the qdisc is not counted. "
        "QUIC: the sending end's counters. Losses: packets the dialer sent that QUIC "
        "declared lost, against the drops the receiving and the sending runner's kernels "
        "counted; the rest was not seen on either runner (each pair's details). "
        "Receiving end: one QUIC packet it sent per so many it received (its "
        "acknowledgements, flow control and, in the TCP run, TCP's acknowledgements), "
        "its congestion window at the end, and TCP's median round trip as a multiple of "
        "QUIC's. One packet per hundreds received, the smallest window (2.8 KiB) after "
        "losses that neither kernel counted, and a TCP round trip several times QUIC's "
        "are the signs of a receiving end whose QUIC could not send in time: TCP's "
        "acknowledgements wait, and TCP's window carries less per round trip "
        "(quic_library `patched-driver` is the build in which it can).",
        "",
    ]
    for p in ps:
        out += pair_detail(p, env)
    return "\n".join(out), passed


def main():
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    text, passed = render(os.environ, Path(sys.argv[1]), sys.argv[2])
    print(text)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
