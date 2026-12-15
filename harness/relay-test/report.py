#!/usr/bin/env python3
"""Job summary of the relay test (.github/workflows/relay-test.yml).

Usage: report.py LISTENER_DIR DIALER_DIR > summary.md

Each directory is a node's results artifact (written by node.sh; either may
be missing): runner.json, build.json, status.json (the job's step
outcomes), errors.txt, and from the dialer result.jsonl (one JSON line per
run). The jobs' results and the run's settings come from the environment
(BUILD_RESULT, LISTENER_RESULT, DIALER_RESULT and the RT_* inputs). Prints
Markdown; the exit code is 0 only if every job succeeded and every run
completed. A run on the relay path completes like any other, but the report
marks it as not a throughput measurement.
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
        ("peer", "wait for the dialer's node ID"),
        ("start", "start the listener"),
        ("publish", "publish the listener's record"),
        ("test", "wait for the runs"),
    ],
    "dialer": [
        ("binary", "get the binary"),
        ("runner", "describe the runner"),
        ("identity", "create the dialer's identity"),
        ("publish", "publish the dialer's node ID"),
        ("peer", "wait for the listener's record"),
        ("test", "run the test"),
    ],
}

CARRIER = {"raw": "raw QUIC stream", "stream": "TCP on a QUIC stream"}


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


def window_limit(window, rtt_ms):
    """The rate a full window per idle round trip allows: a run well below it
    was not limited by the window (queues under load lengthen the round trip,
    so that rate is an upper bound)."""
    try:
        w = int(str(window).removesuffix("MiB"))
    except ValueError:
        return "-"
    if not rtt_ms:
        return "-"
    rate = w / (rtt_ms / 1000)
    return f"{rate:.0f} MiB/s ({w} MiB in {rtt_ms} ms)"


def failed_step(role, status):
    """The first step of the job that failed, from its step outcomes."""
    for step, name in STEPS[role]:
        if (status or {}).get(step, {}).get("outcome") == "failure":
            return name
    return None


def node_outcome(role, job, d):
    errors = read_lines(d / "errors.txt")
    if job == "success" and not errors:
        return "ok"
    if not d.is_dir():
        return "no results (the job ended before it uploaded them)"
    step = failed_step(role, load_json(d / "status.json"))
    s = "failed" + (f" at: {step}" if step else "")
    return s + (": " + "; ".join(errors) if errors else "")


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
        "complete": "yes" if r.get("complete") is True else f"no: {r.get('error')}",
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


def render(env, listener_dir, dialer_dir):
    jobs = {
        "build": env.get("BUILD_RESULT", "unknown"),
        "listener": env.get("LISTENER_RESULT", "unknown"),
        "dialer": env.get("DIALER_RESULT", "unknown"),
    }
    runs = load_lines(dialer_dir / "result.jsonl")
    complete = bool(runs) and all(r.get("complete") is True for r in runs)
    passed = complete and all(v == "success" for v in jobs.values())
    relayed = any((r.get("path") or {}).get("start") != "direct" for r in runs)
    build = load_json(dialer_dir / "build.json") or load_json(listener_dir / "build.json") or {}
    title = "passed" if passed else "FAILED"
    if passed and relayed:
        title += ", on the relay path: not a throughput measurement"
    out = [f"## Relay test: {title}", ""]
    if relayed:
        out += [
            "The nodes did not have a direct path when a run started, so the data "
            "went through the shared relay, capped at "
            f"{cell(env.get('RT_RELAY_AMOUNT', '-'))} per run. Those rates describe the "
            "relay, not the two machines.",
            "",
        ]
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
        "",
    ]
    if jobs["build"] != "success":
        out += [f"The build job ended with `{jobs['build']}`: no node ran.", ""]

    if runs:
        p = runs[0].get("path") or {}
        ttd = p.get("time_to_direct_ms")
        out += [
            "### Connection",
            "",
            "| | |",
            "| --- | --- |",
            f"| path at the first run | {p.get('start', '-')}"
            + (f"; direct {ttd} ms after the dialer started" if ttd is not None else "; never direct")
            + " |",
            f"| round trip before the first run (QUIC) | {num(p.get('rtt_ms'), ' ms')} |",
            f"| most one window carries per round trip | {window_limit(env.get('RT_WINDOW'), p.get('rtt_ms'))} |",
            f"| setup | endpoint bound in {num(p.get('bind_ms'), ' ms')}, "
            f"connected {num(p.get('connect_ms'), ' ms')} later |",
            "",
            "### Runs, on one connection, in this order",
            "",
        ]
        cols = [run_column(r) for r in runs]
        heads = [f"{CARRIER.get(r.get('carrier'), r.get('carrier'))}, {r.get('direction')}" for r in runs]
        out.append("| | " + " | ".join(heads) + " |")
        out.append("| --- " * (len(runs) + 1) + "|")
        for key in cols[0]:
            out.append(f"| {key} | " + " | ".join(c[key] for c in cols) + " |")
        out += [
            "",
            "CPU: user and system time over the run in cores, for the process and its "
            "busiest thread. Each node runs one worker thread: a busiest thread near "
            "1.0 means that node's CPU was the limit, not the network.",
            "",
        ]

    out += [
        "### Nodes",
        "",
        "| node | job | runner CPU | cores | image | outcome |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for role, d in (("listener", listener_dir), ("dialer", dialer_dir)):
        runner = load_json(d / "runner.json") or {}
        out.append(
            f"| {role} | {jobs[role]} | {runner.get('cpu_model', '-')} | "
            f"{runner.get('cores', '-')} | {runner.get('image', '-').strip() or '-'} | "
            f"{node_outcome(role, jobs[role], d)} |"
        )
    out.append("")
    return "\n".join(out), passed


def main():
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    text, passed = render(os.environ, Path(sys.argv[1]), Path(sys.argv[2]))
    print(text)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
