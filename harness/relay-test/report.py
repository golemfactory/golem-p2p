#!/usr/bin/env python3
"""Job summary of the relay test (.github/workflows/relay-test.yml).

Usage: report.py RESULTS_DIR RUN_ATTEMPT > summary.md

RESULTS_DIR holds the nodes' results artifacts, one directory each, named
relay-test-results-ROLE-KEY-RUN_ATTEMPT (written by node.sh and netem.sh;
any may be missing): runner.json, build.json, environment.json, netem.json,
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
        ("delay", "set the delay"),
        ("peer", "wait for the dialer's node ID"),
        ("start", "start the listener"),
        ("publish", "publish the listener's record"),
        ("test", "wait for the runs"),
        ("stats", "check the delay queue"),
    ],
    "dialer": [
        ("binary", "get the binary"),
        ("runner", "describe the runner"),
        ("preflight", "describe the kernel and the network interface"),
        ("delay", "set the delay"),
        ("identity", "create the dialer's identity"),
        ("publish", "publish the dialer's node ID"),
        ("peer", "wait for the listener's record"),
        ("test", "run the test"),
        ("stats", "check the delay queue"),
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
        "QUIC, receiving end": f"{receiver}: {quic_text(quic[receiver])}",
        "TCP resent (segments, bytes)": "-"
        if tcp is None
        else f"{tcp.get('retransmits')}, {tcp.get('retransmitted_bytes')}",
        "TCP timeouts, fast retransmits": "-"
        if tcp is None
        else f"{tcp.get('rto_events')}, {tcp.get('fast_retransmits')}",
        "TCP RTT of the data (min, median, p90)": "-"
        if tcp is None
        else f"{num(rtt.get('min'))}, {num(rtt.get('p50'))}, {num(rtt.get('p90'))} ms",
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
            "",
        ]
        cols = [run_column(r) for r in p.runs]
        heads = [f"{CARRIER.get(r.get('carrier'), r.get('carrier'))}, {r.get('direction')}" for r in p.runs]
        out.append("| run, in this order | " + " | ".join(heads) + " |")
        out.append("| --- " * (len(p.runs) + 1) + "|")
        for key in cols[0]:
            out.append(f"| {key} | " + " | ".join(c[key] for c in cols) + " |")
        out.append("")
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
    if passed and any(p.relayed for p in ps):
        title += "; some pairs on the relay path: not throughput measurements"
    if bad:
        title += f" ({len(bad)} of {len(ps)} pairs: " + ", ".join(cell(p.key) for p in bad) + ")"
    out = [f"## Relay test: {title}", ""]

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
        "| pair | added RTT | RTT (base) | path | raw: steady / avg MiB/s "
        "| TCP: steady / avg MiB/s | window per RTT, MiB/s | busiest thread, dialer / listener: raw; TCP "
        "| QUIC lost of sent, congestion events: raw; TCP | TCP resent, timeouts "
        "| netem drops, dialer / listener | result |",
        "| --- " * 12 + "|",
    ]
    for p in ps:
        raw, tcp = p.run("raw"), p.run("stream")
        delay = p.pair.get("delay_ms") or 0
        rtt = "-"
        if p.rtt_ms is not None:
            rtt = f"{p.rtt_ms} ms ({p.rtt_ms - delay:.1f})"
        first = (p.runs[0].get("path") or {}) if p.runs else {}
        w = window_rate(env.get("RT_WINDOW"), p.rtt_ms)
        out.append(
            f"| {cell(p.key)} | {delay} ms{' (netem)' if p.pair.get('netem') and not delay else ''} "
            f"| {rtt} | {first.get('start', '-')} | {rates(raw)} | {rates(tcp)} "
            f"| {'-' if w is None else f'{w:.0f}'} | {busiest(raw)}; {busiest(tcp)} "
            f"| {loss(raw)}; {loss(tcp)} | {tcp_resent(tcp)} | {netem_drops(p)} | {p.result()} |"
        )
    out += [
        "",
        "Rates: uploads, steady over the second half of a run and the average over all "
        "of it. Window per RTT: the most one QUIC window carries per measured round trip; "
        "a rate near it was limited by the window. CPU: cores used by the node's busiest "
        "thread (each node runs one worker thread): near 1.0, that node's CPU was the "
        "limit, not the network; time the kernel spends in the qdisc is not counted. "
        "QUIC: the sending end's counters.",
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
