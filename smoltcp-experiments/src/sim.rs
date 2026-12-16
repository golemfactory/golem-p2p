//! The `sim` mode: a whole scenario in this process. The nodes are
//! golem-p2p endpoints on a simulated network (golem-p2p-sim), each with
//! one smoltcp interface; their IP packets travel between them over the
//! QUIC connection of each pair, by the scenario's carrier (`carrier.rs`);
//! the scenario's TCP transfers run between the interfaces (`router.rs`).
//!
//! A node may run Linux's TCP instead of smoltcp (`tcp.stack = "kernel"`,
//! `kernel/`): its packets come from a TUN device in a network namespace.
//!
//! A run: start the simulator, bind one endpoint per node, connect every
//! pair that has a transfer (unless `run.preconnect = false`), start the
//! stacks, let the clients connect at their start times, wait until every
//! connection finished (or the last transfer's end plus `run.grace`), then
//! collect: per TCP connection the bytes, rates, time to the first byte,
//! stalls and the TCP counters from the packets; per pair the QUIC
//! statistics and what the carriers dropped; per run the simulator's
//! counters, the CPU time and the peak memory. One JSON line per run on
//! stdout, a summary for people on stderr.

use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use clap::Args;
use golem_p2p::NodeId;
use golem_p2p_sim::{
    DEFAULT_PORT, SimNet, SimNode,
    bulk::{jain, mib_s},
    gns,
    stats::{CpuMeter, CpuUse, Memory, QuicStats, SimSummary},
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use crate::{
    carrier::{CarrierStats, DatagramOptions, NodeShared, datagram_margin},
    kernel::{self, KernelTcp},
    link::FlowStats,
    report::round,
    residency::{self, Regions},
    router::{self, ConnOutcome, ConnPlan, Meter, NodeOutcome, NodePlan, Work},
    scenario::{Dir, Kind, Lanes, MtuPolicy, Oversized, Scenario, TcpStack},
};

/// Arguments of `sim`.
#[derive(Args, Debug, Clone)]
pub struct SimArgs {
    /// The scenario (TOML), see README.md and `scenarios/`.
    #[arg(long)]
    pub scenario: PathBuf,
    /// Changes a value of the scenario: `key=value` with a dotted key, e.g.
    /// `--set tcp.buffer=8MiB --set transfer.0.connections=4`. Repeatable,
    /// applied in order.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub sets: Vec<String>,
    /// Runs of the scenario, each on a new simulated network.
    #[arg(long, default_value_t = 1)]
    pub repeat: u32,
    /// Free text copied into the JSON lines (e.g. the cell of a matrix).
    #[arg(long)]
    pub label: Option<String>,
    /// Only check the scenario and plan its connections: print the
    /// scenario as a run would use it (a JSON line of kind `check`), run
    /// nothing.
    #[arg(long)]
    pub check: bool,
}

impl SimArgs {
    pub fn load(&self) -> anyhow::Result<(Scenario, PathBuf)> {
        crate::scenario::load(&self.scenario, &self.sets)
    }
}

/// Runs the scenario `args.repeat` times; `Ok(false)` if a run did not
/// complete or the simulator could not keep up.
pub async fn run(args: &SimArgs) -> anyhow::Result<bool> {
    let (sc, base) = args.load()?;
    if args.check {
        let mut sc = sc.clone();
        let topo = sc.network.topology(&base)?;
        sc.resolve_nodes(&topo)?;
        let (conns, _) = plan(&sc)?;
        let check = json!({
            "kind": "check",
            "label": args.label,
            "connections": conns.len(),
            "scenario": sc,
        });
        println!("{check}");
        return Ok(true);
    }
    let mut all_ok = true;
    let mut totals = Vec::new();
    for rep in 0..args.repeat.max(1) {
        let v = run_once(&sc, &base, rep, args.label.as_deref()).await?;
        all_ok &= v["complete"] == json!(true) && v["valid"] == json!(true);
        if let Some(t) = v["total"]["steady_mib_s"].as_f64() {
            totals.push(t);
        }
        println!("{v}");
        eprintln!("{}", human(&v));
    }
    if totals.len() > 1 {
        let (med, lo, hi) = median_range(&totals);
        eprintln!(
            "{} runs: total steady {med:.1} MiB/s (median), range {lo:.1} .. {hi:.1}",
            totals.len()
        );
    }
    Ok(all_ok)
}

/// Median, minimum and maximum.
pub fn median_range(v: &[f64]) -> (f64, f64, f64) {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    let n = s.len();
    let med = if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    };
    (med, s[0], s[n - 1])
}

/// The error of a connection that had data on its way at the deadline.
const NOT_FINISHED: &str = "did not finish before the deadline";

/// One TCP connection of the run.
#[derive(Debug, Clone)]
pub(crate) struct Planned {
    slot: usize,
    transfer: usize,
    index: usize,
    client: usize,
    server: usize,
    pub(crate) client_port: u16,
    server_port: u16,
    lane: u32,
}

/// First port of the servers (plus the transfer's index) and of the
/// clients (plus the connection's slot). With a kernel node the clients'
/// first port is drawn per run above `CLIENT_PORT`: the kernel keeps a
/// closed connection's ports in TIME-WAIT for a minute.
const SERVER_PORT: u16 = 5001;
const CLIENT_PORT: u16 = 20000;

pub(crate) fn plan(sc: &Scenario) -> anyhow::Result<(Vec<Planned>, Vec<Vec<ConnPlan>>)> {
    plan_seeded(sc, None)
}

/// `plan`, with the kernel's client ports drawn from `seed` if given: the
/// two processes of the router carrier draw the same (from the run's ID).
pub(crate) fn plan_seeded(
    sc: &Scenario,
    seed: Option<u64>,
) -> anyhow::Result<(Vec<Planned>, Vec<Vec<ConnPlan>>)> {
    let total: usize = sc.transfers.iter().map(|t| t.connections).sum();
    let kernel = (0..sc.nodes.len()).any(|i| sc.tcp_of(i).stack == TcpStack::Kernel);
    let client_base = if kernel && total < 40_000 {
        let draw = seed.unwrap_or_else(crate::rand_u64);
        CLIENT_PORT as usize + (draw % (45_000 - total as u64)) as usize
    } else {
        CLIENT_PORT as usize
    };
    let mut conns = Vec::new();
    let mut per_node = vec![Vec::new(); sc.nodes.len()];
    let mut pair_count: HashMap<(usize, usize), u32> = HashMap::new();
    let addr = |i: usize| sc.nodes[i].addr.expect("addresses are filled in");
    // Connections per pair, over all transfers (`tcp.buffers = "split"`).
    let mut pair_total: HashMap<(usize, usize), usize> = HashMap::new();
    for t in &sc.transfers {
        let a = sc.node_index(&t.client).expect("checked");
        let b = sc.node_index(&t.server).expect("checked");
        *pair_total.entry((a.min(b), a.max(b))).or_default() += t.connections;
    }
    for (ti, t) in sc.transfers.iter().enumerate() {
        let client = sc.node_index(&t.client).expect("checked");
        let server = sc.node_index(&t.server).expect("checked");
        let amount_total = t.amount.unwrap_or(u64::MAX);
        // The receiving application's rate limit.
        let read_rate = t.read_rate()?;
        let on_pair = pair_total[&(client.min(server), client.max(server))];
        for k in 0..t.connections {
            let slot = conns.len();
            let client_port = u16::try_from(client_base + slot)
                .ok()
                .filter(|p| *p < u16::MAX)
                .ok_or_else(|| anyhow::anyhow!("too many connections"))?;
            let server_port = u16::try_from(usize::from(SERVER_PORT) + ti)
                .ok()
                .filter(|p| *p < CLIENT_PORT)
                .ok_or_else(|| anyhow::anyhow!("too many transfers"))?;
            let n = pair_count
                .entry((client.min(server), client.max(server)))
                .or_insert(0);
            let lane = match (sc.carrier.kind, sc.carrier.lanes) {
                (k, _) if k.is_datagram() => 0,
                (_, Lanes::Fixed(l)) => *n % l,
                (_, Lanes::PerConnection) => *n,
            };
            *n += 1;
            let amount = if amount_total == u64::MAX {
                u64::MAX
            } else {
                let per = amount_total / t.connections as u64;
                per + if k == 0 {
                    amount_total % t.connections as u64
                } else {
                    0
                }
            };
            let (cw, sw) = match (t.kind, t.direction) {
                (Kind::Bulk, Dir::Upload) => (Work::Send { amount }, Work::Receive),
                (Kind::Bulk, Dir::Download) => (Work::Receive, Work::Send { amount }),
                (Kind::Requests, _) => (
                    Work::Requester {
                        every: t.every,
                        request: t.request,
                        response: t.response,
                    },
                    Work::Responder {
                        request: t.request,
                        response: t.response,
                    },
                ),
                (Kind::Idle, _) => (Work::Idle, Work::Idle),
            };
            let base = ConnPlan {
                slot,
                transfer: ti,
                index: k,
                peer: server,
                peer_addr: addr(server),
                lane,
                client: true,
                local_port: client_port,
                remote_port: server_port,
                start: t.start_of(k),
                end: t.start + t.duration,
                work: cw,
                read_rate: if t.direction == Dir::Download {
                    read_rate
                } else {
                    None
                },
                buffers: sc.tcp_of(client).socket_buffers(on_pair),
                first_request: None,
            };
            per_node[server].push(ConnPlan {
                peer: client,
                peer_addr: addr(client),
                client: false,
                local_port: server_port,
                remote_port: client_port,
                work: sw,
                read_rate: if t.direction == Dir::Upload {
                    read_rate
                } else {
                    None
                },
                buffers: sc.tcp_of(server).socket_buffers(on_pair),
                ..base.clone()
            });
            per_node[client].push(base);
            conns.push(Planned {
                slot,
                transfer: ti,
                index: k,
                client,
                server,
                client_port,
                server_port,
                lane,
            });
        }
    }
    Ok((conns, per_node))
}

/// Received bytes per connection slot over time.
#[derive(Debug, Default)]
struct Timeline {
    /// Seconds since the start of the run, and the bytes of every slot.
    samples: Vec<(f64, Vec<u64>)>,
    /// Once a second: the process and the nodes' socket buffers.
    seconds: Vec<Second>,
}

/// The process at the end of a second of the run.
#[derive(Debug, Default)]
struct Second {
    /// Seconds since the start of the run.
    t: f64,
    rss: u64,
    /// Per node: bytes of its socket buffers in memory.
    resident: Vec<Option<u64>>,
    /// CPU seconds of each thread so far (`thread_cpu`).
    threads: Vec<(u64, String, f64)>,
}

/// The busiest thread, second by second: cores (CPU seconds per second)
/// and the thread's name, from one second sample to the next.
fn busiest_per_second(seconds: &[Second]) -> Vec<(f64, String)> {
    seconds
        .windows(2)
        .filter(|w| w[1].t > w[0].t)
        .map(|w| {
            let dt = w[1].t - w[0].t;
            w[1].threads
                .iter()
                .map(|(tid, name, cpu)| {
                    let before = w[0]
                        .threads
                        .iter()
                        .find(|x| x.0 == *tid)
                        .map_or(0.0, |x| x.2);
                    ((cpu - before) / dt, name.clone())
                })
                .fold((0.0, String::new()), |a, b| if b.0 > a.0 { b } else { a })
        })
        .collect()
}

impl Timeline {
    /// Bytes of `slot` at `t` (linear between samples).
    fn at(&self, slot: usize, t: f64) -> f64 {
        let s = &self.samples;
        if s.is_empty() || t <= s[0].0 {
            return 0.0;
        }
        let i = s.partition_point(|x| x.0 < t);
        if i >= s.len() {
            return s.last().expect("non-empty").1[slot] as f64;
        }
        let (t0, v0) = (s[i - 1].0, s[i - 1].1[slot] as f64);
        let (t1, v1) = (s[i].0, s[i].1[slot] as f64);
        if t1 <= t0 {
            return v1;
        }
        v0 + (v1 - v0) * (t - t0) / (t1 - t0)
    }

    /// Bytes per second of `slots` together from `a` to `b`.
    fn rate(&self, slots: &[usize], a: f64, b: f64) -> f64 {
        if b <= a {
            return 0.0;
        }
        slots
            .iter()
            .map(|&s| self.at(s, b) - self.at(s, a))
            .sum::<f64>()
            / (b - a)
    }
}

/// QUIC's view of a pair's connection over the run (sampled).
#[derive(Debug, Clone, Default, Serialize)]
struct QuicSampled {
    rtt_min_ms: f64,
    rtt_max_ms: f64,
    rtt_mean_ms: f64,
    rtt_p50_ms: f64,
    rtt_p99_ms: f64,
    cwnd_max: u64,
    samples: u64,
    /// The path MTU (UDP payload) over the run: least and most, and each
    /// change (seconds since the start, new MTU; the first 20).
    mtu_min: u16,
    mtu_max: u16,
    mtu_changes: Vec<(f64, u16)>,
}

#[derive(Debug, Default)]
struct QuicAgg {
    rtt_min: f64,
    rtt_max: f64,
    rtt_sum: f64,
    rtts: Vec<f64>,
    cwnd_max: u64,
    n: u64,
    mtu_min: u16,
    mtu_max: u16,
    mtu_last: u16,
    mtu_changes: Vec<(f64, u16)>,
}

impl QuicAgg {
    fn summary(&self) -> QuicSampled {
        let mut r = self.rtts.clone();
        r.sort_by(f64::total_cmp);
        let q = |f: f64| {
            r.get(((r.len() as f64 * f).ceil() as usize).saturating_sub(1))
                .copied()
                .unwrap_or(0.0)
        };
        QuicSampled {
            rtt_min_ms: round(self.rtt_min, 2),
            rtt_max_ms: round(self.rtt_max, 2),
            rtt_mean_ms: round(self.rtt_sum / self.n.max(1) as f64, 2),
            rtt_p50_ms: round(q(0.5), 2),
            rtt_p99_ms: round(q(0.99), 2),
            cwnd_max: self.cwnd_max,
            samples: self.n,
            mtu_min: self.mtu_min,
            mtu_max: self.mtu_max,
            mtu_changes: self.mtu_changes.clone(),
        }
    }
}

/// Samples the receive meter and QUIC's RTT and window until `stop`.
async fn sample(
    t0: Instant,
    every: Duration,
    meter: Meter,
    nodes: Vec<SimNode>,
    agg: Arc<Mutex<HashMap<(usize, usize), QuicAgg>>>,
    regions: Vec<Regions>,
    mut stop: watch::Receiver<bool>,
) -> Timeline {
    let mut tl = Timeline::default();
    let read = |m: &Meter| m.iter().map(|a| a.load(Ordering::Relaxed)).collect();
    let start = tokio::time::Instant::from_std(t0);
    tokio::time::sleep_until(start).await;
    tl.samples.push((0.0, read(&meter)));
    let mut next_second = 0.0;
    let mut tick = tokio::time::interval_at(start + every, every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.changed() => {}
        }
        let now = Instant::now();
        let t = now.saturating_duration_since(t0).as_secs_f64();
        tl.samples.push((t, read(&meter)));
        if t >= next_second && !*stop.borrow() {
            // Off the runtime's workers: the page tables of large buffers
            // take a while to read.
            next_second += 1.0;
            let regs: Vec<Vec<(usize, usize)>> = regions
                .iter()
                .map(|r| r.lock().expect("poisoned").clone())
                .collect();
            let (resident, threads, rss) = tokio::task::spawn_blocking(move || {
                (
                    regs.iter().map(|r| residency::resident(r)).collect(),
                    thread_cpu(),
                    Memory::now().rss,
                )
            })
            .await
            .unwrap_or_default();
            tl.seconds.push(Second {
                t: round(now.saturating_duration_since(t0).as_secs_f64(), 3),
                rss,
                resident,
                threads,
            });
        }
        {
            let mut agg = agg.lock().expect("poisoned");
            for (i, n) in nodes.iter().enumerate() {
                for c in n.endpoint().connections() {
                    let q = QuicStats::of(c.iroh_connection());
                    if q.rtt_ms <= 0.0 {
                        continue;
                    }
                    let a = agg.entry((i, c.stable_id())).or_default();
                    if a.n == 0 || q.rtt_ms < a.rtt_min {
                        a.rtt_min = q.rtt_ms;
                    }
                    a.rtt_max = a.rtt_max.max(q.rtt_ms);
                    a.rtt_sum += q.rtt_ms;
                    if a.rtts.len() < 100_000 {
                        a.rtts.push(q.rtt_ms);
                    }
                    a.cwnd_max = a.cwnd_max.max(q.cwnd);
                    if a.n == 0 {
                        (a.mtu_min, a.mtu_max) = (q.mtu, q.mtu);
                    } else if q.mtu != a.mtu_last && a.mtu_changes.len() < 20 {
                        a.mtu_changes.push((round(t, 3), q.mtu));
                    }
                    a.mtu_min = a.mtu_min.min(q.mtu);
                    a.mtu_max = a.mtu_max.max(q.mtu);
                    a.mtu_last = q.mtu;
                    a.n += 1;
                }
            }
        }
        if *stop.borrow() {
            return tl;
        }
    }
}

/// Waits until the path MTU of every pair's connection, both ways, has
/// stayed the same for a second and for ten round trips, at most 20 s.
async fn settle_mtu(nodes: &[SimNode], pairs: &BTreeSet<(usize, usize)>, ids: &[NodeId]) {
    let conns: Vec<_> = pairs
        .iter()
        .flat_map(|&(a, b)| [(a, b), (b, a)])
        .filter_map(|(from, to)| {
            nodes[from]
                .endpoint()
                .connections()
                .into_iter()
                .find(|c| c.peer().contains(&ids[to]))
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last: Vec<u16> = Vec::new();
    let mut since = Instant::now();
    while Instant::now() < deadline {
        let q: Vec<QuicStats> = conns
            .iter()
            .map(|c| QuicStats::of(c.iroh_connection()))
            .collect();
        let now: Vec<u16> = q.iter().map(|q| q.mtu).collect();
        if now != last {
            last = now;
            since = Instant::now();
        }
        let rtt = q.iter().map(|q| q.rtt_ms).fold(0.0, f64::max);
        let quiet = Duration::from_secs(1).max(Duration::from_secs_f64(rtt * 10.0 / 1e3));
        if since.elapsed() >= quiet {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// One side of a pair's QUIC connection at the end of the run.
#[derive(Debug, Clone, Serialize)]
struct PairSide {
    node: String,
    peer: String,
    /// Connections this node has to the peer (more than one: both dialed
    /// at once, and packets may take either).
    connections: usize,
    dialed: bool,
    quic: QuicStats,
    sampled: Option<QuicSampled>,
    /// DATAGRAM frames sent and received.
    datagram_frames_tx: u64,
    datagram_frames_rx: u64,
    stream_frames_tx: u64,
    stream_frames_rx: u64,
    /// Datagram carriers, the packets this node sent to the peer: handed to
    /// QUIC but never sent (QUIC's send buffer dropped them, or still held
    /// them at the end), sent but not received by the peer's QUIC (lost on
    /// the way: QUIC does not resend datagrams), received by the peer's
    /// QUIC but not read by its carrier (dropped from its full receive
    /// buffer, or still there at the end), and read but discarded (empty or
    /// larger than the MTU).
    #[serde(skip_serializing_if = "Option::is_none")]
    datagrams_dropped: Option<DatagramDrops>,
    /// The carrier of each lane to the peer.
    carrier: Vec<CarrierStats>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
struct DatagramDrops {
    unsent: u64,
    lost: u64,
    receiver: u64,
    discarded: u64,
}

pub async fn run_once(
    sc: &Scenario,
    base: &Path,
    rep: u32,
    label: Option<&str>,
) -> anyhow::Result<Value> {
    let mut sc = sc.clone();
    let topo = sc.network.topology(base)?;
    sc.resolve_nodes(&topo)?;
    let _ = Memory::reset_peak();
    let mem_before = Memory::now();
    let sim = SimNet::start(
        topo,
        gns::RtConfig {
            workers: sc.network.workers.max(1),
            spin: Duration::from_micros(sc.network.spin_us),
            ..Default::default()
        },
    )?;
    let mut nodes: Vec<SimNode> = Vec::new();
    let mut shared: Vec<Arc<NodeShared>> = Vec::new();
    let r = run_bound(&sc, &sim, &mut nodes, &mut shared, rep, label, mem_before).await;
    for s in &shared {
        s.shutdown();
    }
    let closing: Vec<_> = nodes
        .iter()
        .map(|n| {
            let ep = n.endpoint().clone();
            tokio::spawn(async move { ep.close().await })
        })
        .collect();
    for c in closing {
        let _ = tokio::time::timeout(Duration::from_secs(5), c).await;
    }
    drop(nodes);
    let snap = tokio::task::spawn_blocking(move || sim.shutdown(Duration::from_secs(2)))
        .await
        .context("stopping the simulator")?;
    let mut v = r?;
    let summary = SimSummary::of(&snap);
    v["valid"] = json!(summary.is_valid());
    v["simulator"] = sim_json(&summary);
    v["host"] = host_json();
    let reasons = cpu_limits(&v);
    v["cpu"]["limited"] = json!(!reasons.is_empty());
    v["cpu"]["limited_by"] = json!(reasons);
    Ok(v)
}

/// The machine: CPU model, the cores this process may use, the kernel and
/// the runtime's worker threads.
fn host_json() -> Value {
    let model = std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|c| {
        c.lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split_once(':'))
            .map(|x| x.1.trim().to_string())
    });
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|k| k.trim().to_string());
    json!({
        "cpu_model": model,
        "cores": std::thread::available_parallelism().map_or(0, usize::from),
        "kernel": kernel,
        "threads": crate::report::THREADS.get(),
    })
}

/// Average load of the busiest thread from which a run counts as limited
/// by the machine, and the same for one second.
const BUSIEST_AVG: f64 = 0.85;
const BUSIEST_SECOND: f64 = 0.95;

/// Why the machine rather than the simulated network may have limited a
/// run (empty: no sign of it): a thread near a full core on average or in
/// more than a tenth of the seconds, the runtime's workers or the process
/// near the cores they have, the simulator delivering packets late or
/// dropping them for overload, or a node's UDP socket overflowing.
fn cpu_limits(v: &Value) -> Vec<String> {
    let f = |x: &Value| x.as_f64().unwrap_or(0.0);
    let cpu = &v["cpu"];
    let mut r = Vec::new();
    let busiest = f(&cpu["max_thread_cores"]);
    if busiest >= BUSIEST_AVG {
        r.push(format!("busiest thread {busiest:.2} cores on average"));
    }
    if let Some(per_s) = cpu["busiest_thread_per_second"].as_array() {
        let hot = per_s.iter().filter(|x| f(x) >= BUSIEST_SECOND).count();
        if hot >= 2 && hot * 10 > per_s.len() {
            r.push(format!(
                "busiest thread at {BUSIEST_SECOND} of a core or more in {hot} of {} seconds",
                per_s.len()
            ));
        }
    }
    let threads = v["host"]["threads"].as_f64().unwrap_or(0.0);
    let tokio = f(&cpu["tokio_cores"]);
    if threads > 0.0 && tokio >= 0.85 * threads {
        r.push(format!("runtime workers {tokio:.2} of {threads} cores"));
    }
    let cores = f(&v["host"]["cores"]);
    let total = f(&cpu["cores"]);
    if cores > 0.0 && total >= 0.85 * cores {
        r.push(format!("process {total:.2} of {cores} cores"));
    }
    let sim = &v["simulator"];
    let late = f(&sim["release_error_p999_us"]);
    if late > 1000.0 {
        r.push(format!("simulator p99.9 release error {late:.0} us"));
    }
    if f(&sim["overload_drops"]) > 0.0 {
        r.push(format!(
            "simulator overload drops {}",
            sim["overload_drops"]
        ));
    }
    if let Some(n) = sim["host_drops"]["rx_buffer_full"].as_u64() {
        r.push(format!("{n} datagrams dropped at full UDP receive buffers"));
    }
    r
}

fn sim_json(s: &SimSummary) -> Value {
    json!({
        "overload_drops": s.overload_drops,
        "host_drops": s.host_drops,
        "release_error_p50_us": round(s.release_error_p50_ns as f64 / 1e3, 1),
        "release_error_p999_us": round(s.release_error_p999_ns as f64 / 1e3, 1),
        "release_error_max_us": round(s.release_error_max_ns as f64 / 1e3, 1),
        "directions": s.directions.iter().map(|d| json!({
            "name": d.name,
            "offered": d.offered_packets,
            "delivered": d.delivered_packets,
            "delivered_bytes": d.delivered_bytes,
            "drops": d.drops,
            "queue_max_packets": d.queue_max_packets,
            "queue_max_bytes": d.queue_max_bytes,
        })).collect::<Vec<_>>(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_bound(
    sc: &Scenario,
    sim: &SimNet,
    nodes: &mut Vec<SimNode>,
    shared: &mut Vec<Arc<NodeShared>>,
    rep: u32,
    label: Option<&str>,
    mem_before: Memory,
) -> anyhow::Result<Value> {
    // Endpoints, each on its host (several on one host get their own
    // ports).
    let mut ports: HashMap<String, u16> = HashMap::new();
    for (i, n) in sc.nodes.iter().enumerate() {
        let host = n.host.clone().unwrap_or_else(|| n.name.clone());
        let port = ports.entry(host.clone()).or_insert(DEFAULT_PORT);
        let node = sim
            .node(&host)
            .port(*port)
            .tuning(sc.tuning(i)?)
            .bind()
            .await
            .with_context(|| format!("binding node {}", n.name))?;
        *port += 1;
        nodes.push(node);
    }
    let ids: Vec<NodeId> = nodes.iter().map(SimNode::node_id).collect();
    let (conns, mut per_node) = plan(sc)?;
    let pairs: BTreeSet<(usize, usize)> = conns
        .iter()
        .map(|c| (c.client.min(c.server), c.client.max(c.server)))
        .collect();

    // The QUIC connections, before the clock starts: the lower index
    // dials, the other side waits until it sees the connection too.
    let datagram = sc.carrier.kind.is_datagram();
    let preconnect = sc.run.preconnect || datagram;
    let handshake_start = Instant::now();
    if preconnect {
        let dials: Vec<_> = pairs
            .iter()
            .map(|&(a, b)| {
                let ep = nodes[a].endpoint().clone();
                let to = ids[b];
                tokio::spawn(async move { ep.connect(to).await })
            })
            .collect();
        for (d, (a, b)) in dials.into_iter().zip(&pairs) {
            d.await?.with_context(|| {
                format!("connecting {} to {}", sc.nodes[*a].name, sc.nodes[*b].name)
            })?;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        for &(a, b) in &pairs {
            while !nodes[b]
                .endpoint()
                .connections()
                .iter()
                .any(|c| c.peer().contains(&ids[a]))
            {
                if Instant::now() > deadline {
                    bail!(
                        "{} does not see the connection from {}",
                        sc.nodes[b].name,
                        sc.nodes[a].name
                    );
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
    let handshake_s = handshake_start.elapsed().as_secs_f64();

    // The interface MTU: the scenario's, and with datagrams at most the
    // largest datagram at a path MTU of `min` (`carrier.mtu = "initial"`:
    // the initial MTU, 1200 bytes of UDP payload by default; path MTU
    // discovery may raise the limit later and black-hole detection lower it
    // back to `quic.min-mtu`, never below) or at the MTU discovery settled
    // on (`"path"`), less one byte: when black-hole detection lowers the
    // MTU, noq-proto drops every queued datagram that is not strictly
    // smaller than the new limit (`drop_oversized`), so datagrams of exactly
    // the floor would all be lost (up to its whole send buffer at once).
    // A node may set its own `tcp.mtu` (a VM whose runtime sets its
    // interface): the carriers take the largest, each interface its own
    // within that limit.
    let mut mtu = sc.max_mtu();
    let mut dgram_info = Vec::new();
    if datagram {
        let settle_start = Instant::now();
        if sc.carrier.mtu == MtuPolicy::Path {
            settle_mtu(nodes, &pairs, &ids).await;
        }
        let settle_s = settle_start.elapsed().as_secs_f64();
        for &(a, b) in &pairs {
            for (from, to) in [(a, b), (b, a)] {
                let c = nodes[from]
                    .endpoint()
                    .connections()
                    .into_iter()
                    .find(|c| c.peer().contains(&ids[to]))
                    .ok_or_else(|| anyhow::anyhow!("no connection after connecting"))?;
                let ic = c.iroh_connection();
                let max = ic
                    .max_datagram_size()
                    .ok_or_else(|| anyhow::anyhow!("the peer does not accept datagrams"))?;
                let path_mtu = usize::from(QuicStats::of(ic).mtu);
                let min = usize::from(sc.tuning(from)?.initial_mtu.unwrap_or(1200).max(1200));
                let floor = match sc.carrier.mtu {
                    MtuPolicy::Initial => max.saturating_sub(path_mtu.saturating_sub(min)),
                    MtuPolicy::Path => max,
                }
                .saturating_sub(1);
                dgram_info.push(json!({
                    "pair": [sc.nodes[from].name, sc.nodes[to].name],
                    "policy": sc.carrier.mtu,
                    "max_datagram_size": max,
                    "path_mtu": path_mtu,
                    "floor": floor,
                    "settle_s": round(settle_s, 3),
                }));
                mtu = mtu.min(floor);
            }
        }
    }

    // Carriers and stacks.
    let limit = sc.carrier.limit()?;
    for (i, n) in nodes.iter().enumerate() {
        let send_buffer = sc.tuning(i)?.datagram_send_buffer.unwrap_or(1 << 20);
        let dgram = DatagramOptions {
            margin: datagram_margin(send_buffer),
            oversized: sc.carrier.oversized,
            read_rate: sc.carrier.read_rate()?,
            pace: sc.carrier.pace()?,
        };
        let s = NodeShared::new(
            i,
            n.endpoint().clone(),
            ids.clone(),
            sc.carrier.kind,
            limit,
            mtu,
            dgram,
        );
        if datagram {
            s.start_datagram_readers();
        }
        if !datagram || sc.carrier.oversized == Oversized::Stream {
            s.start_accepting();
        }
        shared.push(s);
    }
    let slots = conns.len();
    let meter: Meter = Arc::new((0..slots).map(|_| AtomicU64::new(0)).collect());
    let (stop_tx, stop_rx) = watch::channel(false);
    let regions: Vec<Regions> = (0..shared.len()).map(|_| Regions::default()).collect();
    let plans: Vec<NodePlan> = (0..shared.len())
        .map(|i| NodePlan {
            addr: sc.nodes[i].addr.expect("filled in"),
            tcp: sc.tcp_of(i),
            mtu: sc.iface_mtu(i, mtu),
            conns: std::mem::take(&mut per_node[i]),
            verify: sc.run.verify,
            stall: sc.run.stall,
            seed: crate::rand_u64(),
            series: sc.run.series,
            sniffer: sc.run.sniffer,
            regions: regions[i].clone(),
        })
        .collect();
    // Kernel nodes: their agents take the plans and open the devices
    // before the clock starts.
    let mut sessions = Vec::new();
    for (i, p) in plans.iter().enumerate() {
        sessions.push(if p.tcp.stack == TcpStack::Kernel {
            Some(
                kernel::Session::open(i, p, sc.run.sample)
                    .await
                    .with_context(|| format!("kernel node {}", sc.nodes[i].name))?,
            )
        } else {
            None
        });
    }
    let t0 = Instant::now() + Duration::from_millis(100);
    let mut stacks = Vec::new();
    let mut dones = Vec::new();
    for ((s, p), session) in shared.iter().zip(plans).zip(sessions) {
        let (done_tx, done_rx) = oneshot::channel();
        dones.push(done_rx);
        stacks.push(match session {
            Some(k) => tokio::spawn(kernel::run_node(
                k,
                s.clone(),
                p,
                t0,
                meter.clone(),
                stop_rx.clone(),
                done_tx,
            )),
            None => tokio::spawn(router::run(
                s.clone(),
                p,
                t0,
                meter.clone(),
                stop_rx.clone(),
                done_tx,
            )),
        });
    }
    let agg = Arc::new(Mutex::new(HashMap::new()));
    let sampler = tokio::spawn(sample(
        t0,
        sc.run.sample,
        meter.clone(),
        nodes.clone(),
        agg.clone(),
        regions,
        stop_rx.clone(),
    ));
    tokio::time::sleep_until(t0.into()).await;
    let cpu = CpuMeter::start();

    // Until every node is done, or the deadline; the series meanwhile.
    let deadline = t0 + sc.end() + sc.run.grace;
    let waiting = async {
        let mut timed_out = false;
        for d in dones {
            if tokio::time::timeout_at(deadline.into(), d).await.is_err() {
                timed_out = true;
                break;
            }
        }
        let wall = t0.elapsed().as_secs_f64();
        let cpu_use = cpu.read();
        let _ = stop_tx.send(true);
        (timed_out, wall, cpu_use)
    };
    let names: Vec<String> = sc.nodes.iter().map(|n| n.name.clone()).collect();
    let recording = async {
        if sc.run.series {
            series(sim, nodes, shared, &names, t0, stop_rx.clone()).await
        } else {
            Vec::new()
        }
    };
    let (run_series, (timed_out, wall, cpu_use)) = tokio::join!(recording, waiting);
    let mut outcomes: Vec<NodeOutcome> = Vec::new();
    for s in stacks {
        outcomes.push(s.await.context("a node's stack failed")?);
    }
    let tl = sampler.await.context("the sampler failed")?;
    let mem = Memory::now();

    // Per pair, both sides.
    let agg = agg.lock().expect("poisoned");
    let mut pair_sides = Vec::new();
    for &(a, b) in &pairs {
        for (me, peer) in [(a, b), (b, a)] {
            let cs: Vec<_> = nodes[me]
                .endpoint()
                .connections()
                .into_iter()
                .filter(|c| c.peer().contains(&ids[peer]))
                .collect();
            let Some(c) = cs
                .iter()
                .max_by_key(|c| c.iroh_connection().stats().udp_tx.datagrams)
            else {
                continue;
            };
            let ic = c.iroh_connection();
            let st = ic.stats();
            let sampled = agg.get(&(me, c.stable_id())).map(QuicAgg::summary);
            let carrier = shared[me]
                .links()
                .iter()
                .filter(|l| l.peer == peer)
                .map(|l| l.stats())
                .collect();
            pair_sides.push(PairSide {
                node: sc.nodes[me].name.clone(),
                peer: sc.nodes[peer].name.clone(),
                connections: cs.len(),
                dialed: c.direction() == golem_p2p::Direction::Outgoing,
                quic: QuicStats::of(ic),
                sampled,
                datagram_frames_tx: st.frame_tx.datagram,
                datagram_frames_rx: st.frame_rx.datagram,
                stream_frames_tx: st.frame_tx.stream,
                stream_frames_rx: st.frame_rx.stream,
                datagrams_dropped: None,
                carrier,
            });
        }
    }
    drop(agg);
    if datagram {
        let find = |a: &str, b: &str| {
            pair_sides
                .iter()
                .find(|p| p.node == a && p.peer == b)
                .map(|p| {
                    let handed: u64 = p.carrier.iter().map(|c| c.packets_out).sum();
                    let taken: u64 = p.carrier.iter().map(|c| c.packets_in).sum();
                    let discarded: u64 = p.carrier.iter().map(|c| c.rx_discarded).sum();
                    (
                        handed,
                        taken + discarded,
                        discarded,
                        p.datagram_frames_tx,
                        p.datagram_frames_rx,
                    )
                })
        };
        let drops: Vec<Option<DatagramDrops>> = pair_sides
            .iter()
            .map(|p| {
                let (handed, _, _, tx, _) = find(&p.node, &p.peer)?;
                let (_, read, discarded, _, rx) = find(&p.peer, &p.node)?;
                Some(DatagramDrops {
                    unsent: handed.saturating_sub(tx),
                    lost: tx.saturating_sub(rx),
                    receiver: rx.saturating_sub(read),
                    discarded,
                })
            })
            .collect();
        for (p, d) in pair_sides.iter_mut().zip(drops) {
            p.datagrams_dropped = d;
        }
    }

    let mut v = assemble(
        sc,
        &conns,
        &outcomes,
        &tl,
        pair_sides,
        Assembly {
            rep,
            label,
            mtu,
            dgram_info,
            handshake_s,
            wall,
            timed_out,
            cpu: cpu_use,
            mem_before,
            mem,
        },
    );
    if !run_series.is_empty() {
        v["series"] = json!(run_series);
    }
    Ok(v)
}

/// The run second by second outside the nodes' loops (`run.series`): QUIC
/// connections, carrier queues, threads and simulated links. Counters are
/// totals from the start.
async fn series(
    sim: &SimNet,
    nodes: &[SimNode],
    shared: &[Arc<NodeShared>],
    names: &[String],
    t0: Instant,
    mut stop: watch::Receiver<bool>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let every = Duration::from_secs(1);
    let mut tick = tokio::time::interval_at(tokio::time::Instant::from_std(t0) + every, every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.changed() => {}
        }
        let t = round(t0.elapsed().as_secs_f64(), 3);
        let mut quic = Vec::new();
        for (i, n) in nodes.iter().enumerate() {
            for c in n.endpoint().connections() {
                let ic = c.iroh_connection();
                let q = QuicStats::of(ic);
                let st = ic.stats();
                quic.push(json!({
                    "node": names[i],
                    "id": c.stable_id(),
                    "cwnd": q.cwnd,
                    "rtt_ms": round(q.rtt_ms, 2),
                    "mtu": q.mtu,
                    "sent": q.sent_packets,
                    "lost": q.lost_packets,
                    "congestion_events": q.congestion_events,
                    "udp_tx": q.udp_tx_datagrams,
                    "udp_rx": q.udp_rx_datagrams,
                    "datagrams_tx": st.frame_tx.datagram,
                    "datagrams_rx": st.frame_rx.datagram,
                    "datagram_space": ic.datagram_send_buffer_space(),
                }));
            }
        }
        let mut carriers = Vec::new();
        for (i, s) in shared.iter().enumerate() {
            for l in s.links() {
                let (op, ob) = l.out.occupancy();
                let (ip, ib) = l.inq.occupancy();
                carriers.push(json!({
                    "node": names[i],
                    "peer": names.get(l.peer),
                    "out_packets": op,
                    "out_bytes": ob,
                    "in_packets": ip,
                    "in_bytes": ib,
                    "pushed": l.out.pushed(),
                }));
            }
        }
        let snap = sim.snapshot();
        let links: Vec<Value> = snap
            .links
            .iter()
            .flat_map(|l| l.directions.iter())
            .filter(|d| d.stats.offered_packets > 0)
            .map(|d| {
                json!({
                    "name": d.name,
                    "queue_bytes": d.stats.queue_bytes,
                    "in_flight_bytes": d.stats.in_flight_bytes,
                    "delivered": d.stats.delivered_packets,
                    "drops": d.stats.drops.iter().map(|(_, c)| c).sum::<u64>(),
                })
            })
            .collect();
        let host_drops: u64 = snap
            .nodes
            .iter()
            .flat_map(|n| n.stats.drops.iter())
            .chain(snap.sockets.iter().flat_map(|s| s.stats.drops.iter()))
            .map(|(_, c)| c)
            .sum();
        out.push(json!({
            "t": t,
            "quic": quic,
            "carriers": carriers,
            "links": links,
            "host_drops": host_drops,
            "threads": thread_cpu(),
        }));
        if *stop.borrow() {
            return out;
        }
    }
}

/// CPU seconds (user and system) of each thread of the process: thread
/// ID, name, seconds (Linux `/proc`; empty elsewhere).
fn thread_cpu() -> Vec<(u64, String, f64)> {
    let mut v = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return v;
    };
    for e in dir.flatten() {
        let Some(tid) = e.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        let Some((head, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let name = head.split_once('(').map_or("", |x| x.1).to_string();
        let f: Vec<&str> = rest.split_whitespace().collect();
        let tick = |i: usize| f.get(i).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
        // utime and stime, in clock ticks of 1/100 s.
        v.push((tid, name, (tick(11) + tick(12)) / 100.0));
    }
    v.sort_by_key(|x| x.0);
    v
}

struct Assembly<'a> {
    rep: u32,
    label: Option<&'a str>,
    mtu: usize,
    dgram_info: Vec<Value>,
    handshake_s: f64,
    wall: f64,
    timed_out: bool,
    cpu: CpuUse,
    mem_before: Memory,
    mem: Memory,
}

/// The result of one connection, both ends together.
#[derive(Debug, Clone, Serialize)]
struct ConnResult {
    transfer: String,
    index: usize,
    /// Who sends the data (bulk) or the requests.
    from: String,
    to: String,
    lane: u32,
    /// Client and server port.
    ports: [u16; 2],
    complete: bool,
    error: Option<String>,
    /// Bytes the sender handed to TCP and the receiver got.
    bytes_sent: u64,
    bytes_received: u64,
    /// MiB/s: from `run.steady-from` of the transfer to its end, and from
    /// the client's connect to its end. The end is the last byte received
    /// for a transfer with an amount, else the transfer's end (data the
    /// sender's TCP buffer still held then is not counted).
    steady_mib_s: f64,
    avg_mib_s: f64,
    /// From the client's connect to the first byte at the receiver.
    ttfb_ms: Option<f64>,
    /// From the client's connect until a 0.5 s window reached 90 % of the
    /// steady rate.
    ramp_s: Option<f64>,
    /// Bulk: MiB/s in the first 2 s after the client's connect.
    #[serde(skip_serializing_if = "Option::is_none")]
    first_2s_mib_s: Option<f64>,
    /// Bulk: from the client's connect until a 1 s window gave the
    /// connection half of its fair share (the bulk connections' rate in
    /// that window divided by how many were there all of it).
    #[serde(skip_serializing_if = "Option::is_none")]
    fair_share_s: Option<f64>,
    /// Bulk: MiB/s in each second of the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    mib_s_per_second: Vec<f64>,
    connect_s: Option<f64>,
    last_s: Option<f64>,
    /// Receiver: the longest gap without data, and the gaps over
    /// `run.stall`.
    stall_max_ms: f64,
    stalls: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stall_gaps: Vec<(f64, f64)>,
    /// Requests: completed, answer time percentiles, late requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<Value>,
    /// TCP counters of the sending and the receiving end.
    sender: Option<FlowStats>,
    receiver: Option<FlowStats>,
    /// A kernel end: the kernel's own counters (TCP_INFO).
    #[serde(skip_serializing_if = "Option::is_none")]
    sender_kernel: Option<KernelTcp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receiver_kernel: Option<KernelTcp>,
}

/// Where the rates of a bulk connection are measured to (seconds since the
/// start): the last byte received if the transfer has an amount, else the
/// transfer's end (the sender stops writing then; what its TCP buffer still
/// holds arrives later and is not counted). `None` if nothing arrived.
fn measured_end(t: &crate::scenario::Transfer, last: Option<f64>) -> Option<f64> {
    let last = last?;
    Some(match t.amount {
        Some(_) => last,
        None => last.min((t.start + t.duration).as_secs_f64()),
    })
}

fn pct(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[i]
}

fn latency_json(lat: &[f64], late: u64) -> Value {
    let mut s = lat.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    json!({
        "count": s.len(),
        "late": late,
        "p50_ms": round(pct(&s, 0.5), 2),
        "p90_ms": round(pct(&s, 0.9), 2),
        "p99_ms": round(pct(&s, 0.99), 2),
        "max_ms": round(s.last().copied().unwrap_or(0.0), 2),
        "over_200ms": s.iter().filter(|v| **v > 200.0).count(),
        "over_1s": s.iter().filter(|v| **v > 1000.0).count(),
    })
}

fn assemble(
    sc: &Scenario,
    conns: &[Planned],
    outcomes: &[NodeOutcome],
    tl: &Timeline,
    pairs: Vec<PairSide>,
    a: Assembly<'_>,
) -> Value {
    let find = |node: usize, slot: usize, client: bool| -> Option<&ConnOutcome> {
        outcomes[node]
            .conns
            .iter()
            .find(|c| c.slot == slot && c.client == client)
    };
    let f = sc.run.steady_from;
    let mut results = Vec::new();
    for p in conns {
        let t = &sc.transfers[p.transfer];
        let cl = find(p.client, p.slot, true);
        let sv = find(p.server, p.slot, false);
        let (snd, rcv, snd_i, rcv_i) = match (t.kind, t.direction) {
            (Kind::Bulk, Dir::Download) => (sv, cl, p.server, p.client),
            _ => (cl, sv, p.client, p.server),
        };
        let errors: Vec<String> = [cl, sv]
            .iter()
            .flatten()
            .filter_map(|c| c.error.clone())
            .collect();
        let bytes_sent = snd.map_or(0, |c| c.bytes);
        let bytes_received = rcv.map_or(0, |c| c.bytes);
        let done = cl.is_some_and(|c| c.done) && sv.is_some_and(|c| c.done);
        let bulk = t.kind == Kind::Bulk;
        let complete = done && errors.is_empty() && (!bulk || bytes_sent == bytes_received);
        let connect = cl.and_then(|c| c.connect_s);
        let first = rcv.and_then(|c| c.first_s);
        let last = rcv.and_then(|c| c.last_s);
        let (mut steady, mut avg, mut ramp) = (0.0, 0.0, None);
        let (mut first_2s, mut per_second) = (None, Vec::new());
        let end = measured_end(t, last);
        if bulk && let (Some(c0), Some(l)) = (connect, end) {
            first_2s = Some(round(mib_s(tl.rate(&[p.slot], c0, c0 + 2.0)), 3));
            per_second = (0..(l.ceil() as usize))
                .map(|k| round(mib_s(tl.rate(&[p.slot], k as f64, k as f64 + 1.0)), 2))
                .collect();
            let from = c0 + f * (l - c0);
            steady = mib_s(tl.rate(&[p.slot], from, l));
            avg = mib_s(tl.at(p.slot, l) / (l - c0).max(1e-9));
            let target = steady * 0.9;
            let mut t = c0;
            while t + 0.5 <= l {
                if mib_s(tl.rate(&[p.slot], t, t + 0.5)) >= target {
                    ramp = Some(round(t + 0.5 - c0, 2));
                    break;
                }
                t += sc.run.sample.as_secs_f64().max(0.01);
            }
        }
        let ttfb = match (connect, first) {
            (Some(c), Some(f)) => Some(round((f - c) * 1e3, 2)),
            _ => None,
        };
        let requests = (t.kind == Kind::Requests)
            .then(|| cl.map(|c| latency_json(&c.latencies_ms, c.late_requests)))
            .flatten();
        results.push(ConnResult {
            transfer: t.label(),
            index: p.index,
            from: sc.nodes[snd_i].name.clone(),
            to: sc.nodes[rcv_i].name.clone(),
            lane: p.lane,
            ports: [p.client_port, p.server_port],
            complete,
            error: errors
                .iter()
                .find(|e| *e != "not complete")
                .or(errors.first())
                .cloned()
                .or_else(|| (!done).then(|| NOT_FINISHED.to_string())),
            bytes_sent,
            bytes_received,
            steady_mib_s: round(steady, 3),
            avg_mib_s: round(avg, 3),
            ttfb_ms: ttfb,
            ramp_s: ramp,
            first_2s_mib_s: first_2s,
            fair_share_s: None,
            mib_s_per_second: per_second,
            connect_s: connect,
            last_s: last,
            stall_max_ms: round(rcv.map_or(0.0, |c| c.stall_max_ms), 1),
            stalls: rcv.map_or(0, |c| c.stalls),
            stall_gaps: rcv.map(|c| c.stall_gaps.clone()).unwrap_or_default(),
            requests,
            sender: snd.and_then(|c| c.tcp.clone()),
            receiver: rcv.and_then(|c| c.tcp.clone()),
            sender_kernel: snd.and_then(|c| c.kernel.clone()),
            receiver_kernel: rcv.and_then(|c| c.kernel.clone()),
        });
    }

    // The bulk connections: slot, connect and measured end.
    let bulk: Vec<(usize, usize, f64, f64)> = conns
        .iter()
        .zip(&results)
        .enumerate()
        .filter(|(_, (p, _))| sc.transfers[p.transfer].kind == Kind::Bulk)
        .filter_map(|(i, (p, r))| {
            let end = measured_end(&sc.transfers[p.transfer], r.last_s)?;
            Some((i, p.slot, r.connect_s?, end))
        })
        .collect();
    for &(i, slot, c0, _) in &bulk {
        let step = sc.run.sample.as_secs_f64().max(0.01);
        let mut t = c0 + 1.0;
        let last = bulk.iter().map(|b| b.3).fold(0.0, f64::max);
        while t <= last {
            let there: Vec<usize> = bulk
                .iter()
                .filter(|b| b.2 <= t - 1.0 && b.3 >= t)
                .map(|b| b.1)
                .collect();
            if !there.is_empty() {
                let fair = tl.rate(&there, t - 1.0, t) / there.len() as f64;
                if fair > 0.0 && tl.rate(&[slot], t - 1.0, t) >= 0.5 * fair {
                    results[i].fair_share_s = Some(round(t - c0, 2));
                    break;
                }
            }
            t += step;
        }
    }
    // The window in which every bulk connection was there: its second
    // half (after the last one joined and had time to settle).
    let common = {
        let from = bulk.iter().map(|b| b.2).fold(f64::MIN, f64::max);
        let to = bulk.iter().map(|b| b.3).fold(f64::MAX, f64::min);
        if !bulk.is_empty() && to > from {
            let a = from + (to - from) / 2.0;
            let rates: Vec<f64> = bulk.iter().map(|b| mib_s(tl.rate(&[b.1], a, to))).collect();
            let lo = rates.iter().copied().fold(f64::MAX, f64::min);
            let hi = rates.iter().copied().fold(0.0, f64::max);
            json!({
                "from_s": round(a, 2),
                "to_s": round(to, 2),
                "mib_s": round(rates.iter().sum::<f64>(), 3),
                "jain": round(jain(&rates), 4),
                "min_mib_s": round(lo, 3),
                "max_mib_s": round(hi, 3),
            })
        } else {
            Value::Null
        }
    };

    // Per transfer and in total.
    let mut transfers = Vec::new();
    let mut steady_all = Vec::new();
    let mut steady_transfers = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_steady = 0.0;
    for (ti, t) in sc.transfers.iter().enumerate() {
        let rs: Vec<&ConnResult> = conns
            .iter()
            .zip(&results)
            .filter(|(p, _)| p.transfer == ti)
            .map(|(_, r)| r)
            .collect();
        let slots: Vec<usize> = conns
            .iter()
            .filter(|p| p.transfer == ti)
            .map(|p| p.slot)
            .collect();
        let bytes: u64 = rs.iter().map(|r| r.bytes_received).sum();
        let steady: f64 = rs.iter().map(|r| r.steady_mib_s).sum();
        let mut v = json!({
            "name": t.label(),
            "kind": t.kind,
            "direction": t.direction,
            "connections": t.connections,
            "complete": rs.iter().all(|r| r.complete),
            "bytes": bytes,
        });
        if t.kind == Kind::Bulk {
            total_bytes += bytes;
            total_steady += steady;
            steady_transfers.push(steady);
            steady_all.extend(rs.iter().map(|r| r.steady_mib_s));
            let c0 = rs
                .iter()
                .filter_map(|r| r.connect_s)
                .fold(f64::MAX, f64::min);
            let l =
                measured_end(t, rs.iter().filter_map(|r| r.last_s).reduce(f64::max)).unwrap_or(0.0);
            let per_s: Vec<f64> = if c0 < l {
                (0..(l.ceil() as usize))
                    .map(|k| round(mib_s(tl.rate(&slots, k as f64, k as f64 + 1.0)), 2))
                    .collect()
            } else {
                Vec::new()
            };
            v["steady_mib_s"] = json!(round(steady, 3));
            let in_window: f64 = slots.iter().map(|&s| tl.at(s, l)).sum();
            v["avg_mib_s"] = json!(round(
                if l > c0 {
                    mib_s(in_window / (l - c0))
                } else {
                    0.0
                },
                3
            ));
            v["jain"] = json!(round(
                jain(&rs.iter().map(|r| r.steady_mib_s).collect::<Vec<_>>()),
                4
            ));
            v["retransmits"] = json!(
                rs.iter()
                    .filter_map(|r| r.sender.as_ref())
                    .map(|s| s.retransmits)
                    .sum::<u64>()
            );
            v["rto_events"] = json!(
                rs.iter()
                    .filter_map(|r| r.sender.as_ref())
                    .map(|s| s.rto_events)
                    .sum::<u64>()
            );
            v["stalls"] = json!(rs.iter().map(|r| r.stalls).sum::<u64>());
            v["stall_max_ms"] = json!(rs.iter().map(|r| r.stall_max_ms).fold(0.0, f64::max));
            v["mib_s_per_second"] = json!(per_s);
        } else {
            let mut lat = Vec::new();
            let mut late = 0;
            for p in conns.iter().filter(|p| p.transfer == ti) {
                if let Some(c) = outcomes[p.client]
                    .conns
                    .iter()
                    .find(|c| c.slot == p.slot && c.client)
                {
                    lat.extend_from_slice(&c.latencies_ms);
                    late += c.late_requests;
                }
            }
            v["requests"] = latency_json(&lat, late);
        }
        transfers.push(v);
    }

    let complete = !a.timed_out && results.iter().all(|r| r.complete);
    // Errors other than data still on its way at the deadline.
    let failed = results.iter().any(|r| {
        r.error
            .as_deref()
            .is_some_and(|e| e != NOT_FINISHED && e != "not complete")
    });
    let gib = total_bytes as f64 / (1u64 << 30) as f64;
    let cpu_s = a.cpu.cores * a.wall;
    let nodes: Vec<Value> = sc
        .nodes
        .iter()
        .zip(outcomes)
        .enumerate()
        .map(|(i, (n, o))| {
            let mut v = json!({
                "name": n.name,
                "addr": n.addr,
                "tcp_stack": sc.tcp_of(i).stack.name(),
                "socket_buffers": o.socket_buffers,
                "buffers_resident_new": o.buffers_resident_new,
                "buffers_resident_max": tl
                    .seconds
                    .iter()
                    .filter_map(|x| x.resident.get(i).copied().flatten())
                    .max(),
                "buffers_resident_end": o.buffers_resident_end,
                "held_max": o.held_max,
                "busy_s": o.busy_s,
                "idle_s": o.idle_s,
                "polls": o.polls,
                "waits": o.waits,
                "spin_guards": o.spin_guards,
                "lanes": o.lanes,
                "error": o.error,
            });
            if let Some(k) = &o.kernel {
                v["kernel"] = k.clone();
            }
            if !o.series.is_empty() {
                v["series"] = json!(o.series);
            }
            v
        })
        .collect();
    let busiest = busiest_per_second(&tl.seconds);
    // The kernel nodes' agents run the workload in processes of their own.
    let agents_cpu_s: Option<f64> = outcomes
        .iter()
        .filter_map(|o| o.kernel.as_ref())
        .map(|k| k["agent"]["cpu_s"].as_f64().unwrap_or(0.0))
        .reduce(|a, b| a + b);
    json!({
        "mode": "sim",
        "label": a.label,
        "description": sc.description,
        "rep": a.rep,
        "complete": complete,
        "failed": failed,
        "timed_out": a.timed_out,
        "carrier": sc.carrier.kind,
        "mtu": a.mtu,
        "datagram": a.dgram_info,
        "handshake_s": round(a.handshake_s, 3),
        "wall_s": round(a.wall, 3),
        "total": {
            "bytes": total_bytes,
            "steady_mib_s": round(total_steady, 3),
            "avg_mib_s": round(if a.wall > 0.0 { mib_s(total_bytes as f64 / a.wall) } else { 0.0 }, 3),
            "jain_connections": round(jain(&steady_all), 4),
            "jain_transfers": round(jain(&steady_transfers), 4),
            "common": common,
        },
        "cpu": {
            "cores": round(a.cpu.cores, 3),
            "simulator_cores": round(a.cpu.simulator_cores, 3),
            "tokio_cores": round(a.cpu.tokio_cores, 3),
            "max_thread_cores": round(a.cpu.max_thread_cores, 3),
            "cpu_s_per_gib": if gib > 0.0 { json!(round(cpu_s / gib, 3)) } else { Value::Null },
            "tokio_cpu_s_per_gib": if gib > 0.0 { json!(round(a.cpu.tokio_cores * a.wall / gib, 3)) } else { Value::Null },
            "agents_cpu_s": agents_cpu_s.map(|c| round(c, 3)),
            "cpu_s_per_gib_with_agents": match agents_cpu_s {
                Some(c) if gib > 0.0 => json!(round((cpu_s + c) / gib, 3)),
                _ => Value::Null,
            },
            "busiest_thread_per_second": busiest.iter().map(|b| round(b.0, 3)).collect::<Vec<_>>(),
            "busiest_thread_name": busiest
                .iter()
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|b| b.1.clone()),
        },
        "memory": {
            "rss_before": a.mem_before.rss,
            "rss_end": a.mem.rss,
            "peak_rss": a.mem.peak_rss,
            "rss_per_second": tl.seconds.iter().map(|x| x.rss).collect::<Vec<_>>(),
        },
        "transfers": transfers,
        "connections": results,
        "pairs": pairs,
        "nodes": nodes,
        "scenario": sc,
    })
}

/// A summary of a run's JSON for people.
pub fn human(v: &Value) -> String {
    let f = |x: &Value| x.as_f64().unwrap_or(0.0);
    let mut out = format!(
        "sim{} rep {}: carrier {} mtu {} complete={} valid={} wall {:.1}s cpu {:.2} cores (simulator {:.2}, tokio {:.2}, busiest thread {:.2}), {} s/GiB, peak rss {} MiB\n",
        v["label"]
            .as_str()
            .map(|l| format!(" [{l}]"))
            .unwrap_or_default(),
        v["rep"],
        v["carrier"].as_str().unwrap_or("?"),
        v["mtu"],
        v["complete"],
        v["valid"],
        f(&v["wall_s"]),
        f(&v["cpu"]["cores"]),
        f(&v["cpu"]["simulator_cores"]),
        f(&v["cpu"]["tokio_cores"]),
        f(&v["cpu"]["max_thread_cores"]),
        v["cpu"]["cpu_s_per_gib"],
        v["memory"]["peak_rss"].as_u64().unwrap_or(0) >> 20,
    );
    let stacks: Vec<String> = v["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["tcp_stack"] != json!("0.14"))
        .map(|n| {
            format!(
                "{} {}",
                n["name"].as_str().unwrap_or("?"),
                n["tcp_stack"].as_str().unwrap_or("?")
            )
        })
        .collect();
    if !stacks.is_empty() {
        out.push_str(&format!("  smoltcp: {}, others 0.14\n", stacks.join(", ")));
    }
    out.push_str(&format!(
        "  total: steady {:.1} MiB/s, avg {:.1} MiB/s, jain {:.3} (connections) {:.3} (transfers)\n",
        f(&v["total"]["steady_mib_s"]),
        f(&v["total"]["avg_mib_s"]),
        f(&v["total"]["jain_connections"]),
        f(&v["total"]["jain_transfers"]),
    ));
    for t in v["transfers"].as_array().into_iter().flatten() {
        if t["kind"] == json!("requests") {
            let r = &t["requests"];
            out.push_str(&format!(
                "  {} (requests): {} answers, p50 {:.1} ms, p90 {:.1} ms, p99 {:.1} ms, max {:.1} ms, late {}\n",
                t["name"].as_str().unwrap_or("?"),
                r["count"],
                f(&r["p50_ms"]),
                f(&r["p90_ms"]),
                f(&r["p99_ms"]),
                f(&r["max_ms"]),
                r["late"],
            ));
        } else {
            out.push_str(&format!(
                "  {} ({}, {} conn): steady {:.1} MiB/s, avg {:.1} MiB/s, jain {:.3}, retransmits {}, RTOs {}, stalls {} (longest {:.0} ms){}\n",
                t["name"].as_str().unwrap_or("?"),
                t["direction"].as_str().unwrap_or("?"),
                t["connections"],
                f(&t["steady_mib_s"]),
                f(&t["avg_mib_s"]),
                f(&t["jain"]),
                t["retransmits"],
                t["rto_events"],
                t["stalls"],
                f(&t["stall_max_ms"]),
                if t["complete"] == json!(true) { "" } else { ", INCOMPLETE" },
            ));
        }
    }
    for c in v["connections"].as_array().into_iter().flatten() {
        if c["complete"] != json!(true) {
            out.push_str(&format!(
                "  connection {} #{}: {}\n",
                c["transfer"].as_str().unwrap_or("?"),
                c["index"],
                c["error"].as_str().unwrap_or("incomplete"),
            ));
        }
    }
    for p in v["pairs"].as_array().into_iter().flatten() {
        let q = &p["quic"];
        let dropped: u64 = p["carrier"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                c["out_queue"]["dropped"].as_u64().unwrap_or(0)
                    + c["too_large"].as_u64().unwrap_or(0)
            })
            .sum();
        let d = &p["datagrams_dropped"];
        let datagrams = if d.is_object() {
            format!(
                ", datagrams sent {} (dropped: unsent {}, lost {}, at the receiver {})",
                p["datagram_frames_tx"], d["unsent"], d["lost"], d["receiver"]
            )
        } else {
            String::new()
        };
        out.push_str(&format!(
            "  {}->{}: quic rtt {:.1} ms (sampled {:.1}..{:.1}), cwnd {} B, lost {}/{} packets{}, carrier drops {}{}\n",
            p["node"].as_str().unwrap_or("?"),
            p["peer"].as_str().unwrap_or("?"),
            f(&q["rtt_ms"]),
            f(&p["sampled"]["rtt_min_ms"]),
            f(&p["sampled"]["rtt_max_ms"]),
            q["cwnd"],
            q["lost_packets"],
            q["sent_packets"],
            datagrams,
            dropped,
            if p["connections"].as_u64().unwrap_or(1) > 1 {
                ", SEVERAL CONNECTIONS"
            } else {
                ""
            },
        ));
    }
    let s = &v["simulator"];
    out.push_str(&format!(
        "  simulator: overload drops {}, release error p99.9 {} us, max {} us",
        s["overload_drops"], s["release_error_p999_us"], s["release_error_max_us"]
    ));
    out
}

/// Counters by name, for tests.
#[cfg(test)]
fn by_transfer(v: &Value) -> std::collections::BTreeMap<String, Value> {
    v["transfers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| (t["name"].as_str().unwrap_or("").to_string(), t.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::parse;

    /// Three nodes on a star; every byte checked.
    const THREE: &str = r#"
        [network]
        topology = "star"
        hosts = 3
        delay = "5ms"
        rate = "200mbit"
        queue = "1000p"

        [tcp]
        buffer = "512KiB"
        cc = "reno"

        [run]
        verify = true
        threads = 4
        grace = "60s"

        [[transfer]]
        client = "h1"
        server = "h2"
        amount = "3MiB"
        duration = "30s"

        [[transfer]]
        client = "h2"
        server = "h3"
        direction = "download"
        amount = "2MiB"
        duration = "30s"

        [[transfer]]
        client = "h3"
        server = "h1"
        connections = 2
        amount = "1MiB"
        duration = "30s"
    "#;

    /// A lossy pair.
    const LOSSY: &str = r#"
        [network]
        topology = "pair"
        delay = "10ms"
        rate = "100mbit"
        queue = "1000p"
        loss = "1%"

        [tcp]
        buffer = "256KiB"
        cc = "reno"

        [run]
        verify = true
        grace = "120s"

        [[transfer]]
        client = "a"
        server = "b"
        amount = "1MiB"
        duration = "60s"
    "#;

    /// Two transfers between a pair, one each way, every byte checked.
    const BOTH_WAYS: &str = r#"
        [network]
        topology = "pair"
        delay = "10ms"
        rate = "100mbit"
        queue = "1000p"

        [tcp]
        buffer = "256KiB"

        [run]
        verify = true
        grace = "120s"

        [[node]]
        name = "a"

        [[node]]
        name = "b"

        [[transfer]]
        name = "up"
        client = "a"
        server = "b"
        amount = "2MiB"
        duration = "60s"

        [[transfer]]
        name = "down"
        client = "a"
        server = "b"
        direction = "download"
        amount = "2MiB"
        duration = "60s"
    "#;

    async fn check(text: &str, carrier: &str) -> Value {
        check_with(text, carrier, &[]).await
    }

    async fn check_with(text: &str, carrier: &str, sets: &[&str]) -> Value {
        let mut sets: Vec<String> = sets.iter().map(|s| s.to_string()).collect();
        sets.push(format!("carrier.kind={carrier:?}"));
        let sc = parse(text, &sets).unwrap();
        let v = run_once(&sc, Path::new("."), 0, None).await.unwrap();
        let t = by_transfer(&v);
        assert_eq!(v["complete"], json!(true), "{}", human(&v));
        for c in v["connections"].as_array().unwrap() {
            assert_eq!(c["bytes_sent"], c["bytes_received"], "{}", human(&v));
            assert!(c["bytes_received"].as_u64().unwrap() > 0);
            assert!(c["error"].is_null(), "{c}");
        }
        assert!(!t.is_empty());
        v
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_stream() {
        let v = check(THREE, "stream").await;
        let t = by_transfer(&v);
        assert_eq!(t["h1->h2"]["bytes"], json!(3 << 20));
        assert_eq!(t["h2->h3"]["bytes"], json!(2 << 20));
        assert_eq!(t["h3->h1"]["bytes"], json!(1 << 20));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_stream_drop() {
        check(THREE, "stream-drop").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_datagram() {
        let v = check(THREE, "datagram").await;
        assert!(v["mtu"].as_u64().unwrap() < 1200, "{}", v["mtu"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_datagram_drop() {
        let v = check_with(THREE, "datagram-drop", &["tcp.cc=\"reno\""]).await;
        // The waits through the carrier and QUIC were sampled.
        let w = &v["pairs"][0]["carrier"][0]["datagram_wait"];
        assert!(w["samples"].as_u64().unwrap() > 0, "{w}");
        assert!(w["quic"]["packets"].as_u64().unwrap() > 0, "{w}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_datagram_paced() {
        let v = check_with(
            THREE,
            "datagram",
            &["carrier.pace=true", "carrier.pace-floor=20ms"],
        )
        .await;
        // Each writer took its packets' credit at a rate from QUIC.
        for pair in v["pairs"].as_array().unwrap() {
            for link in pair["carrier"].as_array().unwrap() {
                let p = &link["pace"];
                assert!(p["rates"].as_u64().unwrap() > 0, "{p}");
                assert!(p["rate_mbit"].as_f64().unwrap() > 0.0, "{p}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn series_without_sniffer() {
        let v = check_with(THREE, "datagram", &["run.series=true", "run.sniffer=false"]).await;
        // Each node's loop and the run, second by second.
        for n in v["nodes"].as_array().unwrap() {
            let s = n["series"].as_array().unwrap();
            let last = s.last().unwrap();
            assert!(last["packets_out"].as_u64().unwrap() > 0, "{n}");
            assert!(last["polls"].as_u64().unwrap() > 0, "{n}");
            assert!(!last["conns"].as_array().unwrap().is_empty(), "{n}");
        }
        let r = v["series"].as_array().unwrap();
        assert!(!r.last().unwrap()["quic"].as_array().unwrap().is_empty());
        assert!(!r.last().unwrap()["links"].as_array().unwrap().is_empty());
        // Without the sniffer no TCP counters.
        for c in v["connections"].as_array().unwrap() {
            assert_eq!(c["sender"]["segments_out"].as_u64().unwrap_or(0), 0, "{c}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_two_lanes() {
        let sc = parse(
            THREE,
            &["carrier.lanes=2".into(), "transfer.2.connections=4".into()],
        )
        .unwrap();
        let v = run_once(&sc, Path::new("."), 0, None).await.unwrap();
        assert_eq!(v["complete"], json!(true), "{}", human(&v));
        let lanes: BTreeSet<u64> = v["connections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["lane"].as_u64().unwrap())
            .collect();
        assert_eq!(lanes, BTreeSet::from([0, 1]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lossy_stream() {
        let v = check(LOSSY, "stream").await;
        // QUIC repairs the loss: TCP sees none.
        let c = &v["connections"][0];
        assert_eq!(c["receiver"]["ooo_segments_in"], json!(0), "{c}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lossy_stream_drop() {
        check(LOSSY, "stream-drop").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lossy_datagram() {
        let v = check(LOSSY, "datagram").await;
        // TCP repairs the loss itself.
        let c = &v["connections"][0];
        assert!(c["sender"]["retransmits"].as_u64().unwrap() > 0, "{c}");
    }

    /// smoltcp 0.8.1 has no congestion control.
    const V081: [&str; 2] = ["tcp.stack=\"0.8.1\"", "tcp.cc=\"none\""];

    fn stacks(v: &Value) -> Vec<String> {
        v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["tcp_stack"].as_str().unwrap().to_string())
            .collect()
    }

    async fn three_nodes_081(carrier: &str) {
        let v = check_with(THREE, carrier, &V081).await;
        assert_eq!(stacks(&v), ["0.8.1"; 3]);
        let t = by_transfer(&v);
        assert_eq!(t["h1->h2"]["bytes"], json!(3 << 20));
        assert_eq!(t["h2->h3"]["bytes"], json!(2 << 20));
        assert_eq!(t["h3->h1"]["bytes"], json!(1 << 20));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_081_stream() {
        three_nodes_081("stream").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_081_stream_drop() {
        three_nodes_081("stream-drop").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn three_nodes_081_datagram() {
        three_nodes_081("datagram").await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lossy_081_stream() {
        let v = check_with(LOSSY, "stream", &V081).await;
        let c = &v["connections"][0];
        assert_eq!(c["receiver"]["ooo_segments_in"], json!(0), "{c}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "0.8.1 can stall for good after a loss on the datagram carrier"]
    async fn lossy_081_datagram() {
        let v = check_with(LOSSY, "datagram", &V081).await;
        assert_eq!(stacks(&v), ["0.8.1"; 2]);
        let c = &v["connections"][0];
        assert!(c["sender"]["retransmits"].as_u64().unwrap() > 0, "{c}");
    }

    /// A 0.8.1 node and a 0.14 node, data both ways.
    async fn mixed(carrier: &str, sets: &[&str]) {
        let mut all = vec!["node.0.tcp-stack=\"0.8.1\""];
        all.extend_from_slice(sets);
        let v = check_with(BOTH_WAYS, carrier, &all).await;
        assert_eq!(stacks(&v), ["0.8.1", "0.14"]);
        let t = by_transfer(&v);
        assert_eq!(t.len(), 2);
        for (_, t) in t {
            assert_eq!(t["bytes"], json!(2 << 20), "{t}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn mixed_stacks_stream() {
        mixed("stream", &[]).await;
    }

    /// Not run by default: about one run in eight never completes. The
    /// upload of the 0.8.1 node stops delivering after a loss and is still
    /// stalled three minutes later, at 1 % and at 0.1 % loss alike
    /// (`docs/smoltcp-versions.md`, section 10).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "0.8.1 can stall for good after a loss on the datagram carrier"]
    async fn mixed_stacks_lossy_datagram() {
        mixed("datagram", &["network.loss=\"1%\""]).await;
    }

    #[test]
    fn plans_ports_and_lanes() {
        let mut sc = parse(THREE, &["carrier.lanes=per-connection".into()]).unwrap();
        let topo = sc.network.topology(Path::new(".")).unwrap();
        sc.resolve_nodes(&topo).unwrap();
        let (conns, per_node) = plan(&sc).unwrap();
        assert_eq!(conns.len(), 4);
        assert_eq!(per_node.iter().map(Vec::len).sum::<usize>(), 8);
        let lanes: Vec<u32> = conns.iter().map(|c| c.lane).collect();
        assert_eq!(lanes, [0, 0, 0, 1]);
        assert_eq!(conns[3].server_port, SERVER_PORT + 2);
        let ports: BTreeSet<u16> = conns.iter().map(|c| c.client_port).collect();
        assert_eq!(ports.len(), 4);
    }

    #[test]
    fn shipped_scenarios_are_valid() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            let (mut sc, base) = crate::scenario::load(&p, &[]).unwrap();
            let topo = sc.network.topology(&base).unwrap();
            sc.resolve_nodes(&topo)
                .unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
            plan(&sc).unwrap();
            n += 1;
        }
        assert!(n >= 5);
    }

    #[test]
    fn timeline_interpolates() {
        let tl = Timeline {
            samples: vec![(0.0, vec![0]), (1.0, vec![100]), (2.0, vec![300])],
            seconds: Vec::new(),
        };
        assert_eq!(tl.at(0, 0.5), 50.0);
        assert_eq!(tl.at(0, 1.5), 200.0);
        assert_eq!(tl.at(0, 5.0), 300.0);
        assert_eq!(tl.rate(&[0], 1.0, 2.0), 200.0);
        assert_eq!(median_range(&[3.0, 1.0, 2.0]), (2.0, 1.0, 3.0));
    }

    #[test]
    fn kernel_runs_draw_client_ports() {
        let mut sc = parse(
            BOTH_WAYS,
            &["node.0.tcp-stack=0.14".into(), "tcp.mtu=1500".into()],
        )
        .unwrap();
        let (conns, _) = plan(&sc).unwrap();
        assert_eq!(conns[0].client_port, CLIENT_PORT);
        if crate::kernel::AVAILABLE {
            sc.nodes[1].tcp_stack = Some(TcpStack::Kernel);
            let (conns, per_node) = plan(&sc).unwrap();
            assert!(conns[0].client_port >= CLIENT_PORT);
            assert_eq!(conns[1].client_port, conns[0].client_port + 1);
            assert_eq!(per_node[1][0].remote_port, conns[0].client_port);
        }
    }

    #[test]
    fn read_rate_goes_to_the_receiver() {
        let sets = |extra: &[&str]| {
            let mut s = vec![
                "transfer.0.read-rate=200mbit".to_string(),
                "transfer.1.read-rate=\"0\"".to_string(),
            ];
            s.extend(extra.iter().map(|x| x.to_string()));
            s
        };
        let mut stacks = vec![vec![]];
        if crate::kernel::AVAILABLE {
            stacks.push(vec!["tcp.stack=\"kernel\""]);
        }
        for extra in stacks {
            let (_, per_node) = plan(&parse(BOTH_WAYS, &sets(&extra)).unwrap()).unwrap();
            // Upload: b receives; download: a receives (and stalls).
            assert_eq!(per_node[1][0].read_rate, Some(25_000_000));
            assert_eq!(per_node[0][0].read_rate, None);
            assert_eq!(per_node[0][1].read_rate, Some(0));
            assert_eq!(per_node[1][1].read_rate, None);
        }
    }

    #[test]
    fn plans_buffers_stagger_and_idle() {
        let mut sc = parse(
            BOTH_WAYS,
            &[
                "tcp.buffers=split".into(),
                "tcp.budget=1MiB".into(),
                "transfer.0.connections=3".into(),
                "transfer.0.stagger=\"2s\"".into(),
                "transfer.1.kind=idle".into(),
            ],
        )
        .unwrap();
        let topo = sc.network.topology(Path::new(".")).unwrap();
        sc.resolve_nodes(&topo).unwrap();
        let (conns, per_node) = plan(&sc).unwrap();
        assert_eq!(conns.len(), 4);
        // The split counts the pair's connections of all transfers.
        for p in per_node.iter().flatten() {
            assert_eq!(p.buffers, (256 << 10, 256 << 10));
        }
        let starts: Vec<u64> = per_node[0].iter().map(|p| p.start.as_secs()).collect();
        assert_eq!(starts, [0, 2, 4, 0]);
        assert!(per_node[0].iter().all(|p| p.end == Duration::from_secs(60)));
        assert!(matches!(per_node[0][3].work, Work::Idle));
        assert!(matches!(per_node[1][3].work, Work::Idle));
    }

    /// Two staggered uploads and an idle connection under a shared send
    /// budget, the second upload's reader stalled until the end.
    const BUDGET: &str = r#"
        [network]
        topology = "pair"
        delay = "5ms"
        rate = "100mbit"
        queue = "1000p"

        [tcp]
        buffer = "1MiB"
        buffers = "shared-send"
        budget = "256KiB"

        [run]
        verify = true
        grace = "30s"

        [[node]]
        name = "a"

        [[node]]
        name = "b"

        [[transfer]]
        name = "bulk"
        client = "a"
        server = "b"
        connections = 2
        stagger = "500ms"
        duration = "2s"

        [[transfer]]
        name = "stalled"
        client = "a"
        server = "b"
        read-rate = "0"
        duration = "2s"

        [[transfer]]
        name = "idle"
        kind = "idle"
        client = "a"
        server = "b"
        duration = "2s"
    "#;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn shared_send_budget() {
        let sc = parse(BUDGET, &["carrier.kind=\"datagram\"".into()]).unwrap();
        let v = run_once(&sc, Path::new("."), 0, None).await.unwrap();
        assert_eq!(v["complete"], json!(true), "{}", human(&v));
        for c in v["connections"].as_array().unwrap() {
            assert_eq!(c["bytes_sent"], c["bytes_received"], "{c}");
            assert!(c["error"].is_null(), "{c}");
        }
        let a = &v["nodes"][0];
        // Each socket has the budget. Together they hold about the budget
        // (a node sending only), but a share that shrinks when a
        // connection joins does not take back what the others hold
        // already: the two connecting at once get half each, the one
        // joining later a third (B/2 + B/2 + B/3 while the first drains;
        // the stalled one never does).
        assert_eq!(a["socket_buffers"], json!(4 * 2 * (256 << 10)), "{a}");
        let held = a["held_max"].as_u64().unwrap();
        assert!(held > 0 && held <= 3 * (256 << 10) / 2, "{a}");
        let c = v["connections"].as_array().unwrap();
        assert_eq!(c.len(), 4);
        // Staggered: the second bulk connection connects 0.5 s later.
        let c1 = c[1]["connect_s"].as_f64().unwrap();
        assert!((0.5..0.7).contains(&c1), "{}", c[1]);
        assert!(!c[0]["mib_s_per_second"].as_array().unwrap().is_empty());
        // The stalled reader got its first byte at the end.
        let first = c[2]["ttfb_ms"].as_f64().unwrap();
        assert!(first >= 1900.0, "{}", c[2]);
        assert_eq!(c[3]["bytes_received"], json!(0));
        let common = &v["total"]["common"];
        assert!(common["jain"].as_f64().unwrap() > 0.0, "{common}");
        assert!(v["cpu"]["limited_by"].is_array(), "{}", v["cpu"]);
        assert!(v["host"]["cores"].as_u64().unwrap() > 0);
        if cfg!(target_os = "linux") {
            assert!(a["buffers_resident_end"].as_u64().is_some(), "{a}");
            assert!(!v["memory"]["rss_per_second"].as_array().unwrap().is_empty());
        }
    }

    /// Kernel nodes. They need the network namespaces of kernel-netns.sh,
    /// which needs root, so they are ignored by default:
    ///
    /// ```text
    /// export GP2PK_DIR=$PWD/target/gp2pk
    /// cargo build --release -p smoltcp-experiments --features kernel
    /// smoltcp-experiments/kernel-netns.sh up 2 --bin target/release/smoltcp-experiments
    /// cargo test -p smoltcp-experiments --features kernel -- --ignored kernel_
    /// smoltcp-experiments/kernel-netns.sh down
    /// ```
    #[cfg(all(feature = "kernel", target_os = "linux"))]
    mod kernel_nodes {
        use super::*;

        /// One run at a time: each namespace's agent serves one.
        static AGENTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

        fn kernel_of<'a>(c: &'a Value, end: &str) -> &'a Value {
            let k = &c[end];
            assert!(k.is_object(), "no {end}: {c}");
            k
        }

        /// Both ends kernel, both directions, every byte checked.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "needs root: the namespaces of `kernel-netns.sh up 2` and GP2PK_DIR"]
        async fn kernel_pair_stream_verified() {
            let _one = AGENTS.lock().await;
            let v = check_with(
                BOTH_WAYS,
                "stream",
                &["node.0.tcp-stack=kernel", "node.1.tcp-stack=kernel"],
            )
            .await;
            for c in v["connections"].as_array().unwrap() {
                let k = kernel_of(c, "sender_kernel");
                assert!(k["bytes_acked"].as_u64().unwrap() >= 2 << 20, "{k}");
                assert_eq!(k["cc"], json!("cubic"));
                kernel_of(c, "receiver_kernel");
            }
            let t = by_transfer(&v);
            assert_eq!(t["up"]["bytes"], json!(2 << 20));
            assert_eq!(t["down"]["bytes"], json!(2 << 20));
        }

        /// smoltcp 0.14 on one end, the kernel on the other, both ways.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "needs root: the namespaces of `kernel-netns.sh up 2` and GP2PK_DIR"]
        async fn smoltcp_and_kernel_both_ways() {
            let _one = AGENTS.lock().await;
            let v = check_with(BOTH_WAYS, "stream", &["node.1.tcp-stack=kernel"]).await;
            let stacks: Vec<&str> = v["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n["tcp_stack"].as_str().unwrap())
                .collect();
            assert_eq!(stacks, ["0.14", "kernel"]);
            for c in v["connections"].as_array().unwrap() {
                // The kernel end is b: the receiver of "up", the sender of
                // "down".
                let end = if c["from"] == json!("b") {
                    "sender_kernel"
                } else {
                    "receiver_kernel"
                };
                kernel_of(c, end);
            }
        }

        /// Both ends kernel over lossy datagrams: the kernel repairs.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "needs root: the namespaces of `kernel-netns.sh up 2` and GP2PK_DIR"]
        async fn kernel_pair_lossy_datagram() {
            let _one = AGENTS.lock().await;
            let v = check_with(LOSSY, "datagram", &["tcp.stack=kernel"]).await;
            let c = &v["connections"][0];
            let k = kernel_of(c, "sender_kernel");
            assert_eq!(k["cc"], json!("reno"));
            assert!(k["retransmits"].as_u64().unwrap() > 0, "{k}");
            assert!(v["mtu"].as_u64().unwrap() < 1500);
        }
    }
}
