//! Statistics of a run: the simulator's counters per link direction, QUIC's
//! view of a connection, and the CPU time of the process.

use std::{collections::BTreeMap, time::Instant};

use gns::core::{DropReason, Snapshot, stats::HistogramSummary};
use golem_p2p::iroh::endpoint::Connection as IrohConnection;
use serde::Serialize;

/// The simulator's counters of one link direction.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DirectionSummary {
    /// `"from->to"`.
    pub name: String,
    /// Packets offered to the direction (entered its queue or were dropped
    /// there).
    pub offered_packets: u64,
    /// Packets delivered to the far end.
    pub delivered_packets: u64,
    /// Bytes delivered (IP size, headers included).
    pub delivered_bytes: u64,
    /// Drops by reason (only non-zero reasons).
    pub drops: BTreeMap<&'static str, u64>,
    /// Most packets waiting in the queue at once.
    pub queue_max_packets: u64,
    /// Most bytes waiting in the queue at once.
    pub queue_max_bytes: u64,
    /// Packets admitted later than their logical time.
    pub late_admissions: u64,
    /// Release time minus modelled arrival time, ns.
    pub release_error: HistogramSummary,
    /// Modelled one-way delay of delivered packets, ns.
    pub delay: HistogramSummary,
}

/// Summary of a simulator snapshot: every link direction that carried
/// traffic, and the drops outside links.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SimSummary {
    /// Network time of the snapshot, ns.
    pub time_ns: u64,
    /// Directions with at least one offered packet.
    pub directions: Vec<DirectionSummary>,
    /// Datagrams sent by all sockets.
    pub socket_tx_packets: u64,
    /// Datagrams received by all sockets.
    pub socket_rx_packets: u64,
    /// Drops at hosts and sockets by reason (no socket, receive buffer full,
    /// no route, overload).
    pub host_drops: BTreeMap<&'static str, u64>,
    /// Drops because the simulator could not keep up. Non-zero means the
    /// run does not model the configured network: discard it.
    pub overload_drops: u64,
    /// Largest release error of any direction, ns: how late the simulator
    /// delivered a packet against its modelled arrival time.
    pub release_error_max_ns: u64,
    /// Largest 99.9th percentile release error of any direction, ns.
    pub release_error_p999_ns: u64,
    /// Largest median release error of any direction, ns.
    pub release_error_p50_ns: u64,
}

impl SimSummary {
    /// Summarises `snap`.
    pub fn of(snap: &Snapshot) -> Self {
        let mut s = SimSummary {
            time_ns: snap.time,
            overload_drops: gns::overload_drops(snap),
            ..Default::default()
        };
        for d in snap.links.iter().flat_map(|l| l.directions.iter()) {
            let st = &d.stats;
            if st.offered_packets == 0 {
                continue;
            }
            let release_error = st.release_error.summary();
            s.release_error_max_ns = s.release_error_max_ns.max(release_error.max);
            s.release_error_p999_ns = s.release_error_p999_ns.max(release_error.p999);
            s.release_error_p50_ns = s.release_error_p50_ns.max(release_error.p50);
            s.directions.push(DirectionSummary {
                name: d.name.clone(),
                offered_packets: st.offered_packets,
                delivered_packets: st.delivered_packets,
                delivered_bytes: st.delivered_bytes,
                drops: drops(st.drops.iter()),
                queue_max_packets: st.queue_max_packets,
                queue_max_bytes: st.queue_max_bytes,
                late_admissions: st.late_admissions,
                release_error,
                delay: st.delay.summary(),
            });
        }
        let mut host = BTreeMap::new();
        for n in &snap.nodes {
            for (r, c) in n.stats.drops.iter() {
                *host.entry(r.name()).or_insert(0) += c;
            }
        }
        for sock in &snap.sockets {
            s.socket_tx_packets += sock.stats.tx_packets;
            s.socket_rx_packets += sock.stats.rx_packets;
            for (r, c) in sock.stats.drops.iter() {
                *host.entry(r.name()).or_insert(0) += c;
            }
        }
        host.retain(|_, c| *c > 0);
        s.host_drops = host;
        s
    }

    /// The direction named `"from->to"`.
    pub fn direction(&self, name: &str) -> Option<&DirectionSummary> {
        self.directions.iter().find(|d| d.name == name)
    }

    /// Packets dropped by links for `reason`, all directions.
    pub fn link_drops(&self, reason: DropReason) -> u64 {
        self.directions
            .iter()
            .filter_map(|d| d.drops.get(reason.name()))
            .sum()
    }

    /// `true` unless the simulator dropped packets because it could not
    /// keep up.
    pub fn is_valid(&self) -> bool {
        self.overload_drops == 0
    }

    /// One line per direction, for people.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        for d in &self.directions {
            let drops: Vec<String> = d.drops.iter().map(|(r, c)| format!("{r}={c}")).collect();
            out.push_str(&format!(
                "  {}: offered={} delivered={} drops[{}] queue_max={}p/{}KiB release_err p50={:.1}us \
                 p99={:.1}us p99.9={:.1}us max={:.1}us late={}\n",
                d.name,
                d.offered_packets,
                d.delivered_packets,
                drops.join(" "),
                d.queue_max_packets,
                d.queue_max_bytes / 1024,
                d.release_error.p50 as f64 / 1e3,
                d.release_error.p99 as f64 / 1e3,
                d.release_error.p999 as f64 / 1e3,
                d.release_error.max as f64 / 1e3,
                d.late_admissions,
            ));
        }
        out
    }
}

fn drops(it: impl Iterator<Item = (DropReason, u64)>) -> BTreeMap<&'static str, u64> {
    it.filter(|(_, c)| *c > 0)
        .map(|(r, c)| (r.name(), c))
        .collect()
}

/// QUIC's view of the selected path of a connection.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct QuicStats {
    /// Smoothed round-trip time, ms.
    pub rtt_ms: f64,
    /// Congestion window, bytes.
    pub cwnd: u64,
    /// Current path MTU (UDP payload), bytes.
    pub mtu: u16,
    /// Packets sent on the path.
    pub sent_packets: u64,
    /// Packets declared lost.
    pub lost_packets: u64,
    /// Bytes declared lost.
    pub lost_bytes: u64,
    /// Congestion events (window reductions).
    pub congestion_events: u64,
    /// Congestion events found spurious later.
    pub spurious_congestion_events: u64,
    /// UDP datagrams the connection sent, all paths.
    pub udp_tx_datagrams: u64,
    /// UDP datagrams the connection received, all paths.
    pub udp_rx_datagrams: u64,
}

impl QuicStats {
    /// Statistics of `conn`'s selected path (zero if none is selected).
    pub fn of(conn: &IrohConnection) -> Self {
        let c = conn.stats();
        let mut q = QuicStats {
            udp_tx_datagrams: c.udp_tx.datagrams,
            udp_rx_datagrams: c.udp_rx.datagrams,
            ..Default::default()
        };
        if let Some(p) = conn.paths().iter().find(|p| p.is_selected()) {
            let s = p.stats();
            q.rtt_ms = s.rtt.as_secs_f64() * 1e3;
            q.cwnd = s.cwnd;
            q.mtu = s.current_mtu;
            q.sent_packets = s.sent_packets;
            q.lost_packets = s.lost_packets;
            q.lost_bytes = s.lost_bytes;
            q.congestion_events = s.congestion_events;
            q.spurious_congestion_events = s.spurious_congestion_events;
        }
        q
    }
}

/// Clock ticks per second of `/proc` CPU times (`USER_HZ`, 100 on Linux).
const TICKS: f64 = 100.0;

/// Name and CPU seconds (user and system) from a `/proc/.../stat` line.
fn proc_cpu(stat: &str) -> Option<(String, f64)> {
    let (head, rest) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1.to_string();
    let f: Vec<&str> = rest.split_whitespace().collect();
    let user: f64 = f.get(11)?.parse().ok()?;
    let sys: f64 = f.get(12)?.parse().ok()?;
    Some((name, (user + sys) / TICKS))
}

/// CPU seconds of the process and of each of its threads (Linux `/proc`;
/// empty elsewhere).
#[derive(Debug, Clone, Default)]
struct CpuTimes {
    total: f64,
    /// Thread ID, name, seconds.
    threads: BTreeMap<u64, (String, f64)>,
}

impl CpuTimes {
    fn now() -> Self {
        let mut c = CpuTimes::default();
        if let Some((_, t)) = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|s| proc_cpu(&s))
        {
            c.total = t;
        }
        let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
            return c;
        };
        for e in dir.flatten() {
            let Some(tid) = e.file_name().to_str().and_then(|s| s.parse().ok()) else {
                continue;
            };
            if let Some(v) = std::fs::read_to_string(e.path().join("stat"))
                .ok()
                .and_then(|s| proc_cpu(&s))
            {
                c.threads.insert(tid, v);
            }
        }
        c
    }
}

/// Measures the CPU use of the process over an interval.
#[derive(Debug, Clone)]
pub struct CpuMeter {
    start: Instant,
    times: CpuTimes,
}

/// CPU use over an interval, in cores (CPU seconds per second). Resolution
/// 10 ms of CPU time per thread.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CpuUse {
    /// The whole process.
    pub cores: f64,
    /// The simulator's worker threads (`gns-worker-*`).
    pub simulator_cores: f64,
    /// tokio's threads (`tokio-rt-worker`, `tokio-runtime-worker`).
    pub tokio_cores: f64,
    /// The busiest single thread: near 1.0 means that thread limits.
    pub max_thread_cores: f64,
}

impl CpuMeter {
    /// Starts measuring.
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
            times: CpuTimes::now(),
        }
    }

    /// CPU use since [`start`](Self::start).
    pub fn read(&self) -> CpuUse {
        let wall = self.start.elapsed().as_secs_f64().max(1e-9);
        let now = CpuTimes::now();
        let mut u = CpuUse {
            cores: (now.total - self.times.total) / wall,
            ..Default::default()
        };
        for (tid, (name, t)) in &now.threads {
            let before = self.times.threads.get(tid).map_or(0.0, |(_, t)| *t);
            let cores = (t - before) / wall;
            if name.starts_with("gns-worker") {
                u.simulator_cores += cores;
            } else if name.starts_with("tokio-r") {
                u.tokio_cores += cores;
            }
            u.max_thread_cores = u.max_thread_cores.max(cores);
        }
        u
    }
}

/// Resident memory of the process (Linux `/proc/self/status`; zero
/// elsewhere).
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Memory {
    /// Resident set size now, bytes.
    pub rss: u64,
    /// Peak resident set size since the process started or since
    /// [`Memory::reset_peak`], bytes.
    pub peak_rss: u64,
}

impl Memory {
    /// Current values.
    pub fn now() -> Self {
        let mut m = Memory::default();
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return m;
        };
        for line in status.lines() {
            let kib = |rest: &str| -> u64 {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .unwrap_or(0)
                    * 1024
            };
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                m.rss = kib(rest);
            } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                m.peak_rss = kib(rest);
            }
        }
        m
    }

    /// Resets the peak to the current resident set size (Linux 4.0 and
    /// later); returns whether that worked.
    pub fn reset_peak() -> bool {
        std::fs::write("/proc/self/clear_refs", "5").is_ok()
    }
}
