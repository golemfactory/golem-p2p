//! `mem-run`: the requestor. Connects to `--peers` providers of `mem-host`,
//! runs the workload in phases, and prints one JSON record: the process
//! at each step and phase, the transfers and requests, and the memory per
//! part (docs/memory-tuning.md, "The record").
//!
//! Steps before the run's clock starts (`steps`): `start` (the runtime
//! only), `bound` (the endpoint, no peers), `quic` (a QUIC connection to
//! every provider, idle), `carrier` (the stack's carrier reads every
//! connection; the providers have their plans). Phases from the clock's
//! start (`phases`): `tcp-idle` (one rr TCP connection to every provider,
//! established and idle), `light` (a request every `--every` on each),
//! `bulk-K` (the bulk transfers of phase K, requests beside them), `gap`,
//! `tail`, `closing` (until every connection has closed). Steps after:
//! `stack-stopped` (the sockets freed), `carrier-closed`, `quic-closed`.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow, bail, ensure};
use clap::Args;
use golem_p2p::{Connection, NodeId, PathKind, VerifiedRecord};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Semaphore, oneshot, watch},
    task::JoinSet,
};

use super::{
    Bulk, FromHost, Quic, ToHost, Workload,
    probe::{self, Snapshot},
};
use crate::{
    carrier::{DatagramOptions, NodeShared, PaceStats, datagram_margin},
    report::round,
    router::{self, ConnOutcome, ConnPlan, Meter, NodeOutcome, NodePlan, Work},
    spec,
};

/// A bulk phase: its direction for the providers that take part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BulkDir {
    /// The requestor sends.
    Upload,
    /// The providers send.
    Download,
    /// Odd providers send, even ones receive.
    Mixed,
}

/// `upload:30s`, `download:30s` or `mixed:20s`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BulkPhase {
    pub dir: BulkDir,
    pub duration: Duration,
}

fn parse_bulk(s: &str) -> Result<BulkPhase, String> {
    let (d, t) = s
        .split_once(':')
        .ok_or_else(|| format!("{s:?}: DIRECTION:DURATION, e.g. download:30s"))?;
    let dir = match d {
        "upload" | "up" => BulkDir::Upload,
        "download" | "down" => BulkDir::Download,
        "mixed" => BulkDir::Mixed,
        _ => return Err(format!("{d:?}: upload, download or mixed")),
    };
    let duration = spec::parse_duration(t)?;
    if duration.is_zero() {
        return Err("a bulk phase needs a duration above 0".into());
    }
    Ok(BulkPhase { dir, duration })
}

#[derive(Args, Debug, Clone)]
pub struct RunArgs {
    /// The providers' `ready` lines (the JSON lines `mem-host` prints, of
    /// all hosts, concatenated).
    #[arg(long, value_name = "FILE")]
    pub hosts: PathBuf,
    /// Providers to connect to: the first N of `--hosts`.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub peers: u32,
    /// UDP address to bind, e.g. `127.0.0.1:0`.
    #[arg(long)]
    pub bind: Option<SocketAddr>,
    /// A setting of the run's scenario, as `sim --set` takes it: the
    /// requestor's `[tcp]`, `[carrier]` and `[quic]`, `[run]`, the
    /// providers' VMs `node.N.tcp`. Repeat for several.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub sets: Vec<String>,
    /// From the clock's start: the rr connections connect and stay idle
    /// (QUIC's keep-alives only) this long.
    #[arg(long, default_value = "10s", value_parser = spec::parse_duration)]
    pub idle: Duration,
    /// Then a request every this long on each rr connection, until the end.
    #[arg(long, default_value = "1s", value_parser = spec::parse_duration)]
    pub every: Duration,
    #[arg(long, default_value = "1KiB", value_parser = spec::parse_bytes)]
    pub request: u64,
    #[arg(long, default_value = "4KiB", value_parser = spec::parse_bytes)]
    pub response: u64,
    /// Requests only, after the idle phase.
    #[arg(long, default_value = "10s", value_parser = spec::parse_duration)]
    pub light: Duration,
    /// Bulk phases, one after another (`upload:30s,download:30s`); each
    /// opens `--bulk-conns` new TCP connections to each of `--bulk-peers`
    /// providers.
    #[arg(long, value_delimiter = ',', value_parser = parse_bulk)]
    pub bulk: Vec<BulkPhase>,
    /// Providers in each bulk phase, at once (providers 1 to K).
    #[arg(long, default_value_t = 1)]
    pub bulk_peers: usize,
    /// TCP connections to a provider in each bulk phase, at once.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=64))]
    pub bulk_conns: u32,
    /// Requests only between bulk phases.
    #[arg(long, default_value = "2s", value_parser = spec::parse_duration)]
    pub gap: Duration,
    /// Requests only after the last bulk phase.
    #[arg(long, default_value = "3s", value_parser = spec::parse_duration)]
    pub tail: Duration,
    /// Receive and send buffer of the providers' stand-in VMs (smoltcp).
    #[arg(long, default_value = "4MiB", value_parser = spec::parse_bytes)]
    pub standin_buffer: u64,
    /// QUIC connections and control steps at once.
    #[arg(long, default_value_t = 32)]
    pub parallel: usize,
    /// The process's series: a reading this often.
    #[arg(long, default_value = "1s", value_parser = spec::parse_duration)]
    pub sample: Duration,
    /// Free text copied into the record.
    #[arg(long)]
    pub label: Option<String>,
    /// Also append the record to this file.
    #[arg(long)]
    pub out: Option<PathBuf>,
}

/// A phase of the run, from the clock's start.
#[derive(Debug, Clone, Serialize)]
pub struct Phase {
    pub name: String,
    pub start_s: f64,
    /// `None`: until every connection has closed (`closing`).
    pub end_s: Option<f64>,
}

/// The workload and its phases from the arguments.
pub fn plan(args: &RunArgs) -> anyhow::Result<(Workload, Vec<Phase>)> {
    let peers = args.peers as usize;
    ensure!(
        args.bulk.is_empty() || (1..=peers).contains(&args.bulk_peers),
        "--bulk-peers: 1 to --peers"
    );
    let ms = |d: Duration| d.as_millis() as u64;
    let s = |ms: u64| ms as f64 / 1000.0;
    let mut phases = vec![Phase {
        name: "tcp-idle".into(),
        start_s: 0.0,
        end_s: Some(s(ms(args.idle))),
    }];
    let mut cursor = ms(args.idle + args.light);
    phases.push(Phase {
        name: "light".into(),
        start_s: s(ms(args.idle)),
        end_s: Some(s(cursor)),
    });
    let mut bulk = Vec::new();
    for (k, b) in args.bulk.iter().enumerate() {
        if k > 0 {
            phases.push(Phase {
                name: "gap".into(),
                start_s: s(cursor),
                end_s: Some(s(cursor + ms(args.gap))),
            });
            cursor += ms(args.gap);
        }
        let d = ms(b.duration);
        for peer in 1..=args.bulk_peers {
            let download = match b.dir {
                BulkDir::Upload => false,
                BulkDir::Download => true,
                BulkDir::Mixed => peer % 2 == 1,
            };
            for _ in 0..args.bulk_conns {
                bulk.push(Bulk {
                    peer,
                    download,
                    start_ms: cursor,
                    duration_ms: d,
                });
            }
        }
        phases.push(Phase {
            name: format!("bulk-{k}"),
            start_s: s(cursor),
            end_s: Some(s(cursor + d)),
        });
        cursor += d;
    }
    let end = cursor + ms(args.tail);
    phases.push(Phase {
        name: "tail".into(),
        start_s: s(cursor),
        end_s: Some(s(end)),
    });
    phases.push(Phase {
        name: "closing".into(),
        start_s: s(end),
        end_s: None,
    });
    let w = Workload {
        peers,
        sets: args.sets.clone(),
        standin: super::standin(args.standin_buffer),
        first_request_ms: ms(args.idle),
        every_ms: ms(args.every),
        request: usize::try_from(args.request)?,
        response: usize::try_from(args.response)?,
        end_ms: end,
        bulk,
    };
    w.scenario()?;
    Ok((w, phases))
}

/// The first `n` provider records of a hosts file.
fn read_hosts(path: &std::path::Path, n: usize) -> anyhow::Result<Vec<VerifiedRecord>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).context("a hosts line")?;
        if v["event"] != "ready" {
            continue;
        }
        let hex_text = v["record"]
            .as_str()
            .context("a ready line without a record")?;
        let bytes = hex::decode(hex_text).context("the record must be hex")?;
        out.push(VerifiedRecord::verify(&bytes).map_err(|e| anyhow!("invalid record: {e}"))?);
        if out.len() == n {
            return Ok(out);
        }
    }
    bail!("{} has {} providers, not {n}", path.display(), out.len())
}

/// Quantiles of `v` (nearest rank): p50, p90, max, and the mean of the
/// last tenth (by order of `v`, not sorted).
fn spread(v: &[f64]) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    let tail = &v[v.len() - v.len().div_ceil(10)..];
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let q = |p: f64| s[((s.len() as f64 * p).ceil() as usize).clamp(1, s.len()) - 1];
    json!({
        "n": s.len(),
        "min": round(s[0], 3),
        "p50": round(q(0.5), 3),
        "p90": round(q(0.9), 3),
        "p99": round(q(0.99), 3),
        "max": round(s[s.len() - 1], 3),
        "mean": round(s.iter().sum::<f64>() / s.len() as f64, 3),
        "last_tenth_mean": round(tail.iter().sum::<f64>() / tail.len() as f64, 3),
    })
}

/// A phase as it went: the process at its start and end (peaks: within
/// the phase), CPU, and the QUIC counters of all connections.
#[derive(Debug, Clone, Serialize)]
struct PhaseRecord {
    name: String,
    /// As planned; read from `PHASE_LEAD` before (`boundary`).
    start_s: f64,
    end_s: f64,
    at_start: Snapshot,
    at_end: Snapshot,
    quic: Quic,
    /// The process's CPU in the phase, its busiest thread's share.
    cpu: Option<crate::report::Cpu>,
    /// The carrier's pacer in the phase, if on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pace: Option<PacePhase>,
}

/// The carrier's pacers (`carrier.pace`) in a phase: their waits, and the
/// rate, window and round trip they worked with, read every
/// `PACE_READING` (the readings at which a pacer had computed a rate since
/// the one before).
#[derive(Debug, Clone, Serialize)]
struct PacePhase {
    waits: u64,
    waited_ms: f64,
    unpaced: u64,
    readings: usize,
    rate_mbit: Value,
    cwnd: Value,
    rtt_ms: Value,
}

/// How often the phases read the carrier's pacers.
const PACE_READING: Duration = Duration::from_millis(100);

impl PacePhase {
    fn of(before: Option<PaceStats>, after: PaceStats, readings: &[PaceStats]) -> Self {
        let b = before.unwrap_or_default();
        let of = |f: fn(&PaceStats) -> f64| spread(&readings.iter().map(f).collect::<Vec<_>>());
        PacePhase {
            waits: after.waits.saturating_sub(b.waits),
            waited_ms: round(after.waited_ms - b.waited_ms, 3),
            unpaced: after.unpaced.saturating_sub(b.unpaced),
            readings: readings.len(),
            rate_mbit: of(|r| r.rate_mbit),
            cwnd: of(|r| r.cwnd as f64),
            rtt_ms: of(|r| r.rtt_ms),
        }
    }
}

/// Phases after the first are read from this long before their planned
/// start: the stack opens a phase's connections at that instant, in another
/// task, and the reading before must not see their buffers already made.
const PHASE_LEAD: Duration = Duration::from_millis(200);

/// The instant a phase boundary `s` (seconds from `t0`) is read at.
fn boundary(t0: Instant, s: f64) -> Instant {
    let at = t0 + Duration::from_secs_f64(s);
    if s > 0.0 {
        at.checked_sub(PHASE_LEAD).unwrap_or(t0).max(t0)
    } else {
        at
    }
}

/// Reads the process at each phase boundary (`boundary`) and every
/// `every`, until the last (open) phase ends with `closing`; with
/// `pacing`, that node's carrier pacers every `PACE_READING` too.
async fn sample_phases(
    origin: Instant,
    t0: Instant,
    phases: Vec<Phase>,
    conns: Vec<Connection>,
    every: Duration,
    mut closing: oneshot::Receiver<()>,
    pacing: Option<Arc<NodeShared>>,
) -> (Vec<PhaseRecord>, Vec<(f64, Option<u64>, Option<u64>)>) {
    let mut records = Vec::new();
    let mut series = Vec::new();
    let mut next_sample = t0;
    for p in phases {
        tokio::time::sleep_until(boundary(t0, p.start_s).into()).await;
        // The pacers' readings: room made before the phase's first reading
        // of the process.
        let mut readings: Vec<PaceStats> = match (&pacing, p.end_s) {
            (None, _) => Vec::new(),
            (Some(_), Some(e)) => Vec::with_capacity(
                ((e - p.start_s).max(0.0) / PACE_READING.as_secs_f64()) as usize + 2,
            ),
            (Some(_), None) => Vec::with_capacity(64),
        };
        probe::reset_peaks();
        let at_start = probe::snapshot(origin);
        let meter = crate::report::CpuMeter::start();
        let q0 = Quic::sum(&conns);
        let pace0 = pacing.as_ref().and_then(|s| s.pace_stats());
        let mut rates = pace0.map_or(0, |s| s.rates);
        let mut next_pace = Instant::now() + PACE_READING;
        let end = p.end_s.map(|e| boundary(t0, e));
        loop {
            let mut wake = end.map_or(next_sample, |e| e.min(next_sample));
            if pacing.is_some() {
                wake = wake.min(next_pace);
            }
            let ended = tokio::select! {
                _ = tokio::time::sleep_until(wake.into()) => end.is_some_and(|e| Instant::now() >= e),
                _ = &mut closing, if end.is_none() => true,
            };
            if Instant::now() >= next_sample {
                let s = probe::snapshot(origin);
                series.push((round(t0.elapsed().as_secs_f64(), 3), s.heap, s.rss_kib));
                while next_sample <= Instant::now() {
                    next_sample += every;
                }
            }
            if let Some(shared) = &pacing
                && Instant::now() >= next_pace
            {
                if let Some(r) = shared.pace_stats()
                    && r.rates > rates
                {
                    rates = r.rates;
                    readings.push(r);
                }
                while next_pace <= Instant::now() {
                    next_pace += PACE_READING;
                }
            }
            if ended {
                break;
            }
        }
        let at_end = probe::snapshot(origin);
        records.push(PhaseRecord {
            name: p.name,
            start_s: p.start_s,
            end_s: round(t0.elapsed().as_secs_f64(), 3),
            at_start,
            at_end,
            quic: Quic::sum(&conns).since(&q0),
            cpu: meter.read(),
            pace: pacing
                .as_ref()
                .and_then(|s| s.pace_stats())
                .map(|after| PacePhase::of(pace0, after, &readings)),
        });
    }
    (records, series)
}

/// Waits `d`, then reads the process (a named step).
async fn step(origin: Instant, d: Duration) -> Snapshot {
    tokio::time::sleep(d).await;
    probe::snapshot(origin)
}

/// The requestor's run; prints its record. `Ok(false)`: a connection did
/// not meet the criterion (docs/memory-tuning.md, section 4).
pub async fn run(args: &RunArgs) -> anyhow::Result<bool> {
    let origin = Instant::now();
    let check = probe::allocator_check();
    let mut steps: Vec<(&str, Snapshot)> = vec![("start", probe::snapshot(origin))];
    let (workload, phases) = plan(args)?;
    let sc = workload.scenario()?;
    let n = workload.peers;
    let records = read_hosts(&args.hosts, n)?;
    let ids: Vec<NodeId> = records.iter().map(VerifiedRecord::default_id).collect();
    let tuning = sc.tuning(0)?;
    let ep = super::bind(args.bind, Some(tuning.clone()), &records).await?;
    let me = ep.node_id();
    steps.push(("bound", step(origin, Duration::from_millis(500)).await));

    // A QUIC connection to every provider, `--parallel` at a time.
    let gate = Arc::new(Semaphore::new(args.parallel.max(1)));
    let mut set = JoinSet::new();
    let connecting = Instant::now();
    for (i, id) in ids.iter().copied().enumerate() {
        let (ep, gate) = (ep.clone(), gate.clone());
        set.spawn(async move {
            let _permit = gate.acquire_owned().await;
            let t = Instant::now();
            let r = tokio::time::timeout(super::STEP_TIMEOUT, ep.connect(id)).await;
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let r = match r {
                Ok(Ok(c)) => Ok(c),
                Ok(Err(e)) => Err(anyhow!("provider {}: connecting: {e}", i + 1)),
                Err(_) => Err(anyhow!("provider {}: connecting timed out", i + 1)),
            };
            (i, r, ms, connecting.elapsed().as_secs_f64() * 1000.0)
        });
    }
    let mut conns: Vec<Option<Connection>> = vec![None; n];
    let mut connect_ms = vec![0.0; n];
    let mut connected_at_ms = vec![0.0; n];
    while let Some(r) = set.join_next().await {
        let (i, c, ms, at) = r?;
        conns[i] = Some(c?);
        connect_ms[i] = ms;
        connected_at_ms[i] = at;
    }
    let conns: Vec<Connection> = conns.into_iter().map(|c| c.expect("all joined")).collect();
    let connect_all_ms = connecting.elapsed().as_secs_f64() * 1000.0;
    let direct_by = Instant::now() + Duration::from_secs(10);
    while conns.iter().any(|c| c.path() != PathKind::Direct) && Instant::now() < direct_by {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let not_direct = conns
        .iter()
        .filter(|c| c.path() != PathKind::Direct)
        .count();
    ensure!(not_direct == 0, "{not_direct} connections are not direct");
    steps.push(("quic", step(origin, Duration::from_secs(1)).await));

    // The carrier: the largest datagram of every connection.
    let mut mtu = sc.max_mtu();
    let mut datagram = Value::Null;
    for c in &conns {
        let (floor, info) = crate::routed::datagram_floor(&sc, c)?;
        if floor < mtu {
            mtu = floor;
            datagram = info;
        }
    }
    let dgram = DatagramOptions {
        margin: datagram_margin(tuning.datagram_send_buffer.unwrap_or(1 << 20)),
        oversized: sc.carrier.oversized,
        read_rate: sc.carrier.read_rate()?,
        pace: sc.carrier.pace()?,
    };
    let mut all_ids = vec![me];
    all_ids.extend(&ids);
    let shared = NodeShared::new(
        0,
        ep.clone(),
        all_ids,
        sc.carrier.kind,
        sc.carrier.limit()?,
        mtu,
        dgram,
    );
    shared.without_wait_samples();
    shared.start_datagram_readers();
    let seed = crate::rand_u64();
    let (planned, mut per_node) = crate::sim::plan_seeded(&sc, Some(seed))?;
    let mut my_conns = std::mem::take(&mut per_node[0]);
    for c in &mut my_conns {
        if matches!(c.work, Work::Requester { .. }) {
            c.first_request = Some(Duration::from_millis(workload.first_request_ms));
        }
    }
    let rr_buffers: usize = my_conns
        .iter()
        .filter(|c| matches!(c.work, Work::Requester { .. }))
        .map(|c| c.buffers.0 + c.buffers.1)
        .sum();
    let my_plans = my_conns.clone();
    let plan = NodePlan {
        addr: sc.nodes[0].addr.expect("filled in"),
        tcp: sc.tcp_of(0),
        mtu: sc.iface_mtu(0, mtu),
        conns: my_conns,
        verify: sc.run.verify,
        stall: sc.run.stall,
        seed: crate::rand_u64(),
        series: sc.run.series,
        sniffer: sc.run.sniffer,
        regions: Default::default(),
    };
    let iface_mtu = plan.mtu;

    // The providers' plans, then the start.
    let ask = |msg: Arc<dyn Fn(usize) -> ToHost + Send + Sync>| {
        let mut set = JoinSet::new();
        for (i, c) in conns.iter().enumerate() {
            let (c, to, gate, msg) = (c.clone(), ids[i], gate.clone(), msg.clone());
            set.spawn(async move {
                let _permit = gate.acquire_owned().await;
                (i, super::exchange(&c, me, to, &msg(i + 1)).await)
            });
        }
        async move {
            let mut out: Vec<Option<anyhow::Result<FromHost>>> = (0..n).map(|_| None).collect();
            while let Some(r) = set.join_next().await {
                match r {
                    Ok((i, a)) => out[i] = Some(a),
                    Err(e) => tracing::warn!("a control step failed: {e}"),
                }
            }
            out
        }
    };
    let t = Instant::now();
    let w = Arc::new(workload.clone());
    let me_text = me.to_string();
    let answers = ask(Arc::new(move |node| ToHost::Plan {
        workload: (*w).clone(),
        node,
        requestor: me_text.clone(),
        mtu,
        seed,
    }))
    .await;
    let plan_all_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mut provider_kernel = false;
    for (i, a) in answers.into_iter().enumerate() {
        match a {
            Some(Ok(FromHost::Ready { kernel, .. })) => provider_kernel |= kernel,
            Some(Ok(FromHost::Failed(e))) => bail!("provider {} refused the plan: {e}", i + 1),
            Some(Ok(other)) => bail!("provider {}: unexpected answer {other:?}", i + 1),
            Some(Err(e)) => return Err(e.context(format!("provider {}: the plan", i + 1))),
            None => bail!("provider {}: no answer to the plan", i + 1),
        }
    }
    steps.push(("carrier", step(origin, Duration::from_secs(1)).await));

    let t = Instant::now();
    let answers = ask(Arc::new(|_| ToHost::Go)).await;
    let go_all_ms = t.elapsed().as_secs_f64() * 1000.0;
    for (i, a) in answers.into_iter().enumerate() {
        if !matches!(a, Some(Ok(FromHost::Started))) {
            bail!("provider {} did not start: {a:?}", i + 1);
        }
    }

    // The run.
    let meter: Meter = Arc::new((0..planned.len()).map(|_| AtomicU64::new(0)).collect());
    let (stop_tx, stop_rx) = watch::channel(false);
    let (done_tx, done_rx) = oneshot::channel();
    let (closing_tx, closing_rx) = oneshot::channel();
    let t0 = Instant::now();
    // The process's CPU over the run: its busiest thread near one core
    // would make the run measure the machine (the validity rules).
    let cpu = crate::report::CpuMeter::start();
    let sampler = tokio::spawn(sample_phases(
        origin,
        t0,
        phases.clone(),
        conns.clone(),
        args.sample,
        closing_rx,
        dgram.pace.map(|_| shared.clone()),
    ));
    let task = tokio::spawn(router::run(
        shared.clone(),
        plan,
        t0,
        meter,
        stop_rx,
        done_tx,
    ));
    let deadline = t0 + sc.end() + sc.run.grace;
    let late = tokio::time::timeout_at(deadline.into(), done_rx)
        .await
        .is_err();
    let _ = closing_tx.send(());
    let cpu = cpu.read();
    let (phase_records, series) = sampler.await?;

    // The providers stop and report while this stack still acknowledges.
    let answers = ask(Arc::new(|_| ToHost::Stop)).await;
    let mut providers = Vec::with_capacity(n);
    for (i, a) in answers.into_iter().enumerate() {
        providers.push(match a {
            Some(Ok(FromHost::Result(v))) => v,
            other => json!({"node": i + 1, "error": format!("{other:?}")}),
        });
    }
    let _ = stop_tx.send(true);
    let out = task.await.unwrap_or_else(|e| NodeOutcome {
        error: Some(format!("the stack failed: {e}")),
        ..NodeOutcome::default()
    });
    steps.push((
        "stack-stopped",
        step(origin, Duration::from_millis(500)).await,
    ));
    let links: Vec<Value> = shared.links().iter().map(|l| json!(l.stats())).collect();
    let read = super::datagrams_read(&shared);
    shared.shutdown();
    drop(shared);
    steps.push((
        "carrier-closed",
        step(origin, Duration::from_millis(500)).await,
    ));
    let quic_end: Vec<Quic> = conns.iter().map(Quic::of).collect();
    // Direct at the start (checked above) and still at the end.
    let not_direct_end = conns
        .iter()
        .filter(|c| c.path() != PathKind::Direct)
        .count();
    // Datagrams QUIC received that the carrier never read: dropped by
    // QUIC's datagram receive buffer, full while the reader lagged.
    let receive_dropped = quic_end
        .iter()
        .map(|q| q.datagrams_in)
        .sum::<u64>()
        .saturating_sub(read);
    for c in &conns {
        c.close();
    }
    drop(conns);
    steps.push(("quic-closed", step(origin, Duration::from_secs(2)).await));
    ep.close().await;

    // The record.
    let rec = Record {
        workload: &workload,
        plans: &my_plans,
        out: &out,
        providers: &providers,
        steps: &steps,
        phase_records: &phase_records,
        rr_buffers,
    };
    let (transfers, rr, ok) = rec.results();
    let v = json!({
        "kind": "mem-run",
        "label": args.label,
        "complete": !late && out.error.is_none(),
        "ok": ok && !late,
        "peers": n,
        "sets": args.sets,
        "workload": workload,
        "phases": phases,
        "build": {
            "alloc_count": probe::counting(),
            "runtime_threads": crate::report::THREADS.get(),
            "smoltcp_socket_bytes": std::mem::size_of::<smoltcp::socket::tcp::Socket<'static>>(),
        },
        "allocator_check": check,
        "settings": {
            "tcp": sc.tcp_of(0),
            "carrier": sc.carrier,
            "quic": format!("{tuning:?}"),
            "carrier_mtu": mtu,
            "iface_mtu": iface_mtu,
            "datagram": datagram,
            "provider_vm": if provider_kernel { "kernel" } else { "standin" },
            "provider_tcp": sc.tcp_of(1),
        },
        "setup": {
            "connect_ms": spread(&connect_ms),
            "connected_at_ms": spread(&connected_at_ms),
            "connect_all_ms": round(connect_all_ms, 1),
            "plan_all_ms": round(plan_all_ms, 1),
            "go_all_ms": round(go_all_ms, 1),
            "rr_established_s": spread(&out.conns.iter()
                .filter(|c| c.transfer < n)
                .filter_map(|c| c.established_s).collect::<Vec<_>>()),
        },
        "steps": steps.iter().map(|(k, s)| (k.to_string(), json!(s))).collect::<serde_json::Map<_, _>>(),
        "phase_records": phase_records,
        "parts": rec.parts(),
        "transfers": transfers,
        "rr": rr,
        "series": series,
        "requestor": {
            "error": out.error,
            "late": late,
            "socket_buffers": out.socket_buffers,
            "buffers_resident_new": out.buffers_resident_new,
            "buffers_resident_end": out.buffers_resident_end,
            "held_max": out.held_max,
            "polls": out.polls,
            "waits": out.waits,
            "spin_guards": out.spin_guards,
            "busy_s": out.busy_s,
            "lanes": out.lanes,
            "datagram_receive_dropped": receive_dropped,
            "paths_not_direct_at_end": not_direct_end,
            "cpu": cpu,
            "links": if n <= 8 { json!(links) } else { json!(links.len()) },
            "quic_end": if n <= 8 { json!(quic_end) } else { json!(Quic::default()) },
        },
        "providers": if n <= 8 { json!(providers) } else {
            json!(providers.iter().filter(|p| p["outcome"]["conns"].as_array()
                .is_some_and(|c| c.len() > 1) || p.get("error").is_some()).collect::<Vec<_>>())
        },
    });
    let line = v.to_string();
    println!("{line}");
    if let Some(path) = &args.out {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        writeln!(f, "{line}")?;
    }
    eprintln!("{}", summary_line(&v));
    Ok(v["ok"] == json!(true))
}

/// The longest gap allowed within a transfer, and before its first byte
/// (the criterion, docs/memory-tuning.md).
const GAP_LIMIT_MS: f64 = 2000.0;
/// The slowest answer allowed to a request.
const ANSWER_LIMIT_MS: f64 = 2000.0;

struct Record<'a> {
    workload: &'a Workload,
    /// The requestor's connections (it is the client of all).
    plans: &'a [ConnPlan],
    out: &'a NodeOutcome,
    providers: &'a [Value],
    steps: &'a [(&'a str, Snapshot)],
    phase_records: &'a [PhaseRecord],
    rr_buffers: usize,
}

impl Record<'_> {
    fn provider_conn(&self, peer: usize, slot: usize) -> Option<ConnOutcome> {
        let p = self.providers.get(peer - 1)?;
        p["outcome"]["conns"]
            .as_array()?
            .iter()
            .find(|c| c["slot"].as_u64() == Some(slot as u64))
            .and_then(|c| serde_json::from_value(c.clone()).ok())
    }

    fn mine(&self, slot: usize) -> Option<&ConnOutcome> {
        self.out.conns.iter().find(|c| c.slot == slot)
    }

    /// The bulk transfers, the requests, and whether all met the
    /// criterion.
    fn results(&self) -> (Value, Value, bool) {
        let w = self.workload;
        let mut ok = true;
        let mut transfers = Vec::new();
        for p in self.plans.iter().filter(|p| p.transfer >= w.peers) {
            let b = &w.bulk[p.transfer - w.peers];
            let mine = self.mine(p.slot).cloned().unwrap_or_default();
            let theirs = self.provider_conn(b.peer, p.slot).unwrap_or_default();
            let (sender, receiver) = if b.download {
                (&theirs, &mine)
            } else {
                (&mine, &theirs)
            };
            let start = b.start_ms as f64 / 1000.0;
            let dur = b.duration_ms as f64 / 1000.0;
            let first_delay = receiver.first_s.map(|f| round(f - start, 3));
            let active = match (receiver.first_s, receiver.last_s) {
                (Some(f), Some(l)) if l > f => Some(l - f),
                _ => None,
            };
            let mbit = |bytes: u64, s: f64| round(bytes as f64 * 8.0 / s / 1e6, 3);
            let met = receiver.done
                && receiver.error.is_none()
                && sender.error.is_none()
                && receiver.bytes > 0
                && receiver.stall_max_ms <= GAP_LIMIT_MS
                && first_delay.is_some_and(|d| d * 1000.0 <= GAP_LIMIT_MS);
            ok &= met;
            transfers.push(json!({
                "peer": b.peer,
                "direction": if b.download { "download" } else { "upload" },
                "start_s": start,
                "duration_s": dur,
                "bytes": receiver.bytes,
                "sent": sender.bytes,
                "mbit_s": mbit(receiver.bytes, dur),
                "active_mbit_s": active.map(|a| mbit(receiver.bytes, a)),
                "first_byte_s": first_delay,
                "gap_max_ms": round(receiver.stall_max_ms, 1),
                "gaps_over_stall": receiver.stalls,
                "gap_list": receiver.stall_gaps,
                "receiver_done": receiver.done,
                "receiver_error": receiver.error,
                "sender_error": sender.error,
                "sender_kernel": sender.kernel,
                "receiver_kernel": receiver.kernel,
                "met": met,
            }));
        }
        // Requests: every rr connection alive and answered to the end.
        let mut answered = 0usize;
        let mut expected = 0usize;
        let mut all_lat = Vec::new();
        let mut failed = Vec::new();
        let per_conn = ((w.end_ms - w.first_request_ms).div_ceil(w.every_ms)) as usize;
        for p in self.plans.iter().filter(|p| p.transfer < w.peers) {
            let c = self.mine(p.slot).cloned().unwrap_or_default();
            expected += per_conn;
            answered += c.latencies_ms.len();
            let worst = c.latencies_ms.iter().copied().fold(0.0, f64::max);
            all_lat.extend(c.latencies_ms.iter().copied());
            let alive = c.done && c.error.is_none() && !c.latencies_ms.is_empty();
            if !alive || worst > ANSWER_LIMIT_MS {
                failed.push(json!({
                    "peer": p.transfer + 1,
                    "done": c.done,
                    "error": c.error,
                    "answered": c.latencies_ms.len(),
                    "worst_ms": round(worst, 1),
                }));
            }
        }
        ok &= failed.is_empty();
        let rr = json!({
            "connections": w.peers,
            "all_alive_and_answered": failed.is_empty(),
            "answered": answered,
            "scheduled": expected,
            "latency_ms": spread(&all_lat),
            "failed": failed.iter().take(20).collect::<Vec<_>>(),
            "failed_count": failed.len(),
        });
        (json!(transfers), rr, ok)
    }

    fn step(&self, name: &str) -> Option<&Snapshot> {
        self.steps.iter().find(|(k, _)| *k == name).map(|(_, s)| s)
    }

    fn phase(&self, name: &str) -> Option<&PhaseRecord> {
        self.phase_records.iter().find(|p| p.name == name)
    }

    /// The requestor's memory by part: differences between steps and
    /// phases, per provider (or per connection of a bulk phase).
    fn parts(&self) -> Value {
        let n = self.workload.peers as f64;
        let heap = |s: Option<&Snapshot>| s.and_then(|s| s.heap).map(|h| h as f64);
        let anon = |s: Option<&Snapshot>| s.and_then(|s| s.rss_anon_kib).map(|k| k as f64 * 1024.0);
        let diff = |a: Option<f64>, b: Option<f64>, per: f64| {
            a.zip(b).map(|(a, b)| round((b - a) / per, 0))
        };
        let both = |a: Option<&Snapshot>, b: Option<&Snapshot>, per: f64| {
            json!({
                "heap": diff(heap(a), heap(b), per),
                "rss_anon": diff(anon(a), anon(b), per),
            })
        };
        let idle_end = self.phase("tcp-idle").map(|p| &p.at_end);
        let light_end = self.phase("light").map(|p| &p.at_end);
        let mut bulk = Vec::new();
        let w = self.workload;
        for ph in self
            .phase_records
            .iter()
            .filter(|p| p.name.starts_with("bulk-"))
        {
            let start_ms = (ph.start_s * 1000.0).round() as u64;
            let mine: Vec<&ConnPlan> = self
                .plans
                .iter()
                .filter(|c| {
                    c.transfer >= w.peers && w.bulk[c.transfer - w.peers].start_ms == start_ms
                })
                .collect();
            let conns = mine.len().max(1) as f64;
            let buffers: usize = mine.iter().map(|c| c.buffers.0 + c.buffers.1).sum();
            let growth = ph
                .at_start
                .heap
                .zip(ph.at_end.heap_peak)
                .map(|(s, p)| p as f64 - s as f64);
            let rss_growth = ph
                .at_start
                .rss_anon_kib
                .zip(ph.at_end.hwm_kib.zip(ph.at_end.rss_file_kib))
                .map(|(s, (hwm, file))| (hwm as f64 - file as f64 - s as f64) * 1024.0);
            bulk.push(json!({
                "phase": ph.name,
                "connections": mine.len(),
                "socket_buffers": buffers,
                "heap_peak_growth": growth.map(|g| round(g, 0)),
                "heap_peak_growth_per_connection": growth.map(|g| round(g / conns, 0)),
                "beyond_socket_buffers_per_connection":
                    growth.map(|g| round((g - buffers as f64) / conns, 0)),
                "rss_anon_peak_growth": rss_growth.map(|g| round(g, 0)),
                "quic": ph.quic,
            }));
        }
        json!({
            "endpoint": both(self.step("start"), self.step("bound"), 1.0),
            "quic_per_peer": both(self.step("bound"), self.step("quic"), n),
            "carrier_setup_per_peer": both(self.step("quic"), self.step("carrier"), n),
            "tcp_idle_per_peer": both(self.step("carrier"), idle_end, n),
            "tcp_idle_socket_buffers_per_peer": round(self.rr_buffers as f64 / n, 0),
            "light_growth_per_peer": both(idle_end, light_end, n),
            "bulk": bulk,
            "left_after_stack_per_peer": both(self.step("carrier"), self.step("stack-stopped"), n),
            "left_after_carrier_per_peer": both(self.step("quic"), self.step("carrier-closed"), n),
            "left_after_quic_per_peer": both(self.step("bound"), self.step("quic-closed"), n),
        })
    }
}

/// One line for the log.
fn summary_line(v: &Value) -> String {
    let mut s = format!(
        "mem-run peers={} ok={} heap/peer: quic {} tcp-idle {}",
        v["peers"],
        v["ok"],
        v["parts"]["quic_per_peer"]["heap"],
        v["parts"]["tcp_idle_per_peer"]["heap"]
    );
    for t in v["transfers"].as_array().into_iter().flatten() {
        s += &format!(
            " | {} p{} {} Mbit/s gap {} ms",
            t["direction"], t["peer"], t["mbit_s"], t["gap_max_ms"]
        );
    }
    s += &format!(
        " | rr answered {}/{} worst {}",
        v["rr"]["answered"], v["rr"]["scheduled"], v["rr"]["latency_ms"]["max"]
    );
    s
}
