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
    pub error: Option<String>,
}

impl SideResult {
    pub fn complete(&self) -> bool {
        self.error.is_none() && self.conns.iter().all(|c| c.done && c.error.is_none())
    }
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
}

impl CpuMeter {
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
            times: cpu_times(),
        }
    }

    pub fn read(&self) -> Option<Cpu> {
        let (u0, s0) = self.times?;
        let (u1, s1) = cpu_times()?;
        let wall_s = self.start.elapsed().as_secs_f64();
        let (user_s, sys_s) = (u1 - u0, s1 - s0);
        Some(Cpu {
            user_s: round(user_s, 2),
            sys_s: round(sys_s, 2),
            wall_s: round(wall_s, 3),
            cores: round((user_s + sys_s) / wall_s.max(1e-9), 3),
            threads: THREADS.get().copied().unwrap_or(0),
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
    }
    let seconds = if last > first { last - first } else { 0.0 };
    let (mib_s, gbit_s) = rate(bytes, seconds);
    let t = &spec.tcp;
    let smoltcp = spec.carrier != crate::spec::Carrier::Raw;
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
        },
        "conns": conns,
        "link": smoltcp.then(|| json!({"dialer": dialer.link, "listener": listener.link})),
        "cpu": cpu,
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
        ": {} MiB/s ({} Gbit/s), {:.1} MiB in {} s",
        total["mib_s"],
        total["gbit_s"],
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
    if let Some(cpu) = v["cpu"].as_object() {
        let parts: Vec<String> = cpu
            .iter()
            .filter_map(|(k, c)| Some(format!("{k} {}", c["cores"].as_f64()?)))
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
