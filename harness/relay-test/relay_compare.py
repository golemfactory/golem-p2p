#!/usr/bin/env python3
"""The cells of .github/workflows/relay-compare.yml: both network libraries
on the shaped network of harness/relay-test/netns.sh, direct paths only
(docs/ya-relay-comparison.md, section 10).

A cell is GROUP@RATE/RTT/LOSS[@N][@ROWS]:

  bulk   bulk upload with requests beside it, N node pairs at once (1 by
         default): ya-relay's transfer channel (row transfer; transfer-tx:
         its send buffer raised to one bandwidth-delay product) against
         one golem-p2p stream (row stream)
  vpn    N TCP connections inside one direct connection, the case of
         yagna's VPN (ya-relay-measure/vpn_compare.py): rows old, shipped,
         proposed by default (old-tx: the old stack's send buffer raised to
         one bandwidth-delay product; old-udp: its UDP socket buffers
         raised; old-log: its warnings logged), upload and download, N a
         list of connection counts (1,5,20 by default)

e.g. `vpn@100mbit/36ms/0%@1,2,5,10,20`, `vpn@100mbit/90ms/0%@5@old,old-tx`
or `bulk@100mbit/36ms/0%@4@transfer,stream`. Cells on the same network
(rate, round trip, loss) run in one job, one run at a time, interleaved:
each repetition goes through all of the job's cells and rows before the
next.

    relay_compare.py plan --preset first [--cells "..."] [--github-output F]
    relay_compare.py run --preset first [--cells "..."] --net NET --out DIR \\
        --ya-relay-measure BIN --shipped BIN --proposed BIN
    relay_compare.py environment --out DIR
    relay_compare.py merge --in DIR --out DIR
"""

import argparse
import json
import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT / "ya-relay-measure"))
import vpn_compare as vc  # noqa: E402

NETNS = HERE / "netns.sh"
NSENTER = os.environ.get("RC_NSENTER", "/usr/local/sbin/rc-nsenter")
# A test of this driver without namespaces: RC_LOOPBACK=1 runs every node
# on 127.0.0.1 without entering a namespace, with RC_NETNS standing in for
# netns.sh and RC_CPUS for the cores.
LOOPBACK = os.environ.get("RC_LOOPBACK") == "1"
if LOOPBACK:
    NETNS = Path(os.environ.get("RC_NETNS", NETNS))
ADDR = {"dialer": "10.81.1.2", "listener": "10.81.2.2", "server": "10.81.3.2"}
NS = {"dialer": "rc-d", "listener": "rc-l", "server": "rc-s"}

PRESETS = {
    "smoke": {
        "duration": "5s", "runs": 1,
        "cells": ["bulk@100mbit/36ms/0%", "vpn@100mbit/36ms/0%@5"],
    },
    "first": {
        "duration": "30s", "runs": 3,
        "cells": (
            [f"bulk@{r}/{t}/0%" for r in ("20mbit", "100mbit", "500mbit")
             for t in ("36ms", "90ms", "150ms")]
            + ["vpn@20mbit/36ms/0%@1,5,20",
               "vpn@100mbit/36ms/0%@1,2,5,10,20",
               "vpn@500mbit/36ms/0%@1,5,20",
               "vpn@100mbit/90ms/0%@1,5,20",
               "vpn@100mbit/150ms/0%@1,5,20",
               "bulk@100mbit/36ms/0.1%", "bulk@100mbit/90ms/0.1%",
               "vpn@100mbit/36ms/0.1%@1,5,20",
               "vpn@100mbit/90ms/0.1%@1,5,20"]),
    },
    "none": {"duration": "30s", "runs": 3, "cells": []},
}

VPN_ROWS = ("old", "old-tx", "old-udp", "old-log", "shipped", "proposed")
# transfer-tx: ya-relay's TCP send buffer raised to one bandwidth-delay
# product (as shipped: 128 KiB).
BULK_ROWS = ("transfer", "transfer-tx", "stream")


def parse_cell(text):
    parts = text.strip().split("@")
    if len(parts) < 2 or parts[0] not in ("bulk", "vpn"):
        raise ValueError(f"cell {text!r}: GROUP@RATE/RTT/LOSS[@CONNS][@ROWS]")
    group = parts[0]
    net = parts[1].split("/")
    if len(net) != 3:
        raise ValueError(f"cell {text!r}: RATE/RTT/LOSS, e.g. 100mbit/36ms/0%")
    rate, rtt, loss = net
    for v, suffix in ((rate, "mbit"), (rtt, "ms"), (loss, "%")):
        if not v.endswith(suffix):
            raise ValueError(f"cell {text!r}: {v} should end in {suffix}")
        float(v[: -len(suffix)])
    if group == "vpn":
        conns = [int(x) for x in parts[2].split(",")] if len(parts) > 2 else [1, 5, 20]
        rows = parts[3].split(",") if len(parts) > 3 else ["old", "shipped", "proposed"]
        known, most = VPN_ROWS, 64
    else:
        # For bulk cells, the number is of node pairs, each with its own
        # bulk upload, all at once through the same bottleneck.
        conns = [int(x) for x in parts[2].split(",")] if len(parts) > 2 else [1]
        rows = parts[3].split(",") if len(parts) > 3 else ["transfer", "stream"]
        known, most = BULK_ROWS, 8
    for r in rows:
        if r not in known:
            raise ValueError(f"cell {text!r}: no row {r} (rows: {', '.join(known)})")
    if not all(1 <= c <= most for c in conns):
        raise ValueError(f"cell {text!r}: 1 to {most}")
    if len(parts) > 4:
        raise ValueError(f"cell {text!r}: GROUP@RATE/RTT/LOSS[@N][@ROWS]")
    return {"group": group, "rate": rate, "rtt": rtt, "loss": loss,
            "conns": conns, "rows": rows, "text": text.strip()}


def net_id(c):
    return f"{c['rate']}-{c['rtt']}-{c['loss'].rstrip('%')}"


def cells_of(a):
    p = PRESETS[a.preset]
    cells = [parse_cell(x) for x in p["cells"]]
    cells += [parse_cell(x) for x in (a.cells or "").replace("\n", " ").split() if x]
    return cells, a.duration or p["duration"], a.runs or p["runs"]


def runs_of(cell, runs):
    ways = 1 if cell["group"] == "bulk" else 2
    return runs * ways * len(cell["conns"]) * len(cell["rows"])


def plan(a):
    cells, duration, runs = cells_of(a)
    if not cells:
        sys.exit("no cells: give a preset or --cells")
    nets = {}
    for c in cells:
        nets.setdefault(net_id(c), []).append(c)
    secs = vc.seconds_of(duration)
    lines = [f"Preset `{a.preset}`: {len(cells)} cells, {len(nets)} jobs, "
             f"{duration} per run, {runs} runs per row and cell.", "",
             "| job | cells | runs | minutes (estimate) |", "|---|---|---|---|"]
    total = 0
    for n, cs in nets.items():
        k = sum(runs_of(c, runs) for c in cs)
        # A run takes its duration and about 10 s of start, stop and
        # counters; a job about 3 minutes of setup and shaping checks.
        m = k * (secs + 10) / 60 + 3
        total += m
        lines.append(f"| {n} | {'; '.join(c['text'] for c in cs)} | {k} | {m:.0f} |")
    lines += ["", f"About {total:.0f} runner minutes of measuring jobs."]
    print("\n".join(lines))
    if a.github_output:
        with open(a.github_output, "a") as f:
            f.write(f"nets={json.dumps(list(nets))}\n")


def netns(*args, check=True):
    r = subprocess.run([str(NETNS), *args], capture_output=True, text=True)
    if check and r.returncode not in (0,):
        raise RuntimeError(f"netns.sh {' '.join(args)}: {r.stderr.strip()}")
    return r


def net_stats():
    r = netns("stats", check=False)
    try:
        return json.loads(r.stdout)
    except ValueError:
        return {"error": r.stderr.strip()[-300:]}


def net_delta(before, after):
    """What the network did during a run: drops and packets per qdisc,
    packets longer than the MTU, the nodes' UDP errors."""
    out = {}
    for k, v in after.items():
        b = before.get(k) or {}
        if k.endswith(" udp"):
            out[k] = {x: v.get(x, 0) - b.get(x, 0) for x in
                      ("InDatagrams", "OutDatagrams", "InErrors",
                       "RcvbufErrors", "SndbufErrors")}
            continue
        if not isinstance(v, dict) or "qdiscs" not in v:
            continue
        q = {}
        for qd in v["qdiscs"]:
            prev = next((p for p in b.get("qdiscs") or []
                         if p.get("kind") == qd.get("kind")
                         and p.get("handle") == qd.get("handle")), {})
            if qd.get("kind") in ("netem", "tbf"):
                q[qd["kind"]] = {x: (qd.get(x) or 0) - (prev.get(x) or 0)
                                 for x in ("packets", "bytes", "drops")}
        over = v.get("oversized")
        out[k] = {"qdiscs": q,
                  "oversized": None if over is None else over - (b.get("oversized") or 0)}
    return out


def wraps(a):
    """The namespaces' prefixes: netns.sh's helper, which joins the
    namespace and runs the command as this user, as its own process."""
    for role, ns in NS.items():
        setattr(a, f"wrap_{role}",
                "" if LOOPBACK else f"{NSENTER} --net=/run/netns/{ns} --")
        setattr(a, f"{role}_ip", "127.0.0.1" if LOOPBACK else ADDR[role])


def bdp_bytes(rate, rtt):
    """Rate times round trip, as netns.sh sizes the bottleneck's queue."""
    return int(float(rate[:-4]) * 1e6 / 8 * float(rtt[:-2]) / 1000)


def kib(n):
    return f"{max(1, round(n / 1024))}KiB"


def run_job(a):
    cells, duration, runs = cells_of(a)
    mine = [c for c in cells if net_id(c) == a.net]
    if not mine:
        sys.exit(f"no cell on network {a.net}")
    out = a.out
    out.mkdir(parents=True, exist_ok=True)
    rate, rtt, loss = mine[0]["rate"], mine[0]["rtt"], mine[0]["loss"]
    (out / "shape.json").write_text(netns("shape", rate, rtt, loss).stdout)
    chk = netns("check", rate, rtt, loss, check=False)
    (out / "check.json").write_text(chk.stdout or json.dumps(
        {"valid": False, "problems": [chk.stderr.strip()[-300:]]}))
    print(f"check: {chk.stdout.strip()}", file=sys.stderr, flush=True)
    (out / "show-before.txt").write_text(netns("show", check=False).stdout)
    a.duration = duration
    a.cpus = os.environ.get("RC_CPUS") or f"0-{os.cpu_count() - 1}"
    # The proposed row's budget per pair: the path's bytes, rate times
    # round trip plus the bottleneck's queue (one more). The old-tx row's
    # send buffer: one bandwidth-delay product.
    a.budget = kib(2 * bdp_bytes(rate, rtt))
    a.old_tx_buffer = kib(max(128 << 10, bdp_bytes(rate, rtt)))
    wraps(a)
    (out / "settings.json").write_text(json.dumps({
        "net": a.net, "cells": [c["text"] for c in mine], "runs": runs,
        "duration": duration, "budget": a.budget,
        "old_tx_buffer": a.old_tx_buffer, "old_udp_buffer": a.old_udp_buffer,
        "shipped_sets": vc.shipped_sets(),
        "proposed_sets": vc.proposed_sets(a.budget)}, indent=1) + "\n")
    todo = []
    for c in mine:
        if c["group"] == "bulk":
            todo += [("bulk", r, "upload", n) for n in c["conns"]
                     for r in c["rows"]]
        else:
            todo += [("vpn", r, d, n) for d in ("upload", "download")
                     for n in c["conns"] for r in c["rows"]]
    results = []
    with open(out / "results.jsonl", "a") as rf:
        for i in range(runs):
            for key in todo:
                results.append(one_run(a, key, i, (rate, rtt, loss), rf))
        # Validity rule 5 (docs/ya-relay-comparison.md, section 10): where
        # the runs of a row are not within 20 % of their median, one more.
        for key in todo:
            if spread_too_wide([v for v in results if v["key"] == list(key)]):
                results.append(one_run(a, key, runs, (rate, rtt, loss), rf))
    (out / "show-after.txt").write_text(netns("show", check=False).stdout)


def one_run(a, key, i, net, rf):
    group, row, d, n = key
    rate, rtt, loss = net
    work = a.out / "work" / f"{group}-{row}-{d}-{n}-{i}"
    work.mkdir(parents=True, exist_ok=True)
    before = net_stats()
    t0 = time.time()
    try:
        if group == "bulk":
            v = run_bulk(a, row, n, work)
        elif row.startswith("old"):
            v = vc.run_old(a, row, d, n, work)
        else:
            v = vc.run_new(a, row, d, n, work)
    except Exception as e:  # noqa: BLE001 - a failed run is a result
        v = {"complete": False, "error": f"driver: {e}"}
    after = net_stats()
    (work / "net-before.json").write_text(json.dumps(before))
    (work / "net-after.json").write_text(json.dumps(after))
    v.update({"group": group, "row": row, "direction_wanted": d,
              "conns_wanted": n, "index": i, "net": a.net, "key": list(key),
              "rate": rate, "rtt": rtt, "loss": loss,
              "net_delta": net_delta(before, after),
              "wall_s": round(time.time() - t0, 1)})
    rf.write(json.dumps(v) + "\n")
    rf.flush()
    print(f"{a.net} {group}/{row}/{d}/{n} run {i}: "
          f"complete {v.get('complete')}, "
          f"{round((v.get('total') or {}).get('steady_mib_s') or 0, 1)} MiB/s, "
          f"{v['wall_s']} s", file=sys.stderr, flush=True)
    return v


def steady(v):
    """A run's rate, 0 if it did not complete: for the VPN the total the
    receiving application got in the run's duration (vpn_compare.py), for
    bulk the steady rate."""
    if not v.get("complete"):
        return 0.0
    if v.get("group") == "vpn":
        return vc.figures(v).get("total") or 0.0
    return (v.get("total") or {}).get("steady_mib_s") or 0.0


def spread_too_wide(vs):
    xs = [steady(v) for v in vs]
    if len(xs) < 2:
        return False
    m = statistics.median(xs)
    return any(abs(x - m) > 0.2 * m for x in xs) if m > 0 else any(xs)


def run_bulk(a, row, pairs, work):
    """Bulk uploads with requests beside them, one per node pair, all at
    once: ya-relay's transfer channel (one relay server for registration)
    or one golem-p2p stream."""
    d = ["--duration", a.duration, "--requests"]
    started = []
    dials = []
    try:
        if row.startswith("transfer"):
            B = a.ya_relay_measure
            srv = f"{a.server_ip}:{a.port_base}"
            server = vc.Proc(vc.cmd(a, "server", [B, "server", "--", "--listen-on", srv]),
                             work / "server.out", work / "server.log")
            started.append(server)
            server.first_line()
            relay = ["--relay", f"udp://{srv}"]
            tx = (["--tcp-tx-buffer", a.old_tx_buffer] if row == "transfer-tx" else [])
            for k in range(pairs):
                listener = vc.Proc(vc.cmd(a, "listener", [B, "listen"] + relay + [
                    "--bind", f"udp://{a.listener_ip}:0", "--runs", "1"]),
                    work / f"listener-{k}.out", work / f"listener-{k}.log")
                started.append(listener)
                ready = listener.first_line()
                dials.append((vc.cmd(a, "dialer", [B, "dial"] + relay + [
                    "--bind", f"udp://{a.dialer_ip}:0", "--to", ready["node_id"],
                    "--channel", "transfer", "--label", f"bulk/{row}/{k}"] + tx + d),
                    listener, ready.get("public")))
        else:
            B = a.shipped
            for k in range(pairs):
                record = work / f"listener-{k}.record"
                listener = vc.Proc(vc.cmd(a, "listener", [
                    B, "listen", "--bind", f"{a.listener_ip}:0",
                    "--record-file", str(record), "--runs", "1"]),
                    work / f"listener-{k}.out", work / f"listener-{k}.log")
                started.append(listener)
                listener.first_line()
                dials.append((vc.cmd(a, "dialer", [
                    B, "dial", "--bind", f"{a.dialer_ip}:0",
                    "--peer-record", f"@{record}", "--require-direct",
                    "--carrier", "raw", "--label", f"bulk/{row}/{k}"] + d),
                    listener, None))
        vs = dial_pairs(a, dials, work)
    finally:
        for p in reversed(started):
            p.stop()
    if pairs == 1:
        return vs[0]
    # The pairs together: their rates summed; each pair's report kept.
    tot = sum((v.get("total") or {}).get("steady_mib_s") or 0 for v in vs)
    return {"complete": all(v.get("complete") for v in vs),
            "error": "; ".join(str(v["error"]) for v in vs if v.get("error")) or None,
            "total": {"steady_mib_s": tot,
                      "bytes": sum((v.get("total") or {}).get("bytes") or 0 for v in vs)},
            "listener_public": vs[0].get("listener_public")
            if all(v.get("listener_public") is not False for v in vs) else False,
            "pairs": vs}


def dial_pairs(a, dials, work):
    """Start every pair's dialer at once; their reports when all ended."""
    procs = []
    for k, (dial, listener, public) in enumerate(dials):
        (work / f"dialer-{k}.cmd").write_text(" ".join(dial) + "\n")
        out = open(work / f"dialer-{k}.out", "w")
        err = open(work / f"dialer-{k}.log", "w")
        procs.append((subprocess.Popen(dial, stdout=out, stderr=err, text=True),
                      out, err, listener, public))
    vs = []
    limit = time.time() + vc.seconds_of(a.duration) + 600
    for k, (p, out, err, listener, public) in enumerate(procs):
        try:
            code = p.wait(max(1.0, limit - time.time()))
        except subprocess.TimeoutExpired:
            p.kill()
            code = p.wait()
        out.close()
        err.close()
        listener.wait(15)
        v = vc.last_json(work / f"dialer-{k}.out")
        if v is None:
            tail = (work / f"dialer-{k}.log").read_text()[-400:]
            v = {"complete": False, "error": f"dialer {k} exit {code}: {tail}"}
        v["dialer_exit"] = code
        v["listener_public"] = public
        vs.append(v)
    return vs


def validity(v, loss):
    """Why a run does not count (empty: it counts)."""
    why = []
    if not v.get("complete"):
        why.append(f"incomplete: {v.get('error')}")
    for x in v.get("pairs") or [v]:
        p = x.get("path") or {}
        if v.get("complete") and (p.get("start"), p.get("end")) != ("direct", "direct"):
            why.append(f"path {p.get('start')} -> {p.get('end')}")
    if v.get("listener_public") is False:
        why.append("the ya-relay listener was not public")
    nd = v.get("net_delta") or {}
    counts = [x.get("oversized") for k, x in nd.items()
              if isinstance(x, dict) and "qdiscs" in x]
    if any(c is None for c in counts) or (not counts and not LOOPBACK):
        why.append("packet sizes not proven (no counting filter)")
    over = sum(c for c in counts if c)
    if over:
        why.append(f"{over} packets longer than the MTU")
    netem = [((x or {}).get("qdiscs") or {}).get("netem", {})
             for x in nd.values() if isinstance(x, dict)]
    drops = sum(q.get("drops", 0) for q in netem)
    sent = sum(q.get("packets", 0) for q in netem)
    # netem drops the cell's loss at random, and nothing else (its limit is
    # never reached): at most the expected count and four standard
    # deviations of the binomial.
    p_loss = float(loss.rstrip("%")) / 100
    expect = p_loss * (sent + drops)
    if drops > expect + 4 * (expect * (1 - p_loss)) ** 0.5 + 3:
        why.append(f"netem dropped {drops}, expected about {expect:.0f}")
    for x in v.get("pairs") or [v]:
        for side, c in (x.get("cpu") or {}).items():
            if (c or {}).get("busiest_thread", 0) > 0.9:
                why.append(f"CPU-bound: {side}'s busiest thread {c['busiest_thread']}")
    return why


def merge(a):
    rows = []
    checks = {}
    envs = {}
    for f in sorted(a.input.rglob("results.jsonl")):
        if f.parent.name == "merged":
            continue
        rows += [json.loads(x) for x in f.read_text().splitlines() if x.strip()]
        c = f.parent / "check.json"
        if c.exists():
            try:
                checks[f.parent.name] = json.loads(c.read_text())
            except ValueError:
                checks[f.parent.name] = {"valid": False, "problems": ["unreadable"]}
        e = f.parent / "environment.json"
        if e.exists():
            envs[f.parent.name] = json.loads(e.read_text())
    a.out.mkdir(parents=True, exist_ok=True)
    keys = {}
    for v in rows:
        keys.setdefault((v["net"], tuple(v.get("key") or ())), []).append(v)
    with open(a.out / "results.jsonl", "w") as f:
        for v in rows:
            v["invalid"] = validity(v, v.get("loss", "0%"))
            v["spread_over_20pct"] = spread_too_wide(
                keys[(v["net"], tuple(v.get("key") or ()))])
            f.write(json.dumps(v) + "\n")
    text = [f"# relay-compare: {len(rows)} runs", ""]
    nets = sorted({v["net"] for v in rows}, key=lambda n: (
        float(n.split("-")[2]), float(n.split("-")[0][:-4]),
        float(n.split("-")[1][:-2])))
    for n in nets:
        mine = [v for v in rows if v["net"] == n]
        job = next((k for k in checks if k.endswith(n)), None)
        ck = checks.get(job) or {}
        env = envs.get(job) or {}
        text += [f"## {n}", ""]
        text.append(f"Runner: {env.get('cpu_model', '?')}, {env.get('cores', '?')} cores, "
                    f"socket buffers {env.get('socket_buffers', '?')}.")
        up, down = ck.get("up") or {}, ck.get("down") or {}
        text.append(
            f"Shaping check ({'valid' if ck.get('valid') else 'NOT VALID'}): "
            f"round trip {((ck.get('ping_ms') or {}).get('avg'))} ms; kernel TCP "
            f"(iperf3, Cubic, 10 s) up {fmt_mbit(up)}, down {fmt_mbit(down)} "
            f"({'a gate' if ck.get('gate') == 'rate' else 'a yardstick, loss cell'})."
            + (f" Problems: {'; '.join(ck.get('problems') or [])}." if ck.get("problems") else ""))
        text.append("")
        bulk = [v for v in mine if v.get("group") == "bulk"]
        if bulk:
            text += bulk_table(bulk, ck)
        vpn = [v for v in mine if v.get("group") == "vpn"]
        if vpn:
            md = vc.summary_text(vpn)
            text += [md, ""]
            text += vpn_net_table(vpn)
        bad = [(v["row"], v["direction_wanted"], v["conns_wanted"], v["index"], v["invalid"])
               for v in mine if v.get("invalid")]
        if bad:
            text += ["Runs that do not count (kept in the tables above, marked here):", ""]
            text += [f"* {r}/{d}/{c} run {i}: {'; '.join(w)}" for r, d, c, i, w in bad]
            text.append("")
        wide = sorted({(v["row"], v["direction_wanted"], v["conns_wanted"])
                       for v in mine if v.get("spread_over_20pct")})
        if wide:
            text += ["Rows whose runs are not within 20 % of their median "
                     "(one more run was made; the range above shows the spread): "
                     + ", ".join(f"{r}/{d}/{c}" for r, d, c in wide) + ".", ""]
    (a.out / "summary.md").write_text("\n".join(text) + "\n")
    print("\n".join(text))


def fmt_mbit(x):
    b = (x or {}).get("bits_per_second")
    return "-" if b is None else f"{b / 1e6:.1f} Mbit/s"


def bulk_table(vs, ck):
    """Per row and number of node pairs: the pairs' rates summed; answer
    times, CPU and drops of the pairs (median over pairs and runs)."""
    out = ["| row | pairs | runs | complete | steady MiB/s | request p50 ms | p99 ms | "
           "CPU s/GiB sender / receiver | socket drops | bottleneck drops |",
           "|---|---|---|---|---|---|---|---|---|---|"]
    up = (ck.get("up") or {}).get("bits_per_second")
    if up:
        out.append(f"| kernel TCP, Cubic (iperf3, 10 s; "
                   f"{'gate' if ck.get('gate') == 'rate' else 'yardstick'}) | 1 | 1 | 1 | "
                   f"{up / 8 / vc.MIB:.3g} | - | - | - | - | - |")
    keys = sorted({(v["row"], v.get("conns_wanted", 1)) for v in vs},
                  key=lambda k: (BULK_ROWS.index(k[0]) if k[0] in BULK_ROWS else 9, k[1]))
    for row, pairs in keys:
        mine = [v for v in vs if (v["row"], v.get("conns_wanted", 1)) == (row, pairs)]
        each = [x for v in mine for x in (v.get("pairs") or [v])]

        def col(f, over=mine):
            return vc.fmt([f(v) for v in over])

        out.append(
            f"| {row} | {pairs} | {len(mine)} | {sum(1 for v in mine if v.get('complete'))} | "
            f"{col(lambda v: (v.get('total') or {}).get('steady_mib_s'))} | "
            f"{col(lambda v: (v.get('requests') or {}).get('p50_ms'), each)} | "
            f"{col(lambda v: (v.get('requests') or {}).get('p99_ms'), each)} | "
            f"{col(lambda v: cpu_gib(v, 'dialer'), each)} / "
            f"{col(lambda v: cpu_gib(v, 'listener'), each)} | "
            f"{col(lambda v: sum(x or 0 for x in (v.get('socket_drops') or {}).values()), each)} | "
            f"{col(lambda v: tbf_drops(v))} |")
    return out + [""]


def cpu_gib(v, side):
    c = (v.get("cpu") or {}).get(side) or {}
    gib = ((v.get("total") or {}).get("bytes") or 0) / vc.GIB
    if not c or gib < 0.01:
        return None
    return (c.get("user_s", 0) + c.get("sys_s", 0)) / gib


def tbf_drops(v, end=None):
    nd = v.get("net_delta") or {}
    return sum(((x or {}).get("qdiscs") or {}).get("tbf", {}).get("drops", 0)
               for k, x in nd.items() if isinstance(x, dict)
               and (end is None or k.endswith(end)))


def vpn_net_table(vs):
    """The bottleneck's drops per run: towards the VM (upload) and towards
    the requestor (download)."""
    out = ["| direction | row | conns | bottleneck drops to the VM | to the requestor |",
           "|---|---|---|---|---|"]
    keys = sorted({(v["direction_wanted"], v["row"], v["conns_wanted"]) for v in vs},
                  key=lambda k: (k[0], vc.ROW_ORDER.get(k[1], 9), k[2]))
    for d, r, n in keys:
        mine = [v for v in vs if (v["direction_wanted"], v["row"], v["conns_wanted"]) == (d, r, n)]
        out.append(f"| {d} | {r} | {n} | {vc.fmt([tbf_drops(v, 'to-l') for v in mine])} | "
                   f"{vc.fmt([tbf_drops(v, 'to-d') for v in mine])} |")
    return out + [""]


def environment(a):
    model = "?"
    for line in Path("/proc/cpuinfo").read_text().splitlines():
        if line.startswith("model name"):
            model = line.split(":", 1)[1].strip()
            break
    env = {"cpu_model": model, "cores": os.cpu_count(),
           "kernel": os.uname().release,
           "socket_buffers": os.environ.get("RC_SOCKET_BUFFERS", "stock")}
    # The socket buffer limits as the nodes see them (netns.sh up set them).
    # The kernel keeps them per namespace or globally, depending on its
    # version: the node's namespace's value if it has one, else the root's.
    for k in ("rmem_max", "wmem_max", "rmem_default", "wmem_default"):
        path = f"/proc/sys/net/core/{k}"
        enter = [] if LOOPBACK else [NSENTER, "--net=/run/netns/rc-d", "--"]
        try:
            r = subprocess.run(enter + ["cat", path], capture_output=True,
                               text=True)
            value, where = r.stdout.strip(), "node"
        except OSError:
            value = ""
        if not value:
            value, where = Path(path).read_text().strip(), "global"
        env[f"net.core.{k}"] = f"{value} ({where})"
    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "environment.json").write_text(json.dumps(env) + "\n")
    print(json.dumps(env))


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("plan", "run"):
        p = sub.add_parser(name)
        p.add_argument("--preset", choices=sorted(PRESETS), default="none")
        p.add_argument("--cells", default="")
        p.add_argument("--duration", help="per run (default: the preset's)")
        p.add_argument("--runs", type=int, help="per row and cell (default: the preset's)")
    sub.choices["plan"].add_argument("--github-output")
    r = sub.choices["run"]
    r.add_argument("--net", required=True)
    r.add_argument("--out", required=True, type=Path)
    r.add_argument("--ya-relay-measure", required=True)
    r.add_argument("--shipped", required=True)
    r.add_argument("--proposed", required=True)
    r.add_argument("--port-base", type=int, default=47470)
    r.add_argument("--old-udp-buffer", default="4MiB")
    m = sub.add_parser("merge")
    m.add_argument("--in", dest="input", required=True, type=Path)
    m.add_argument("--out", required=True, type=Path)
    e = sub.add_parser("environment")
    e.add_argument("--out", required=True, type=Path)
    a = ap.parse_args()
    {"plan": plan, "run": run_job, "merge": merge, "environment": environment}[a.cmd](a)


if __name__ == "__main__":
    main()
