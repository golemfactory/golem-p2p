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
         raised; old-log: its warnings logged; shipped-014 and
         proposed-stock: shipped and proposed with smoltcp 0.14.0 as
         released, no patch), upload and download, N a
         list of connection counts (1,5,20 by default). In these rows the
         VM is Linux, the kernel's TCP of netns.sh's VM namespace behind
         its TAP device (the agent that holds it runs for the job). Rows
         with the VM stand-in instead (smoltcp 0.14 in the listener's
         process, as every run before had it): old-standin,
         shipped-standin, proposed-standin, and old-frag (old-standin
         with the VM's interface at the requestor's MTU, 1386, not the
         1220 of real VMs, so that full frames are split into IP
         fragments)

e.g. `vpn@100mbit/36ms/0%@1,2,5,10,20`, `vpn@100mbit/90ms/0%@5@old,old-tx`
or `bulk@100mbit/36ms/0%@4@transfer,stream`. Cells on the same network
(rate, round trip, loss) run in one job, one run at a time, interleaved:
each repetition goes through all of the job's cells and rows before the
next.

    relay_compare.py plan --preset third [--cells "..."] [--github-output F]
    relay_compare.py run --preset third [--cells "..."] --net NET --out DIR \\
        --ya-relay-measure BIN --shipped BIN --proposed BIN \\
        [--shipped-014 BIN] [--proposed-stock BIN]

The VM's agent is the shipped build's `kernel-agent` (both builds have
the `kernel` feature); on loopback (RC_LOOPBACK=1), where there is no
TAP device, `ya-relay-measure fake-vm-agent` stands in for it: it passes
a socket pair instead of the device and answers with smoltcp instead of
Linux, so that everything but the kernel's part runs.
    relay_compare.py environment --out DIR
    relay_compare.py merge --in DIR --out DIR
"""

import argparse
import array
import csv
import json
import os
import re
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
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
NS = {"dialer": "rc-d", "listener": "rc-l", "server": "rc-s", "vm": "rc-v"}
# netns.sh's TAP device of the VM, and the agent's worker threads.
VM_DEV = "vm0"
VM_AGENT_THREADS = "2"
# netns.sh's links: all shaping is on the router's links towards the two
# nodes (netem, tbf under it); the nodes' links have no qdisc. The counting
# filters' sizes: longer than a frame, than two, than 10000 bytes.
ROUTER_LINKS = ("rc-r to-d", "rc-r to-l", "rc-r to-s")
SHAPED = {"listener": "rc-r to-l", "dialer": "rc-r to-d"}
NODE_LINKS = {"dialer": "rc-d eth0", "listener": "rc-l eth0"}
FRAME = "1514"
SIZES = (FRAME, "3000", "10000")

STANDIN = "old-standin,shipped-standin,proposed-standin"
# The rows of the TCP library alone, smoltcp 0.14.0 as released, and the
# two they are compared with.
STOCK = "shipped-014,proposed-stock"
GOLEM = "shipped,shipped-014,proposed,proposed-stock"
PRESETS = {
    # Every row once, the kernel's and the stand-in's, at 100 Mbit/s and
    # 36 ms; the kernel rows with 20 connections at 20 and 500 Mbit/s.
    "smoke": {
        "duration": "5s", "runs": 1,
        "cells": ["bulk@100mbit/36ms/0%",
                  "vpn@100mbit/36ms/0%@1,10@old,old-tx,old-udp,old-log,"
                  f"{GOLEM},{STANDIN},old-frag",
                  "vpn@20mbit/36ms/0%@20",
                  "vpn@500mbit/36ms/0%@20",
                  "bulk@100mbit/36ms/0.1%",
                  "bulk@500mbit/150ms/0%"],
    },
    "first": {
        "duration": "30s", "runs": 3,
        "cells": (
            [f"bulk@{r}/{t}/0%" for r in ("20mbit", "100mbit", "500mbit")
             for t in ("36ms", "90ms", "150ms")]
            + [f"vpn@20mbit/36ms/0%@1,5,20@{STANDIN}",
               f"vpn@100mbit/36ms/0%@1,2,5,10,20@{STANDIN}",
               f"vpn@500mbit/36ms/0%@1,5,20@{STANDIN}",
               f"vpn@100mbit/90ms/0%@1,5,20@{STANDIN}",
               f"vpn@100mbit/150ms/0%@1,5,20@{STANDIN}",
               "bulk@100mbit/36ms/0.1%", "bulk@100mbit/90ms/0.1%",
               f"vpn@100mbit/36ms/0.1%@1,5,20@{STANDIN}",
               f"vpn@100mbit/90ms/0.1%@1,5,20@{STANDIN}"]),
    },
    # After `first`: every VPN cell again with the VM's MTU as real VMs
    # have it, the fragmenting case (old-frag) beside it at 100 Mbit/s and
    # 36 ms, and the bulk cells of the networks whose check failed. (In
    # `first` and `second` the VM was the stand-in: the rows are named
    # as they are now.)
    "second": {
        "duration": "30s", "runs": 3,
        "cells": (
            [f"vpn@20mbit/36ms/0%@1,5,20@{STANDIN}",
             f"vpn@100mbit/36ms/0%@1,2,5,10,20@{STANDIN},old-frag",
             f"vpn@500mbit/36ms/0%@1,5,20@{STANDIN}",
             f"vpn@100mbit/90ms/0%@1,5,20@{STANDIN}",
             f"vpn@100mbit/150ms/0%@1,5,20@{STANDIN}",
             f"vpn@100mbit/36ms/0.1%@1,5,20@{STANDIN},old-frag",
             f"vpn@100mbit/90ms/0.1%@1,5,20@{STANDIN}"]
            + [f"bulk@{n}/0%" for n in ("20mbit/150ms", "100mbit/90ms",
                                        "100mbit/150ms", "500mbit/90ms",
                                        "500mbit/150ms")]),
    },
    # `second`'s VPN cells with Linux as the VM, and the stand-in's rows
    # beside them at 100 Mbit/s and 36 ms, on the same runner.
    "third": {
        "duration": "30s", "runs": 3,
        "cells": ["vpn@20mbit/36ms/0%@1,5,20",
                  "vpn@100mbit/36ms/0%@1,2,5,10,20",
                  f"vpn@100mbit/36ms/0%@1,5,20@{STANDIN}",
                  "vpn@500mbit/36ms/0%@1,5,20",
                  "vpn@100mbit/90ms/0%@1,5,20",
                  "vpn@100mbit/150ms/0%@1,5,20",
                  "vpn@100mbit/36ms/0.1%@1,5,20",
                  "vpn@100mbit/90ms/0.1%@1,5,20"],
    },
    # Stock smoltcp 0.14.0 against the patched one, with Linux as the VM:
    # the rows of golem-p2p's VPN (shipped and proposed, and each with
    # smoltcp as released), on the line without loss at two round trips
    # and with random loss.
    "fourth": {
        "duration": "30s", "runs": 3,
        "cells": [f"vpn@100mbit/36ms/0%@1,5,20@{GOLEM}",
                  f"vpn@100mbit/90ms/0%@1,5,20@{GOLEM}",
                  f"vpn@100mbit/36ms/0.1%@1,5,20@{GOLEM}"],
    },
    # A check of the stock rows before `fourth`: 5 s, once, one network.
    "fourth-smoke": {
        "duration": "5s", "runs": 1,
        "cells": [f"vpn@100mbit/36ms/0%@1,5,20@{STOCK}"],
    },
    "none": {"duration": "30s", "runs": 3, "cells": []},
}

VPN_ROWS = ("old", "old-tx", "old-udp", "old-log", "shipped", "shipped-014",
            "proposed", "proposed-stock", "old-standin", "old-frag",
            "shipped-standin", "proposed-standin")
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


def keys_of(cell):
    """A cell's rows: (group, row, direction, N) in the order they run."""
    if cell["group"] == "bulk":
        return [("bulk", r, "upload", n) for n in cell["conns"] for r in cell["rows"]]
    return [("vpn", r, d, n) for d in ("upload", "download")
            for n in cell["conns"] for r in cell["rows"]]


def run_seconds(key, secs, rate):
    """A run's duration, what it took beyond it in the first smoke run (5 s
    runs; the most in the old stack's rows and in downloads), and the two
    readings of the counters (about 1.5 s). golem-p2p's downloads wait
    until the VM has sent what it had written by the end, up to 4 MiB per
    connection: at the line's rate at best, minutes with loss."""
    group, row, d, n = key
    if group == "bulk":
        extra = 1.5 if row.startswith("transfer") else 0.6
    elif row == "old-frag":
        # And the wait for its fragments to expire (one_run), at most.
        extra = 4.9 + FRAG_WAIT_S
    elif vc.base_row(row).startswith("old"):
        extra = 4.9
    else:
        extra = 3.3 if d == "download" else 0.6
        if d == "download":
            extra += n * (4 << 20) * 8 / (float(rate[:-4]) * 1e6)
    return secs + extra + 1.5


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
             "| job | cells | runs | minutes (estimate) | at most, with rule 5 |",
             "|---|---|---|---|---|"]
    total = most = 0
    for n, cs in nets.items():
        keys = [k for c in cs for k in keys_of(c)]
        rate = cs[0]["rate"]
        k = len(keys) * runs
        # A job: about 3 minutes of checkout, namespaces, shaping check
        # (about 90 s) and upload; validity rule 5 adds at most one run per
        # row.
        m = sum(run_seconds(x, secs, rate) for x in keys) * runs / 60 + 3
        extra = sum(run_seconds(x, secs, rate) for x in keys) / 60
        total += m
        most += m + extra
        lines.append(f"| {n} | {'; '.join(c['text'] for c in cs)} | {k} | {m:.0f} | {m + extra:.0f} |")
    lines += ["", f"About {total:.0f} runner minutes of measuring jobs, at most "
              f"{most:.0f} if every row needs rule 5's extra run; plus the build "
              "(about 9 minutes without cargo's cache) and a minute each for "
              "plan and merge."]
    print("\n".join(lines))
    if a.github_output:
        with open(a.github_output, "a") as f:
            f.write(f"nets={json.dumps(list(nets))}\n")


def netns(*args, check=True):
    r = subprocess.run([str(NETNS), *args], capture_output=True, text=True)
    if check and r.returncode not in (0,):
        raise RuntimeError(f"netns.sh {' '.join(args)}: {r.stderr.strip()}")
    return r


def net_stats(raw=None):
    """The network's counters (netns.sh stats), read; with RAW, the text as
    netns.sh gave it is kept there too."""
    r = netns("stats", check=False)
    if raw is not None:
        raw.write_text(r.stdout + (f"@@ - - stderr\n{r.stderr}" if r.stderr.strip() else ""))
    try:
        return parse_stats(r.stdout)
    except Exception as e:  # noqa: BLE001 - kept as the reading's result
        return {"error": f"{type(e).__name__}: {e}; {r.stderr.strip()[-300:]}"}


QDISC_FIELDS = ("kind", "handle", "parent", "bytes", "packets", "drops",
                "overlimits", "requeues", "backlog", "qlen")
UDP_FIELDS = ("InDatagrams", "OutDatagrams", "InErrors", "RcvbufErrors",
              "SndbufErrors")
# IP's fragments: datagrams reassembled, reassemblies that failed (those
# that timed out and those refused, mostly for want of memory: Linux keeps
# at most ipfrag_high_thresh bytes of fragments per namespace, each for at
# most ipfrag_time) and fragments made.
IP_FIELDS = ("ReasmReqds", "ReasmOKs", "ReasmFails", "ReasmTimeout",
             "FragOKs", "FragFails", "FragCreates")


def parse_stats(text):
    """netns.sh stats, part by part: a part that cannot be read is kept as
    an error of its link and leaves the other parts."""
    out = {}
    parts = re.split(r"^@@ (\S+) (\S+) (\S+)[ \t]*\n", text, flags=re.M)
    for i in range(1, len(parts) - 3, 4):
        ns, dev, part, body = parts[i:i + 4]
        if part == "stderr":
            continue
        key = {"snmp": f"{ns} udp", "softnet": "softnet"}.get(part, f"{ns} {dev}")
        e = out.setdefault(key, {})
        try:
            if part == "snmp":
                lines = [x.split() for x in body.splitlines() if x.startswith("Udp:")]
                e.update(dict(zip(lines[0][1:], map(int, lines[1][1:]))))
                lines = [x.split() for x in body.splitlines() if x.startswith("Ip:")]
                out[f"{ns} ip"] = dict(zip(lines[0][1:], map(int, lines[1][1:])))
            elif part == "softnet":
                rows = [x.split() for x in body.splitlines() if x.strip()]
                e["dropped"] = sum(int(r[1], 16) for r in rows)
                e["time_squeeze"] = sum(int(r[2], 16) for r in rows)
            elif part == "qdisc":
                e["qdiscs"] = [{k: q.get(k) for k in QDISC_FIELDS} for q in json.loads(body)]
            elif part == "qdisc-text":
                e["qdiscs_text"] = qdiscs_from_text(body)
            elif part == "filter":
                e["filters"] = filters_from_text(body)
            elif part == "link":
                s64 = json.loads(body)[0]["stats64"]
                e["link"] = {f"{d}_{x}": s64[d][x] for d in ("rx", "tx")
                             for x in ("packets", "bytes", "dropped")}
        except (ValueError, KeyError, IndexError, TypeError) as err:
            e.setdefault("errors", {})[part] = f"{type(err).__name__}: {err}: {body.strip()[:300]}"
    for e in out.values():
        # tc's text where its JSON could not be read.
        t = e.pop("qdiscs_text", None)
        if e.get("qdiscs") is None and t is not None:
            e["qdiscs"] = t
    return out


def qdiscs_from_text(body):
    """`tc -s qdisc show`: each qdisc's kind, handle, parent and counters."""
    out = []
    for m in re.finditer(
            r"^qdisc (\S+) (\S+) (?:root|parent (\S+))[^\n]*\n\s*Sent (\d+) bytes (\d+) pkt "
            r"\(dropped (\d+), overlimits (\d+) requeues (\d+)\)[ \t]*"
            r"(?:\n\s*backlog (\d+)b (\d+)p)?", body, re.M):
        out.append({"kind": m[1], "handle": m[2], "parent": m[3], "bytes": int(m[4]),
                    "packets": int(m[5]), "drops": int(m[6]), "overlimits": int(m[7]),
                    "requeues": int(m[8]),
                    "backlog": None if m[9] is None else int(m[9]),
                    "qlen": None if m[10] is None else int(m[10])})
    if not out and body.strip():
        raise ValueError("no qdisc")
    return out


def filters_from_text(body):
    """`tc -s filter show`: per counting filter (its size), the packets and
    bytes its action counted, and the packets that matched as the kernel
    handed them over (`skbs`, where tc prints the filter's own counter).
    tc counts a segmentation batch as its packets."""
    out = {}
    for b in re.split(r"^(?=filter )", body, flags=re.M):
        size = re.search(r"pkt_len gt (\d+)", b)
        if not size:
            continue
        sent = re.search(r"Sent (\d+) bytes (\d+) pkt", b)
        hits = re.search(r"rule hit (\d+) success (\d+)", b)
        out[size[1]] = {"bytes": int(sent[1]) if sent else None,
                        "packets": int(sent[2]) if sent else None,
                        "skbs": int(hits[2]) if hits else None}
    if not out and body.strip():
        raise ValueError("no counting filter")
    return out


def diff(a, b):
    return None if a is None else a - (b or 0)


def net_delta(before, after):
    """What the network did between two readings, per link: the packets,
    bytes and drops of netem, of tbf and of clsact (every packet the link
    is given, before its qdisc), and how many more packets they held at
    the second reading than at the first (qlen; netem's includes tbf's);
    each counting filter's packets, bytes and batches; the link's packets
    and drops. Per node its UDP counters and IP's fragments; the kernel's
    input queues' drops. None where a reading is missing."""
    out = {}
    for k, v in after.items():
        b = before.get(k) or {}
        if not isinstance(v, dict):
            continue
        if k == "softnet":
            out[k] = {x: diff(v.get(x), b.get(x)) for x in ("dropped", "time_squeeze")}
            continue
        if k.endswith(" udp"):
            out[k] = {x: diff(v.get(x), b.get(x)) for x in UDP_FIELDS}
            continue
        if k.endswith(" ip"):
            out[k] = {x: diff(v.get(x), b.get(x)) for x in IP_FIELDS}
            continue
        q = None
        if v.get("qdiscs") is not None and b.get("qdiscs") is not None:
            q = {}
            for qd in v["qdiscs"]:
                if qd.get("kind") in ("clsact", "netem", "tbf"):
                    prev = next((p for p in b["qdiscs"]
                                 if p.get("kind") == qd.get("kind")
                                 and p.get("handle") == qd.get("handle")), {})
                    q[qd["kind"]] = {x: diff(qd.get(x), prev.get(x))
                                     for x in ("packets", "bytes", "drops", "qlen")}
        f = None
        if v.get("filters") is not None and b.get("filters") is not None:
            f = {size: {x: diff(c.get(x), (b["filters"].get(size) or {}).get(x))
                        for x in ("packets", "bytes", "skbs")}
                 for size, c in v["filters"].items()}
        link = None
        if v.get("link") and b.get("link"):
            link = {x: diff(v["link"].get(x), b["link"].get(x)) for x in v["link"]}
        out[k] = {"qdiscs": q, "filters": f,
                  "oversized": ((f or {}).get(FRAME) or {}).get("packets"),
                  "link": link}
        errors = {**(b.get("errors") or {}), **(v.get("errors") or {})}
        if errors:
            out[k]["errors"] = errors
    return out


def wraps(a):
    """The namespaces' prefixes: netns.sh's helper, which joins the
    namespace and runs the command as this user, as its own process."""
    for role, ns in NS.items():
        setattr(a, f"wrap_{role}",
                "" if LOOPBACK else f"{NSENTER} --net=/run/netns/{ns} --")
        setattr(a, f"{role}_ip", "127.0.0.1" if LOOPBACK else ADDR.get(role))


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
    a.cpus = os.environ.get("RC_CPUS") or f"0-{os.cpu_count() - 1}"
    wraps(a)
    todo = [k for c in mine for k in keys_of(c)]
    for row in sorted({k[1] for k in todo if k[0] == "vpn"}):
        attr = vc.NEW_ROWS.get(vc.base_row(row), (None,))[0]
        if attr and not getattr(a, attr):
            sys.exit(f"relay_compare: row {row} needs --{attr.replace('_', '-')}")
    # The VM's agent before anything else: a job whose kernel rows cannot
    # run stops here, before the check and the runs.
    agent, a.vm_agent = None, None
    if any(k[0] == "vpn" and vc.kernel_vm(k[1]) for k in todo):
        try:
            agent = start_vm_agent(a, out)
            probe_vm_agent(a, out)
        except (RuntimeError, OSError) as e:
            if agent:
                stop_vm_agent(agent)
            sys.exit(f"relay_compare: the job stops before measuring: {e}")
    try:
        measure_job(a, mine, todo, runs, duration, (rate, rtt, loss))
    finally:
        if agent:
            stop_vm_agent(agent)
    (out / "show-after.txt").write_text(netns("show", check=False).stdout)


def measure_job(a, mine, todo, runs, duration, shape):
    """The job's check, then its runs (run_job's part with the agent up)."""
    out = a.out
    rate, rtt, loss = shape
    (out / "shape.json").write_text(netns("shape", rate, rtt, loss).stdout)
    # The network's counters around the check: kernel TCP's batches at the
    # nodes' links and what reached the router.
    before = net_stats(out / "check-net-before.txt")
    chk = netns("check", rate, rtt, loss, str(out / "check"), check=False)
    after = net_stats(out / "check-net-after.txt")
    (out / "check-net.json").write_text(json.dumps(net_delta(before, after)) + "\n")
    (out / "check.json").write_text(chk.stdout or json.dumps(
        {"valid": False, "problems": [chk.stderr.strip()[-300:]]}))
    print(f"check: {chk.stdout.strip()}", file=sys.stderr, flush=True)
    (out / "show-before.txt").write_text(netns("show", check=False).stdout)
    a.duration = duration
    # The proposed row's budget per pair: the path's bytes, rate times
    # round trip plus the bottleneck's queue (one more). The old-tx row's
    # send buffer: one bandwidth-delay product.
    a.budget = kib(2 * bdp_bytes(rate, rtt))
    a.old_tx_buffer = kib(max(128 << 10, bdp_bytes(rate, rtt)))
    (out / "settings.json").write_text(json.dumps({
        "net": a.net, "cells": [c["text"] for c in mine], "runs": runs,
        "duration": duration, "budget": a.budget,
        "old_tx_buffer": a.old_tx_buffer, "old_udp_buffer": a.old_udp_buffer,
        "shipped_sets": vc.shipped_sets(),
        "shipped_014_sets": vc.shipped_sets(True, "0.14"),
        "proposed_sets": vc.proposed_sets(a.budget),
        "proposed_stock_sets": vc.proposed_stock_sets(a.budget),
        "standin_vm_sets": vc.vm_sets(False),
        "vm_agent": "fake (loopback)" if LOOPBACK else "kernel-agent"},
        indent=1) + "\n")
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


def start_vm_agent(a, out):
    """The VM's agent for the job, in the VM's namespace as this user:
    the shipped build's kernel-agent on netns.sh's TAP device, or on
    loopback ya-relay-measure's stand-in for it. Its socket in a short
    temporary directory (a Unix socket's path is short); a.vm_agent names
    it. The process and the directory, for the end of the job. The agent
    opens its device once at its start and exits if it cannot: then this
    raises, with the agent's log."""
    tmp = Path(tempfile.mkdtemp(prefix="rc-vm-"))
    sock, pid = tmp / "agent.sock", tmp / "agent.pid"
    if LOOPBACK:
        args = [a.ya_relay_measure, "fake-vm-agent"]
    else:
        args = [a.vm_agent_bin or a.shipped, "--threads", VM_AGENT_THREADS,
                "kernel-agent", "--device", VM_DEV]
    args += ["--socket", str(sock), "--pid-file", str(pid)]
    p = vc.Proc(vc.cmd(a, "vm", args), out / "vm-agent.out", out / "vm-agent.log")
    end = time.time() + 20
    while time.time() < end and not (sock.exists() and pid.exists()
                                     and pid.read_text().strip()):
        if p.p.poll() is not None:
            break
        time.sleep(0.1)
    if not sock.exists() or p.p.poll() is not None:
        code = p.p.poll()
        stop_vm_agent((p, tmp))
        log = (out / "vm-agent.log").read_text().strip()
        why = "it exited with status " + str(code) if code is not None \
            else "no socket within 20 s"
        raise RuntimeError(f"the VM's agent did not start ({why}); its log:\n{log[-2000:]}")
    a.vm_agent = str(sock)
    print(f"VM agent: pid {p.pid}, {' '.join(args[:2])}", file=sys.stderr, flush=True)
    return p, tmp


def stop_vm_agent(agent):
    proc, tmp = agent
    proc.stop()
    shutil.rmtree(tmp, ignore_errors=True)


# The VM's addresses as the rows' plans have them: ya-relay-measure's VM
# (rows old*) and smoltcp-experiments' router scenario, node 1 (shipped,
# proposed), both on the VM's device, at its MTU.
VM_PLAN_ADDRS = ("192.168.8.2", "10.99.0.2")
VM_MTU = 1220


def probe_vm_agent(a, out):
    """Asks the agent for its device as a row's listener does, once per
    address of VM_PLAN_ADDRS: a plan without connections, then the
    descriptor and Ready (the run then ends unstarted). The answers go to
    vm-agent-probe.json; an agent that refuses, or sends no descriptor,
    raises with its words."""
    answers = {}
    for addr in VM_PLAN_ADDRS:
        plan = {"Open": {
            "node": 1, "addr": addr, "mtu": VM_MTU, "conns": [],
            "verify": False, "stall": {"secs": 0, "nanos": 200_000_000},
            "cc": None, "nodelay": False,
            "sample": {"secs": 0, "nanos": 100_000_000}, "accept_any": True}}
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(20)
            try:
                s.connect(a.vm_agent)
                s.sendall(json.dumps(plan).encode() + b"\n")
                byte, anc, _, _ = s.recvmsg(1, socket.CMSG_SPACE(4))
                fds = array.array("i")
                for level, kind, data in anc:
                    if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
                        fds.frombytes(data[:len(data) - len(data) % fds.itemsize])
                for fd in fds:
                    os.close(fd)
                line = s.makefile("rb").readline()
            except OSError as e:
                raise RuntimeError(f"the VM's agent did not answer at {addr}: {e}")
        try:
            answer = json.loads(line)
        except ValueError:
            answer = {"Failed": f"no answer ({line[:200]!r})"}
        answers[addr] = answer
        if "Ready" not in answer or byte != b"F" or not fds:
            (out / "vm-agent-probe.json").write_text(json.dumps(answers) + "\n")
            why = answer.get("Failed") or answer
            raise RuntimeError(f"the VM's agent cannot serve a run at {addr}: {why}")
    (out / "vm-agent-probe.json").write_text(json.dumps(answers) + "\n")
    r = answers[VM_PLAN_ADDRS[0]]["Ready"]
    print(f"VM agent: device {r.get('device', '-')}, tap {r.get('tap')}, "
          f"mtu {r.get('mtu')}, link {json.dumps(r.get('link'))}",
          file=sys.stderr, flush=True)


# Linux's ipfrag_time for a new namespace (seconds), and a margin.
FRAG_WAIT_S = 32


def fragments_held(a):
    """Bytes of IP fragments the two nodes' kernels hold for reassembly
    (/proc/net/sockstat, which shows the reading process's namespace); None
    if it cannot be read."""
    held = 0
    for role in ("dialer", "listener"):
        cmd = [*getattr(a, f"wrap_{role}").split(), "cat", "/proc/net/sockstat"]
        r = subprocess.run(cmd, capture_output=True, text=True, check=False)
        m = re.search(r"^FRAG: inuse \d+ memory (\d+)", r.stdout, re.M)
        if not m:
            return None
        held += int(m[1])
    return held


def drain_fragments(a):
    """Wait until neither node holds fragments, at most FRAG_WAIT_S: what
    a run of row old-frag leaves behind times out (ipfrag_time) in its own
    counters, not in the next run's, and the next run starts with the
    reassembly memory empty. The seconds waited, and the bytes still held
    at the end (None if unreadable)."""
    t0 = time.time()
    while True:
        held = fragments_held(a)
        if not held or time.time() - t0 >= FRAG_WAIT_S:
            return round(time.time() - t0, 1), held
        time.sleep(1)


def one_run(a, key, i, net, rf):
    group, row, d, n = key
    rate, rtt, loss = net
    work = a.out / "work" / f"{group}-{row}-{d}-{n}-{i}"
    work.mkdir(parents=True, exist_ok=True)
    before = net_stats(work / "net-before.txt")
    t0 = time.time()
    try:
        if group == "bulk":
            v = run_bulk(a, row, n, work)
        elif vc.base_row(row).startswith("old"):
            v = vc.run_old(a, row, d, n, work)
        else:
            v = vc.run_new(a, row, d, n, work)
    except Exception as e:  # noqa: BLE001 - a failed run is a result
        v = {"complete": False, "error": f"driver: {e}"}
    if row == "old-frag":
        waited, held = drain_fragments(a)
        v["fragments_drained"] = {"waited_s": waited, "bytes_left": held}
    after = net_stats(work / "net-after.txt")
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
    why += network_problems(v.get("net_delta") or {}, loss)
    for x in v.get("pairs") or [v]:
        for side, c in (x.get("cpu") or {}).items():
            if (c or {}).get("busiest_thread", 0) > 0.9:
                why.append(f"CPU-bound: {side}'s busiest thread {c['busiest_thread']}")
    why += vm_problems(v)
    return why


def vm_problems(v):
    """A run whose VM is the kernel: what the agent's records say against
    it (rule 3 for the VM's device: a real VM's frames would not be
    dropped there; rule 4 for the agent's threads)."""
    if v.get("group") != "vpn" or not vc.kernel_vm(v.get("row", "")):
        return []
    k = vc.vm_facts(v)
    if k is None or k.get("counters") is None:
        return ["the VM agent's records are missing"]
    why = []
    tx, rx = k.get("tap_tx_dropped") or 0, k.get("tap_rx_dropped") or 0
    if not LOOPBACK and (k.get("tap_tx_dropped") is None
                         or k.get("tap_rx_dropped") is None):
        why.append("the VM's TAP device's drops not read")
    if tx or rx:
        why.append(f"the VM's TAP device dropped {tx} frames the VM sent "
                   f"(its queue to the listener full) and {rx} it was given")
    pump = (vc.vm_kernel(v) or {}).get("pump") or {}
    if pump.get("write_errors"):
        why.append(f"{pump['write_errors']} frames not written into the VM's device")
    if (k.get("agent_busiest") or 0) > 0.9:
        why.append(f"CPU-bound: the VM agent's busiest thread {k['agent_busiest']}")
    return why


def losses(nd, to, loss):
    """netem's random drops towards a node, from the packets' balance: what
    the link was given (clsact's count) less what left it (netem's), what
    tbf's queue dropped and what the two held at the second reading beyond
    the first (netem's qlen, which counts tbf's); how many the cell's loss
    explains; and netem's own drop count less tbf's (netem counts its
    child's drops as its own), a cross-check."""
    qd = (nd.get(SHAPED[to]) or {}).get("qdiscs") or {}
    cl, ne, tb = qd.get("clsact") or {}, qd.get("netem") or {}, qd.get("tbf") or {}
    if None in (cl.get("packets"), ne.get("packets"), tb.get("drops")):
        return None, None, None
    p = float(loss.rstrip("%")) / 100
    lost = cl["packets"] - ne["packets"] - tb["drops"] - (ne.get("qlen") or 0)
    counted = None if ne.get("drops") is None else ne["drops"] - tb["drops"]
    return lost, p * cl["packets"], counted


def outside_drops(nd):
    """Packets dropped neither by netem nor by tbf: by a veth when its peer
    did not take them (its transmit drops) or by the kernel's input queues
    (global); None if unread. (A link's receive drops also count packets
    of no protocol the namespace handles; they are kept, not counted. The
    VM's TAP device is not a link: the agent counts its drops for the run
    alone, vm_problems.)"""
    known = [v["link"]["tx_dropped"] for k, v in nd.items()
             if isinstance(v, dict) and not k.startswith(f"{NS['vm']} ")
             and (v.get("link") or {}).get("tx_dropped") is not None]
    soft = (nd.get("softnet") or {}).get("dropped")
    if soft is not None:
        known.append(soft)
    return sum(known) if known else None


def network_problems(nd, loss):
    """Validity rule 3: the router's filters there and at 0, netem's drops
    what the loss explains, nothing dropped outside the shaping."""
    why = []
    if LOOPBACK and not nd:
        return why
    over = [(nd.get(k) or {}).get("oversized") for k in ROUTER_LINKS]
    if any(o is None for o in over):
        why.append("packet sizes at the router not proven (no counting filter, "
                   "or its counters not read)")
    elif sum(over):
        why.append(f"{sum(over)} packets longer than the MTU reached the router's qdiscs")
    p = float(loss.rstrip("%")) / 100
    for to in SHAPED:
        lost, expect, _ = losses(nd, to, loss)
        if lost is None:
            why.append(f"the shaping towards the {to}: counters not read")
        # netem drops the cell's loss at random and nothing else (its limit
        # is never reached): within four standard deviations of the
        # binomial, either way.
        elif abs(lost - expect) > 4 * (expect * (1 - p)) ** 0.5 + 3:
            why.append(f"netem dropped {lost} towards the {to}, expected about {expect:.0f}")
    other = outside_drops(nd)
    if other is None:
        why.append("drops outside the shaping not read")
    elif other:
        why.append(f"{other} packets dropped outside the shaping "
                   "(a veth or the kernel's input queue)")
    return why


def raw_delta(before, after):
    """net_delta of the raw readings kept beside a run or a check, so that
    a merge reads them as this version does; None if one is missing."""
    try:
        return net_delta(parse_stats(before.read_text()), parse_stats(after.read_text()))
    except OSError:
        return None


def read_json(path, default):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return default


def merge(a):
    rows = []
    checks, check_nets, envs = {}, {}, {}
    for f in sorted(a.input.rglob("results.jsonl")):
        # A job's own directory (not an earlier merge's).
        if not (f.parent / "settings.json").exists():
            continue
        mine = [json.loads(x) for x in f.read_text().splitlines() if x.strip()]
        for v in mine:
            w = f.parent / "work" / (f"{v['group']}-{v['row']}-{v['direction_wanted']}-"
                                     f"{v['conns_wanted']}-{v['index']}")
            nd = raw_delta(w / "net-before.txt", w / "net-after.txt")
            if nd is not None:
                v["net_delta"] = nd
        rows += mine
        job = f.parent.name
        if (f.parent / "check.json").exists():
            checks[job] = read_json(f.parent / "check.json",
                                    {"valid": False, "problems": ["unreadable"]})
        check_nets[job] = (raw_delta(f.parent / "check-net-before.txt",
                                     f.parent / "check-net-after.txt")
                           or read_json(f.parent / "check-net.json", {}))
        envs[job] = read_json(f.parent / "environment.json", {})
    a.out.mkdir(parents=True, exist_ok=True)
    per_second(rows, a.out / "per-second.csv")
    keys = {}
    for v in rows:
        keys.setdefault((v["net"], tuple(v.get("key") or ())), []).append(v)
    # The shaping check and the network during it (validity rules 2 and 3).
    for job, ck in checks.items():
        if check_nets.get(job):
            ck["network"] = network_problems(check_nets[job], f"{ck.get('loss_pct', 0)}%")
    with open(a.out / "results.jsonl", "w") as f:
        for v in rows:
            v["invalid"] = validity(v, v.get("loss", "0%"))
            ck = checks.get(v["net"])
            if ck is not None and (not ck.get("valid") or ck.get("network")):
                v["invalid"].append("the shaping check did not pass")
            v["spread_over_20pct"] = spread_too_wide(
                keys[(v["net"], tuple(v.get("key") or ()))])
            f.write(json.dumps(v) + "\n")
    text = [f"# relay-compare: {len(rows)} runs", ""]
    nets = sorted({v["net"] for v in rows}, key=lambda n: (
        float(n.split("-")[2]), float(n.split("-")[0][:-4]),
        float(n.split("-")[1][:-2])))
    for n in nets:
        mine = [v for v in rows if v["net"] == n]
        job = n
        ck = checks.get(job) or {}
        env = envs.get(job) or {}
        text += [f"## {n}", ""]
        text.append(f"Runner: {env.get('cpu_model', '?')}, {env.get('cores', '?')} cores, "
                    f"socket buffers {env.get('socket_buffers', '?')}.")
        pm = ck.get("ping_ms") or {}
        text.append(
            f"Shaping check ({'valid' if ck.get('valid') else 'NOT VALID'}): "
            f"round trip median {pm.get('median')} ms (min {pm.get('min')}, mean "
            f"{pm.get('avg')}, max {pm.get('max')}, of {pm.get('replies')} replies; "
            f"the one before them, not counted: {pm.get('first')}); {check_rates(ck)}."
            + (f" Problems: {'; '.join(ck.get('problems') or [])}." if ck.get("problems") else "")
            + (f" The network during the check: {'; '.join(ck['network'])}."
               if ck.get("network") else ""))
        text.append("")
        text += check_batches(check_nets.get(job) or {}, ck)
        bulk = [v for v in mine if v.get("group") == "bulk"]
        if bulk:
            text += bulk_table(bulk, ck)
        vpn = [v for v in mine if v.get("group") == "vpn"]
        if vpn:
            md = vc.summary_text(vpn)
            text += [md, ""]
        text += network_table(mine)
        text += reassembly_table(vpn)
        text += batch_table(mine)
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


def fmt_mbit(x, key="bits_per_second"):
    b = (x or {}).get(key)
    return "-" if b is None else f"{b / 1e6:.1f} Mbit/s"


def check_rates(ck):
    """The check's rates as text: what the line carried (the gate) and
    kernel TCP beside it; the first set's checks had kernel TCP for 10 s
    as the gate."""
    if "line" not in ck:
        up, down = ck.get("up") or {}, ck.get("down") or {}
        return (f"kernel TCP (iperf3, Cubic, 10 s) up {fmt_mbit(up)}, down {fmt_mbit(down)} "
                f"({'a gate' if ck.get('gate') == 'rate' else 'a yardstick, loss cell'})")
    line, tcp = ck.get("line") or {}, ck.get("tcp") or {}
    return (f"the line (UDP offered at 110 % of the rate, 10 s; the gate) carried up "
            f"{fmt_mbit(line.get('up'))}, down {fmt_mbit(line.get('down'))}; kernel TCP "
            f"(iperf3, Cubic, 30 s, windows up to {ck.get('tcp_window_max', 0) >> 20} MiB) "
            f"up {fmt_mbit(tcp.get('up'))} (its last 20 s "
            f"{fmt_mbit(tcp.get('up'), 'late_bits_per_second')}), down "
            f"{fmt_mbit(tcp.get('down'))} (last 20 s "
            f"{fmt_mbit(tcp.get('down'), 'late_bits_per_second')})")


def bulk_table(vs, ck):
    """Per row and number of node pairs: the pairs' rates summed; answer
    times, CPU and drops of the pairs (median over pairs and runs)."""
    out = ["| row | pairs | runs | complete | steady MiB/s | request p50 ms | p99 ms | "
           "CPU s/GiB sender / receiver | socket drops | bottleneck drops |",
           "|---|---|---|---|---|---|---|---|---|---|"]
    tcp = (ck.get("tcp") or {}).get("up") or {}
    up = tcp.get("bits_per_second") or (ck.get("up") or {}).get("bits_per_second")
    if up:
        what = ("30 s; its last 20 s " + f"{tcp['late_bits_per_second'] / 8 / vc.MIB:.3g}"
                if tcp.get("late_bits_per_second") else "10 s")
        out.append(f"| kernel TCP, Cubic (iperf3, {what}; not a gate) | 1 | 1 | 1 | "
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


def row_keys(vs):
    """(group, row, direction, N) of the runs, in the tables' order."""
    order = {r: i for i, r in enumerate(BULK_ROWS)}
    return sorted({(v.get("group"), v["row"], v["direction_wanted"], v["conns_wanted"])
                   for v in vs},
                  key=lambda k: (k[0] != "bulk", k[2],
                                 order.get(k[1], vc.ROW_ORDER.get(k[1], 9)), k[3]))


def network_table(vs):
    """Per row, the network's drops per run (median and range): tbf's queue
    and netem's random losses towards the listener (the VM; upload's data)
    and towards the dialer (the requestor), and drops outside the shaping,
    which make a run not count."""
    out = ["| group | row | direction | N | bottleneck drops to listener / dialer | "
           "random losses to listener / dialer | expected | netem's count | "
           "dropped outside the shaping |",
           "|---|---|---|---|---|---|---|---|---|"]
    for g, r, d, n in row_keys(vs):
        mine = [v for v in vs if (v.get("group"), v["row"], v["direction_wanted"],
                                  v["conns_wanted"]) == (g, r, d, n)]
        nds = [v.get("net_delta") or {} for v in mine]
        loss = mine[0].get("loss", "0%")

        def col(to, i):
            return vc.fmt([losses(x, to, loss)[i] for x in nds])

        out.append(
            f"| {g} | {r} | {d} | {n} | {vc.fmt([tbf_drops(v, 'to-l') for v in mine])} / "
            f"{vc.fmt([tbf_drops(v, 'to-d') for v in mine])} | "
            f"{col('listener', 0)} / {col('dialer', 0)} | "
            f"{col('listener', 1)} / {col('dialer', 1)} | "
            f"{col('listener', 2)} / {col('dialer', 2)} | "
            f"{vc.fmt([outside_drops(x) for x in nds])} |")
    return out + [""]


def reassembly_table(vs):
    """Per VPN row, IP fragments at the listener (the VM's side) and the
    dialer (the requestor's): fragments the node's kernel made of its
    datagrams, datagrams reassembled, reassemblies that failed other than
    by timing out (a fragment refused, mostly for want of memory) and that
    timed out."""
    if not vs:
        return []
    out = ["IP fragments per run (a real VM's frames are one IP packet each; "
           "in row old-frag, frames of 1400 bytes travel as two fragments; a "
           "node keeps at most 4 MiB of fragments, each for at most 30 s; a "
           "run of old-frag ends when neither node holds any, at most 32 s "
           "after its traffic, so that its time-outs are its own):", "",
           "| row | direction | N | fragments made at listener / dialer | "
           "reassembled | failed, not timed out | timed out |",
           "|---|---|---|---|---|---|---|"]

    def ip(v, ns, f):
        return ((v.get("net_delta") or {}).get(f"{ns} ip") or {}).get(f)

    def refused(v, ns):
        a, b = ip(v, ns, "ReasmFails"), ip(v, ns, "ReasmTimeout")
        return None if None in (a, b) else a - b

    for _, r, d, n in row_keys(vs):
        mine = [v for v in vs if (v["row"], v["direction_wanted"], v["conns_wanted"]) == (r, d, n)]

        def both(f):
            return " / ".join(vc.fmt([f(v, ns) for v in mine]) for ns in ("rc-l", "rc-d"))

        out.append(f"| {r} | {d} | {n} | {both(lambda v, ns: ip(v, ns, 'FragCreates'))} | "
                   f"{both(lambda v, ns: ip(v, ns, 'ReasmOKs'))} | "
                   f"{both(refused)} | {both(lambda v, ns: ip(v, ns, 'ReasmTimeout'))} |")
    return out + [""]


def batched(nd, side, size):
    """At a node's link (no qdisc there): the share of the frames it sent
    that left the node's stack in batches longer than SIZE bytes, %."""
    x = nd.get(NODE_LINKS[side]) or {}
    c = ((x.get("filters") or {}).get(size) or {}).get("packets")
    sent = (x.get("link") or {}).get("tx_packets")
    if c is None or not sent:
        return None
    return 100.0 * c / sent


def batch_size(nd, side):
    """The mean batch at a node's link: packets per batch longer than a
    frame, where tc prints the filter's own count."""
    c = ((nd.get(NODE_LINKS[side]) or {}).get("filters") or {}).get(FRAME) or {}
    return c["packets"] / c["skbs"] if c.get("skbs") and c.get("packets") is not None else None


def router_oversized(nd):
    over = [(nd.get(k) or {}).get("oversized") for k in ROUTER_LINKS]
    return None if any(o is None for o in over) else sum(over)


def batches_cells(nd_list):
    """The cells of one row of the batch tables."""
    cells = []
    for side in ("dialer", "listener"):
        cells.append(" / ".join(vc.fmt([batched(x, side, s) for x in nd_list], 2)
                                for s in SIZES))
        cells.append(vc.fmt([batch_size(x, side) for x in nd_list], 2))
    cells.append(vc.fmt([router_oversized(x) for x in nd_list]))
    return cells


BATCH_HEAD = (f"dialer's link: % of frames sent in batches over {' / '.join(SIZES)} "
              "bytes | mean batch | listener's link: % | mean batch | "
              f"router: packets over {FRAME} bytes |")


def check_batches(nd, ck):
    """Kernel TCP's batches during the shaping check (iperf3 upload from the
    dialer, download from the listener)."""
    if not nd:
        return []
    return ["Packet sizes during the check (segmentation batches leave a "
            "node's stack whole and are split on the way into its link, "
            "which has no qdisc; the router, where the shaping is, must see "
            "none):", "",
            "| traffic | " + BATCH_HEAD, "|---|---|---|---|---|---|",
            "| ping and kernel TCP | " + " | ".join(batches_cells([nd])) + " |", ""]


def batch_table(vs):
    out = ["Packet sizes per row (as in the check):", "",
           "| group | row | direction | N | " + BATCH_HEAD,
           "|---|---|---|---|---|---|---|---|---|"]
    for g, r, d, n in row_keys(vs):
        nds = [v.get("net_delta") or {} for v in vs
               if (v.get("group"), v["row"], v["direction_wanted"], v["conns_wanted"])
               == (g, r, d, n)]
        out.append(f"| {g} | {r} | {d} | {n} | " + " | ".join(batches_cells(nds)) + " |")
    return out + [""]


def per_second(vs, path):
    """Every VPN connection's bytes per second at the receiving
    application, one line per second (runs as results.jsonl has them)."""
    with open(path, "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["net", "row", "direction", "conns", "run", "conn", "second", "bytes"])
        for v in vs:
            if v.get("group") != "vpn":
                continue
            for c in v.get("conns") or []:
                for t, b in enumerate(c.get("per_second") or []):
                    w.writerow([v["net"], v["row"], v["direction_wanted"], v["conns_wanted"],
                                v["index"], c.get("index"), t, b])


def environment(a):
    model = "?"
    for line in Path("/proc/cpuinfo").read_text().splitlines():
        if line.startswith("model name"):
            model = line.split(":", 1)[1].strip()
            break
    env = {"cpu_model": model, "cores": os.cpu_count(),
           "kernel": os.uname().release,
           "socket_buffers": os.environ.get("RC_SOCKET_BUFFERS", "stock")}
    # As the listener's namespace (the VM's side) sees them: the socket
    # buffer limits (netns.sh up set them), IP's reassembly limits and
    # kernel TCP's windows (before the check raises them). The kernel keeps
    # some per namespace and some globally, depending on its version: the
    # namespace's value if it has one, else the root's.
    # The VM's namespace: its TCP's settings (the agent records them with
    # every run too).
    node = ("core/rmem_max", "core/wmem_max", "core/rmem_default",
            "core/wmem_default", "ipv4/ipfrag_high_thresh",
            "ipv4/ipfrag_low_thresh", "ipv4/ipfrag_time", "ipv4/tcp_rmem",
            "ipv4/tcp_wmem")
    vm = ("ipv4/tcp_congestion_control", "ipv4/tcp_sack", "ipv4/tcp_dsack",
          "ipv4/tcp_recovery", "ipv4/tcp_early_retrans", "ipv4/tcp_frto",
          "ipv4/tcp_timestamps", "ipv4/tcp_no_metrics_save",
          "ipv4/tcp_rmem", "ipv4/tcp_wmem", "core/default_qdisc")
    for prefix, ns, keys in (("net", "rc-l", node), ("vm.net", NS["vm"], vm)):
        for k in keys:
            path = f"/proc/sys/net/{k}"
            enter = [] if LOOPBACK else [NSENTER, f"--net=/run/netns/{ns}", "--"]
            try:
                r = subprocess.run(enter + ["cat", path], capture_output=True,
                                   text=True)
                value, where = " ".join(r.stdout.split()), "node"
            except OSError:
                value = ""
            if not value:
                try:
                    value = " ".join(Path(path).read_text().split())
                except OSError:
                    value = "?"
                where = "global"
            env[f"{prefix}.{k.replace('/', '.')}"] = f"{value} ({where})"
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
    r.add_argument("--shipped-014",
                   help="smoltcp-experiments as the lock file pins it, built "
                   "with smoltcp's assembler-max-segment-count-32 (row "
                   "shipped-014)")
    r.add_argument("--proposed-stock",
                   help="smoltcp-experiments' measurement build `stock` "
                   "(row proposed-stock)")
    r.add_argument("--port-base", type=int, default=47470)
    r.add_argument("--vm-agent-bin",
                   help="the VM agent's binary, smoltcp-experiments with "
                   "the kernel feature (default: --shipped)")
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
