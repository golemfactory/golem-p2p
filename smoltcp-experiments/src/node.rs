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
//! connection), the run ID and the connection index. With `--requests`, the
//! dialer opens one more stream per request, starting with [`TAG_REQUEST`],
//! the run ID and the size of the answer it wants. The listener serves one
//! run at a time.

use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow, bail};
use clap::Args;
use golem_p2p::{
    Connection, Endpoint, Event, HttpDirectory, Identities, InMemorySigner, MemoryDiscovery,
    MultiDiscovery, NodeId, PathKind, RecvStream, SendStream, TransportMode, TransportTuning,
    VerifiedRecord,
    iroh::{RelayConfig, TransportAddr, tls::CaTlsConfig},
};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    sync::{mpsc, oneshot, watch},
};

use crate::{
    carrier::{self, NodeShared, TAG_CARRIER, TAG_OVERSIZED},
    link::{self, Queue},
    raw,
    report::{self, CpuMeter, SideResult},
    routed,
    spec::{Carrier, Direction, MAX_REQUEST, Requests, RunSpec},
    stack::{self, Role},
};

const TAG_CONTROL: u8 = b'C';
const TAG_PACKETS: u8 = b'P';
const TAG_RAW: u8 = b'R';
const TAG_REQUEST: u8 = b'Q';

/// Longest control message.
const MAX_LINE: u64 = 1 << 20;
/// How long a run may take beyond its duration before it is given up.
const GRACE: Duration = Duration::from_secs(60);
/// How long to wait for the peer's streams and messages around the data.
const STEP_TIMEOUT: Duration = Duration::from_secs(20);
/// A request without an answer by then counts as an error.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// Use the relays only, no direct UDP: the connection stays relayed.
    #[arg(long, requires = "relay")]
    relay_only: bool,
    /// File with the secret identity key (hex, from `keygen`) instead of a
    /// new temporary identity.
    #[arg(long, value_name = "FILE")]
    key: Option<PathBuf>,
    /// QUIC: this end's receive window of one stream, e.g. `16MiB`
    /// (default 1 250 000 bytes; with noq-proto 1.4.0 keep it at 2 MiB or
    /// less, see `docs/simulated-network.md`, section 5).
    #[arg(long, value_parser = crate::spec::parse_bytes)]
    quic_stream_window: Option<u64>,
    /// QUIC: this end's receive window of a connection, all streams
    /// together (default: no limit beyond the stream windows).
    #[arg(long, value_parser = crate::spec::parse_bytes)]
    quic_conn_window: Option<u64>,
    /// QUIC: what this end keeps unacknowledged on a connection (default
    /// 10 000 000 bytes).
    #[arg(long, value_parser = crate::spec::parse_bytes)]
    quic_send_window: Option<u64>,
}

impl NodeArgs {
    /// The QUIC settings of `--quic-*`, or `None` for golem-p2p's defaults.
    fn tuning(&self) -> Option<TransportTuning> {
        if self.quic_stream_window.is_none()
            && self.quic_conn_window.is_none()
            && self.quic_send_window.is_none()
        {
            return None;
        }
        let mut t = TransportTuning::default();
        if let Some(w) = self.quic_stream_window {
            t.stream_receive_window = w;
        }
        t.receive_window = self.quic_conn_window.or(t.receive_window);
        if let Some(w) = self.quic_send_window {
            t.send_window = w;
        }
        Some(t)
    }
}

/// Writes a new secret identity key (hex) to `path`, which must not exist
/// (created with mode 0600), and returns its node ID.
pub fn keygen(path: &Path) -> anyhow::Result<NodeId> {
    use std::io::Write;
    let signer = InMemorySigner::new();
    let id = signer.generate();
    let secret = signer.secret(id).context("the new key")?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .and_then(|mut f| f.write_all(hex::encode(secret).as_bytes()))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(id)
}

/// Reads a secret identity key written by [`keygen`].
fn read_key(path: &Path) -> anyhow::Result<[u8; 32]> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut key = [0u8; 32];
    hex::decode_to_slice(text.trim(), &mut key)
        .with_context(|| format!("{} must hold 64 hex digits", path.display()))?;
    Ok(key)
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

/// Binds an endpoint with the `--key` identity, or a new temporary identity
/// (its key is never written anywhere). `peer` is a record the dialer was
/// given.
async fn bind(
    args: &NodeArgs,
    peer: Option<&VerifiedRecord>,
    record_ttl: Option<Duration>,
) -> anyhow::Result<Endpoint> {
    let signer = InMemorySigner::new();
    let id = match &args.key {
        Some(path) => signer.add_secret(&read_key(path)?)?,
        None => signer.generate(),
    };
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
    } else if args.relay_only {
        TransportMode::RelayOnly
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
    if let Some(t) = args.tuning() {
        b = b.transport_tuning(t);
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
    /// The listener's endpoint (for the router carrier).
    endpoint: Option<Endpoint>,
    /// The carriers of the current run of the router carrier, which take
    /// its carrier streams.
    carrier: Mutex<Option<Arc<NodeShared>>>,
    /// Told when a run ends (whether it completed at both ends) and on
    /// which connection, with `--runs`.
    ended: Option<mpsc::UnboundedSender<(bool, Connection)>>,
    /// A kernel agent's socket (`--kernel-agent`).
    kernel_agent: Option<PathBuf>,
}

/// Runs a listener until `duration` (or forever) or SIGINT/SIGTERM. Prints
/// its `ready` line on stdout and, if `record_file` is given, keeps its
/// latest record there (hex). With `accept_from`, streams of any other node
/// are refused. With `runs`, it ends after that many runs instead, and
/// returns whether all of them completed at both ends (false if fewer
/// came). `kernel_agent`: the agent of a kernel node, for runs that ask for
/// one.
pub async fn listen(
    args: &NodeArgs,
    duration: Option<Duration>,
    record_file: Option<PathBuf>,
    runs: Option<u32>,
    accept_from: Option<NodeId>,
    kernel_agent: Option<PathBuf>,
) -> anyhow::Result<bool> {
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
    let (ended_tx, mut ended_rx) = mpsc::unbounded_channel();
    let router = Arc::new(Router {
        ended: runs.map(|_| ended_tx),
        endpoint: Some(ep.clone()),
        kernel_agent,
        ..Router::default()
    });
    let accept = async {
        while let Some(inc) = ep.accept().await {
            let peer = inc.from();
            if accept_from.is_some_and(|id| id != peer) {
                eprintln!("refused a stream from {peer}: not the expected dialer");
                tokio::spawn(async move {
                    let (mut send, _recv) = inc.into_streams();
                    let msg = Msg::Error("not the expected dialer".into());
                    let _ = write_msg(&mut send, &msg).await;
                    let _ = send.finish();
                });
                continue;
            }
            let router = router.clone();
            let conn = inc.connection().clone();
            tokio::spawn(async move {
                let (send, recv) = inc.into_streams();
                if let Err(e) = serve_stream(&router, &conn, peer, send, recv).await {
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
    // With `runs`: whether all completed, and the last one's connection.
    let served = async {
        let (mut all_complete, mut last) = (true, None);
        for _ in 0..runs.unwrap_or(0) {
            let (complete, conn) = ended_rx.recv().await?;
            all_complete &= complete;
            last = Some(conn);
        }
        Some((all_complete, last?))
    };
    let mut done = None;
    tokio::select! {
        _ = accept => {}
        _ = records => {}
        _ = stop => {}
        _ = crate::shutdown_signal() => {}
        Some(d) = served, if runs.is_some() => done = Some(d),
    }
    let Some(runs) = runs else {
        ep.close().await;
        return Ok(true);
    };
    let complete = match done {
        Some((complete, conn)) => {
            // Let the dialer read the last messages and close first.
            let _ = tokio::time::timeout(STEP_TIMEOUT, conn.closed()).await;
            complete
        }
        None => {
            eprintln!("fewer than {runs} runs from a dialer before the listener stopped");
            false
        }
    };
    ep.close().await;
    Ok(complete)
}

async fn serve_stream(
    router: &Router,
    conn: &Connection,
    from: NodeId,
    send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let mut tag = [0u8; 1];
    tokio::time::timeout(STEP_TIMEOUT, recv.read_exact(&mut tag)).await??;
    match tag[0] {
        TAG_CONTROL => serve_run(router, conn, from, send, recv).await,
        TAG_CARRIER | TAG_OVERSIZED => {
            let node = router.carrier.lock().expect("poisoned").clone();
            let node = node.ok_or_else(|| anyhow!("a carrier stream without a run"))?;
            carrier::accept_tagged(&node, from, conn, tag[0], send, recv).await
        }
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
        TAG_REQUEST => serve_request(router, send, recv).await,
        t => bail!("unknown stream tag {t}"),
    }
}

/// Answers one request of the current run: reads it to its end, then
/// writes the answer and finishes the stream.
async fn serve_request(
    router: &Router,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let mut head = [0u8; 12];
    tokio::time::timeout(STEP_TIMEOUT, recv.read_exact(&mut head)).await??;
    let run = u64::from_be_bytes(head[..8].try_into().expect("8 bytes"));
    let size = u32::from_be_bytes(head[8..].try_into().expect("4 bytes")) as usize;
    match &*router.current.lock().expect("poisoned") {
        Some((r, _)) if *r == run => {}
        _ => bail!("request of a run that is not running"),
    }
    let mut n = 0;
    while let Some(chunk) =
        tokio::time::timeout(STEP_TIMEOUT, recv.read_chunk(usize::MAX)).await??
    {
        n += chunk.len();
        if n > MAX_REQUEST {
            bail!("request larger than {MAX_REQUEST} bytes");
        }
    }
    send.write_all(&vec![0u8; size.min(MAX_REQUEST)]).await?;
    send.finish()?;
    Ok(())
}

/// The dialer's requests of a run, one at a time, until `until`.
async fn request_loop(
    conn: Connection,
    from: NodeId,
    to: NodeId,
    run: u64,
    r: Requests,
    until: Instant,
) -> Value {
    let interval = Duration::from_secs_f64(r.interval_ms / 1000.0);
    let body = vec![0u8; r.size];
    let (mut ms, mut errors, mut sent) = (Vec::new(), 0u64, 0u64);
    let mut next = Instant::now();
    while next < until {
        tokio::time::sleep_until(next.into()).await;
        let t0 = Instant::now();
        next = t0 + interval;
        sent += 1;
        let once = request(&conn, from, to, run, &r, &body);
        match tokio::time::timeout(REQUEST_TIMEOUT, once).await {
            Ok(Ok(())) => ms.push(t0.elapsed().as_secs_f64() * 1000.0),
            Ok(Err(e)) => {
                tracing::warn!("request {sent}: {e:#}");
                errors += 1;
            }
            Err(_) => errors += 1,
        }
        next = next.max(Instant::now());
    }
    report::latencies(ms, errors, sent)
}

/// One request on a new stream, and its whole answer.
async fn request(
    conn: &Connection,
    from: NodeId,
    to: NodeId,
    run: u64,
    r: &Requests,
    body: &[u8],
) -> anyhow::Result<()> {
    let (mut s, mut recv) = conn.open_bi(from, to).await?;
    let mut msg = Vec::with_capacity(13 + body.len());
    msg.push(TAG_REQUEST);
    msg.extend_from_slice(&run.to_be_bytes());
    msg.extend_from_slice(&(r.response_size as u32).to_be_bytes());
    msg.extend_from_slice(body);
    s.write_all(&msg).await?;
    s.finish()?;
    let mut got = 0;
    while let Some(chunk) = recv.read_chunk(usize::MAX).await? {
        got += chunk.len();
    }
    if got != r.response_size {
        bail!("an answer of {got} bytes, not {}", r.response_size);
    }
    Ok(())
}

/// The listener's side of one run.
async fn serve_run(
    router: &Router,
    conn: &Connection,
    from: NodeId,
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
    let ep = router.endpoint.as_ref().context("no endpoint")?;
    // The router carrier's stack listens from before the run is accepted
    // (a kernel node: its agent's sockets).
    let prepared = match spec.carrier {
        Carrier::Router => {
            let p = match routed::Prepared::new(&spec, 1, ep, conn, [from, ep.node_id()], false) {
                Ok(mut p) => p
                    .open_kernel(router.kernel_agent.as_deref())
                    .await
                    .map(|()| p),
                Err(e) => Err(e),
            };
            match p {
                Ok(p) => {
                    *router.carrier.lock().expect("poisoned") = Some(p.shared());
                    Some(p)
                }
                Err(e) => {
                    *router.current.lock().expect("poisoned") = None;
                    let e = format!("{e:#}");
                    write_msg(&mut send, &Msg::Error(e.clone())).await?;
                    bail!("refused run: {e}");
                }
            }
        }
        _ => None,
    };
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
            (ep, None),
            prepared,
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
        Ok(local.complete() && peer.complete())
    }
    .await;
    *router.current.lock().expect("poisoned") = None;
    *router.carrier.lock().expect("poisoned") = None;
    // Tell the dialer this end is free for the next run.
    let _ = write_msg(&mut send, &Msg::Ok).await;
    let _ = send.finish();
    if let Some(ended) = &router.ended {
        let _ = ended.send((matches!(result, Ok(true)), conn.clone()));
    }
    result.map(drop)
}

/// One end's part of a run once both ends agreed on `spec`: sets up the
/// carrier or the raw streams (opening them on `conn` at the dialer, which
/// gives the peer's ID in `ep`, taking them from `incoming` at the
/// listener), runs the workload, then exchanges the results over the
/// control stream. The router carrier's end is `prepared`. Returns this
/// end's and the peer's results.
#[allow(clippy::too_many_arguments)]
async fn run_side(
    spec: &RunSpec,
    role: Role,
    sends: bool,
    mut incoming: mpsc::Receiver<DataStream>,
    ep: (&Endpoint, Option<NodeId>),
    prepared: Option<routed::Prepared>,
    conn: &Connection,
    control: (&mut SendStream, &mut BufReader<RecvStream>),
) -> anyhow::Result<(SideResult, SideResult)> {
    let (control, lines) = control;
    let open = ep.1.map(|to| (ep.0, to));
    let ports = udp_ports(ep.0);
    let drops0 = report::udp_drops(&ports);
    let clock = Instant::now();
    let cpu = CpuMeter::start();
    let quic0 = quic_snapshot(conn);
    // The data streams of this run (none with requests only).
    let wanted = match spec.carrier {
        _ if spec.connections == 0 => 0,
        Carrier::Router => 0,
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
    let requests = match (spec.requests, open) {
        (Some(r), Some((ep, to))) => {
            let until = Instant::now() + spec.duration();
            let task = request_loop(conn.clone(), ep.node_id(), to, spec.run, r, until);
            Some(tokio::spawn(task))
        }
        _ => None,
    };

    let (mut local, carrier) = match spec.carrier {
        // Requests only: both ends stay for the duration.
        _ if spec.connections == 0 => {
            tokio::time::sleep(spec.duration()).await;
            let r = SideResult {
                cpu: cpu.read(),
                ..SideResult::default()
            };
            (r, None)
        }
        Carrier::Router => {
            let p = prepared.context("the router carrier is not prepared")?;
            let mut running = p.start();
            let late = running.wait_done().await;
            let cpu = cpu.read();
            // Stop when both ends are done (the peer may still wait for
            // this end's acknowledgements), or the peer gave up.
            write_msg(control, &Msg::Ok).await?;
            let peer = tokio::time::timeout(GRACE, read_msg(lines)).await;
            let mut r = running.stop().await;
            r.cpu = cpu;
            if let Some(e) = late {
                r.error.get_or_insert(e);
            }
            if !matches!(peer, Ok(Ok(Msg::Ok))) {
                r.error
                    .get_or_insert_with(|| "the peer did not finish".into());
            }
            (r, None)
        }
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
    if let Some(task) = requests {
        local.requests = task.await.ok();
    }
    local.quic = Some(quic_delta(&quic0, &quic_snapshot(conn)));
    local.memory = report::memory();
    local.socket_drops = report::udp_drops(&ports)
        .zip(drops0)
        .map(|(a, b)| a.saturating_sub(b));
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

/// The local UDP ports of `ep` (its direct addresses).
fn udp_ports(ep: &Endpoint) -> Vec<u16> {
    let mut v: Vec<u16> = ep
        .local_record()
        .record()
        .direct_addrs
        .iter()
        .map(|a| a.port())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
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
    /// A run that starts on a path that is not direct (through a relay)
    /// sends at most this much, whatever `--amount` says, e.g. `64MiB`.
    #[arg(long, value_parser = crate::spec::parse_bytes)]
    pub relay_amount: Option<u64>,
}

/// The amount of a run that starts on `path`: `--relay-amount` caps it
/// unless the path is direct.
fn run_amount(amount: Option<u64>, path: PathKind, relay_amount: Option<u64>) -> Option<u64> {
    match (path, relay_amount) {
        (PathKind::Direct, _) | (_, None) => amount,
        (_, Some(cap)) => Some(amount.map_or(cap, |a| a.min(cap))),
    }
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

/// Counter differences between two QUIC snapshots (the end's other fields),
/// and the congestion window at the start.
fn quic_delta(before: &Value, after: &Value) -> Value {
    let mut v = after.clone();
    v["cwnd_start"] = before["cwnd"].clone();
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

/// The kind of an address, for reports that must not show addresses.
fn addr_kind(addr: &SocketAddr) -> &'static str {
    match addr.ip() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            if ip.is_loopback() {
                "ipv4 loopback"
            } else if ip.is_private() {
                "ipv4 private"
            } else if a == 100 && b & 0xc0 == 64 {
                // The shared address space of carrier-grade NAT (RFC 6598).
                "ipv4 shared"
            } else if ip.is_link_local() {
                "ipv4 link-local"
            } else {
                "ipv4 public"
            }
        }
        IpAddr::V6(ip) => {
            if ip.is_loopback() {
                "ipv6 loopback"
            } else if ip.is_unicast_link_local() {
                "ipv6 link-local"
            } else if ip.is_unique_local() {
                "ipv6 unique local"
            } else {
                "ipv6 global"
            }
        }
    }
}

/// How many addresses of each kind.
fn addr_kinds<'a>(addrs: impl IntoIterator<Item = &'a SocketAddr>) -> Value {
    let mut kinds = serde_json::Map::new();
    for a in addrs {
        let n = kinds.entry(addr_kind(a)).or_insert(json!(0));
        *n = json!(n.as_u64().unwrap_or(0) + 1);
    }
    Value::Object(kinds)
}

/// The kinds of the paths the connection has, and which one is selected.
fn path_kinds(conn: &Connection) -> Value {
    let ic = conn.iroh_connection();
    let paths = ic.paths();
    let v: Vec<Value> = paths
        .iter()
        .map(|p| {
            let kind = match p.remote_addr() {
                TransportAddr::Relay(_) => "relay",
                TransportAddr::Ip(a) => addr_kind(a),
                _ => "custom",
            };
            json!({"kind": kind, "selected": p.is_selected()})
        })
        .collect();
    Value::Array(v)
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
    if args.relay_amount == Some(0) {
        bail!("--relay-amount must be above 0");
    }
    let started = Instant::now();
    let ep = bind(&args.node, record.as_ref(), None).await?;
    let bound = started.elapsed();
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
    for (mut spec, label) in specs {
        let start_path = conn.path();
        spec.amount = run_amount(spec.amount, start_path, args.relay_amount);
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
                        "bind_ms": bound.as_millis(),
                        "connect_ms": (connected - bound).as_millis(),
                        "rtt_ms": quic0["rtt_ms"],
                        // Why a direct path came or not: how long the dialer
                        // waited for one, the address kinds each side
                        // published, and the paths of the connection.
                        "direct_wait_ms": args.direct_timeout.as_millis(),
                        "addr_kinds": {
                            "dialer": addr_kinds(&ep.local_record().record().direct_addrs),
                            "listener": record.as_ref().map(|r| addr_kinds(&r.record().direct_addrs)),
                        },
                        "paths": path_kinds(&conn),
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
    // The router carrier: this end's carriers take the listener's streams
    // and datagrams from now; the listener learns this end's IP MTU.
    let mut spec = spec.clone();
    let prepared = match spec.carrier {
        Carrier::Router => {
            let p = routed::Prepared::new(&spec, 0, ep, conn, [ep.node_id(), to], true)?;
            if let Some(r) = &mut spec.router {
                r.mtu = Some(p.mtu());
            }
            Some(p)
        }
        _ => None,
    };
    let spec = &spec;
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
        (ep, Some(to)),
        prepared,
        conn,
        (&mut send, &mut lines),
    )
    .await;
    let _ = send.finish();
    // Wait until the listener is free for the next run.
    let _ = tokio::time::timeout(STEP_TIMEOUT, read_msg(&mut lines)).await;
    r
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    /// A new empty directory for one test.
    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("smoltcp-experiments-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn quic_delta_keeps_the_window_at_the_start() {
        let before = json!({"cwnd": 100, "sent_packets": 10, "rtt_ms": 1.0});
        let after = json!({"cwnd": 300, "sent_packets": 25, "rtt_ms": 2.0});
        let d = quic_delta(&before, &after);
        assert_eq!(d["cwnd_start"], json!(100));
        assert_eq!(d["cwnd"], json!(300));
        assert_eq!(d["sent_packets"], json!(15));
        assert_eq!(d["rtt_ms"], json!(2.0));
    }

    #[test]
    fn addresses_are_reported_by_kind() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        let v4 = |a, b, c, d| SocketAddr::from((Ipv4Addr::new(a, b, c, d), 1));
        let v6 = |s: [u16; 8]| SocketAddr::from((Ipv6Addr::from(s), 1));
        let addrs = [
            v4(10, 1, 2, 3),
            v4(192, 168, 1, 1),
            v4(100, 64, 0, 1),
            v4(100, 128, 0, 1),
            v4(127, 0, 0, 1),
            v4(169, 254, 1, 1),
            v6([0xfe80, 0, 0, 0, 0, 0, 0, 1]),
            v6([0xfd00, 0, 0, 0, 0, 0, 0, 1]),
            v6([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1]),
            v6([0, 0, 0, 0, 0, 0, 0, 1]),
        ];
        assert_eq!(
            addr_kinds(&addrs),
            json!({
                "ipv4 private": 2,
                "ipv4 shared": 1,
                "ipv4 public": 1,
                "ipv4 loopback": 1,
                "ipv4 link-local": 1,
                "ipv6 link-local": 1,
                "ipv6 unique local": 1,
                "ipv6 global": 1,
                "ipv6 loopback": 1,
            })
        );
        assert_eq!(addr_kinds(&[]), json!({}));
    }

    /// Loopback only, no relay.
    fn loopback() -> NodeArgs {
        NodeArgs {
            relay: Vec::new(),
            relay_ca: Vec::new(),
            directory: Vec::new(),
            bind: Some(([127, 0, 0, 1], 0).into()),
            relay_only: false,
            key: None,
            // Large windows, as for the measurements between machines.
            quic_stream_window: Some(16 << 20),
            quic_conn_window: Some(16 << 20),
            quic_send_window: Some(32 << 20),
        }
    }

    /// The dialer's settings and runs, from its command line.
    fn dial_command(args: &[&str]) -> (DialArgs, Vec<(RunSpec, Option<String>)>) {
        let cli =
            crate::Cli::try_parse_from(["smoltcp-experiments", "dial"].iter().chain(args)).unwrap();
        let crate::Cmd::Dial { dial, carrier, run } = cli.cmd else {
            panic!("dial expected");
        };
        let specs = carrier.iter().flat_map(|c| run.specs(*c).unwrap());
        (*dial, specs.map(|s| (s, None)).collect())
    }

    #[test]
    fn relay_amount_caps_runs_off_the_direct_path() {
        let (cap, big) = (Some(64 << 20), Some(1 << 30));
        assert_eq!(run_amount(None, PathKind::Direct, cap), None);
        assert_eq!(run_amount(big, PathKind::Direct, cap), big);
        assert_eq!(run_amount(None, PathKind::Relay, cap), cap);
        assert_eq!(run_amount(big, PathKind::Unknown, cap), cap);
        assert_eq!(
            run_amount(Some(1 << 20), PathKind::Relay, cap),
            Some(1 << 20)
        );
        assert_eq!(run_amount(big, PathKind::Relay, None), big);
    }

    #[test]
    fn keygen_writes_a_key_that_bind_reads() {
        let dir = test_dir("keygen");
        let path = dir.join("node.key");
        let id = keygen(&path).unwrap();
        let signer = InMemorySigner::new();
        assert_eq!(signer.add_secret(&read_key(&path).unwrap()).unwrap(), id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // An existing file is never overwritten.
        assert!(keygen(&path).is_err());
        assert_eq!(signer.add_secret(&read_key(&path).unwrap()).unwrap(), id);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn listener_serves_its_runs_to_the_expected_dialer_only() {
        let dir = test_dir("runs");
        let key = dir.join("dialer.key");
        let other = dir.join("other.key");
        let record = dir.join("listener.record");
        let expected = keygen(&key).unwrap();
        keygen(&other).unwrap();
        let listener = {
            let record = record.clone();
            tokio::spawn(async move {
                let limit = Some(Duration::from_secs(60));
                listen(
                    &loopback(),
                    limit,
                    Some(record),
                    Some(2),
                    Some(expected),
                    None,
                )
                .await
            })
        };
        for _ in 0..200 {
            let rec = std::fs::read_to_string(&record).unwrap_or_default();
            if hex::decode(rec.trim()).is_ok_and(|b| VerifiedRecord::verify(&b).is_ok()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let peer = format!("@{}", record.display());
        let run = [
            "--bind",
            "127.0.0.1:0",
            "--peer-record",
            &peer,
            "--duration",
            "1s",
            "--amount",
            "1MiB",
            "--verify",
        ];
        // Another node is refused, and the listener goes on waiting.
        let (args, specs) = dial_command(&[&run[..], &["--key", other.to_str().unwrap()]].concat());
        assert!(!dial(&args, specs).await.unwrap());
        assert!(!listener.is_finished());
        // The expected dialer gets its two runs on one connection, then the
        // listener ends.
        let ours = ["--key", key.to_str().unwrap(), "--carrier", "raw,stream"];
        let (args, specs) = dial_command(&[&run[..], &ours].concat());
        assert_eq!(specs.len(), 2);
        assert!(dial(&args, specs).await.unwrap());
        let served = tokio::time::timeout(Duration::from_secs(30), listener)
            .await
            .expect("the listener ends after its run");
        assert!(served.unwrap().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn listener_counts_runs_over_several_connections() {
        let dir = test_dir("fresh");
        let key = dir.join("dialer.key");
        let record = dir.join("listener.record");
        let expected = keygen(&key).unwrap();
        let listener = {
            let record = record.clone();
            tokio::spawn(async move {
                let limit = Some(Duration::from_secs(60));
                listen(
                    &loopback(),
                    limit,
                    Some(record),
                    Some(2),
                    Some(expected),
                    None,
                )
                .await
            })
        };
        for _ in 0..200 {
            let rec = std::fs::read_to_string(&record).unwrap_or_default();
            if hex::decode(rec.trim()).is_ok_and(|b| VerifiedRecord::verify(&b).is_ok()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let peer = format!("@{}", record.display());
        // One dialer process per run: each has a connection of its own.
        for carrier in ["raw", "stream"] {
            let (args, specs) = dial_command(&[
                "--bind",
                "127.0.0.1:0",
                "--peer-record",
                &peer,
                "--duration",
                "1s",
                "--amount",
                "1MiB",
                "--key",
                key.to_str().unwrap(),
                "--carrier",
                carrier,
            ]);
            assert!(dial(&args, specs).await.unwrap());
        }
        let served = tokio::time::timeout(Duration::from_secs(30), listener)
            .await
            .expect("the listener ends after its runs");
        assert!(served.unwrap().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_are_answered_alone_and_beside_a_transfer() {
        let dir = test_dir("requests");
        let record = dir.join("listener.record");
        let listener = {
            let record = record.clone();
            tokio::spawn(async move {
                let limit = Some(Duration::from_secs(60));
                listen(&loopback(), limit, Some(record), Some(2), None, None).await
            })
        };
        for _ in 0..200 {
            let rec = std::fs::read_to_string(&record).unwrap_or_default();
            if hex::decode(rec.trim()).is_ok_and(|b| VerifiedRecord::verify(&b).is_ok()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let peer = format!("@{}", record.display());
        let base = [
            "--bind",
            "127.0.0.1:0",
            "--peer-record",
            &peer,
            "--duration",
            "1s",
            "--carrier",
            "raw",
            "--requests",
            "--request-interval",
            "50ms",
        ];
        for conns in ["0", "1"] {
            let (args, specs) = dial_command(&[&base[..], &["--conns", conns]].concat());
            assert!(dial(&args, specs).await.unwrap());
        }
        let served = tokio::time::timeout(Duration::from_secs(30), listener)
            .await
            .expect("the listener ends after its runs");
        assert!(served.unwrap().unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_connections_need_requests() {
        let (_, specs) = dial_command(&["--peer-record", "00", "--conns", "0", "--requests"]);
        assert_eq!(specs[0].0.connections, 0);
        assert!(specs[0].0.requests.is_some());
        let cli = crate::Cli::try_parse_from([
            "smoltcp-experiments",
            "dial",
            "--peer-record",
            "00",
            "--conns",
            "0",
        ]);
        assert!(cli.is_ok_and(|c| match c.cmd {
            crate::Cmd::Dial { run, carrier, .. } => run.specs(carrier[0]).is_err(),
            _ => false,
        }));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn listener_without_its_runs_fails() {
        let wait = Some(Duration::from_millis(300));
        assert!(
            !listen(&loopback(), wait, None, Some(1), None, None)
                .await
                .unwrap()
        );
    }
}
