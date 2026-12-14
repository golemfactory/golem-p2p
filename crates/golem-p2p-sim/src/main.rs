//! Measures golem-p2p bulk throughput, memory and request latency on a
//! simulated network, or over the loopback UDP sockets of the operating
//! system for comparison.
//!
//! Every run binds fresh endpoints on a fresh simulated network, connects
//! each flow's client to its server by node ID, then transfers on all flows
//! at once for `--secs` (uploads from the clients, or downloads from the
//! servers). Per run it prints one JSON line on stdout and one line for
//! people on stderr; after `--repeat` runs, one summary line of each
//! (median and range).
//!
//! Throughput counts application bytes received: the average over the whole
//! transfer, and the steady rate from `--steady-from` (a fraction of the
//! transfer) to the end. A run in which the simulator dropped packets
//! because it could not keep up (`overload`) is marked invalid.
//!
//! `--scenario idle` instead binds one server and `--flows` clients,
//! connects them all and reports the memory per endpoint and per idle
//! connection.

#![forbid(unsafe_code)]

use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};
use clap::{Parser, ValueEnum};
use golem_p2p::{
    CongestionController, Endpoint, Identities, InMemorySigner, MemoryDiscovery, TransportMode,
    TransportTuning,
};
use golem_p2p_sim::{
    DEFAULT_PORT, SimNet,
    bulk::{self, Meter, Timeline, Writes, gbit_s, jain, mib_s},
    gns::{
        self,
        core::{LinkOverrides, Selector, units},
    },
    stats::{CpuMeter, CpuUse, Memory, QuicStats, SimSummary},
    topology,
};
use serde::Serialize;
use serde_json::json;
use tokio::runtime::{Handle, Runtime};

#[derive(Parser, Debug, Clone, Serialize)]
#[command(about = "golem-p2p throughput, memory and latency on a simulated network")]
struct Args {
    /// Label copied into the output.
    #[arg(long, default_value = "")]
    label: String,
    /// `gns`: the simulator. `udp`: loopback UDP sockets of the operating
    /// system, no simulated link (pair only).
    #[arg(long, value_enum, default_value_t = Transport::Gns)]
    transport: Transport,
    /// `pair`: client on host a, server on host b, one link between them.
    /// `parallel`, `fan-out` and `fan-in` put clients and servers on both
    /// sides of one shared bottleneck link (fast access links): N clients
    /// each to its own server, one client to N servers, N clients to one
    /// server. `idle`: one server on b and N clients on a, connected and
    /// idle, for memory.
    #[arg(long, value_enum, default_value_t = Scenario::Pair)]
    scenario: Scenario,
    /// Number of flows (N) of the bottleneck scenarios, clients of `idle`.
    #[arg(long, default_value_t = 4)]
    flows: usize,
    /// Streams per flow, all on the flow's one connection; 0: no transfer
    /// (to time requests on an idle connection).
    #[arg(long, default_value_t = 1)]
    streams: usize,
    /// `upload`: clients send to servers. `download`: servers send to
    /// clients.
    #[arg(long, value_enum, default_value_t = Direction::Upload)]
    direction: Direction,
    /// One-way delay of the link (pair) or the bottleneck, ms.
    #[arg(long, default_value_t = 18.0)]
    delay_ms: f64,
    /// Rate of the link or bottleneck: "unlimited", "1gbit", "10gbit", ...
    /// It counts IP and UDP headers.
    #[arg(long, default_value = "unlimited")]
    rate: String,
    /// Queue limit of the link or bottleneck: "1000p", "4MiB", "50ms".
    #[arg(long, default_value = "1000p")]
    queue: String,
    /// Random (Bernoulli) loss of the link or bottleneck in percent, both
    /// directions.
    #[arg(long, default_value_t = 0.0)]
    loss_pct: f64,
    /// Transfer time, seconds.
    #[arg(long, default_value_t = 9.0)]
    secs: f64,
    /// The steady rate is measured from this fraction of the transfer to
    /// its end.
    #[arg(long, default_value_t = 0.5)]
    steady_from: f64,
    /// Per-stream receive window of all endpoints, bytes ("16MiB");
    /// default golem-p2p's.
    #[arg(long)]
    stream_window: Option<String>,
    /// Connection receive window of all endpoints, bytes; default none.
    #[arg(long)]
    conn_window: Option<String>,
    /// Send window of all endpoints, bytes; default golem-p2p's.
    #[arg(long)]
    send_window: Option<String>,
    /// Sets the stream, connection and send windows of the clients to this
    /// size, over the options above.
    #[arg(long)]
    client_windows: Option<String>,
    /// Sets the stream, connection and send windows of the servers to this
    /// size, over the options above.
    #[arg(long)]
    server_windows: Option<String>,
    /// Congestion controller.
    #[arg(long, value_enum, default_value_t = Cc::Cubic)]
    cc: Cc,
    /// Initial congestion window, bytes; default the controller's.
    #[arg(long)]
    initial_window: Option<String>,
    /// The receivers stop reading this many seconds into the transfer...
    #[arg(long)]
    stall_at: Option<f64>,
    /// ...for this many seconds.
    #[arg(long, default_value_t = 3.0)]
    stall_secs: f64,
    /// Every write is a newly allocated buffer, so that unacknowledged data
    /// costs memory as in an application (default: one shared static buffer).
    #[arg(long)]
    heap_writes: bool,
    /// Size of each write, bytes.
    #[arg(long, default_value_t = 256 * 1024)]
    chunk: usize,
    /// Times a small request and its answer every this many ms during the
    /// transfer, client to server of the first flow (0: off).
    #[arg(long, default_value_t = 0)]
    control_ms: u64,
    /// Stream priority of the timed requests and answers.
    #[arg(long, default_value_t = 0)]
    control_priority: i8,
    /// `same`: the timed requests use the flow's connection. `separate`:
    /// a second pair of endpoints on the same hosts, default settings.
    #[arg(long, value_enum, default_value_t = ControlConn::Same)]
    control_conn: ControlConn,
    /// `idle`: seconds to stay idle before measuring.
    #[arg(long, default_value_t = 5.0)]
    idle_secs: f64,
    /// tokio worker threads: of the one runtime all endpoints share, or of
    /// each endpoint's own runtime (`--runtime per-node`).
    #[arg(long, default_value_t = 4)]
    threads: usize,
    /// The simulator's worker threads.
    #[arg(long, default_value_t = 2)]
    sim_workers: usize,
    /// How long before a packet is due a simulator worker stops sleeping
    /// and spins, µs: precise timing for CPU.
    #[arg(long, default_value_t = 50)]
    sim_spin_us: u64,
    /// `shared`: all endpoints on one tokio runtime. `per-node`: each
    /// endpoint on its own.
    #[arg(long, value_enum, default_value_t = RuntimeMode::Shared)]
    runtime: RuntimeMode,
    /// Runs of the cell, one after the other. Memory figures are only
    /// meaningful in the first run of a process.
    #[arg(long, default_value_t = 3)]
    repeat: usize,
    /// Sampling interval of the received bytes, ms.
    #[arg(long, default_value_t = 100)]
    sample_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Transport {
    Gns,
    Udp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Scenario {
    Pair,
    Parallel,
    FanOut,
    FanIn,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Direction {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Cc {
    Cubic,
    NewReno,
    Bbr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum RuntimeMode {
    Shared,
    PerNode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
enum ControlConn {
    Same,
    Separate,
}

fn bytes_arg(s: &str) -> anyhow::Result<u64> {
    if let Ok(n) = s.parse() {
        return Ok(n);
    }
    units::parse_size(s).map_err(anyhow::Error::msg)
}

impl Args {
    /// The tuning of the clients (`server == false`) or the servers.
    fn tuning(&self, server: bool) -> anyhow::Result<TransportTuning> {
        let mut t = TransportTuning::default();
        if let Some(s) = &self.stream_window {
            t.stream_receive_window = bytes_arg(s)?;
        }
        if let Some(s) = &self.conn_window {
            t.receive_window = Some(bytes_arg(s)?);
        }
        if let Some(s) = &self.send_window {
            t.send_window = bytes_arg(s)?;
        }
        let side = if server {
            &self.server_windows
        } else {
            &self.client_windows
        };
        if let Some(s) = side {
            let w = bytes_arg(s)?;
            t.stream_receive_window = w;
            t.receive_window = Some(w);
            t.send_window = w;
        }
        t.congestion_controller = match self.cc {
            Cc::Cubic => CongestionController::Cubic,
            Cc::NewReno => CongestionController::NewReno,
            Cc::Bbr => CongestionController::Bbr,
        };
        if let Some(s) = &self.initial_window {
            t.initial_window = Some(bytes_arg(s)?);
        }
        Ok(t)
    }

    fn link(&self) -> anyhow::Result<LinkOverrides> {
        let mut l = LinkOverrides::default()
            .delay(Duration::from_secs_f64(self.delay_ms / 1e3))
            .rate(units::parse_rate(&self.rate).map_err(anyhow::Error::msg)?)
            .queue(units::parse_queue_limit(&self.queue).map_err(anyhow::Error::msg)?);
        if self.loss_pct > 0.0 {
            l = l.loss(Selector::bernoulli(self.loss_pct / 100.0));
        }
        Ok(l)
    }

    /// Client and server hosts, and the flows as (client, server) indices.
    fn layout(&self) -> (Vec<String>, Vec<String>, Vec<(usize, usize)>) {
        let n = self.flows;
        let names = |p: &str, k: usize| (1..=k).map(|i| format!("{p}{i}")).collect::<Vec<_>>();
        match self.scenario {
            Scenario::Pair | Scenario::Idle => (vec!["a".into()], vec!["b".into()], vec![(0, 0)]),
            Scenario::Parallel => (
                names("c", n),
                names("s", n),
                (0..n).map(|i| (i, i)).collect(),
            ),
            Scenario::FanOut => (
                names("c", 1),
                names("s", n),
                (0..n).map(|i| (0, i)).collect(),
            ),
            Scenario::FanIn => (
                names("c", n),
                names("s", 1),
                (0..n).map(|i| (i, 0)).collect(),
            ),
        }
    }

    fn describe(&self) -> String {
        let mut s = format!(
            "{} {} {} delay={}ms rate={} queue={} loss={}% streams={}",
            ser(&self.transport),
            ser(&self.scenario),
            ser(&self.direction),
            self.delay_ms,
            self.rate,
            self.queue,
            self.loss_pct,
            self.streams
        );
        if self.scenario != Scenario::Pair {
            s += &format!(" flows={}", self.flows);
        }
        for (k, v) in [
            ("stream_window", &self.stream_window),
            ("conn_window", &self.conn_window),
            ("send_window", &self.send_window),
            ("client_windows", &self.client_windows),
            ("server_windows", &self.server_windows),
            ("initial_window", &self.initial_window),
        ] {
            if let Some(v) = v {
                s += &format!(" {k}={v}");
            }
        }
        if self.cc != Cc::Cubic {
            s += &format!(" cc={}", ser(&self.cc));
        }
        if let Some(at) = self.stall_at {
            s += &format!(" stall={}s+{}s", at, self.stall_secs);
        }
        if self.heap_writes {
            s += " heap-writes";
        }
        if self.control_ms > 0 {
            s += &format!(
                " control={}ms/{}/prio{}",
                self.control_ms,
                ser(&self.control_conn),
                self.control_priority
            );
        }
        s
    }
}

fn ser<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn runtime(threads: usize) -> anyhow::Result<Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads.max(1))
        .max_blocking_threads(2)
        .enable_all()
        .build()?)
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    if args.transport == Transport::Udp
        && (args.scenario != Scenario::Pair || args.control_conn == ControlConn::Separate)
    {
        bail!("--transport udp supports --scenario pair with --control-conn same only");
    }
    // Shared: everything runs on one runtime. Per node: the driver (timeline,
    // orchestration) runs on a small runtime of its own.
    let driver = match args.runtime {
        RuntimeMode::Shared => runtime(args.threads)?,
        RuntimeMode::PerNode => runtime(1)?,
    };
    if args.scenario == Scenario::Idle {
        let (j, h) = driver.block_on(run_idle(&args))?;
        println!("{}", serde_json::to_string(&j)?);
        eprintln!("{h}");
        return Ok(());
    }
    let mut runs = Vec::new();
    for i in 0..args.repeat.max(1) {
        let r = driver.block_on(run(&args, i))?;
        println!("{}", serde_json::to_string(&r.json)?);
        eprintln!("{}", r.human);
        runs.push(r);
        // Let the previous run's tasks and sockets wind down.
        std::thread::sleep(Duration::from_millis(500));
    }
    if runs.len() > 1 {
        let (j, h) = summary(&args, &runs);
        println!("{}", serde_json::to_string(&j)?);
        eprintln!("{h}");
    }
    Ok(())
}

/// An endpoint of a run, on its runtime.
struct Node {
    ep: Endpoint,
    rt: Handle,
}

/// Binds endpoints on hosts of a simulated network or on loopback UDP.
struct Binder<'a> {
    args: &'a Args,
    sim: Option<SimNet>,
    discovery: MemoryDiscovery,
    signer: InMemorySigner,
    runtimes: Vec<Runtime>,
}

impl<'a> Binder<'a> {
    fn new(args: &'a Args, topo: Option<gns::core::Topology>) -> anyhow::Result<Self> {
        let sim = match topo {
            Some(t) => Some(SimNet::start(
                t,
                gns::RtConfig {
                    workers: args.sim_workers.max(1),
                    spin: Duration::from_micros(args.sim_spin_us),
                    ..Default::default()
                },
            )?),
            None => None,
        };
        Ok(Self {
            args,
            sim,
            discovery: MemoryDiscovery::new(),
            signer: InMemorySigner::new(),
            runtimes: Vec::new(),
        })
    }

    fn runtime(&mut self) -> anyhow::Result<Handle> {
        match self.args.runtime {
            RuntimeMode::Shared => Ok(Handle::current()),
            RuntimeMode::PerNode => {
                let rt = runtime(self.args.threads)?;
                let h = rt.handle().clone();
                self.runtimes.push(rt);
                Ok(h)
            }
        }
    }

    async fn bind(
        &mut self,
        host: &str,
        port: u16,
        tuning: TransportTuning,
    ) -> anyhow::Result<Node> {
        let rt = self.runtime()?;
        if let Some(sim) = &self.sim {
            let n = sim
                .node(host)
                .port(port)
                .tuning(tuning)
                .runtime(rt)
                .bind()
                .await?;
            return Ok(Node {
                ep: n.endpoint().clone(),
                rt: n.runtime().clone(),
            });
        }
        let b = Endpoint::builder(self.signer.clone(), Identities::new(self.signer.generate()))
            .discovery(self.discovery.clone())
            .transport_mode(TransportMode::DirectOnly)
            .bind_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
            .transport_tuning(tuning);
        let ep = rt.spawn(b.bind()).await??;
        Ok(Node { ep, rt })
    }

    /// Closes `nodes`, stops the simulator and returns its summary.
    async fn finish(self, nodes: impl IntoIterator<Item = &Node>) -> Option<SimSummary> {
        for n in nodes {
            let ep = n.ep.clone();
            let _ = n.rt.spawn(async move { ep.close().await }).await;
        }
        let s = self
            .sim
            .map(|s| SimSummary::of(&s.shutdown(Duration::from_secs(2))));
        // A runtime cannot be dropped (which waits) inside another one.
        for rt in self.runtimes {
            rt.shutdown_background();
        }
        s
    }
}

struct RunResult {
    json: serde_json::Value,
    human: String,
    valid: bool,
    avg: f64,
    steady: f64,
    ramp_up: Option<f64>,
    cores: f64,
    flow_steady: Vec<f64>,
    jain_steady: f64,
    rtt_ms: f64,
    peak_delta: u64,
    control_p50: f64,
    control_p99: f64,
}

/// Percentiles of `v` (ms): count, p50, p90, p99, max.
fn percentiles(v: &[f64]) -> serde_json::Value {
    let mut v: Vec<f64> = v.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    let q = |p: f64| {
        if v.is_empty() {
            f64::NAN
        } else {
            v[((v.len() - 1) as f64 * p).round() as usize]
        }
    };
    json!({
        "count": v.len(),
        "p50": round(q(0.5), 2),
        "p90": round(q(0.9), 2),
        "p99": round(q(0.99), 2),
        "max": round(q(1.0), 2),
    })
}

async fn run(args: &Args, index: usize) -> anyhow::Result<RunResult> {
    let (client_tuning, server_tuning) = (args.tuning(false)?, args.tuning(true)?);
    let (client_hosts, server_hosts, flows) = args.layout();
    let mem_start = Memory::now();
    let topo = match args.transport {
        Transport::Gns => Some(match args.scenario {
            Scenario::Pair => topology::two_hosts(args.link()?)?,
            _ => topology::dumbbell(client_hosts.len(), server_hosts.len(), args.link()?, None)?,
        }),
        Transport::Udp => None,
    };
    let mut binder = Binder::new(args, topo)?;
    let bind_start = Instant::now();
    let mut clients = Vec::new();
    for h in &client_hosts {
        clients.push(binder.bind(h, DEFAULT_PORT, client_tuning.clone()).await?);
    }
    let mut servers = Vec::new();
    for h in &server_hosts {
        servers.push(binder.bind(h, DEFAULT_PORT, server_tuning.clone()).await?);
    }
    let bind_ms = bind_start.elapsed().as_secs_f64() * 1e3;
    // The timed requests: on the first flow's connection, or between a second
    // pair of endpoints on the same hosts.
    let (c0, s0) = flows[0];
    let control = if args.control_ms > 0 && args.control_conn == ControlConn::Separate {
        let c = binder
            .bind(
                &client_hosts[c0],
                DEFAULT_PORT + 1,
                TransportTuning::default(),
            )
            .await?;
        let s = binder
            .bind(
                &server_hosts[s0],
                DEFAULT_PORT + 1,
                TransportTuning::default(),
            )
            .await?;
        Some((c, s))
    } else {
        None
    };

    let meter = Meter::new(flows.len());
    for s in servers.iter().chain(control.iter().map(|(_, s)| s)) {
        s.rt.spawn(bulk::serve(s.ep.clone(), meter.clone()));
    }
    // Connect every flow and measure its round trip before the transfer.
    let mut connect_ms = Vec::new();
    let mut ping_ms = Vec::new();
    let mut pairs: Vec<(&Node, &Node)> = flows
        .iter()
        .map(|&(c, s)| (&clients[c], &servers[s]))
        .collect();
    if let Some((c, s)) = &control {
        pairs.push((c, s));
    }
    for (c, s) in &pairs {
        let (from, to) = (c.ep.clone(), s.ep.node_id());
        let t = Instant::now();
        c.rt.spawn({
            let from = from.clone();
            async move { from.connect(to).await }
        })
        .await??;
        connect_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let pings =
            c.rt.spawn(async move {
                let mut v = Vec::new();
                for _ in 0..5 {
                    v.push(bulk::ping(&from, to).await?.as_secs_f64() * 1e3);
                }
                anyhow::Ok(v)
            })
            .await??;
        ping_ms.push(median(&pings));
    }

    let mem_baseline = Memory::now();
    let peak_reset = Memory::reset_peak();
    let cpu = CpuMeter::start();
    let start = Instant::now();
    let until = start + Duration::from_secs_f64(args.secs);
    if let Some(at) = args.stall_at {
        meter.stall(
            start + Duration::from_secs_f64(at),
            Duration::from_secs_f64(args.stall_secs),
        );
    }
    let writes = Writes {
        chunk: args.chunk,
        heap: args.heap_writes,
    };
    let mut transfers = Vec::new();
    for (f, &(c, s)) in flows.iter().enumerate() {
        for _ in 0..args.streams {
            let (from, to) = (clients[c].ep.clone(), servers[s].ep.node_id());
            transfers.push(match args.direction {
                Direction::Upload => clients[c]
                    .rt
                    .spawn(bulk::upload(from, to, f as u32, until, writes)),
                Direction::Download => clients[c].rt.spawn(bulk::download(
                    from,
                    to,
                    f as u32,
                    until,
                    writes,
                    meter.clone(),
                )),
            });
        }
    }
    let control_task = (args.control_ms > 0).then(|| {
        let (c, s) = match &control {
            Some((c, s)) => (c, s),
            None => (&clients[c0], &servers[s0]),
        };
        let (from, to) = (c.ep.clone(), s.ep.node_id());
        let (every, prio) = (
            Duration::from_millis(args.control_ms),
            args.control_priority,
        );
        c.rt.spawn(async move {
            let mut v = Vec::new();
            let mut tick = tokio::time::interval_at((start + every).into(), every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if Instant::now() >= until {
                    return anyhow::Ok(v);
                }
                v.push(
                    bulk::ping_with_priority(&from, to, prio)
                        .await?
                        .as_secs_f64()
                        * 1e3,
                );
            }
        })
    });
    let timeline = Timeline::record(
        meter.clone(),
        start,
        until,
        Duration::from_millis(args.sample_ms.max(10)),
    )
    .await;
    let cpu_use = cpu.read();
    let mem_transfer = Memory::now();
    let threads = std::fs::read_dir("/proc/self/task").map_or(0, |d| d.count());
    let quic: Vec<(QuicStats, QuicStats)> = flows
        .iter()
        .map(|&(c, s)| {
            let of = |ep: &Endpoint, peer| {
                ep.connections()
                    .iter()
                    .find(|x| x.peer().contains(&peer))
                    .map(|x| QuicStats::of(x.iroh_connection()))
                    .unwrap_or_default()
            };
            (
                of(&clients[c].ep, servers[s].ep.node_id()),
                of(&servers[s].ep, clients[c].ep.node_id()),
            )
        })
        .collect();
    let mut errors = Vec::new();
    for t in transfers {
        match tokio::time::timeout(Duration::from_secs(60), t).await {
            Ok(Ok(Ok(_))) => {}
            Ok(Ok(Err(e))) => errors.push(format!("{e:#}")),
            Ok(Err(e)) => errors.push(e.to_string()),
            Err(_) => errors.push("transfer did not finish in 60 s".into()),
        }
    }
    let control_ms = match control_task {
        Some(t) => match tokio::time::timeout(Duration::from_secs(60), t).await {
            Ok(Ok(Ok(v))) => v,
            Ok(Ok(Err(e))) => {
                errors.push(format!("control: {e:#}"));
                Vec::new()
            }
            _ => {
                errors.push("control requests did not finish".into());
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let all: Vec<&Node> = clients
        .iter()
        .chain(&servers)
        .chain(control.iter().flat_map(|(c, s)| [c, s]))
        .collect();
    let sim_summary = binder.finish(all).await;

    let steady_from = args.secs * args.steady_from;
    let avg = timeline.average(None);
    let steady = timeline.steady(None, steady_from);
    let ramp_up = timeline.ramp_up(None, steady, 0.9, 0.5);
    let flow_avg: Vec<f64> = (0..flows.len())
        .map(|f| timeline.average(Some(f)))
        .collect();
    let flow_steady: Vec<f64> = (0..flows.len())
        .map(|f| timeline.steady(Some(f), steady_from))
        .collect();
    let overload = sim_summary.as_ref().map_or(0, |s| s.overload_drops);
    let mut problems = errors;
    if overload > 0 {
        problems.push(format!("simulator overload: {overload} packets dropped"));
    }
    let valid = problems.is_empty();
    let rtt_ms = median(&ping_ms[..flows.len()]);
    let peak_delta = mem_transfer.peak_rss.saturating_sub(mem_baseline.rss);
    let control_json = percentiles(&control_ms);
    let pct = |k: &str| control_json[k].as_f64().unwrap_or(f64::NAN);
    let (control_p50, control_p99) = (pct("p50"), pct("p99"));

    let flows_json: Vec<_> = flows
        .iter()
        .enumerate()
        .map(|(f, &(c, s))| {
            json!({
                "from": client_hosts[c],
                "to": server_hosts[s],
                "connect_ms": round(connect_ms[f], 2),
                "ping_ms": round(ping_ms[f], 3),
                "avg_mib_s": round(mib_s(flow_avg[f]), 2),
                "steady_mib_s": round(mib_s(flow_steady[f]), 2),
                "steady_gbit_s": round(gbit_s(flow_steady[f]), 4),
                "quic_client": quic[f].0,
                "quic_server": quic[f].1,
            })
        })
        .collect();
    let json = json!({
        "kind": "run",
        "label": args.label,
        "run": index + 1,
        "config": args,
        "client_tuning": format!("{client_tuning:?}"),
        "server_tuning": format!("{server_tuning:?}"),
        "valid": valid,
        "problems": problems,
        "bind_ms": round(bind_ms, 1),
        "rtt_ms": round(rtt_ms, 3),
        "bytes": meter.total(),
        "avg_mib_s": round(mib_s(avg), 2),
        "avg_gbit_s": round(gbit_s(avg), 4),
        "steady_mib_s": round(mib_s(steady), 2),
        "steady_gbit_s": round(gbit_s(steady), 4),
        "steady_from_s": steady_from,
        "ramp_up_s": ramp_up.map(|r| round(r, 2)),
        "jain_avg": round(jain(&flow_avg), 4),
        "jain_steady": round(jain(&flow_steady), 4),
        "rate_mib_s_per_500ms": timeline.rates(None, 0.5).iter().map(|r| round(mib_s(*r), 1)).collect::<Vec<_>>(),
        "rss_mib_per_500ms": timeline.rss.iter().step_by((500 / args.sample_ms.max(10)).max(1) as usize).map(|r| round(*r as f64 / 1048576.0, 1)).collect::<Vec<_>>(),
        "memory": {
            "rss_start": mem_start.rss,
            "rss_baseline": mem_baseline.rss,
            "peak_rss": mem_transfer.peak_rss,
            "peak_reset": peak_reset,
            "rss_end_of_transfer": mem_transfer.rss,
            "peak_over_baseline": peak_delta,
        },
        "control_ms": control_json,
        "flows": flows_json,
        "cpu": cpu_use,
        "threads": threads,
        "sim": sim_summary,
    });
    let human = human(
        args,
        index,
        &HumanParts {
            avg,
            steady,
            ramp_up,
            rtt_ms,
            quic: &quic,
            flow_steady: &flow_steady,
            cpu: cpu_use,
            peak_delta,
            control: (!control_ms.is_empty()).then_some(&control_json),
            sim: sim_summary.as_ref(),
            problems: &problems,
        },
    );
    Ok(RunResult {
        json,
        human,
        valid,
        avg,
        steady,
        ramp_up,
        cores: cpu_use.cores,
        jain_steady: jain(&flow_steady),
        flow_steady,
        rtt_ms,
        peak_delta,
        control_p50,
        control_p99,
    })
}

struct HumanParts<'a> {
    avg: f64,
    steady: f64,
    ramp_up: Option<f64>,
    rtt_ms: f64,
    quic: &'a [(QuicStats, QuicStats)],
    flow_steady: &'a [f64],
    cpu: CpuUse,
    peak_delta: u64,
    control: Option<&'a serde_json::Value>,
    sim: Option<&'a SimSummary>,
    problems: &'a [String],
}

fn human(args: &Args, index: usize, p: &HumanParts<'_>) -> String {
    let mut s = format!(
        "[{}] run {}/{} {}: avg {:.1} MiB/s ({:.3} Gbit/s) steady {:.1} MiB/s ({:.3} Gbit/s) ramp-up {} | ping {:.1} ms",
        args.label,
        index + 1,
        args.repeat.max(1),
        args.describe(),
        mib_s(p.avg),
        gbit_s(p.avg),
        mib_s(p.steady),
        gbit_s(p.steady),
        p.ramp_up.map_or("-".to_string(), |r| format!("{r:.1} s")),
        p.rtt_ms,
    );
    for ((c, sv), r) in p.quic.iter().zip(p.flow_steady) {
        // The sender's view of the path: the client's for uploads.
        let q = match args.direction {
            Direction::Upload => c,
            Direction::Download => sv,
        };
        s += &format!(
            " | flow {:.1} MiB/s sender rtt {:.1} ms cwnd {:.2} MB lost {}/{} cong {} mtu {}",
            mib_s(*r),
            q.rtt_ms,
            q.cwnd as f64 / 1e6,
            q.lost_packets,
            q.sent_packets,
            q.congestion_events,
            q.mtu
        );
    }
    if p.quic.len() > 1 {
        s += &format!(" | jain {:.3}", jain(p.flow_steady));
    }
    if let Some(c) = p.control {
        s += &format!(
            " | requests n={} p50 {} ms p90 {} ms p99 {} ms max {} ms",
            c["count"], c["p50"], c["p90"], c["p99"], c["max"]
        );
    }
    s += &format!(
        " | cpu {:.2} cores (sim {:.2}, tokio {:.2}, busiest thread {:.2}) | peak rss +{:.1} MiB",
        p.cpu.cores,
        p.cpu.simulator_cores,
        p.cpu.tokio_cores,
        p.cpu.max_thread_cores,
        p.peak_delta as f64 / 1048576.0
    );
    if let Some(sim) = p.sim {
        let drops: Vec<String> = sim
            .directions
            .iter()
            .flat_map(|d| {
                d.drops
                    .iter()
                    .map(move |(r, c)| format!("{}:{r}={c}", d.name))
            })
            .collect();
        let qmax = sim
            .directions
            .iter()
            .map(|d| d.queue_max_bytes)
            .max()
            .unwrap_or(0);
        s += &format!(
            " | sim drops [{}] host drops {:?} queue max {} KiB release err p50 {:.1} us p99.9 {:.1} us max {:.1} us",
            drops.join(" "),
            sim.host_drops,
            qmax / 1024,
            sim.release_error_p50_ns as f64 / 1e3,
            sim.release_error_p999_ns as f64 / 1e3,
            sim.release_error_max_ns as f64 / 1e3,
        );
    }
    if p.problems.is_empty() {
        s += " | valid";
    } else {
        s += &format!(" | INVALID: {}", p.problems.join("; "));
    }
    s
}

fn summary(args: &Args, runs: &[RunResult]) -> (serde_json::Value, String) {
    let valid: Vec<&RunResult> = runs.iter().filter(|r| r.valid).collect();
    let stat = |f: &dyn Fn(&RunResult) -> f64| {
        let v: Vec<f64> = valid
            .iter()
            .map(|r| f(r))
            .filter(|x| x.is_finite())
            .collect();
        let (lo, hi) = v
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                (a.min(*x), b.max(*x))
            });
        (median(&v), lo, hi)
    };
    let range =
        |(m, lo, hi): (f64, f64, f64), d: usize| json!([round(m, d), round(lo, d), round(hi, d)]);
    let gbit = |(m, lo, hi): (f64, f64, f64)| {
        let g = |x: f64| gbit_s(x * 1048576.0);
        (g(m), g(lo), g(hi))
    };
    let avg = stat(&|r| mib_s(r.avg));
    let steady = stat(&|r| mib_s(r.steady));
    let ramp = stat(&|r| r.ramp_up.unwrap_or(f64::NAN));
    let cores = stat(&|r| r.cores);
    let jain_s = stat(&|r| r.jain_steady);
    let rtt = stat(&|r| r.rtt_ms);
    let peak = stat(&|r| r.peak_delta as f64 / 1048576.0);
    let c50 = stat(&|r| r.control_p50);
    let c99 = stat(&|r| r.control_p99);
    let nflows = runs.first().map_or(0, |r| r.flow_steady.len());
    let flows: Vec<_> = (0..nflows)
        .map(|f| range(stat(&|r| mib_s(r.flow_steady[f])), 2))
        .collect();
    let j = json!({
        "kind": "cell",
        "label": args.label,
        "config": args,
        "runs": runs.len(),
        "valid_runs": valid.len(),
        "avg_mib_s": range(avg, 2),
        "avg_gbit_s": range(gbit(avg), 4),
        "steady_mib_s": range(steady, 2),
        "steady_gbit_s": range(gbit(steady), 4),
        "ramp_up_s": range(ramp, 2),
        "flow_steady_mib_s": flows,
        "jain_steady": range(jain_s, 4),
        "cores": range(cores, 2),
        "rtt_ms": range(rtt, 2),
        "peak_rss_over_baseline_mib": range(peak, 1),
        "control_p50_ms": range(c50, 2),
        "control_p99_ms": range(c99, 2),
    });
    let mut h = format!(
        "[{}] CELL {} ({} of {} runs valid): avg {:.1} MiB/s [{:.1}-{:.1}] steady {:.1} MiB/s [{:.1}-{:.1}] ({:.3} Gbit/s) ramp-up {:.1} s [{:.1}-{:.1}] cpu {:.2} cores",
        args.label,
        args.describe(),
        valid.len(),
        runs.len(),
        avg.0,
        avg.1,
        avg.2,
        steady.0,
        steady.1,
        steady.2,
        gbit(steady).0,
        ramp.0,
        ramp.1,
        ramp.2,
        cores.0,
    );
    if nflows > 1 {
        h += &format!(" jain {:.3}", jain_s.0);
    }
    if args.control_ms > 0 {
        h += &format!(" requests p50 {:.1} ms p99 {:.1} ms", c50.0, c99.0);
    }
    (j, h)
}

/// Binds one server and `--flows` clients, connects every client, and
/// reports the memory per endpoint and per connection.
async fn run_idle(args: &Args) -> anyhow::Result<(serde_json::Value, String)> {
    let (client_tuning, server_tuning) = (args.tuning(false)?, args.tuning(true)?);
    let n = args.flows.max(1);
    let mem0 = Memory::now();
    let mut binder = Binder::new(args, Some(topology::two_hosts(args.link()?)?))?;
    let t = Instant::now();
    let server = binder.bind("b", DEFAULT_PORT, server_tuning).await?;
    let meter = Meter::new(0);
    server.rt.spawn(bulk::serve(server.ep.clone(), meter));
    let mut clients = Vec::with_capacity(n);
    for i in 0..n {
        let port = u16::try_from(10_000 + i).context("too many clients")?;
        clients.push(binder.bind("a", port, client_tuning.clone()).await?);
    }
    let bind_s = t.elapsed().as_secs_f64();
    let mem_bound = Memory::now();
    let t = Instant::now();
    let to = server.ep.node_id();
    let mut tasks = Vec::new();
    for c in &clients {
        let ep = c.ep.clone();
        tasks.push(c.rt.spawn(async move {
            ep.connect(to).await?;
            bulk::ping(&ep, to).await?;
            anyhow::Ok(())
        }));
        // Some spacing, so that the server's accept queue does not overflow.
        if tasks.len() % 50 == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let mut failed = Vec::new();
    for t in tasks {
        if let Err(e) = t.await.map_err(anyhow::Error::from).and_then(|r| r) {
            failed.push(format!("{e:#}"));
        }
    }
    let connect_s = t.elapsed().as_secs_f64();
    let mem_connected = Memory::now();
    tokio::time::sleep(Duration::from_secs_f64(args.idle_secs)).await;
    let mem_idle = Memory::now();
    let server_conns = server.ep.connections().len();
    let threads = std::fs::read_dir("/proc/self/task").map_or(0, |d| d.count());
    let cpu = CpuMeter::start();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let idle_cpu = cpu.read();
    let all: Vec<&Node> = std::iter::once(&server).chain(&clients).collect();
    let sim = binder.finish(all).await;
    let per_endpoint = mem_bound.rss.saturating_sub(mem0.rss) as f64 / (n + 1) as f64;
    let ok = n - failed.len();
    let per_conn = mem_idle.rss.saturating_sub(mem_bound.rss) as f64 / ok.max(1) as f64;
    let valid = failed.is_empty() && sim.as_ref().is_none_or(|s| s.is_valid());
    let j = json!({
        "kind": "idle",
        "label": args.label,
        "config": args,
        "clients": n,
        "connected": ok,
        "server_connections": server_conns,
        "failed": failed.iter().take(5).collect::<Vec<_>>(),
        "valid": valid,
        "bind_s": round(bind_s, 2),
        "connect_s": round(connect_s, 2),
        "rss_start": mem0.rss,
        "rss_bound": mem_bound.rss,
        "rss_connected": mem_connected.rss,
        "rss_idle": mem_idle.rss,
        "peak_rss": mem_idle.peak_rss,
        "rss_per_endpoint_kib": round(per_endpoint / 1024.0, 1),
        "rss_per_connection_kib": round(per_conn / 1024.0, 1),
        "idle_cpu": idle_cpu,
        "threads": threads,
        "sim": sim,
    });
    let h = format!(
        "[{}] idle {} clients ({} connected, server sees {}), client_windows={:?} server_windows={:?}: \
         bind {:.1} s, connect {:.1} s | rss start {:.1} MiB, bound {:.1} MiB, connected {:.1} MiB, \
         idle {:.1} MiB | per endpoint {:.0} KiB, per connection (both ends) {:.0} KiB | idle cpu {:.2} cores | threads {} | {}",
        args.label,
        n,
        ok,
        server_conns,
        args.client_windows,
        args.server_windows,
        bind_s,
        connect_s,
        mem0.rss as f64 / 1048576.0,
        mem_bound.rss as f64 / 1048576.0,
        mem_connected.rss as f64 / 1048576.0,
        mem_idle.rss as f64 / 1048576.0,
        per_endpoint / 1024.0,
        per_conn / 1024.0,
        idle_cpu.cores,
        threads,
        if valid { "valid" } else { "INVALID" }
    );
    Ok((j, h))
}

fn median(v: &[f64]) -> f64 {
    let mut v: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

fn round(x: f64, d: usize) -> f64 {
    let p = 10f64.powi(d as i32);
    (x * p).round() / p
}
