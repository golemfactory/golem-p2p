#!/usr/bin/env python3
"""Memory per connection against throughput: the driver of
.github/workflows/memory-tuning.yml (docs/memory-tuning.md).

A requestor (`smoltcp-experiments mem-run`: one golem-p2p endpoint,
smoltcp 0.14.0 as released, the VPN's packets in QUIC datagrams) and one
provider (`smoltcp-experiments mem-host`) whose VM is Linux: the kernel's
TCP in the VM's namespace behind a TAP device of the VM's MTU (1220),
held by the binary's kernel agent. The network is that of
harness/relay-test/netns.sh, called unchanged (the requestor in rc-d, the
provider in rc-l, the VM in rc-v), and relay_compare.py's helpers do what
they do there: the VM's agent and its probe, the network's counters
around every run, and the validity rules that apply.

A cell is one setting (the requestor's buffers, `SETTINGS`) on one
network (rate/round trip/loss). Its run: the QUIC connection, a TCP
connection for requests (idle 3 s, then 1 KiB answered with 4 KiB every
second to the end), then a bulk upload and, 2 s after it, a bulk download
on new TCP connections, each `bulk_s` seconds, then 3 s of requests only.

Commands:

  plan  --preset P [overrides] [--github-output FILE]
        the preset's jobs (smoke: one job; grid: one per network), with
        runs and minutes
  run   --preset P [overrides] --job ID --bin B --out DIR
        one job: the VM's agent, then per network the shaping and its
        check, then the cells; a run that does not count, or misses the
        criterion, runs once more (both kept); DIR/results.jsonl
  merge --in DIR... --out DIR
        summary.md (the grid as tables), runs.jsonl and runs.csv (one flat
        row per run), records.jsonl (every run's full record)

Environment: RC_NSENTER (netns.sh's helper), MT_REQUESTOR_CPUS and
MT_PROVIDER_CPUS (taskset lists for the requestor, and for the provider
and the VM's agent; default all cores).
"""

import argparse
import csv
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT / "harness" / "relay-test"))
import relay_compare as rc  # noqa: E402
import vpn_compare as vc  # noqa: E402  (relay_compare put it on the path)

ROLE = {"requestor": "dialer", "provider": "listener"}

KiB, MiB = 1024, 1 << 20
# The datagram carrier's IP MTU at QUIC's initial path MTU (1161) less the
# IP and TCP headers: the MSS of both ends (the VM's is clamped to it).
MSS = 1121
# Bytes on the shaped line per full segment: the IP packet (MSS + 40) in a
# QUIC datagram (short header, datagram frame, AEAD tag: about 25 bytes),
# UDP, IP and Ethernet headers. tbf counts the frame.
WIRE_PER_SEGMENT = MSS + 40 + 25 + 8 + 20 + 14

# The requestor on the datagram carrier with smoltcp as released: smoltcp
# 0.14 without congestion control of its own (QUIC's Cubic paces), Nagle
# off, delayed ACK 40 ms, the interface's MTU lowered to the largest
# datagram (1161), as relay-compare's rows on the datagram carrier.
BASE = ['carrier.kind="datagram"', "tcp.stack=0.14", "tcp.cc=none",
        "tcp.mtu=1386", "tcp.nagle=false", "tcp.ack-delay=40ms"]

QUIC_DEFAULT = {"datagram_send": MiB, "datagram_receive": 1_250_000,
                "stream_window": 1_250_000, "conn_window": None,
                "send_window": 10_000_000, "queue": 256 * KiB}


def clamp(v, lo, hi):
    return max(lo, min(hi, v))


def matched(r):
    """The QUIC buffers and windows and the carrier's queue that go with
    TCP buffers of `r` bytes: about one TCP window each, within a floor
    that keeps a few datagrams and golem-p2p's defaults above. Not the
    datagram receive buffer, which stays at golem-p2p's default: it is a
    limit, not an allocation, what it holds is bounded by the TCP windows
    of the peer's connections (a window of R bytes is about 1.04 R in
    datagrams), and when it is full QUIC drops what arrives, a TCP segment
    lost with each (golem-p2p tuning.rs). The knob 256k-drecv-16k shows a
    small one."""
    w = clamp(r, 64 * KiB, 1_250_000)
    return {"datagram_send": clamp(r, 16 * KiB, MiB),
            "datagram_receive": QUIC_DEFAULT["datagram_receive"],
            "stream_window": w, "conn_window": 2 * w,
            "send_window": clamp(2 * r, 128 * KiB, 10_000_000),
            "queue": clamp(r, 16 * KiB, 256 * KiB)}


def quic_sets(q):
    s = [f"quic.datagram-send-buffer={q['datagram_send']}",
         f"quic.datagram-receive-buffer={q['datagram_receive']}",
         f"quic.stream-window={q['stream_window']}",
         f"quic.send-window={q['send_window']}",
         # The carrier's queue takes a unit (bytes, packets or time).
         f"carrier.queue={q['queue'] // KiB}KiB"]
    if q["conn_window"]:
        s.append(f"quic.conn-window={q['conn_window']}")
    return s


def own(rx, tx, q):
    return {"sets": BASE + ['tcp.buffers="own"', f"tcp.buffer={max(rx, tx)}",
                            f"tcp.rx-buffer={rx}", f"tcp.tx-buffer={tx}"] + quic_sets(q),
            "rx": rx, "tx": tx, "quic": q}


LADDER = [("1seg", MSS), ("2seg", 2 * MSS), ("8k", 8 * KiB), ("16k", 16 * KiB),
          ("32k", 32 * KiB), ("64k", 64 * KiB), ("128k", 128 * KiB),
          ("256k", 256 * KiB), ("512k", 512 * KiB), ("1m", MiB), ("2m", 2 * MiB),
          ("4m", 4 * MiB), ("8m", 8 * MiB)]
# The grid's rungs: 512 KiB to 8 MiB for each of a socket's two buffers
# (1 to 16 MiB a connection).
GRID = ["512k", "1m", "2m", "4m", "8m"]

SETTINGS = {name: own(r, r, matched(r)) for name, r in LADDER}
# yagna's buffer sizes on the datagram carrier: 4 MiB receive buffers, a
# send budget of 512 KiB per peer (every socket's send buffer that size,
# their data together within it), QUIC and the carrier at their defaults.
SETTINGS["yagna"] = {
    "sets": BASE + ['tcp.buffers="shared-send"', "tcp.budget=512KiB",
                    f"tcp.rx-buffer={4 * MiB}"],
    "rx": 4 * MiB, "tx": 512 * KiB, "quic": dict(QUIC_DEFAULT)}
# Knobs, each changed alone from 256k (input `settings`; in no preset).
_k = 256 * KiB
SETTINGS["256k-quic-default"] = own(_k, _k, dict(QUIC_DEFAULT))
SETTINGS["256k-dsend-16k"] = own(_k, _k, {**matched(_k), "datagram_send": 16 * KiB})
SETTINGS["256k-drecv-16k"] = own(_k, _k, {**matched(_k), "datagram_receive": 16 * KiB})
SETTINGS["256k-queue-4k"] = own(_k, _k, {**matched(_k), "queue": 4 * KiB})
SETTINGS["256k-tx-16k"] = own(_k, 16 * KiB, matched(_k))

# The grid's rungs with smoltcp's own congestion control on (Cubic or
# Reno, as released): the one change from the rung.
TCP_CC = [f"{r}-{cc}" for cc in ("cubic", "reno") for r in GRID]
for _cc in ("cubic", "reno"):
    for _r in GRID:
        SETTINGS[f"{_r}-{_cc}"] = {**SETTINGS[_r],
                                   "sets": SETTINGS[_r]["sets"] + [f"tcp.cc={_cc}"]}

# yagna's sizes with smoltcp's Cubic on.
SETTINGS["yagna-cubic"] = {**SETTINGS["yagna"],
                           "sets": SETTINGS["yagna"]["sets"] + ["tcp.cc=cubic"]}
TCP_CC.append("yagna-cubic")

# yagna's sizes with the requestor's carrier pacing what it hands to QUIC
# (`carrier.pace`): at QUIC's window per round trip, the round trip at
# least 0, 10 or 20 ms, a credit of two datagrams (the default).
PACE = []
for _floor in (0, 10, 20):
    SETTINGS[f"yagna-pace{_floor}"] = {
        **SETTINGS["yagna"],
        "sets": SETTINGS["yagna"]["sets"] + ["carrier.pace=true",
                                             f"carrier.pace-floor={_floor}ms"]}
    PACE.append(f"yagna-pace{_floor}")

# Several connections to the provider at once in each bulk phase (`conns`:
# mem-run's --bulk-conns): each its own receive buffer of 1 MiB, all of
# them within one send budget of 1 MiB.
# `rx512k-xN`: the same with receive buffers of 512 KiB (the sizes chosen
# for the VPN: 512 KiB to receive, a send budget of 1 MiB).
# `rx200k-tx400k-xN`: receive buffers of 200 KiB, a send budget of 400 KiB.
CONNS, CONNS_512K, CONNS_200K = [], [], []
for _name, _rx, _tx, _list in (("1m", MiB, MiB, CONNS),
                               ("rx512k", 512 * KiB, MiB, CONNS_512K),
                               ("rx200k-tx400k", 200 * KiB, 400 * KiB, CONNS_200K)):
    for _n in (1, 2, 4, 8, 16):
        SETTINGS[f"{_name}-x{_n}"] = {
            "sets": BASE + ['tcp.buffers="shared-send"', f"tcp.budget={_tx // KiB}KiB",
                            f"tcp.rx-buffer={_rx}"],
            "rx": _rx, "tx": _tx, "quic": dict(QUIC_DEFAULT), "conns": _n}
        _list.append(f"{_name}-x{_n}")

LADDER_NAMES = [n for n, _ in LADDER] + ["yagna"]
KNOBS = ["256k-quic-default", "256k-dsend-16k", "256k-drecv-16k", "256k-queue-4k",
         "256k-tx-16k"] + TCP_CC + PACE + CONNS + CONNS_512K + CONNS_200K
NETS = [f"100mbit/{r}ms/0%" for r in (0, 5, 20, 36, 90, 150, 300)]
# Lines as devices make them: the queue holds at least 1000 frames (a
# network card's default), so a short line delays a burst and does not
# drop it. A local network, a nearby node, the grid's longer round trips,
# and a poor wireless link: slower, a longer round trip, without and with
# a little loss.
REAL = [f"100mbit/{r}ms/0%/q1000" for r in (0, 5, 20, 36, 90, 150, 300)] + [
    "20mbit/40ms/0%/q1000", "20mbit/40ms/0.1%/q1000"]

PRESETS = {
    # Proves every part: two settings (the smallest that holds a segment
    # in flight and one more, and yagna's sizes) on two networks, in one
    # job, 5 s transfers.
    "smoke": {"settings": ["2seg", "yagna"],
              "nets": ["100mbit/5ms/0%", "100mbit/150ms/0%"],
              "bulk_s": 5, "job_per_net": False},
    # The grid: its rungs on seven round trips at 100 Mbit/s, one job per
    # network, 30 s each way. At 0 ms the line has no delay and its queue
    # is the shaper's least, two frames.
    "grid": {"settings": GRID, "nets": NETS, "bulk_s": 30, "job_per_net": True},
    # The grid with smoltcp's congestion control on: Cubic and Reno.
    "grid-cc": {"settings": [n for n in TCP_CC if n != "yagna-cubic"], "nets": NETS,
                "bulk_s": 30, "job_per_net": True},
    # yagna's sizes on the lines with a device's queue (`REAL`), smoltcp's
    # congestion control off.
    "real": {"settings": ["yagna"], "nets": REAL, "bulk_s": 30, "job_per_net": True},
    # The grid's buffer sizes on those lines.
    "grid-real": {"settings": GRID, "nets": REAL, "bulk_s": 30, "job_per_net": True},
    # 1, 2, 4, 8 and 16 connections at once on those lines: receive
    # buffers of 1 MiB each, one send budget of 1 MiB.
    "conns": {"settings": CONNS, "nets": REAL, "bulk_s": 30, "job_per_net": True},
    # The same with receive buffers of 512 KiB each.
    "conns-512k": {"settings": CONNS_512K, "nets": REAL, "bulk_s": 30,
                   "job_per_net": True},
    # The same with 200 KiB to receive each and a send budget of 400 KiB.
    "conns-200k": {"settings": CONNS_200K, "nets": REAL, "bulk_s": 30,
                   "job_per_net": True},
    # yagna's sizes (4 MiB to receive, a send budget of 512 KiB) with
    # smoltcp's congestion control off and with its Cubic on.
    "yagna-cc": {"settings": ["yagna", "yagna-cubic"], "nets": NETS, "bulk_s": 30,
                 "job_per_net": True},
}

# The run around the transfers: idle, requests only, upload, gap,
# download, requests only (seconds).
IDLE_S, LIGHT_S, GAP_S, TAIL_S = 3, 2, 2, 3
# Requests: 1 KiB answered with 4 KiB, once a second.
EVERY, REQUEST, RESPONSE = "1s", "1KiB", "4KiB"
# Seconds a run takes beyond its phases: the processes, the steps the
# requestor reads before and after (5.5 s), the network's counters.
RUN_OVERHEAD_S = 12
# Seconds of a network's shaping and check (netns.sh check: pings, iperf3
# UDP 10 s and TCP 30 s each way), and of a job's own steps (checkout,
# artifact, tools, namespaces, upload).
CHECK_S, JOB_S = 100, 180
# The busiest thread's share of a core above which a run measures the
# runner, not the network (relay-compare's rule 4).
BUSY = 0.9


def net_id(net):
    return net.replace("/", "-").replace("%", "pct").replace(".", "_")


def parse_net(net):
    """RATE/RTT/LOSS or RATE/RTT/LOSS/qN (the line's queue holds at least
    N frames; without it netns.sh's own least, 2): rate, round trip, loss
    and N."""
    rate, rtt, loss, *q = net.split("/")
    return rate, rtt, loss, int(q[0][1:]) if q else None


def jobs_of(a):
    """The preset with the overrides, as jobs: [(id, {nets, settings,
    bulk_s})]."""
    p = dict(PRESETS[a.preset])
    if a.settings:
        p["settings"] = [s.strip() for s in a.settings.split(",") if s.strip()]
    if a.nets:
        p["nets"] = a.nets.split()
    if a.duration:
        p["bulk_s"] = int(a.duration)
    for s in p["settings"]:
        if s not in SETTINGS:
            sys.exit(f"unknown setting {s!r}; known: {', '.join(SETTINGS)}")
    for n in p["nets"]:
        parts = n.split("/")
        if len(parts) not in (3, 4) or not parts[0].endswith("mbit") \
                or not parts[1].endswith("ms") or not parts[2].endswith("%") \
                or (len(parts) == 4 and not re.fullmatch(r"q[0-9]+", parts[3])):
            sys.exit("a network is RATE/RTT/LOSS or RATE/RTT/LOSS/qFRAMES, e.g. "
                     f"100mbit/36ms/0% or 100mbit/0ms/0%/q1000, not {n!r}")
    job = {"settings": p["settings"], "bulk_s": p["bulk_s"]}
    if p["job_per_net"]:
        return [(f"{a.preset}-{net_id(n)}", {**job, "nets": [n]}) for n in p["nets"]]
    return [(a.preset, {**job, "nets": p["nets"]})]


def run_seconds(bulk_s):
    return IDLE_S + LIGHT_S + 2 * bulk_s + GAP_S + TAIL_S + RUN_OVERHEAD_S


def plan(a):
    jobs = jobs_of(a)
    lines = ["| job | networks | settings | runs | minutes (estimate) | at most, every run twice |",
             "|---|---|---|---|---|---|"]
    runs = total = most = 0
    for j, d in jobs:
        n = len(d["nets"]) * len(d["settings"])
        cells_s = n * run_seconds(d["bulk_s"])
        m = (cells_s + len(d["nets"]) * CHECK_S + JOB_S) / 60
        runs += n
        total += m
        most += m + cells_s / 60
        lines.append(f"| {j} | {' '.join(d['nets'])} | {', '.join(d['settings'])} | {n} | "
                     f"{m:.0f} | {m + cells_s / 60:.0f} |")
    wall = max((len(d["nets"]) * len(d["settings"]) * run_seconds(d["bulk_s"])
                + len(d["nets"]) * CHECK_S + JOB_S) / 60 for _, d in jobs)
    lines += ["", f"Preset `{a.preset}`: {len(jobs)} measuring job{'s' * (len(jobs) != 1)}, {runs} runs (at most "
              f"{2 * runs} with the re-run rule), about {total:.0f} runner minutes of measuring "
              f"jobs (at most {most:.0f}); wall time about {wall:.0f} minutes for the longest "
              "job, plus the build (about 10 minutes without cargo's cache) and a minute "
              "each for plan and merge."]
    print("\n".join(lines))
    if a.github_output:
        with open(a.github_output, "a") as f:
            f.write(f"jobs={json.dumps([j for j, _ in jobs])}\n")


# --- one job -----------------------------------------------------------


def wrap(role):
    """A role's command prefix: netns.sh's helper into its namespace, and
    the cores."""
    ns = rc.NS[ROLE[role]]
    cpus = os.environ.get("MT_REQUESTOR_CPUS" if role == "requestor" else "MT_PROVIDER_CPUS")
    return [rc.NSENTER, f"--net=/run/netns/{ns}", "--"] + (["taskset", "-c", cpus] if cpus else [])


def last_json(path):
    try:
        lines = Path(path).read_text().splitlines()
    except OSError:
        return None
    for line in reversed(lines):
        line = line.strip()
        if line.startswith("{"):
            try:
                return json.loads(line)
            except ValueError:
                return None
    return None


def stop(p, wait=10):
    if p.poll() is None:
        p.send_signal(signal.SIGTERM)
        try:
            p.wait(wait)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()


def run_once(a, setting, net, bulk_s, work):
    """One run: the provider (its VM the kernel's, through the agent), the
    requestor, its record (or one that says why there is none)."""
    work.mkdir(parents=True, exist_ok=True)
    sets = SETTINGS[setting]["sets"] + vc.vm_sets(True)
    args = [a.bin, "mem-run", "--hosts", str(work / "hosts.jsonl"), "--peers", "1",
            "--bind", f"{rc.ADDR['dialer']}:0",
            "--idle", f"{IDLE_S}s", "--light", f"{LIGHT_S}s",
            "--bulk", f"upload:{bulk_s}s,download:{bulk_s}s", "--gap", f"{GAP_S}s",
            "--bulk-conns", str(SETTINGS[setting].get("conns", 1)),
            "--tail", f"{TAIL_S}s",
            "--every", EVERY, "--request", REQUEST, "--response", RESPONSE,
            "--label", f"{net} {setting}"]
    for x in sets:
        args += ["--set", x]
    host_args = wrap("provider") + [a.bin, "--threads", "2", "mem-host", "--endpoints", "1",
                                    "--bind", rc.ADDR["listener"], "--kernel-agent", a.vm_agent]
    started = time.time()
    code, host = None, None
    with open(work / "host.out", "w") as ho, open(work / "host.log", "w") as he:
        try:
            host = subprocess.Popen(host_args, stdout=ho, stderr=he, text=True)
            # Its ready line, whole (it ends with a newline).
            end = time.time() + 30
            while time.time() < end and host.poll() is None \
                    and "\n" not in (work / "host.out").read_text():
                time.sleep(0.1)
            ready = (work / "host.out").read_text()
            if "\n" not in ready:
                code = f"no provider (exit {host.poll()})"
            else:
                (work / "hosts.jsonl").write_text(ready.splitlines()[0] + "\n")
                cmd = wrap("requestor") + args
                (work / "requestor.cmd").write_text(shlex.join(cmd) + "\n")
                with open(work / "requestor.out", "w") as o, \
                        open(work / "requestor.log", "w") as e:
                    p = subprocess.Popen(cmd, stdout=o, stderr=e, text=True)
                    try:
                        code = p.wait(run_seconds(bulk_s) + 240)
                    except subprocess.TimeoutExpired:
                        stop(p)
                        code = "timeout"
        finally:
            if host is not None:
                stop(host)
    rec = last_json(work / "requestor.out")
    if rec is None:
        tail = ""
        for f in ("requestor.log", "host.log"):
            try:
                tail += f" {f}: " + (work / f).read_text()[-400:]
            except OSError:
                pass
        rec = {"kind": "mem-run", "ok": False, "complete": False,
               "error": f"no record (exit {code}):{tail}"}
    rec["exit"] = code
    rec["wall_s"] = round(time.time() - started, 1)
    return rec


def vm_facts(rec):
    """The VM's facts of a run (vpn_compare.vm_facts on the provider's
    records), or None."""
    prov = (rec.get("providers") or [{}])[0]
    k = (prov.get("outcome") or {}).get("kernel")
    if not k:
        return None
    return vc.vm_facts({"router": {"listener": {"kernel": k}},
                        "conns": (prov.get("outcome") or {}).get("conns") or []})


def problems_of(rec, loss):
    """Why a run does not count (relay-compare's rules where they apply):
    its path direct at the start and the end (1; a run that did not finish
    in time is the stack's result and misses the criterion); nothing dropped outside the shaping
    and netem's drops as the loss explains (3, the network's counters
    around the run), nor by the VM's device or on the way into it; no
    busiest thread above BUSY of a core (4: the requestor in each phase,
    the provider over the run, the VM's agent); and this tool's own: its
    allocator's self-check, the provider's answer, a kernel VM. Rule 2
    (the network's check) marks the job's runs in run_job."""
    why = []
    if rec.get("error"):
        return [rec["error"][:400]]
    if (rec.get("requestor") or {}).get("paths_not_direct_at_end"):
        why.append("a path was not direct at the end")
    if not (rec.get("allocator_check") or {}).get("ok"):
        why.append("the counting allocator's check failed")
    why += rc.network_problems(rec.get("net_delta") or {}, loss)
    for p in rec.get("phase_records") or []:
        b = (p.get("cpu") or {}).get("busiest_thread") or 0
        if b > BUSY and (p.get("cpu") or {}).get("wall_s", 0) >= 1:
            why.append(f"CPU-bound: the requestor's busiest thread {b} in {p['name']}")
    provs = rec.get("providers") or []
    if not provs:
        why.append("no provider's result")
    for p in provs:
        if p.get("error"):
            why.append(f"provider: {str(p['error'])[:200]}")
        # The VM's agent failing is the test bed's failure; the carrier's (a
        # QUIC connection lost) is the stack's, and misses the criterion.
        err = str((p.get("outcome") or {}).get("error") or "")
        if "agent" in err:
            why.append(f"the provider's VM: {err[:200]}")
        b = (p.get("cpu") or {}).get("busiest_thread") or 0
        if b > BUSY:
            why.append(f"CPU-bound: the provider's busiest thread {b}")
    if (rec.get("settings") or {}).get("provider_vm") != "kernel":
        why.append("the VM is not the kernel's TCP")
    k = vm_facts(rec)
    if k is None or k.get("counters") is None:
        why.append("the VM agent's records are missing")
    else:
        tx, rx = k.get("tap_tx_dropped"), k.get("tap_rx_dropped")
        if tx is None or rx is None:
            why.append("the VM's TAP device's drops not read")
        elif tx or rx:
            why.append(f"the VM's TAP device dropped {tx} frames the VM sent and {rx} it was given")
        pump = ((((provs or [{}])[0].get("outcome") or {}).get("kernel") or {})
                .get("pump") or {})
        if pump.get("write_errors"):
            why.append(f"{pump['write_errors']} frames not written into the VM's device")
        if (k.get("agent_busiest") or 0) > BUSY:
            why.append(f"CPU-bound: the VM agent's busiest thread {k['agent_busiest']}")
    return why


def run_cell(a, setting, net, bulk_s, out, rf, check_valid):
    """A cell: one run, and one more if it does not count or misses the
    criterion (both kept; not when the network's check failed: that does
    not change)."""
    rate, rtt, loss, qmin = parse_net(net)
    for attempt in (1, 2):
        work = out / "work" / f"{net_id(net)}-{setting}-{attempt}"
        work.mkdir(parents=True, exist_ok=True)
        before = rc.net_stats(work / "net-before.txt")
        rec = run_once(a, setting, net, bulk_s, work)
        after = rc.net_stats(work / "net-after.txt")
        rec["net_delta"] = rc.net_delta(before, after)
        why = problems_of(rec, loss)
        if not check_valid:
            why.append("the network's check failed")
        rec.update({"job": a.job, "net": net, "rate": rate, "rtt": rtt, "loss": loss,
                    "queue_min_frames": qmin,
                    "setting": setting, "bulk_s": bulk_s, "attempt": attempt,
                    "valid": not why, "problems": why, "vm": vm_facts(rec),
                    "setting_detail": {k: v for k, v in SETTINGS[setting].items()
                                       if k != "sets"}})
        rf.write(json.dumps(rec) + "\n")
        rf.flush()
        print(f"{net} {setting} attempt {attempt}: valid={not why} ok={rec.get('ok')} "
              f"{'; '.join(why)[:300]}", file=sys.stderr, flush=True)
        if (not why and rec.get("ok")) or not check_valid:
            return


def run_job(a):
    jobs = dict(jobs_of(a))
    if a.job not in jobs:
        sys.exit(f"no job {a.job}; the preset's: {', '.join(jobs)}")
    job = jobs[a.job]
    out = a.out
    out.mkdir(parents=True, exist_ok=True)
    (out / "job.json").write_text(json.dumps({
        "job": a.job, "preset": a.preset, **job,
        "settings_sets": {s: SETTINGS[s]["sets"] for s in job["settings"]},
        "vm_sets": vc.vm_sets(True)}, indent=1) + "\n")
    # relay_compare's helpers read these.
    a.cpus = os.environ.get("MT_PROVIDER_CPUS") or f"0-{os.cpu_count() - 1}"
    a.vm_agent_bin, a.shipped = a.bin, a.bin
    rc.wraps(a)
    # The VM's agent first: a job whose VM cannot run stops before
    # measuring.
    agent = None
    try:
        agent = rc.start_vm_agent(a, out)
        rc.probe_vm_agent(a, out)
    except (RuntimeError, OSError) as e:
        if agent:
            rc.stop_vm_agent(agent)
        sys.exit(f"mem_tuning: the job stops before measuring: {e}")
    try:
        with open(out / "results.jsonl", "a") as rf:
            for net in job["nets"]:
                rate, rtt, loss, qmin = parse_net(net)
                nout = out / net_id(net)
                nout.mkdir(parents=True, exist_ok=True)
                # netns.sh reads the queue's least length from here.
                if qmin is None:
                    os.environ.pop("RC_QUEUE_MIN_FRAMES", None)
                else:
                    os.environ["RC_QUEUE_MIN_FRAMES"] = str(qmin)
                (nout / "shape.json").write_text(rc.netns("shape", rate, rtt, loss).stdout)
                before = rc.net_stats(nout / "check-net-before.txt")
                chk = rc.netns("check", rate, rtt, loss, str(nout / "check"), check=False)
                after = rc.net_stats(nout / "check-net-after.txt")
                (nout / "check-net.json").write_text(
                    json.dumps(rc.net_delta(before, after)) + "\n")
                try:
                    check = json.loads(chk.stdout)
                except ValueError:
                    check = {"valid": False, "problems": [chk.stderr.strip()[-300:]]}
                (nout / "check.json").write_text(json.dumps(check) + "\n")
                print(f"check {net}: {chk.stdout.strip()[:600]}", file=sys.stderr, flush=True)
                (nout / "show-before.txt").write_text(rc.netns("show", check=False).stdout)
                for s in job["settings"]:
                    run_cell(a, s, net, job["bulk_s"], out, rf, bool(check.get("valid")))
                (nout / "show-after.txt").write_text(rc.netns("show", check=False).stdout)
    finally:
        rc.stop_vm_agent(agent)


# --- merge -------------------------------------------------------------


def g(d, *path, default=None):
    for p in path:
        if not isinstance(d, dict):
            return default
        d = d.get(p)
    return default if d is None else d


def ceilings(rec):
    """Expected Mbit/s of a phase's connections together, computed: the
    line's goodput, or the window over the round trip (the receive buffers
    for downloads; the send buffer or the budget for uploads, which
    connections under a budget share), whichever is lower."""
    d = rec.get("setting_detail") or {}
    try:
        line = float(rec["rate"][:-4]) * MSS / WIRE_PER_SEGMENT
        rtt = float(rec["rtt"][:-2]) / 1000
    except (KeyError, TypeError, ValueError):
        return None, None
    if rtt <= 0:
        # No delay: no window limits the rate.
        return round(line, 2), round(line, 2)
    n = d.get("conns", 1)
    return (round(min(line, d.get("tx", 0) * 8 / rtt / 1e6), 2),
            round(min(line, n * d.get("rx", 0) * 8 / rtt / 1e6), 2))


# A receiver's (uploads) and a sender's (downloads) counters of the VM's
# kernel that add up over a phase's connections.
KERNEL_SUMS = ("rcv_ooopack", "dsack_dups", "retransmits", "rto_timeouts")


def transfer(rec, direction):
    """A direction's transfers as one: the rates added, the longest gap
    and the latest first byte, the criterion of all, and the slowest and
    the fastest connection. `mbit_delivery`: the bytes over the time the
    slowest took to deliver them, if that is longer than the phase (data
    queued on the way arrives after the senders stop, and the rate over
    the phase counts it as the phase's)."""
    ts = [t for t in rec.get("transfers") or [] if t.get("direction") == direction]
    if not ts:
        return {}
    rates = [t.get("mbit_s") or 0 for t in ts]
    firsts = [t.get("first_byte_s") for t in ts]
    took = [t["bytes"] * 8 / 1e6 / t["active_mbit_s"] for t in ts
            if t.get("active_mbit_s") and t.get("bytes")]
    over = max(took + [t.get("duration_s") or 0 for t in ts])
    out = {"conns": len(ts), "mbit_s": round(sum(rates), 3),
           "mbit_delivery": round(sum(t.get("bytes") or 0 for t in ts) * 8 / 1e6 / over, 3)
           if over else None,
           "conn_min_mbit": min(rates), "conn_max_mbit": max(rates),
           "gap_max_ms": max(t.get("gap_max_ms") or 0 for t in ts),
           "first_byte_s": None if None in firsts else max(firsts),
           "met": all(t.get("met") for t in ts)}
    for side in ("receiver_kernel", "sender_kernel"):
        ks = [t[side] for t in ts if t.get(side)]
        if ks:
            out[side] = {k: sum(x.get(k) or 0 for x in ks) for k in KERNEL_SUMS
                         if any(x.get(k) is not None for x in ks)}
    return out


def row_of(rec):
    """A run's figures as one flat row (runs.jsonl, runs.csv)."""
    up, down = transfer(rec, "upload"), transfer(rec, "download")
    cu, cd = ceilings(rec)
    parts = rec.get("parts") or {}
    bulk = {b.get("phase"): b for b in parts.get("bulk") or []}
    phases = {p["name"]: p for p in rec.get("phase_records") or []}
    k_up, k_down = up.get("receiver_kernel") or {}, down.get("sender_kernel") or {}
    prov = (rec.get("providers") or [{}])[0]
    vm = rec.get("vm") or {}
    return {
        "job": rec.get("job"), "net": rec.get("net"), "setting": rec.get("setting"),
        "attempt": rec.get("attempt"), "valid": rec.get("valid"), "ok": rec.get("ok"),
        "problems": "; ".join(rec.get("problems") or [])[:400],
        "conns": up.get("conns") or down.get("conns"),
        "up_mbit": up.get("mbit_s"), "up_ceiling": cu, "up_gap_ms": up.get("gap_max_ms"),
        "up_mbit_delivery": up.get("mbit_delivery"),
        "down_mbit_delivery": down.get("mbit_delivery"),
        "up_conn_min_mbit": up.get("conn_min_mbit"),
        "up_conn_max_mbit": up.get("conn_max_mbit"),
        "down_conn_min_mbit": down.get("conn_min_mbit"),
        "down_conn_max_mbit": down.get("conn_max_mbit"),
        "up_first_byte_s": up.get("first_byte_s"), "up_met": up.get("met"),
        "down_mbit": down.get("mbit_s"), "down_ceiling": cd,
        "down_gap_ms": down.get("gap_max_ms"), "down_first_byte_s": down.get("first_byte_s"),
        "down_met": down.get("met"),
        # Upload: the requestor's lost QUIC datagrams (TCP segments to send
        # again), the VM's out-of-order and duplicate arrivals; download: the
        # VM's own retransmissions and timeouts (TCP_INFO).
        "up_quic_lost": g(bulk, "bulk-0", "quic", "lost_packets"),
        "up_vm_ooo": k_up.get("rcv_ooopack"), "up_vm_dsack": k_up.get("dsack_dups"),
        "down_vm_retrans": k_down.get("retransmits"), "down_vm_rto": k_down.get("rto_timeouts"),
        # Datagrams QUIC received and dropped from a full datagram receive
        # buffer, the requestor's (downloads) and the provider's (uploads).
        "dgram_dropped_requestor": g(rec, "requestor", "datagram_receive_dropped"),
        "dgram_dropped_provider": prov.get("datagram_receive_dropped"),
        # A stack's own failure (the carrier: its QUIC connection lost).
        "requestor_error": g(rec, "requestor", "error"),
        "provider_error": g(prov, "outcome", "error") or prov.get("error"),
        "rr_ok": g(rec, "rr", "all_alive_and_answered"),
        "rr_answered": g(rec, "rr", "answered"), "rr_scheduled": g(rec, "rr", "scheduled"),
        "rr_p50_ms": g(rec, "rr", "latency_ms", "p50"),
        "rr_max_ms": g(rec, "rr", "latency_ms", "max"),
        "quic_rtt_ms": g(phases, "light", "quic", "rtt_ms"),
        "heap_endpoint": g(parts, "endpoint", "heap"),
        "heap_quic": g(parts, "quic_per_peer", "heap"),
        "rss_anon_quic": g(parts, "quic_per_peer", "rss_anon"),
        "heap_carrier": g(parts, "carrier_setup_per_peer", "heap"),
        "heap_tcp_idle": g(parts, "tcp_idle_per_peer", "heap"),
        "rss_anon_tcp_idle": g(parts, "tcp_idle_per_peer", "rss_anon"),
        "socket_buffers": parts.get("tcp_idle_socket_buffers_per_peer"),
        "heap_light_growth": g(parts, "light_growth_per_peer", "heap"),
        "up_heap_growth": g(bulk, "bulk-0", "heap_peak_growth_per_connection"),
        "up_beyond_buffers": g(bulk, "bulk-0", "beyond_socket_buffers_per_connection"),
        "up_rss_anon_growth": g(bulk, "bulk-0", "rss_anon_peak_growth"),
        "down_heap_growth": g(bulk, "bulk-1", "heap_peak_growth_per_connection"),
        "down_beyond_buffers": g(bulk, "bulk-1", "beyond_socket_buffers_per_connection"),
        "down_rss_anon_growth": g(bulk, "bulk-1", "rss_anon_peak_growth"),
        # Held once the stack and the carrier have stopped: what the QUIC
        # connection keeps after the transfers until it closes.
        "heap_left_in_quic": g(parts, "left_after_carrier_per_peer", "heap"),
        "requestor_busiest_bulk": max(
            [g(phases, n, "cpu", "busiest_thread") or 0 for n in ("bulk-0", "bulk-1")]),
        "provider_busiest": g(prov, "cpu", "busiest_thread"),
        "vm_agent_busiest": vm.get("agent_busiest"), "vm_cc": vm.get("cc"),
        "vm_mss_clamp": vm.get("mss_clamp"), "vm_tx_queue_len": vm.get("tx_queue_len"),
        "vm_tap_tx_dropped": vm.get("tap_tx_dropped"),
        "vm_tap_rx_dropped": vm.get("tap_rx_dropped"),
        "net_valid": g(rec, "network_check", "valid"),
        "net_rtt_ms": g(rec, "network_check", "rtt_median_ms"),
        "wall_s": rec.get("wall_s"),
    }


def fmt(v, digits=1):
    if v is None:
        return "–"
    if isinstance(v, bool):
        return "yes" if v else "NO"
    if isinstance(v, float):
        return f"{v:.{digits}f}"
    return str(v)


def kib(v):
    return "–" if v is None else f"{v / 1024:.0f}"


def table(rows, cols, cell):
    """A markdown table, rows × cols, cell(row, col) its text."""
    out = ["| | " + " | ".join(cols) + " |", "|---" * (len(cols) + 1) + "|"]
    for r in rows:
        out.append(f"| {r} | " + " | ".join(cell(r, c) for c in cols) + " |")
    return "\n".join(out)


def pick(rows, **kw):
    """The run that stands for a cell: the last that counts, else the
    last."""
    m = [r for r in rows if all(r.get(k) == v for k, v in kw.items())]
    if not m:
        return None
    return ([r for r in m if r.get("valid")] or m)[-1]


def attempts(rows, **kw):
    m = [r for r in rows if all(r.get(k) == v for k, v in kw.items())]
    if len(m) < 2:
        return ""
    return " (" + "→".join("ok" if r.get("ok") and r.get("valid") else
                           ("invalid" if not r.get("valid") else "miss") for r in m) + ")"


def order(names, known):
    return [n for n in known if n in names] + sorted(n for n in names if n not in known)


def by_rtt(nets):
    def key(n):
        rate, rtt, loss, qmin = parse_net(n)
        return (qmin or 0, -float(rate[:-4]), float(rtt[:-2]), loss)
    return sorted(nets, key=key)


SPECS = [
    ("Download Mbit/s (ceiling)",
     lambda r: f"{fmt(r['down_mbit'])} ({fmt(r['down_ceiling'])})"),
    ("Upload Mbit/s (ceiling)",
     lambda r: f"{fmt(r['up_mbit'])} ({fmt(r['up_ceiling'])})"),
    ("Longest gap in the received data, ms: download / upload",
     lambda r: f"{fmt(r['down_gap_ms'], 0)} / {fmt(r['up_gap_ms'], 0)}"),
    ("Mbit/s over the time the delivery took (data queued on the way arrives after "
     "the phase): download / upload",
     lambda r: f"{fmt(r.get('down_mbit_delivery'))} / {fmt(r.get('up_mbit_delivery'))}"),
    ("Connections at once; the slowest and the fastest, Mbit/s: download / upload",
     lambda r: f"{fmt(r.get('conns'))}; {fmt(r.get('down_conn_min_mbit'))}–"
               f"{fmt(r.get('down_conn_max_mbit'))} / {fmt(r.get('up_conn_min_mbit'))}–"
               f"{fmt(r.get('up_conn_max_mbit'))}"),
    ("Criterion met (both transfers and the requests)",
     lambda r: fmt(bool(r["ok"])) + ("" if r["valid"] else " (does not count)")),
    ("Requests: answered / scheduled, slowest answer ms",
     lambda r: f"{fmt(r['rr_answered'])}/{fmt(r['rr_scheduled'])}, {fmt(r['rr_max_ms'], 0)}"),
    ("Download: the VM's retransmissions / timeouts (its TCP_INFO)",
     lambda r: f"{fmt(r['down_vm_retrans'])} / {fmt(r['down_vm_rto'])}"),
    ("Upload: the requestor's QUIC datagrams lost (each a TCP segment sent again)",
     lambda r: fmt(r["up_quic_lost"])),
    ("Datagrams dropped by a full QUIC datagram receive buffer: requestor / provider",
     lambda r: f"{fmt(r['dgram_dropped_requestor'])} / {fmt(r['dgram_dropped_provider'])}"),
    ("Heap of the idle TCP connection, KiB (its socket buffers)",
     lambda r: f"{kib(r['heap_tcp_idle'])} ({kib(r['socket_buffers'])})"),
    ("Heap growth per bulk connection at its peak, KiB: download / upload "
     "(beyond its socket buffers)",
     lambda r: f"{kib(r['down_heap_growth'])} / {kib(r['up_heap_growth'])} "
               f"({kib(r['down_beyond_buffers'])} / {kib(r['up_beyond_buffers'])})"),
    ("Resident (anonymous) growth at the peak, KiB: download / upload",
     lambda r: f"{kib(r['down_rss_anon_growth'])} / {kib(r['up_rss_anon_growth'])}"),
    ("Heap the QUIC connection still holds after the transfers, KiB (until it closes)",
     lambda r: kib(r["heap_left_in_quic"])),
    ("The idle QUIC connection, KiB: heap (resident, anonymous); the carrier's setup",
     lambda r: f"{kib(r['heap_quic'])} ({kib(r['rss_anon_quic'])}); {kib(r['heap_carrier'])}"),
]


def summary(rows):
    md = ["# Memory per connection: settings × round trip", "",
          "One requestor (smoltcp 0.14.0 as released, the VPN's packets in QUIC datagrams) "
          "and one provider whose VM is Linux's TCP; figures from the requestor's process. "
          "Heap: the counting allocator's live bytes; resident: the kernel's count of the "
          "process's pages. Ceilings are computed, not measured: the window over the round "
          f"trip or the line's goodput ({MSS}/{WIRE_PER_SEGMENT} of the rate), whichever is "
          "lower. One run per cell; a run that did not count or missed the criterion ran "
          "once more (the attempts in brackets; the table shows the last that counts). "
          "docs/memory-tuning.md describes every figure.", ""]
    nets = by_rtt({r["net"] for r in rows if r.get("net")})
    sets = order({r["setting"] for r in rows if r.get("setting")}, LADDER_NAMES + KNOBS)

    def mk(fn):
        def cell(s, n):
            r = pick(rows, setting=s, net=n)
            return "" if r is None else fn(r) + attempts(rows, setting=s, net=n)
        return cell

    for name, fn in SPECS:
        md += [f"## {name}", "", table(sets, nets, mk(fn)), ""]
    md += ["## Networks and the VM", ""]
    for n in nets:
        rs = [r for r in rows if r.get("net") == n]
        valid = sorted({str(r.get("net_valid")) for r in rs})
        ping = sorted({str(r.get("net_rtt_ms")) for r in rs})
        cc = sorted({str(r.get("vm_cc")) for r in rs})
        mss = sorted({str(r.get("vm_mss_clamp")) for r in rs})
        q = sorted({str(r.get("vm_tx_queue_len")) for r in rs})
        md.append(f"- {n}: check valid {', '.join(valid)}; ping median {', '.join(ping)} ms; "
                  f"the VM's congestion control {', '.join(cc)}, MSS clamp {', '.join(mss)}, "
                  f"device queue {', '.join(q)} frames")
    bad = [r for r in rows if not r.get("valid")]
    md += ["", f"Runs: {len(rows)}; not counted: {len(bad)}."]
    for r in bad[:60]:
        md.append(f"- {r['net']} {r['setting']} attempt {r['attempt']}: {r['problems']}")
    return "\n".join(md) + "\n"


def merge(a):
    out = a.out
    out.mkdir(parents=True, exist_ok=True)
    recs = []
    for d in a.ins:
        for f in sorted(Path(d).rglob("results.jsonl")):
            if out in f.parents:
                continue
            job_dir = f.parent
            check = {}
            for line in f.read_text().splitlines():
                if not line.strip():
                    continue
                rec = json.loads(line)
                ck = job_dir / net_id(rec.get("net") or "") / "check.json"
                if ck not in check:
                    try:
                        check[ck] = json.loads(ck.read_text())
                    except (OSError, ValueError):
                        check[ck] = {}
                c = check[ck]
                rec["network_check"] = {"valid": c.get("valid"),
                                        "rtt_median_ms": g(c, "ping_ms", "median"),
                                        "problems": c.get("problems")}
                recs.append(rec)
    rows = [row_of(r) for r in recs]
    with open(out / "records.jsonl", "w") as f:
        for r in recs:
            f.write(json.dumps(r) + "\n")
    with open(out / "runs.jsonl", "w") as f:
        for r in rows:
            f.write(json.dumps(r) + "\n")
    cols = list(rows[0]) if rows else ["job"]
    with open(out / "runs.csv", "w", newline="") as f:
        w = csv.DictWriter(f, fieldnames=cols)
        w.writeheader()
        for r in rows:
            w.writerow(r)
    (out / "summary.md").write_text(summary(rows))
    print(out / "summary.md")


# --- command line ------------------------------------------------------


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("plan", "run"):
        p = sub.add_parser(name)
        p.add_argument("--preset", default="smoke", choices=sorted(PRESETS))
        p.add_argument("--settings", default="",
                       help=f"instead of the preset's, comma-separated: {', '.join(SETTINGS)}")
        p.add_argument("--nets", default="",
                       help="instead of the preset's, space-separated RATE/RTT/LOSS")
        p.add_argument("--duration", default="", help="seconds of each bulk transfer")
    sub.choices["plan"].add_argument("--github-output")
    r = sub.choices["run"]
    r.add_argument("--job", required=True)
    r.add_argument("--bin", required=True, help="smoltcp-experiments with alloc-count, kernel")
    r.add_argument("--out", required=True, type=Path)
    m = sub.add_parser("merge")
    m.add_argument("--in", dest="ins", type=Path, nargs="+", required=True)
    m.add_argument("--out", required=True, type=Path)
    a = ap.parse_args()
    {"plan": plan, "run": run_job, "merge": merge}[a.cmd](a)


if __name__ == "__main__":
    main()
