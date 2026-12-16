//! Results of one end of a run and the run's report, with the same
//! definitions as `smoltcp-experiments` (`src/report.rs` there): the steady
//! rate, the CPU meter with the busiest thread, and the JSON field names. The
//! code is copied, not shared, so that this crate stays out of the workspace.

use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One flow of bulk data as one end saw it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConnSide {
    pub index: usize,
    /// Bytes this end sent (handed to the library) or received.
    pub bytes: u64,
    /// Seconds from this end's start of the run: the sender's are when it
    /// began and when it handed over its last message, the receiver's are
    /// its first and last byte.
    pub first_s: Option<f64>,
    pub last_s: Option<f64>,
    pub done: bool,
    pub error: Option<String>,
    /// The receiver's bytes so far, every `PROGRESS_EVERY` seconds at
    /// most: (seconds as in `first_s`, bytes). For the steady rate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub progress: Vec<(f64, u64)>,
    /// VPN runs: the requestor's port of the connection (both ends know
    /// it), when the connection was established, the receiver's longest
    /// time without data between two arrivals (ms), its bytes per second
    /// of the run, and the TCP counters of this end (`sniffer.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub established_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_max_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub per_second: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<Value>,
    /// `--vm kernel`, the VM's side: the kernel's own view of the
    /// connection (TCP_INFO, from the VM's agent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<Value>,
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

/// The steady part of a transfer the receiver saw from `first` to `last`:
/// bytes and seconds from the latest `progress` sample at or before half
/// the transfer to its end. `None` without such a sample.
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cpu {
    pub user_s: f64,
    pub sys_s: f64,
    pub wall_s: f64,
    /// (user + sys) / wall: the cores the process kept busy on average.
    pub cores: f64,
    /// Threads of the process at the end of the interval.
    pub threads: usize,
    /// The same for the busiest thread: near 1.0, that thread was the
    /// limit.
    pub busiest_thread: f64,
    /// Name of the busiest thread.
    pub busiest_name: Option<String>,
}

/// CPU seconds and name of each thread of this process by thread ID.
fn thread_times() -> std::collections::HashMap<u64, (f64, String)> {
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
        let Some((head, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let name = head.split_once('(').map_or("", |(_, n)| n).to_string();
        let f: Vec<&str> = rest.split_whitespace().collect();
        let tick = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
        m.insert(tid, ((tick(11) + tick(12)) / 100.0, name));
    }
    m
}

/// CPU time of this process so far, from `/proc/self/stat` (user and
/// system seconds, at 100 ticks per second).
fn cpu_times() -> Option<(f64, f64)> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let user: f64 = fields.get(11)?.parse().ok()?;
    let sys: f64 = fields.get(12)?.parse().ok()?;
    Some((user / 100.0, sys / 100.0))
}

/// Measures the CPU time of this process over an interval.
pub struct CpuMeter {
    start: Instant,
    times: Option<(f64, f64)>,
    threads: std::collections::HashMap<u64, (f64, String)>,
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
        let now = thread_times();
        let (busiest, name) = now
            .iter()
            .map(|(tid, (s, n))| {
                let before = self.threads.get(tid).map_or(0.0, |(b, _)| *b);
                (s - before, n.clone())
            })
            .fold(
                (0.0, None),
                |acc, (s, n)| {
                    if s > acc.0 { (s, Some(n)) } else { acc }
                },
            );
        Some(Cpu {
            user_s: round(user_s, 2),
            sys_s: round(sys_s, 2),
            wall_s: round(wall_s, 3),
            cores: round((user_s + sys_s) / wall_s.max(1e-9), 3),
            threads: now.len(),
            busiest_thread: round(busiest / wall_s.max(1e-9), 3),
            busiest_name: name,
        })
    }
}

/// Peak and current resident memory of this process (`VmHWM`, `VmRSS`
/// in `/proc/self/status`), KiB.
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

pub fn round(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (v * f).round() / f
}

/// MiB/s and Gbit/s.
pub fn rate(bytes: u64, seconds: f64) -> (Value, Value) {
    if seconds <= 0.0 {
        return (Value::Null, Value::Null);
    }
    let per_s = bytes as f64 / seconds;
    (
        json!(round(per_s / (1 << 20) as f64, 2)),
        json!(round(per_s * 8.0 / 1e9, 4)),
    )
}

/// The `total` of a report from the receiver's flows: bytes from its first
/// to its last byte, and the steady rate over the second half.
pub fn total(receiver: &[ConnSide]) -> Value {
    let (mut bytes, mut first, mut last) = (0u64, f64::INFINITY, f64::NEG_INFINITY);
    for c in receiver {
        if let (Some(a), Some(b)) = (c.first_s, c.last_s) {
            bytes += c.bytes;
            first = first.min(a);
            last = last.max(b);
        }
    }
    let seconds = if last > first { last - first } else { 0.0 };
    let (mib_s, gbit_s) = rate(bytes, seconds);
    let (steady_mib_s, steady_gbit_s) = match steady(receiver, bytes, first, last) {
        Some((b, s)) if seconds > 0.0 => rate(b, s),
        _ => (Value::Null, Value::Null),
    };
    json!({
        "bytes": bytes,
        "seconds": round(seconds, 4),
        "mib_s": mib_s,
        "gbit_s": gbit_s,
        "steady_mib_s": steady_mib_s,
        "steady_gbit_s": steady_gbit_s,
        // Time to first byte: the receiver's first byte, from its start of
        // the run.
        "ttfb_ms": first.is_finite().then(|| round(first * 1000.0, 2)),
    })
}

/// Latencies of requests, in milliseconds: count and percentiles.
pub fn latencies(mut ms: Vec<f64>, errors: u64, sent: u64) -> Value {
    ms.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| -> Value {
        if ms.is_empty() {
            return Value::Null;
        }
        let i = ((p / 100.0) * (ms.len() - 1) as f64).round() as usize;
        json!(round(ms[i.min(ms.len() - 1)], 3))
    };
    let mean = (!ms.is_empty()).then(|| round(ms.iter().sum::<f64>() / ms.len() as f64, 3));
    json!({
        "sent": sent,
        "answered": ms.len(),
        "errors": errors,
        "min_ms": pct(0.0),
        "p50_ms": pct(50.0),
        "p90_ms": pct(90.0),
        "p99_ms": pct(99.0),
        "max_ms": pct(100.0),
        "mean_ms": mean,
    })
}

pub fn unix_time() -> f64 {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    round(t.as_secs_f64(), 3)
}

/// One line for people.
pub fn human(v: &Value) -> String {
    let total = &v["total"];
    let mut s = format!(
        "{} {} {} path={}: {} MiB/s (steady {}), {:.1} MiB in {} s",
        v["mode"].as_str().unwrap_or("?"),
        v["carrier"].as_str().unwrap_or("?"),
        v["direction"].as_str().unwrap_or("?"),
        v["path"]["start"].as_str().unwrap_or("?"),
        total["mib_s"],
        total["steady_mib_s"],
        total["bytes"].as_u64().unwrap_or(0) as f64 / (1 << 20) as f64,
        total["seconds"],
    );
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
    if v["complete"] != json!(true) {
        s += &format!(", INCOMPLETE: {}", v["error"]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_rate_is_the_second_half() {
        // The same case as in smoltcp-experiments: 1 MB in the first
        // second, then 4 MB per second for two seconds.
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
        let (first, last, total) = (0.0, 3.0, 9_000_000);
        assert_eq!(
            steady(&[c.clone()], total, first, last),
            Some((6_000_000, 1.5))
        );
        c.progress.clear();
        assert_eq!(steady(&[c], total, first, last), None);
    }

    #[test]
    fn percentiles() {
        let v = latencies((1..=100).map(f64::from).collect(), 0, 100);
        assert_eq!(v["p50_ms"], json!(51.0));
        assert_eq!(v["p99_ms"], json!(99.0));
        assert_eq!(v["max_ms"], json!(100.0));
        assert_eq!(latencies(Vec::new(), 1, 1)["p50_ms"], Value::Null);
    }
}
