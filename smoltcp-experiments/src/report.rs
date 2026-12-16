//! Results of one end of a run, and the run's report: one JSON line on
//! stdout with every setting and result, and one line for people on stderr.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    link::{FlowStats, LinkStats},
    spec::{Direction, RunSpec},
};

/// One connection (TCP connection or raw stream) as one end saw it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConnSide {
    pub index: usize,
    /// Bytes this end sent (handed to the socket or stream) or received.
    pub bytes: u64,
    /// Seconds from this end's start of the run: the sender's are when the
    /// connection could send and when everything was acknowledged, the
    /// receiver's are its first and last byte.
    pub first_s: Option<f64>,
    pub last_s: Option<f64>,
    pub done: bool,
    pub error: Option<String>,
    /// TCP counters of the connection seen at this end (smoltcp carriers).
    pub tcp: Option<FlowStats>,
    /// The receiver's bytes so far, every `PROGRESS_EVERY` seconds at
    /// most: (seconds as in `first_s`, bytes). For the steady rate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress: Vec<(f64, u64)>,
    /// The router carrier: when the connection was established (seconds
    /// as in `first_s`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub established_s: Option<f64>,
    /// The router carrier's receiver: the longest time without new data
    /// between its first and last byte, ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_max_ms: Option<f64>,
    /// The router carrier's receiver: the bytes its application read in
    /// each second of the run (the last entry: the part of a second before
    /// the stack stopped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_second: Vec<u64>,
    /// The router carrier's kernel node (`node.1.tcp.stack = "kernel"`):
    /// the kernel's own view of the connection (TCP_INFO).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<crate::kernel::KernelTcp>,
}

/// Least time between two `progress` samples, seconds.
const PROGRESS_EVERY: f64 = 0.1;

impl ConnSide {
    /// Records the bytes received by `t` (seconds), at most every
    /// `PROGRESS_EVERY`.
    pub fn received_at(&mut self, t: f64) {
        if self
            .progress
            .last()
            .is_none_or(|(last, _)| t - last >= PROGRESS_EVERY)
        {
            self.progress.push((t, self.bytes));
        }
    }
}

/// The steady part of a transfer the receivers saw from `first` to `last`
/// (seconds) with `bytes` in total: bytes and seconds from the latest
/// `progress` sample at or before half the transfer to its end (exact for
/// one connection). `None` without such a sample.
fn steady(conns: &[ConnSide], bytes: u64, first: f64, last: f64) -> Option<(u64, f64)> {
    let mid = first + (last - first) / 2.0;
    let (mut from_bytes, mut from_s) = (0u64, None::<f64>);
    for c in conns {
        if let Some((t, b)) = c.progress.iter().take_while(|(t, _)| *t <= mid).last() {
            from_bytes += b;
            from_s = Some(from_s.map_or(*t, |s| s.max(*t)));
        }
    }
    let from_s = from_s?;
    (last > from_s).then(|| (bytes.saturating_sub(from_bytes), last - from_s))
}

/// User and system CPU time of this process over an interval.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Cpu {
    pub user_s: f64,
    pub sys_s: f64,
    pub wall_s: f64,
    /// (user + sys) / wall: the cores the process kept busy on average.
    pub cores: f64,
    /// Worker threads of the process's runtime.
    pub threads: usize,
    /// The same for the busiest thread of the process (Linux): near 1.0,
    /// that thread was the limit.
    #[serde(default)]
    pub busiest_thread: f64,
}

/// CPU seconds (user and system) of each thread of this process by thread
/// ID (Linux `/proc`; empty elsewhere).
fn thread_times() -> std::collections::HashMap<u64, f64> {
    let mut m = std::collections::HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return m;
    };
    for e in dir.flatten() {
        let Some(tid) = e.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        // utime and stime are fields 14 and 15, after the command name.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let f: Vec<&str> = rest.split_whitespace().collect();
        let tick = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
        m.insert(tid, (tick(11) + tick(12)) / 100.0);
    }
    m
}

/// Worker threads of this process's runtime (set once at start).
pub static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// What one end reports at the end of a run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SideResult {
    pub conns: Vec<ConnSide>,
    pub link: Option<LinkStats>,
    pub cpu: Option<Cpu>,
    /// This end's QUIC counters over the run (golem-p2p runs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic: Option<Value>,
    /// Peak and current resident memory of this end's process at the end
    /// of the run (`listen` and `dial`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    /// Request latencies (the dialer, with `--requests`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<Value>,
    /// The router carrier: this end's node (`routed.rs`): its settings,
    /// loop, lanes and carriers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<Value>,
    /// Datagrams the kernel dropped on this end's UDP sockets during the
    /// run (Linux: `/proc/net/udp`; `listen` and `dial`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_drops: Option<u64>,
    pub error: Option<String>,
}

impl SideResult {
    pub fn complete(&self) -> bool {
        self.error.is_none() && self.conns.iter().all(|c| c.done && c.error.is_none())
    }
}

/// Datagrams the kernel dropped on the UDP sockets bound to any of `ports`
/// (Linux: the last column of `/proc/net/udp` and `/proc/net/udp6`, in this
/// network namespace), e.g. because a receive buffer was full.
pub fn udp_drops(ports: &[u16]) -> Option<u64> {
    let mut found = None;
    for table in ["/proc/net/udp", "/proc/net/udp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        for l in text.lines().skip(1) {
            let f: Vec<&str> = l.split_whitespace().collect();
            let port = f
                .get(1)
                .and_then(|a| a.rsplit_once(':'))
                .and_then(|(_, p)| u16::from_str_radix(p, 16).ok());
            if port.is_some_and(|p| ports.contains(&p))
                && let Some(d) = f.last().and_then(|d| d.parse::<u64>().ok())
            {
                *found.get_or_insert(0) += d;
            }
        }
    }
    found
}

/// Peak and current resident memory of this process, KiB (Linux:
/// `VmHWM` and `VmRSS` in `/proc/self/status`).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Memory {
    pub peak_kib: u64,
    pub rss_kib: u64,
}

pub fn memory() -> Option<Memory> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse::<u64>().ok())
    };
    Some(Memory {
        peak_kib: field("VmHWM:")?,
        rss_kib: field("VmRSS:")?,
    })
}

/// Request latencies in milliseconds: how many were sent and answered,
/// errors, and percentiles (nearest rank, as `sim` reports them).
pub fn latencies(mut ms: Vec<f64>, errors: u64, sent: u64) -> Value {
    ms.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| -> Value {
        match ms.len() {
            0 => Value::Null,
            n => json!(round(ms[((n - 1) as f64 * p).round() as usize], 3)),
        }
    };
    let mean = (!ms.is_empty()).then(|| round(ms.iter().sum::<f64>() / ms.len() as f64, 3));
    json!({
        "sent": sent,
        "answered": ms.len(),
        "errors": errors,
        "min_ms": pct(0.0),
        "p50_ms": pct(0.5),
        "p90_ms": pct(0.9),
        "p99_ms": pct(0.99),
        "max_ms": pct(1.0),
        "mean_ms": mean,
    })
}

/// CPU time of this process so far, from `/proc/self/stat` (Linux; user
/// and system seconds, at 100 ticks per second).
pub fn cpu_times() -> Option<(f64, f64)> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    // The command name (field 2) may contain spaces; utime and stime are
    // fields 14 and 15.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let user: f64 = fields.get(11)?.parse().ok()?;
    let sys: f64 = fields.get(12)?.parse().ok()?;
    Some((user / 100.0, sys / 100.0))
}

/// Measures the CPU time of this process from its creation.
pub struct CpuMeter {
    start: Instant,
    times: Option<(f64, f64)>,
    threads: std::collections::HashMap<u64, f64>,
}

impl CpuMeter {
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
            times: cpu_times(),
            threads: thread_times(),
        }
    }

    pub fn read(&self) -> Option<Cpu> {
        let (u0, s0) = self.times?;
        let (u1, s1) = cpu_times()?;
        let wall_s = self.start.elapsed().as_secs_f64();
        let (user_s, sys_s) = (u1 - u0, s1 - s0);
        let busiest = thread_times()
            .iter()
            .map(|(tid, s)| s - self.threads.get(tid).copied().unwrap_or(0.0))
            .fold(0.0, f64::max);
        Some(Cpu {
            user_s: round(user_s, 2),
            sys_s: round(sys_s, 2),
            wall_s: round(wall_s, 3),
            cores: round((user_s + sys_s) / wall_s.max(1e-9), 3),
            threads: THREADS.get().copied().unwrap_or(0),
            busiest_thread: round(busiest / wall_s.max(1e-9), 3),
        })
    }
}

pub fn round(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (v * f).round() / f
}

pub fn secs(d: Duration) -> f64 {
    round(d.as_secs_f64(), 6)
}

fn rate(bytes: u64, seconds: f64) -> (Value, Value) {
    if seconds <= 0.0 {
        return (Value::Null, Value::Null);
    }
    let per_s = bytes as f64 / seconds;
    (
        json!(round(per_s / (1 << 20) as f64, 2)),
        json!(round(per_s * 8.0 / 1e9, 4)),
    )
}

/// Where the run happened, for the report.
pub struct Context {
    /// `local`, or `p2p` (two processes over golem-p2p).
    pub mode: &'static str,
    pub label: Option<String>,
    /// Extra fields: the local pipe's delay, path and QUIC facts.
    pub extra: Vec<(&'static str, Value)>,
}

/// The run's report from both ends' results.
pub fn report(
    spec: &RunSpec,
    ctx: &Context,
    dialer: &SideResult,
    listener: &SideResult,
    cpu: Value,
) -> Value {
    let (sender, receiver) = match spec.direction {
        Direction::Upload => (dialer, listener),
        Direction::Download => (listener, dialer),
    };
    let mut conns = Vec::new();
    let (mut bytes, mut first, mut last) = (0u64, f64::INFINITY, f64::NEG_INFINITY);
    for i in 0..spec.connections {
        let r = receiver.conns.iter().find(|c| c.index == i);
        let s = sender.conns.iter().find(|c| c.index == i);
        let rb = r.map_or(0, |c| c.bytes);
        let seconds = match r.and_then(|c| Some((c.first_s?, c.last_s?))) {
            Some((a, b)) => {
                bytes += rb;
                first = first.min(a);
                last = last.max(b);
                b - a
            }
            None => 0.0,
        };
        let (mib_s, gbit_s) = rate(rb, seconds);
        let sender_s = s.and_then(|c| Some(c.last_s? - c.first_s?));
        let mut extra = serde_json::Map::new();
        if spec.carrier == crate::spec::Carrier::Router {
            let client = match spec.direction {
                Direction::Upload => s,
                Direction::Download => r,
            };
            extra.insert(
                "established_s".into(),
                json!(client.and_then(|c| c.established_s)),
            );
            extra.insert("first_s".into(), json!(r.and_then(|c| c.first_s)));
            extra.insert("last_s".into(), json!(r.and_then(|c| c.last_s)));
            extra.insert("stall_max_ms".into(), json!(r.and_then(|c| c.stall_max_ms)));
            extra.insert(
                "per_second".into(),
                json!(r.map(|c| c.per_second.clone()).unwrap_or_default()),
            );
        }
        conns.push(json!({
            "index": i,
            "bytes": rb,
            "seconds": round(seconds, 4),
            "mib_s": mib_s,
            "gbit_s": gbit_s,
            "sent_bytes": s.map(|c| c.bytes),
            "sender_seconds": sender_s.map(|v| round(v, 4)),
            "done": r.is_some_and(|c| c.done) && s.is_some_and(|c| c.done),
            "error": r.and_then(|c| c.error.clone()).or_else(|| s.and_then(|c| c.error.clone())),
            "sender_tcp": s.and_then(|c| c.tcp.clone()),
            "receiver_tcp": r.and_then(|c| c.tcp.clone()),
        }));
        // A kernel end's own counters (the router carrier's listener).
        for (k, c) in [("sender_kernel", s), ("receiver_kernel", r)] {
            if let Some(t) = c.and_then(|c| c.kernel.as_ref()) {
                extra.insert(k.into(), json!(t));
            }
        }
        if let Some(o) = conns.last_mut().and_then(Value::as_object_mut) {
            o.extend(extra);
        }
    }
    let seconds = if last > first { last - first } else { 0.0 };
    let (mib_s, gbit_s) = rate(bytes, seconds);
    let (steady_mib_s, steady_gbit_s) = match steady(&receiver.conns, bytes, first, last) {
        Some((b, s)) if seconds > 0.0 => rate(b, s),
        _ => (Value::Null, Value::Null),
    };
    let t = &spec.tcp;
    let smoltcp = !matches!(
        spec.carrier,
        crate::spec::Carrier::Raw | crate::spec::Carrier::Router
    );
    let mut v = json!({
        "event": "run",
        "time": unix_time(),
        "mode": ctx.mode,
        "label": ctx.label,
        "run": format!("{:016x}", spec.run),
        "carrier": spec.carrier,
        "direction": spec.direction,
        "connections": spec.connections,
        "duration_s": spec.duration_s,
        "amount": spec.amount,
        "verify": spec.verify,
        "tcp": smoltcp.then(|| json!({
            "mtu": t.mtu,
            "mss": t.mss(),
            "rx_buffer": t.rx_buffer,
            "tx_buffer": t.tx_buffer,
            "window_shift": t.window_shift(),
            "max_window": t.max_window(),
            "cc": t.cc,
            "nagle": t.nagle,
            "ack_delay_ms": t.ack_delay_ms,
            "checksums": t.checksums,
            "queue": t.queue,
            "timestamps": false,
            "sack": false,
            "min_rto_ms": 1000,
        })),
        "total": {
            "bytes": bytes,
            "seconds": round(seconds, 4),
            "mib_s": mib_s,
            "gbit_s": gbit_s,
            "steady_mib_s": steady_mib_s,
            "steady_gbit_s": steady_gbit_s,
            // Time to first byte: the receiver's first byte, from its start
            // of the run.
            "ttfb_ms": first.is_finite().then(|| round(first * 1000.0, 2)),
        },
        "conns": conns,
        "link": smoltcp.then(|| json!({"dialer": dialer.link, "listener": listener.link})),
        "cpu": cpu,
        "memory": (dialer.memory.is_some() || listener.memory.is_some())
            .then(|| json!({"dialer": dialer.memory, "listener": listener.memory})),
        "requests": dialer.requests,
        "router": spec.router.as_ref().map(|r| json!({
            "sets": r.sets,
            "dialer": dialer.router,
            "listener": listener.router,
        })),
        "socket_drops": (dialer.socket_drops.is_some() || listener.socket_drops.is_some())
            .then(|| json!({"dialer": dialer.socket_drops, "listener": listener.socket_drops})),
        "complete": dialer.complete() && listener.complete(),
        "error": dialer.error.clone().or_else(|| listener.error.clone()),
    });
    for (k, x) in &ctx.extra {
        v[*k] = x.clone();
    }
    v
}

/// One line for people.
pub fn human(v: &Value) -> String {
    let mut s = format!(
        "{} {} {} conns={}",
        v["mode"].as_str().unwrap_or("?"),
        v["carrier"].as_str().unwrap_or("?"),
        v["direction"].as_str().unwrap_or("?"),
        v["connections"],
    );
    if let Some(t) = v["tcp"].as_object() {
        s += &format!(
            " mtu={} buf={}KiB cc={}",
            t["mtu"],
            t["rx_buffer"].as_u64().unwrap_or(0) >> 10,
            t["cc"].as_str().unwrap_or("?"),
        );
    }
    if let Some(d) = v["delay_ms"].as_f64() {
        s += &format!(" delay={d}ms");
    }
    let total = &v["total"];
    s += &format!(
        ": {} MiB/s ({} Gbit/s, steady {} MiB/s), {:.1} MiB in {} s",
        total["mib_s"],
        total["gbit_s"],
        total["steady_mib_s"],
        total["bytes"].as_u64().unwrap_or(0) as f64 / (1 << 20) as f64,
        total["seconds"],
    );
    let retrans: u64 = v["conns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["sender_tcp"]["retransmits"].as_u64())
        .sum();
    if v["tcp"].is_object() {
        s += &format!(", retransmits={retrans}");
    }
    if let Some(r) = v["requests"].as_object() {
        s += &format!(
            ", requests {} p50 {} ms p99 {} ms",
            r["answered"], r["p50_ms"], r["p99_ms"]
        );
    }
    if let Some(cpu) = v["cpu"].as_object() {
        let parts: Vec<String> = cpu
            .iter()
            .filter_map(|(k, c)| {
                Some(format!(
                    "{k} {} (busiest thread {})",
                    c["cores"].as_f64()?,
                    c["busiest_thread"]
                ))
            })
            .collect();
        s += &format!(", cpu cores: {}", parts.join(", "));
    }
    if let Some(p) = v["path"].as_object() {
        s += &format!(
            ", path {}->{}",
            p["start"].as_str().unwrap_or("?"),
            p["end"].as_str().unwrap_or("?")
        );
    }
    if v["complete"] != json!(true) {
        s += &format!(", INCOMPLETE: {}", v["error"]);
    }
    s
}

fn unix_time() -> f64 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    round(t.as_secs_f64(), 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_rate_is_the_second_half() {
        // 1 MB in the first second, then 4 MB per second for two seconds.
        let mut c = ConnSide::default();
        for (t, bytes) in [
            (0.0, 0),
            (1.0, 1_000_000),
            (1.5, 3_000_000),
            (2.0, 5_000_000),
        ] {
            c.bytes = bytes;
            c.received_at(t);
        }
        // Samples closer than PROGRESS_EVERY are not kept.
        c.bytes = 5_100_000;
        c.received_at(2.05);
        assert_eq!(c.progress.len(), 4);
        let (first, last, total) = (0.0, 3.0, 9_000_000);
        // Half is at 1.5 s: 6 MB in the last 1.5 s.
        assert_eq!(
            steady(&[c.clone()], total, first, last),
            Some((6_000_000, 1.5))
        );
        // Without a sample before the middle there is no steady rate.
        c.progress.clear();
        assert_eq!(steady(&[c], total, first, last), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn busiest_thread_is_measured() {
        let meter = CpuMeter::start();
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed() < Duration::from_millis(200) {
            x = std::hint::black_box(x.wrapping_add(1));
        }
        let cpu = meter.read().expect("Linux");
        // One thread spun for most of the time.
        assert!(
            cpu.busiest_thread > 0.5 && cpu.busiest_thread <= cpu.cores + 0.05,
            "{cpu:?}"
        );
    }
}
