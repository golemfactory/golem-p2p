#!/usr/bin/env python3
"""Runs the same cells for ya-relay (this crate) and for golem-p2p
(smoltcp-experiments) on one machine and summarizes them: median and range
over the runs of each cell.

Every run starts its processes fresh: for ya-relay the relay server, two
nodes and, for relayed cells, one NAT per node (see src/nat.rs); for
golem-p2p two nodes and, for relayed cells, a local iroh relay with a
self-signed certificate. The relay server's (and NATs') CPU time and peak
memory are read from /proc while the run goes on.

    compare.py --ya-relay-measure BIN --smoltcp-experiments BIN \\
        --iroh-relay BIN --out DIR [--runs 3] [--duration 10s] \\
        [--cpus 0,2,4,6] [--only CELL ...]

Results: DIR/results.jsonl (one line per run, the dialer's report plus the
servers' CPU and memory) and DIR/summary.md.
"""

import argparse
import json
import os
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

TICK = os.sysconf("SC_CLK_TCK")
GIB = float(1 << 30)


def cells(duration):
    """(library, cell, path, dialer arguments). Path: direct or relay."""
    d = ["--duration", duration]
    out = []
    for path in ("direct", "relay"):
        y = [
            ("reliable", ["--channel", "reliable"]),
            ("transfer", ["--channel", "transfer"]),
            ("unreliable", ["--channel", "unreliable"]),
            ("requests", ["--channel", "none", "--requests"]),
            ("requests+transfer", ["--channel", "transfer", "--requests"]),
            ("requests+reliable", ["--channel", "reliable", "--requests"]),
            # The send buffer raised from 128 KiB (as shipped): 4 MiB would
            # fill a long path; 256 KiB and 1 MiB show where it breaks.
            ("reliable-tx4M", ["--channel", "reliable", "--tcp-tx-buffer", "4MiB"]),
        ]
        if path == "direct":
            y += [
                ("reliable-tx256K", ["--channel", "reliable", "--tcp-tx-buffer", "256KiB"]),
                ("reliable-tx1M", ["--channel", "reliable", "--tcp-tx-buffer", "1MiB"]),
            ]
        for name, a in y:
            out.append(("ya-relay", name, path, a + d))
        # TCP in a stream with ya-relay's TCP settings (MTU 1370, receive
        # buffer 4 MiB, send buffer 128 KiB, Nagle off, delayed ACK 40 ms).
        tcp = ["--carrier", "stream", "--mtu", "1370", "--rx-buffer", "4MiB",
               "--tx-buffer", "128KiB", "--nagle", "off", "--ack-delay", "40ms"]
        g = [
            ("stream", ["--carrier", "raw"]),
            ("tcp-in-stream", tcp),
            ("requests", ["--carrier", "raw", "--conns", "0", "--requests"]),
            ("requests+stream", ["--carrier", "raw", "--requests"]),
        ]
        for name, a in g:
            out.append(("golem-p2p", name, path, a + d))
    return out


class Proc:
    """A started process with its stdout lines."""

    def __init__(self, args, log, cpus):
        self.log = open(log, "w")
        self.p = subprocess.Popen(
            ["taskset", "-c", cpus] + args,
            stdout=subprocess.PIPE,
            stderr=self.log,
            text=True,
        )
        self.pid = self.p.pid

    def ready(self, timeout=30):
        """The first stdout line (a JSON `ready` line)."""
        import select

        end = time.time() + timeout
        while time.time() < end:
            r, _, _ = select.select([self.p.stdout], [], [], 0.2)
            if r:
                line = self.p.stdout.readline()
                if line:
                    return json.loads(line)
            if self.p.poll() is not None:
                break
        raise RuntimeError(f"no ready line from {self.p.args}")

    def stop(self):
        if self.p.poll() is None:
            self.p.send_signal(signal.SIGTERM)
            try:
                self.p.wait(5)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()
        self.log.close()


def proc_cpu(pid):
    """(CPU seconds of the process, {thread: CPU seconds})."""
    def ticks(stat):
        f = stat.rsplit(")", 1)[1].split()
        return (int(f[11]) + int(f[12])) / TICK

    try:
        total = ticks(Path(f"/proc/{pid}/stat").read_text())
        threads = {}
        for t in Path(f"/proc/{pid}/task").iterdir():
            try:
                threads[t.name] = ticks((t / "stat").read_text())
            except OSError:
                pass
        return total, threads
    except OSError:
        return None, {}


def proc_peak_kib(pid):
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmHWM:"):
                return int(line.split()[1])
    except OSError:
        pass
    return None


def infra_usage(procs, before, wall):
    """CPU and peak memory of the servers (and NATs) over the run."""
    out = {}
    for name, p in procs.items():
        total0, threads0 = before[name]
        total1, threads1 = proc_cpu(p.pid)
        if total0 is None or total1 is None:
            continue
        busiest = max(
            (s - threads0.get(t, 0.0) for t, s in threads1.items()), default=0.0
        )
        out[name] = {
            "cpu_s": round(total1 - total0, 2),
            "cores": round((total1 - total0) / wall, 3),
            "busiest_thread": round(busiest / wall, 3),
            "peak_kib": proc_peak_kib(p.pid),
        }
    return out


def run_ya_relay(a, path, dial_args, work, cpus):
    B = a.ya_relay_measure
    port = a.port_base
    srv = f"127.0.0.1:{port}"
    procs = {}
    started = []
    try:
        server = Proc([B, "server", "--", "--listen-on", srv], work / "server.log", cpus)
        started.append(server)
        server.ready()
        procs["server"] = server
        relays = [f"udp://{srv}", f"udp://{srv}"]
        if path == "relay":
            for i, name in enumerate(("nat_listener", "nat_dialer")):
                inside = f"127.0.0.1:{port + 1 + i}"
                nat = Proc([B, "nat", "--listen", inside, "--server", srv],
                           work / f"{name}.log", cpus)
                started.append(nat)
                nat.ready()
                procs[name] = nat
                relays[i] = f"udp://{inside}"
        extra = ["--counters"] if a.counters else []
        listener = Proc([B, "listen", "--relay", relays[0], "--runs", "1"] + extra,
                        work / "listener.log", cpus)
        started.append(listener)
        ready = listener.ready()
        if ready["public"] != (path == "direct"):
            raise RuntimeError(f"listener public={ready['public']} for a {path} run")
        before = {n: proc_cpu(p.pid) for n, p in procs.items()}
        t0 = time.time()
        r = subprocess.run(
            ["taskset", "-c", cpus, B, "dial", "--relay", relays[1],
             "--to", ready["node_id"]] + extra + dial_args,
            capture_output=True, text=True, timeout=180,
        )
        wall = time.time() - t0
        (work / "dialer.log").write_text(r.stderr)
        infra = infra_usage(procs, before, wall)
        try:
            listener.p.wait(10)
        except subprocess.TimeoutExpired:
            pass
        if not r.stdout.strip():
            raise RuntimeError(f"dialer exit {r.returncode}: {r.stderr[-300:]}")
        v = json.loads(r.stdout.splitlines()[-1])
        v["infra"] = infra
        return v
    finally:
        for p in reversed(started):
            p.stop()


def run_golem_p2p(a, path, dial_args, work, cpus):
    B = a.smoltcp_experiments
    procs = {}
    started = []
    node = ["--bind", "127.0.0.1:0"]
    dial_extra = []
    try:
        if path == "relay":
            base = a.port_base + 3
            conf = work / "relay.toml"
            conf.write_text(
                "enable_relay = true\n"
                f'http_bind_addr = "127.0.0.1:{base}"\n'
                "enable_quic_addr_discovery = true\n"
                "enable_metrics = false\n"
                "[tls]\n"
                f'https_bind_addr = "127.0.0.1:{base + 1}"\n'
                f'quic_bind_addr = "127.0.0.1:{base + 2}"\n'
                'hostname = "localhost"\n'
                'cert_mode = "Manual"\n'
                f'manual_cert_path = "{a.relay_cert}"\n'
                f'manual_key_path = "{a.relay_key}"\n'
            )
            relay = Proc([a.iroh_relay, "--config-path", str(conf)],
                         work / "relay.log", cpus)
            started.append(relay)
            procs["server"] = relay
            # iroh-relay prints no ready line: wait for its port.
            wait_tcp("127.0.0.1", base + 1)
            node += ["--relay", f"https://127.0.0.1:{base + 1},quic={base + 2}",
                     "--relay-ca", str(a.relay_cert), "--relay-only"]
            dial_extra = ["--direct-timeout", "0s"]
        record = work / "listener.record"
        listener = Proc([B, "listen"] + node + ["--record-file", str(record),
                        "--runs", "1"], work / "listener.log", cpus)
        started.append(listener)
        listener.ready()
        before = {n: proc_cpu(p.pid) for n, p in procs.items()}
        t0 = time.time()
        r = subprocess.run(
            ["taskset", "-c", cpus, B, "dial"] + node + dial_extra
            + ["--peer-record", f"@{record}"] + dial_args,
            capture_output=True, text=True, timeout=180,
        )
        wall = time.time() - t0
        (work / "dialer.log").write_text(r.stderr)
        infra = infra_usage(procs, before, wall)
        try:
            listener.p.wait(10)
        except subprocess.TimeoutExpired:
            pass
        if not r.stdout.strip():
            raise RuntimeError(f"dialer exit {r.returncode}: {r.stderr[-300:]}")
        v = json.loads(r.stdout.splitlines()[-1])
        v["infra"] = infra
        return v
    finally:
        for p in reversed(started):
            p.stop()


def wait_tcp(host, port, timeout=10):
    import socket

    end = time.time() + timeout
    while time.time() < end:
        try:
            socket.create_connection((host, port), 0.2).close()
            return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"nothing listens on {host}:{port}")


def figures(v):
    """The figures of one run that the summary shows."""
    t = v.get("total") or {}
    gib = (t.get("bytes") or 0) / GIB
    cpu = v.get("cpu") or {}

    def cpu_s(c):
        return None if not c else c["user_s"] + c["sys_s"]

    def per_gib(s):
        return None if s is None or gib < 0.01 else s / gib

    infra = v.get("infra") or {}
    server_s = (infra.get("server") or {}).get("cpu_s")
    nat_s = sum((infra.get(n) or {}).get("cpu_s", 0.0)
                for n in ("nat_listener", "nat_dialer"))
    req = v.get("requests") or {}
    mem = v.get("memory") or {}
    path = v.get("path") or {}
    unrel = v.get("unreliable") or {}
    f = {
        "steady MiB/s": t.get("steady_mib_s"),
        "average MiB/s": t.get("mib_s"),
        "first byte ms": t.get("ttfb_ms"),
        "connect ms": path.get("connect_ms"),
        "start ms": path.get("bind_ms"),
        "sender CPU s/GiB": per_gib(cpu_s(cpu.get("dialer"))),
        "receiver CPU s/GiB": per_gib(cpu_s(cpu.get("listener"))),
        "server CPU s/GiB": per_gib(server_s),
        "NAT CPU s/GiB": per_gib(nat_s) if nat_s else None,
        "sender busiest thread": (cpu.get("dialer") or {}).get("busiest_thread"),
        "receiver busiest thread": (cpu.get("listener") or {}).get("busiest_thread"),
        "sender peak MiB": ((mem.get("dialer") or {}).get("peak_kib") or 0) / 1024 or None,
        "receiver peak MiB": ((mem.get("listener") or {}).get("peak_kib") or 0) / 1024 or None,
        "server peak MiB": ((infra.get("server") or {}).get("peak_kib") or 0) / 1024 or None,
        "request p50 ms": req.get("p50_ms"),
        "request p99 ms": req.get("p99_ms"),
        "request max ms": req.get("max_ms"),
        "requests answered": req.get("answered"),
        "unreliable lost %": unrel.get("lost_pct"),
        "path": path.get("end"),
        "complete": v.get("complete"),
    }
    return f


def fmt(xs):
    xs = [x for x in xs if isinstance(x, (int, float)) and not isinstance(x, bool)]
    if not xs:
        return "-"
    m = statistics.median(xs)
    lo, hi = min(xs), max(xs)

    def r(x):
        return f"{x:.3g}" if abs(x) < 100 else f"{x:.0f}"

    return r(m) if len(xs) == 1 or lo == hi else f"{r(m)} ({r(lo)}-{r(hi)})"


def summarize(results, out):
    groups = {}
    for v in results:
        groups.setdefault((v["lib"], v["cell"], v["path_wanted"]), []).append(figures(v))
    keys = [k for k in next(iter(groups.values()))[0].keys()
            if k not in ("path", "complete")]
    lines = ["| library | cell | path | runs | complete | "
             + " | ".join(keys) + " |",
             "|" + "---|" * (len(keys) + 5)]
    for (lib, cell, path), fs in sorted(groups.items(),
                                        key=lambda kv: (kv[0][2], kv[0][1], kv[0][0])):
        complete = sum(1 for f in fs if f["complete"])
        paths = {f["path"] for f in fs}
        cols = [fmt([f[k] for f in fs]) for k in keys]
        lines.append(f"| {lib} | {cell} | {'/'.join(sorted(map(str, paths)))} | "
                     f"{len(fs)} | {complete} | " + " | ".join(cols) + " |")
    (out / "summary.md").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--ya-relay-measure", required=True)
    ap.add_argument("--smoltcp-experiments", required=True)
    ap.add_argument("--iroh-relay", required=True)
    ap.add_argument("--relay-cert", required=True, type=Path,
                    help="self-signed certificate (PEM) for 127.0.0.1")
    ap.add_argument("--relay-key", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--duration", default="10s")
    ap.add_argument("--cpus", default="0,2,4,6,8,10,12,14")
    ap.add_argument("--port-base", type=int, default=47470)
    ap.add_argument("--only", nargs="*", help="cells as LIB/CELL/PATH")
    ap.add_argument("--summarize", action="store_true",
                    help="only summarize OUT/results.jsonl")
    ap.add_argument("--counters", action="store_true",
                    help="ya-relay nodes count packets and bytes (costs CPU)")
    a = ap.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    res_file = a.out / "results.jsonl"
    if a.summarize:
        summarize([json.loads(l) for l in res_file.read_text().splitlines()], a.out)
        return
    todo = cells(a.duration)
    if a.only:
        todo = [c for c in todo if f"{c[0]}/{c[1]}/{c[2]}" in a.only]
    results = []
    with open(res_file, "a") as rf:
        for i in range(a.runs):
            for lib, cell, path, args in todo:
                work = a.out / "work" / f"{lib}-{cell}-{path}-{i}"
                work.mkdir(parents=True, exist_ok=True)
                run = run_ya_relay if lib == "ya-relay" else run_golem_p2p
                try:
                    v = run(a, path, args + ["--label", f"{lib}/{cell}/{path}"],
                            work, a.cpus)
                except Exception as e:  # noqa: BLE001 - a failed run is a result
                    v = {"complete": False, "error": f"driver: {e}"}
                v.update({"lib": lib, "cell": cell, "path_wanted": path, "index": i})
                rf.write(json.dumps(v) + "\n")
                rf.flush()
                results.append(v)
                f = figures(v)
                print(f"{lib}/{cell}/{path} run {i}: steady {f['steady MiB/s']} MiB/s, "
                      f"req p50 {f['request p50 ms']} ms, path {f['path']}, "
                      f"complete {f['complete']}", file=sys.stderr, flush=True)
    summarize([json.loads(l) for l in res_file.read_text().splitlines()], a.out)


if __name__ == "__main__":
    main()
