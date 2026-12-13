//! The two-process case: a listening end and a dialing end, connected by
//! golem-p2p (through a relay and hole punching, or directly, e.g. on
//! loopback).
//!
//! Every run starts with a control stream from the dialer: a header byte
//! [`TAG_CONTROL`], then JSON lines: the dialer's [`Msg::Spec`], the
//! listener's [`Msg::Ok`] (or [`Msg::Error`]), and at the end each end's
//! [`Msg::Result`], and a last [`Msg::Ok`] from the listener once it is
//! free for the next run. The run's data streams start with [`TAG_PACKETS`] (the
//! one carrier stream of smoltcp's packets) or [`TAG_RAW`] (one per raw
//! connection), the run ID and the connection index. The listener serves one
//! run at a time.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow, bail};
use clap::Args;
use golem_p2p::{
    Connection, Endpoint, Event, HttpDirectory, Identities, InMemorySigner, MemoryDiscovery,
    MultiDiscovery, NodeId, PathKind, RecvStream, SendStream, TransportMode, VerifiedRecord,
    iroh::{RelayConfig, tls::CaTlsConfig},
};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    sync::{mpsc, oneshot, watch},
};

use crate::{
    link::{self, Queue},
    raw,
    report::{self, CpuMeter, SideResult},
    spec::{Carrier, Direction, RunSpec},
    stack::{self, Role},
};

const TAG_CONTROL: u8 = b'C';
const TAG_PACKETS: u8 = b'P';
const TAG_RAW: u8 = b'R';

/// Longest control message.
const MAX_LINE: u64 = 1 << 20;
/// How long a run may take beyond its duration before it is given up.
const GRACE: Duration = Duration::from_secs(60);
/// How long to wait for the peer's streams and messages around the data.
const STEP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Msg {
    Spec(RunSpec),
    Ok,
    Error(String),
    Result(SideResult),
}

/// How to reach the network.
#[derive(Args, Debug, Clone)]
pub struct NodeArgs {
    /// Relay URL (https), optionally with `,quic=PORT`, its QUIC address
    /// discovery port. Repeat for several. Without relays the node uses
    /// direct UDP only (e.g. on loopback).
    #[arg(long, value_name = "URL[,quic=PORT]", value_parser = parse_relay)]
    relay: Vec<RelayConfig>,
    /// PEM file of certificates to trust for relay TLS, in addition to the
    /// web PKI roots.
    #[arg(long)]
    relay_ca: Vec<PathBuf>,
    /// Directory URL to publish to and look peers up in (optional: the
    /// dialer can be given the listener's record instead).
    #[arg(long)]
    directory: Vec<url::Url>,
    /// UDP address to bind (default: all interfaces, random port), e.g.
    /// `127.0.0.1:0` for loopback runs.
    #[arg(long)]
    bind: Option<SocketAddr>,
}

fn parse_relay(s: &str) -> Result<RelayConfig, String> {
    let (url, quic) = match s.split_once(",quic=") {
        Some((u, p)) => (u, Some(p.parse::<u16>().map_err(|e| e.to_string())?)),
        None => (s, None),
    };
    let url = url.parse().map_err(|e| format!("{e}"))?;
    Ok(match quic {
        Some(p) => RelayConfig::new(url, Some(iroh_relay::RelayQuicConfig::new(p))),
        None => RelayConfig::from(url),
    })
}

/// Binds an endpoint with a new temporary identity (its key is never
/// written anywhere). `peer` is a record the dialer was given.
async fn bind(
    args: &NodeArgs,
    peer: Option<&VerifiedRecord>,
    record_ttl: Option<Duration>,
) -> anyhow::Result<Endpoint> {
    let signer = InMemorySigner::new();
    let id = signer.generate();
    let memory = MemoryDiscovery::new();
    if let Some(rec) = peer {
        memory.store().insert(rec);
    }
    let mut discovery = MultiDiscovery::new().with(memory);
    for d in &args.directory {
        discovery = discovery.with(HttpDirectory::new(d.clone())?);
    }
    let mode = if args.relay.is_empty() {
        TransportMode::DirectOnly
    } else {
        TransportMode::DirectAndRelay
    };
    let mut b = Endpoint::builder(signer, Identities::new(id))
        .discovery(discovery)
        .transport_mode(mode);
    for r in &args.relay {
        b = b.relay_config(r.clone());
    }
    if !args.relay_ca.is_empty() {
        let mut roots = Vec::new();
        for path in &args.relay_ca {
            let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(path)
                .and_then(|it| it.collect())
                .with_context(|| format!("reading {}", path.display()))?;
            roots.extend(certs);
        }
        b = b.relay_tls(CaTlsConfig::embedded().with_extra_roots(roots));
    }
    if let Some(addr) = args.bind {
        b = b.bind_addr(addr);
    }
    if let Some(ttl) = record_ttl {
        b = b.record_ttl(ttl);
    }
    Ok(b.bind().await?)
}

/// The `ready` line of a listener: what a dialer needs to reach it.
fn ready_line(ep: &Endpoint) -> String {
    let rec = ep.local_record();
    json!({
        "event": "ready",
        "node_id": ep.node_id().to_string(),
        "endpoint_id": ep.endpoint_id().to_string(),
        "relays": rec.record().relay_urls,
        "direct_addrs": rec.record().direct_addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
        "record": hex::encode(rec.to_bytes()),
    })
    .to_string()
}

/// Streams of the current run, from the accept loop to the run.
type DataStream = (u8, usize, SendStream, RecvStream);

#[derive(Default)]
struct Router {
    current: Mutex<Option<(u64, mpsc::Sender<DataStream>)>>,
}

/// Runs a listener until `duration` (or forever) or SIGINT/SIGTERM. Prints
/// its `ready` line on stdout and, if `record_file` is given, keeps its
/// latest record there (hex).
pub async fn listen(
    args: &NodeArgs,
    duration: Option<Duration>,
    record_file: Option<PathBuf>,
) -> anyhow::Result<()> {
    // A long-lived record, so that a dialer given it at the start can still
    // use it hours later.
    let ep = bind(args, None, Some(Duration::from_secs(12 * 3600))).await?;
    let mut events = ep.subscribe();
    println!("{}", ready_line(&ep));
    let write_record = |rec: &VerifiedRecord| {
        if let Some(path) = &record_file
            && let Err(e) = std::fs::write(path, hex::encode(rec.to_bytes()))
        {
            tracing::warn!("writing {}: {e}", path.display());
        }
    };
    write_record(&ep.local_record());
    let router = Arc::new(Router::default());
    let accept = async {
        while let Some(inc) = ep.accept().await {
            let router = router.clone();
            let peer = inc.from();
            let conn = inc.connection().clone();
            tokio::spawn(async move {
                let (send, recv) = inc.into_streams();
                if let Err(e) = serve_stream(&router, &conn, send, recv).await {
                    tracing::warn!(%peer, "{e:#}");
                }
            });
        }
    };
    let records = async {
        loop {
            match events.recv().await {
                Ok(Event::LocalRecordUpdated { record }) => write_record(&record),
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
    };
    let stop = async {
        match duration {
            Some(d) => tokio::time::sleep(d).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = accept => {}
        _ = records => {}
        _ = stop => {}
        _ = crate::shutdown_signal() => {}
    }
    ep.close().await;
    Ok(())
}

async fn serve_stream(
    router: &Router,
    conn: &Connection,
    send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let mut tag = [0u8; 1];
    tokio::time::timeout(STEP_TIMEOUT, recv.read_exact(&mut tag)).await??;
    match tag[0] {
        TAG_CONTROL => serve_run(router, conn, send, recv).await,
        TAG_PACKETS | TAG_RAW => {
            let mut head = [0u8; 12];
            tokio::time::timeout(STEP_TIMEOUT, recv.read_exact(&mut head)).await??;
            let run = u64::from_be_bytes(head[..8].try_into().expect("8 bytes"));
            let index = u32::from_be_bytes(head[8..].try_into().expect("4 bytes")) as usize;
            let tx = match &*router.current.lock().expect("poisoned") {
                Some((r, tx)) if *r == run => tx.clone(),
                _ => bail!("stream of a run that is not running"),
            };
            tx.send((tag[0], index, send, recv))
                .await
                .map_err(|_| anyhow!("run ended"))
        }
        t => bail!("unknown stream tag {t}"),
    }
}

/// The listener's side of one run.
async fn serve_run(
    router: &Router,
    conn: &Connection,
    mut send: SendStream,
    recv: RecvStream,
) -> anyhow::Result<()> {
    let mut lines = BufReader::new(recv);
    let spec = match read_msg(&mut lines).await? {
        Msg::Spec(s) => s,
        m => bail!("expected a run, got {m:?}"),
    };
    let check = spec.check().and_then(|()| match spec.carrier {
        Carrier::Pipe => Err("the pipe carrier is local only".into()),
        _ => Ok(()),
    });
    if let Err(e) = check {
        write_msg(&mut send, &Msg::Error(e.clone())).await?;
        bail!("refused run: {e}");
    }
    let (tx, rx) = mpsc::channel(spec.connections + 1);
    let busy = {
        let mut current = router.current.lock().expect("poisoned");
        let busy = current.is_some();
        if !busy {
            *current = Some((spec.run, tx));
        }
        busy
    };
    if busy {
        write_msg(&mut send, &Msg::Error("busy".into())).await?;
        bail!("refused run: busy");
    }
    let result = async {
        write_msg(&mut send, &Msg::Ok).await?;
        eprintln!(
            "run {:016x}: {:?} {:?} conns={}",
            spec.run, spec.carrier, spec.direction, spec.connections
        );
        let sends = spec.direction == Direction::Download;
        let (local, peer) = run_side(
            &spec,
            Role::Listener,
            sends,
            rx,
            None,
            conn,
            (&mut send, &mut lines),
        )
        .await?;
        eprintln!(
            "run {:016x}: done, complete here {} and there {}",
            spec.run,
            local.complete(),
            peer.complete()
        );
        Ok(())
    }
    .await;
    *router.current.lock().expect("poisoned") = None;
    // Tell the dialer this end is free for the next run.
    let _ = write_msg(&mut send, &Msg::Ok).await;
    let _ = send.finish();
    result
}

/// One end's part of a run once both ends agreed on `spec`: sets up the
/// carrier or the raw streams (opening them on `conn` at the dialer, taking
/// them from `incoming` at the listener), runs the workload, then exchanges
/// the results over the control stream. Returns this end's and the peer's
/// results.
async fn run_side(
    spec: &RunSpec,
    role: Role,
    sends: bool,
    mut incoming: mpsc::Receiver<DataStream>,
    open: Option<(&Endpoint, NodeId)>,
    conn: &Connection,
    control: (&mut SendStream, &mut BufReader<RecvStream>),
) -> anyhow::Result<(SideResult, SideResult)> {
    let (control, lines) = control;
    let clock = Instant::now();
    let cpu = CpuMeter::start();
    let quic0 = quic_snapshot(conn);
    // The data streams of this run.
    let wanted = match spec.carrier {
        Carrier::Stream => 1,
        _ => spec.connections,
    };
    let tag = match spec.carrier {
        Carrier::Stream => TAG_PACKETS,
        _ => TAG_RAW,
    };
    let mut streams = Vec::new();
    for index in 0..wanted {
        let (s, r) = match open {
            Some((ep, to)) => {
                let (mut s, r) = conn.open_bi(ep.node_id(), to).await?;
                let mut head = vec![tag];
                head.extend_from_slice(&spec.run.to_be_bytes());
                head.extend_from_slice(&(index as u32).to_be_bytes());
                s.write_all(&head).await?;
                (s, r)
            }
            None => {
                let (t, i, s, r) = tokio::time::timeout(STEP_TIMEOUT, incoming.recv())
                    .await
                    .context("waiting for the dialer's streams")?
                    .context("run ended")?;
                if t != tag || i >= wanted {
                    bail!("unexpected stream {t} {i}");
                }
                (s, r)
            }
        };
        streams.push((index, s, r));
    }
    let deadline = spec.duration() + GRACE;

    let (mut local, carrier) = match spec.carrier {
        Carrier::Raw => {
            let r = tokio::time::timeout(deadline, raw::run(spec, streams, sends, clock)).await;
            let mut r = r.unwrap_or_else(|_| SideResult {
                error: Some("run did not complete in time".into()),
                ..SideResult::default()
            });
            r.cpu = cpu.read();
            (r, None)
        }
        _ => {
            let (_, s, r) = streams.pop().expect("one stream");
            let (out, inq) = (Queue::new(spec.tcp.queue), Queue::new(spec.tcp.queue));
            let writer = tokio::spawn(link::write_frames(out.clone(), s));
            let reader = tokio::spawn(link::read_frames(inq.clone(), r, spec.tcp.mtu));
            let (done_tx, done_rx) = oneshot::channel();
            let (stop_tx, stop_rx) = watch::channel(false);
            let mut task = Some(tokio::spawn(stack::run(
                role,
                spec.clone(),
                out,
                inq,
                done_tx,
                stop_rx,
            )));
            let snapshot = tokio::time::timeout(deadline, done_rx).await;
            let cpu = cpu.read();
            let mut local = match snapshot {
                Ok(Ok(r)) => r,
                _ => {
                    // Not complete in time (or the stack ended early): stop
                    // it and report what it has.
                    let _ = stop_tx.send(true);
                    let task = task.take().expect("running");
                    let mut r = task.await.unwrap_or_default();
                    r.error
                        .get_or_insert_with(|| "run did not complete in time".into());
                    r
                }
            };
            local.cpu = cpu;
            (local, Some((stop_tx, task, writer, reader)))
        }
    };
    local.quic = Some(quic_delta(&quic0, &quic_snapshot(conn)));
    let result = finish(local, control, lines).await;
    // Both ends are done (or one gave up): stop the stack, which finishes
    // the carrier stream.
    if let Some((stop_tx, task, writer, reader)) = carrier {
        let _ = stop_tx.send(true);
        if let Some(task) = task {
            let _ = task.await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), writer).await;
        reader.abort();
    }
    result
}

/// Sends this end's result and reads the peer's.
async fn finish(
    local: SideResult,
    control: &mut SendStream,
    lines: &mut BufReader<RecvStream>,
) -> anyhow::Result<(SideResult, SideResult)> {
    write_msg(control, &Msg::Result(local.clone())).await?;
    let peer = match tokio::time::timeout(GRACE, read_msg(lines)).await {
        Ok(Ok(Msg::Result(r))) => r,
        Ok(Ok(m)) => bail!("expected a result, got {m:?}"),
        Ok(Err(e)) => return Err(e.context("reading the peer's result")),
        Err(_) => SideResult {
            error: Some("no result from the peer".into()),
            ..SideResult::default()
        },
    };
    Ok((local, peer))
}

async fn write_msg(s: &mut SendStream, m: &Msg) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(m)?;
    line.push(b'\n');
    s.write_all(&line).await?;
    Ok(())
}

async fn read_msg(r: &mut BufReader<RecvStream>) -> anyhow::Result<Msg> {
    let mut line = Vec::new();
    (&mut *r)
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .await?;
    if line.last() != Some(&b'\n') {
        bail!("control stream ended");
    }
    Ok(serde_json::from_slice(&line)?)
}

/// The dialer's settings.
#[derive(Args, Debug, Clone)]
pub struct DialArgs {
    #[command(flatten)]
    pub node: NodeArgs,
    /// The listener's record (hex, from its `ready` line or record file), or
    /// `@FILE` to read it from a file.
    #[arg(long, value_name = "HEX|@FILE", required_unless_present = "to")]
    pub peer_record: Option<String>,
    /// The listener's node ID, to look up in `--directory`.
    #[arg(long)]
    pub to: Option<NodeId>,
    /// How long to wait for a direct path before the first run.
    #[arg(long, default_value = "20s", value_parser = crate::spec::parse_duration)]
    pub direct_timeout: Duration,
    /// Fail if the path is not direct by then (default: run anyway, and
    /// report the path).
    #[arg(long)]
    pub require_direct: bool,
}

/// Samples the connection's path while runs go on.
struct PathLog {
    first_direct: Option<Duration>,
    samples: Vec<PathKind>,
}

fn path_name(p: PathKind) -> &'static str {
    match p {
        PathKind::Direct => "direct",
        PathKind::Relay => "relay",
        PathKind::Unknown => "unknown",
    }
}

/// QUIC facts of the connection: the selected path and the totals.
fn quic_snapshot(conn: &Connection) -> Value {
    let ic = conn.iroh_connection();
    let stats = ic.stats();
    let paths = ic.paths();
    let selected = paths.iter().find(|p| p.is_selected());
    let path = selected.as_ref().map(|p| p.stats());
    json!({
        "remote": selected.as_ref().map(|p| p.remote_addr().to_string()),
        "rtt_ms": path.as_ref().map(|p| report::round(p.rtt.as_secs_f64() * 1000.0, 2)),
        "cwnd": path.as_ref().map(|p| p.cwnd),
        "congestion_events": path.as_ref().map(|p| p.congestion_events),
        "sent_packets": stats.sent_packets,
        "lost_packets": stats.lost_packets,
        "udp_tx_bytes": stats.udp_tx.bytes,
        "udp_rx_bytes": stats.udp_rx.bytes,
    })
}

/// Counter differences between two QUIC snapshots (the end's other fields).
fn quic_delta(before: &Value, after: &Value) -> Value {
    let mut v = after.clone();
    for k in [
        "congestion_events",
        "sent_packets",
        "lost_packets",
        "udp_tx_bytes",
        "udp_rx_bytes",
    ] {
        if let (Some(a), Some(b)) = (before[k].as_u64(), after[k].as_u64()) {
            v[k] = json!(b.saturating_sub(a));
        }
    }
    v
}

/// Connects to the listener and runs `specs` one after another, printing a
/// report per run.
pub async fn dial(args: &DialArgs, specs: Vec<(RunSpec, Option<String>)>) -> anyhow::Result<bool> {
    let record = match &args.peer_record {
        Some(r) => {
            let hex_text = match r.strip_prefix('@') {
                Some(path) => {
                    std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?
                }
                None => r.clone(),
            };
            let bytes = hex::decode(hex_text.trim()).context("record must be hex")?;
            Some(VerifiedRecord::verify(&bytes).map_err(|e| anyhow!("invalid record: {e}"))?)
        }
        None => None,
    };
    let to = match (&record, args.to) {
        (_, Some(to)) => to,
        (Some(r), None) => r.default_id(),
        (None, None) => bail!("give --peer-record or --to"),
    };
    let started = Instant::now();
    let ep = bind(&args.node, record.as_ref(), None).await?;
    let conn = tokio::time::timeout(STEP_TIMEOUT, ep.connect(to))
        .await
        .context("connect timed out")??;
    let connected = started.elapsed();
    let log = Arc::new(Mutex::new(PathLog {
        first_direct: None,
        samples: Vec::new(),
    }));
    let sampler = {
        let (conn, log) = (conn.clone(), log.clone());
        tokio::spawn(async move {
            loop {
                let p = conn.path();
                {
                    let mut l = log.lock().expect("poisoned");
                    if p == PathKind::Direct && l.first_direct.is_none() {
                        l.first_direct = Some(started.elapsed());
                    }
                    l.samples.push(p);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    };
    let wait_direct = async {
        while conn.path() != PathKind::Direct {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let direct = tokio::time::timeout(args.direct_timeout, wait_direct)
        .await
        .is_ok();
    eprintln!(
        "connected to {to} in {} ms, path {} after {} ms",
        connected.as_millis(),
        path_name(conn.path()),
        started.elapsed().as_millis()
    );
    if !direct && args.require_direct {
        sampler.abort();
        ep.close().await;
        bail!("the path is not direct after {:?}", args.direct_timeout);
    }

    let mut all_ok = true;
    for (spec, label) in specs {
        let start_path = conn.path();
        let first_sample = log.lock().expect("poisoned").samples.len();
        let quic0 = quic_snapshot(&conn);
        let run = dial_run(&ep, &conn, to, &spec).await;
        let quic1 = quic_snapshot(&conn);
        let (dialer, listener) = match run {
            Ok(r) => r,
            Err(e) => {
                let r = SideResult {
                    error: Some(format!("{e:#}")),
                    ..SideResult::default()
                };
                (r.clone(), r)
            }
        };
        let samples: Vec<PathKind> = log.lock().expect("poisoned").samples[first_sample..].to_vec();
        let ctx = report::Context {
            mode: "p2p",
            label,
            extra: vec![
                (
                    "path",
                    json!({
                        "start": path_name(start_path),
                        "end": path_name(conn.path()),
                        "relay_samples": samples.iter().filter(|p| **p == PathKind::Relay).count(),
                        "samples": samples.len(),
                        "time_to_direct_ms": log.lock().expect("poisoned").first_direct.map(|d| d.as_millis()),
                    }),
                ),
                ("quic", quic_delta(&quic0, &quic1)),
                (
                    "quic_listener",
                    listener.quic.clone().unwrap_or(Value::Null),
                ),
            ],
        };
        let cpu = json!({"dialer": dialer.cpu, "listener": listener.cpu});
        let v = report::report(&spec, &ctx, &dialer, &listener, cpu);
        all_ok &= v["complete"] == json!(true);
        println!("{v}");
        eprintln!("{}", report::human(&v));
    }
    sampler.abort();
    ep.close().await;
    Ok(all_ok)
}

/// The dialer's side of one run.
async fn dial_run(
    ep: &Endpoint,
    conn: &Connection,
    to: NodeId,
    spec: &RunSpec,
) -> anyhow::Result<(SideResult, SideResult)> {
    let (mut send, recv) = conn.open_bi(ep.node_id(), to).await?;
    send.write_all(&[TAG_CONTROL]).await?;
    write_msg(&mut send, &Msg::Spec(spec.clone())).await?;
    let mut lines = BufReader::new(recv);
    match tokio::time::timeout(STEP_TIMEOUT, read_msg(&mut lines)).await?? {
        Msg::Ok => {}
        Msg::Error(e) => bail!("the listener refused the run: {e}"),
        m => bail!("unexpected answer {m:?}"),
    }
    let sends = spec.direction == Direction::Upload;
    let (_unused, incoming) = mpsc::channel(1);
    let r = run_side(
        spec,
        Role::Dialer,
        sends,
        incoming,
        Some((ep, to)),
        conn,
        (&mut send, &mut lines),
    )
    .await;
    let _ = send.finish();
    // Wait until the listener is free for the next run.
    let _ = tokio::time::timeout(STEP_TIMEOUT, read_msg(&mut lines)).await;
    r
}
