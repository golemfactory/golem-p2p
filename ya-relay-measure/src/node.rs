//! The two nodes of a run, `listen` and `dial`, as in `smoltcp-experiments`:
//! the dialer connects, sends the run's settings, both ends move the data,
//! then they exchange their results and the dialer prints the report.
//!
//! Everything a run sends goes through the library's public channels, the
//! way yagna's net service uses them (`core/net/src/hybrid/service.rs`):
//! reliable and transfer with yagna's framing (a 4-byte big-endian length
//! before every message, `ForwardSender::framed`), unreliable unframed.
//! Control messages and requests go on the reliable channel, as GSB calls
//! do in yagna.

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, anyhow, bail};
use bytes::{Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use url::Url;
use ya_relay_client::channels::{ForwardReceiver, ForwardSender};
use ya_relay_client::crypto::FallbackCryptoProvider;
use ya_relay_client::model::{NodeId, Payload, TransportType};
use ya_relay_client::{Client, ClientBuilder, FailFast};

use crate::counters;
use crate::report::{self, ConnSide, Cpu, CpuMeter, Memory};
use crate::vpn;

/// Kinds of message, the first byte of each.
const K_CONTROL: u8 = 1;
const K_DATA: u8 = 2;
const K_END: u8 = 3;
const K_REQUEST: u8 = 4;
const K_RESPONSE: u8 = 5;

/// How long to wait for the peer around the data.
const STEP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a run may take beyond its duration before it is given up.
const GRACE: Duration = Duration::from_secs(30);
/// How long the receiver of unreliable messages waits after the duration
/// for the last ones (they have no end marker that could not be lost).
const UNRELIABLE_TAIL: Duration = Duration::from_secs(1);
/// A request without an answer by then counts as an error.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How a node reaches the network. The defaults are yagna's
/// (`core/net/src/config.rs`, `core/net/src/hybrid/service.rs`), except
/// the bind address.
#[derive(clap::Args, Debug, Clone)]
pub struct NodeArgs {
    /// The relay server, `udp://HOST:PORT` (yagna: `YA_NET_RELAY_HOST`).
    /// For a relayed run, the inside address of this node's `nat`.
    #[arg(long)]
    pub relay: Url,
    /// UDP address to bind (yagna: `YA_NET_BIND_URL`, by default
    /// `udp://0.0.0.0:11500`).
    #[arg(long, default_value = "udp://127.0.0.1:0")]
    pub bind: Url,
    /// Sessions without traffic for this long are closed (yagna:
    /// `YA_NET_SESSION_EXPIRATION`, 15s; the library's own default is
    /// 25s).
    #[arg(long, default_value = "15s", value_parser = humantime::parse_duration)]
    pub session_expiration: Duration,
    /// Timeout of the session handshake's requests (yagna:
    /// `YA_NET_SESSION_REQUEST_TIMEOUT`, 3s).
    #[arg(long, default_value = "3s", value_parser = humantime::parse_duration)]
    pub session_request_timeout: Duration,
    /// Receive buffer of every virtual TCP socket (library default and
    /// yagna: 4 MiB). A deviation from yagna.
    #[arg(long, value_parser = parse_bytes)]
    pub tcp_rx_buffer: Option<u64>,
    /// Send buffer of every virtual TCP socket (library default and yagna:
    /// 128 KiB). A deviation from yagna.
    #[arg(long, value_parser = parse_bytes)]
    pub tcp_tx_buffer: Option<u64>,
    /// Count the library's packets and bytes per channel (it reports them
    /// with the `metrics` crate, which yagna does not record). Costs some
    /// CPU per packet: a deviation from yagna.
    #[arg(long)]
    pub counters: bool,
    /// Receive and send buffer of the client's UDP socket, set after it is
    /// bound (yagna and the library leave the system's default, usually
    /// 208 KiB; the system's `net.core.rmem_max` and `wmem_max` cap it). A
    /// deviation from yagna.
    #[arg(long, value_parser = parse_bytes)]
    pub udp_buffer: Option<u64>,
}

/// The dialer's settings.
#[derive(clap::Args, Debug, Clone)]
pub struct DialArgs {
    #[command(flatten)]
    pub node: NodeArgs,
    /// The listener's node ID (from its `ready` line).
    #[arg(long, value_parser = parse_node_id)]
    pub to: NodeId,
}

/// Which channel carries the bulk data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    /// Virtual TCP, port 1 (yagna: GSB calls to `/net/...`).
    Reliable,
    /// Virtual TCP, port 2 (yagna: file transfer, `/transfer/net/...`).
    Transfer,
    /// One UDP datagram per message (yagna: VPN packets, `/udp/net/...`).
    Unreliable,
    /// TCP connections of yagna's VPN (`--connections`) from the dialer (a
    /// requestor) to the listener (a provider's VM), their packets on the
    /// unreliable channel as yagna sends them (`vpn.rs`).
    Vpn,
    /// No bulk data (requests only).
    None,
}

/// The provider's VM of a VPN run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum VmKind {
    /// smoltcp 0.14 with Cubic in the listener's process (`vpn.rs`, `Vm`).
    #[default]
    StandIn,
    /// Linux's TCP behind a TAP device, run by a kernel agent in the VM's
    /// network namespace (`vmkernel.rs`; the listener's `--vm-agent`).
    Kernel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// The dialer sends, the listener sinks.
    Upload,
    /// The listener sends, the dialer sinks.
    Download,
}

/// The workload.
#[derive(clap::Args, Debug, Clone)]
pub struct RunArgs {
    #[arg(long, value_enum, default_value = "reliable")]
    pub channel: Channel,
    #[arg(long, value_enum, default_value = "upload")]
    pub direction: Direction,
    /// The sender sends for this long.
    #[arg(long, default_value = "10s", value_parser = humantime::parse_duration)]
    pub duration: Duration,
    /// Stop earlier once this much was sent, e.g. `256MiB`.
    #[arg(long, value_parser = parse_bytes)]
    pub amount: Option<u64>,
    /// Bytes of one message on reliable and transfer (smoltcp-experiments
    /// writes 64 KiB at a time).
    #[arg(long, default_value = "64KiB", value_parser = parse_bytes)]
    pub chunk: u64,
    /// Bytes of one unreliable message.
    #[arg(long, default_value = "1300", value_parser = parse_bytes)]
    pub datagram: u64,
    /// VPN runs: TCP connections at once (1 to 64).
    #[arg(long, default_value_t = 1)]
    pub connections: usize,
    /// VPN runs: the most a TCP connection of the requestor (the dialer)
    /// keeps in its send buffer (as shipped: 128 KiB, `ya-relay-stack`
    /// `socket.rs`, `default_tcp_tx`; yagna main has no setting for it).
    #[arg(long, value_parser = parse_bytes)]
    pub vpn_tx_buffer: Option<u64>,
    /// VPN runs: the IP MTU of the VM's interface (default 1220, as
    /// ya-runtime-vm sets it; its Ethernet frames are 14 bytes more). The
    /// requestor's stack keeps yagna's (frames of 1400 bytes, IP MTU 1386),
    /// and each end's segments fit the MSS the other advertises. At 1386
    /// both ends send frames of 1400 bytes, whose messages IP splits into
    /// two fragments on a path with an MTU of 1500.
    #[arg(long)]
    pub vm_mtu: Option<usize>,
    /// VPN runs: the provider's VM, the smoltcp stand-in or Linux's TCP
    /// (the listener needs `--vm-agent`).
    #[arg(long, value_enum, default_value = "stand-in")]
    pub vm: VmKind,
    /// Measure request latency: the dialer sends a request on the reliable
    /// channel and the listener answers it, one request at a time, a new
    /// one every `--request-interval` (at once if the answer came later).
    #[arg(long)]
    pub requests: bool,
    #[arg(long, default_value_t = 100)]
    pub request_size: usize,
    #[arg(long, default_value_t = 1000)]
    pub response_size: usize,
    #[arg(long, default_value = "20ms", value_parser = humantime::parse_duration)]
    pub request_interval: Duration,
    /// Free text copied into the JSON line.
    #[arg(long)]
    pub label: Option<String>,
}

/// Request settings of a run.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Requests {
    pub size: usize,
    pub response_size: usize,
    pub interval_ms: f64,
}

/// One run, as the dialer sends it to the listener.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSpec {
    pub run: u64,
    pub channel: Channel,
    pub direction: Direction,
    pub duration_s: f64,
    pub amount: Option<u64>,
    pub chunk: usize,
    pub datagram: usize,
    pub requests: Option<Requests>,
    #[serde(default = "one")]
    pub connections: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn_tx_buffer: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_mtu: Option<usize>,
    #[serde(default)]
    pub vm: VmKind,
}

fn one() -> usize {
    1
}

impl RunArgs {
    pub fn spec(&self) -> anyhow::Result<RunSpec> {
        if self.channel == Channel::None && !self.requests {
            bail!("--channel none needs --requests");
        }
        let spec = RunSpec {
            run: rand_u64(),
            channel: self.channel,
            direction: self.direction,
            duration_s: self.duration.as_secs_f64(),
            amount: self.amount,
            chunk: self.chunk as usize,
            datagram: self.datagram as usize,
            connections: self.connections,
            vpn_tx_buffer: self.vpn_tx_buffer.map(|b| b as usize),
            vm_mtu: self.vm_mtu,
            vm: self.vm,
            requests: self.requests.then_some(Requests {
                size: self.request_size,
                response_size: self.response_size,
                interval_ms: self.request_interval.as_secs_f64() * 1000.0,
            }),
        };
        spec.check().map_err(|e| anyhow!(e))?;
        Ok(spec)
    }
}

impl RunSpec {
    /// Limits a listener accepts.
    fn check(&self) -> Result<(), String> {
        if !(self.duration_s > 0.0 && self.duration_s <= 600.0) {
            return Err("duration must be above 0 and at most 600 s".into());
        }
        if !(9..=(16 << 20)).contains(&self.chunk) || !(9..=60_000).contains(&self.datagram) {
            return Err("chunk must be 9 B to 16 MiB, datagram 9 to 60000 B".into());
        }
        if let Some(r) = &self.requests
            && (!(9..=(1 << 20)).contains(&r.size) || !(9..=(1 << 20)).contains(&r.response_size))
        {
            return Err("request and response sizes must be 9 B to 1 MiB".into());
        }
        if !(1..=64).contains(&self.connections) || (self.connections > 1 && !self.vpn()) {
            return Err("connections must be 1 to 64, more than 1 on the VPN only".into());
        }
        if self.vpn() && self.requests.is_some() {
            return Err("no requests beside a VPN run".into());
        }
        if let Some(b) = self.vpn_tx_buffer
            && (!self.vpn() || !((16 << 10)..=(256 << 20)).contains(&b))
        {
            return Err("vpn-tx-buffer: VPN runs only, 16 KiB to 256 MiB".into());
        }
        if let Some(m) = self.vm_mtu
            && (!self.vpn() || !(576..=1386).contains(&m))
        {
            return Err("vm-mtu: VPN runs only, 576 to 1386".into());
        }
        if self.vm == VmKind::Kernel && !self.vpn() {
            return Err("vm kernel: VPN runs only".into());
        }
        Ok(())
    }

    /// The IP MTU of the VM's interface in a VPN run.
    pub fn vm_ip_mtu(&self) -> usize {
        self.vm_mtu.unwrap_or(vpn::VM_IP_MTU)
    }

    fn vpn(&self) -> bool {
        self.channel == Channel::Vpn
    }

    fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.duration_s)
    }

    /// Bulk data on one channel of the library (not the VPN's).
    fn bulk(&self) -> bool {
        !matches!(self.channel, Channel::None | Channel::Vpn)
    }
}

/// Messages on the reliable channel around the data.
#[derive(Debug, Clone, Serialize, Deserialize)]
enum Msg {
    Spec(RunSpec),
    Ok,
    Error(String),
    Result(SideResult),
}

/// What one end reports at the end of a run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SideResult {
    /// The bulk flow as this end saw it (sent or received).
    pub conns: Vec<ConnSide>,
    /// Bulk messages this end sent or received.
    pub messages: Option<u64>,
    pub cpu: Option<Cpu>,
    pub memory: Option<Memory>,
    /// The library's counters over the run (`--counters`).
    pub counters: Value,
    /// Datagrams the kernel dropped at this end's UDP socket over the run.
    pub socket_drops: Option<u64>,
    /// Request latencies (dialer).
    pub requests: Option<Value>,
    /// VPN runs: this end's stack and path counters.
    #[serde(default)]
    pub vpn: Option<Value>,
    /// This end's UDP socket buffers.
    #[serde(default)]
    pub udp_buffers: Option<Value>,
    pub error: Option<String>,
}

impl SideResult {
    fn complete(&self) -> bool {
        self.error.is_none() && self.conns.iter().all(|c| c.done && c.error.is_none())
    }
}

/// The receiving end of the current run's bulk flow.
struct RxRun {
    clock: Instant,
    conn: ConnSide,
    messages: u64,
    end: Option<oneshot::Sender<()>>,
}

/// What the dispatcher hands on.
struct State {
    control: mpsc::UnboundedSender<(NodeId, Msg)>,
    rx: RefCell<Option<RxRun>>,
    /// Listener: requests to answer.
    requests: RefCell<Option<mpsc::UnboundedSender<(NodeId, u64)>>>,
    /// Dialer: answers, with the time each arrived.
    responses: RefCell<Option<mpsc::UnboundedSender<(u64, Instant)>>>,
    /// VPN runs: the net service's way in for the VPN's packets.
    vpn: RefCell<Option<vpn::NetIn>>,
}

impl State {
    fn on_frame(&self, from: NodeId, frame: &[u8]) {
        let Some((&kind, body)) = frame.split_first() else {
            return;
        };
        match kind {
            // Counted by `dispatch` as it arrives.
            K_DATA => {}
            K_END => {
                let total = body
                    .get(..8)
                    .map(|b| u64::from_be_bytes(b.try_into().expect("8")));
                if let Some(r) = self.rx.borrow_mut().as_mut() {
                    r.conn.done = total == Some(r.conn.bytes);
                    if !r.conn.done {
                        r.conn.error = Some(format!(
                            "received {} bytes, the sender sent {total:?}",
                            r.conn.bytes
                        ));
                    }
                    if let Some(end) = r.end.take() {
                        let _ = end.send(());
                    }
                }
            }
            K_CONTROL => match serde_json::from_slice::<Msg>(body) {
                Ok(m) => {
                    let _ = self.control.send((from, m));
                }
                Err(e) => log::warn!("invalid control message from {from}: {e}"),
            },
            K_REQUEST => {
                if let Some(tx) = &*self.requests.borrow() {
                    let _ = tx.send((from, seq(body)));
                }
            }
            K_RESPONSE => {
                if let Some(tx) = &*self.responses.borrow() {
                    let _ = tx.send((seq(body), Instant::now()));
                }
            }
            k => log::warn!("unknown message kind {k} from {from}"),
        }
    }

    fn on_datagram(&self, data: &[u8]) {
        if data.first() == Some(&K_DATA) {
            self.received(data.len() as u64, true);
        }
    }

    /// Counts `n` bytes of bulk data that arrived now; `last` if they end
    /// a message.
    fn received(&self, n: u64, last: bool) {
        if let Some(r) = self.rx.borrow_mut().as_mut() {
            let t = r.clock.elapsed().as_secs_f64();
            r.conn.bytes += n;
            r.messages += u64::from(last);
            r.conn.first_s.get_or_insert(t);
            r.conn.last_s = Some(t);
            r.conn.received_at(t);
        }
    }
}

fn seq(body: &[u8]) -> u64 {
    body.get(..8)
        .map_or(0, |b| u64::from_be_bytes(b.try_into().expect("8")))
}

/// Messages of one peer and channel being put together.
#[derive(Default)]
struct Frames {
    buf: BytesMut,
    /// Bytes of the bulk message at the head of `buf` already counted.
    counted: u64,
}

/// Reads everything the library delivers and splits reliable and transfer
/// into messages, per peer and channel (yagna does the same with
/// `PrefixedStream`). Bulk data is counted as it arrives, not when its
/// message is complete, as smoltcp-experiments counts what a stream
/// delivers.
async fn dispatch(mut rx: ForwardReceiver, state: Rc<State>) {
    let mut frames: HashMap<(NodeId, TransportType), Frames> = HashMap::new();
    while let Some(fwd) = rx.recv().await {
        let data = fwd.payload.as_ref();
        if fwd.transport == TransportType::Unreliable {
            match &*state.vpn.borrow() {
                Some(v) => v.on_payload(fwd.payload),
                None => state.on_datagram(data),
            }
            continue;
        }
        let f = frames.entry((fwd.node_id, fwd.transport)).or_default();
        f.buf.extend_from_slice(data);
        while f.buf.len() >= 4 {
            let len = u32::from_be_bytes(f.buf[..4].try_into().expect("4")) as usize;
            let bulk = f.buf.get(4) == Some(&K_DATA);
            if f.buf.len() < 4 + len {
                if bulk {
                    let have = (f.buf.len() - 4) as u64;
                    state.received(have - f.counted, false);
                    f.counted = have;
                }
                f.buf.reserve(4 + len - f.buf.len());
                break;
            }
            let frame = f.buf.split_to(4 + len);
            if bulk {
                state.received(len as u64 - f.counted, true);
            } else {
                state.on_frame(fwd.node_id, &frame[4..]);
            }
            f.counted = 0;
        }
    }
}

/// A started node.
struct Node {
    client: Client,
    state: Rc<State>,
    control: mpsc::UnboundedReceiver<(NodeId, Msg)>,
    /// The virtual TCP settings, for the report.
    stack: Value,
    bind_addr: SocketAddr,
    /// The UDP socket's buffers, as the kernel reports them.
    udp_buffers: Value,
}

/// The client builder as yagna sets it up (`core/net/src/hybrid/service.rs`,
/// `build_client`), with this node's own throwaway key instead of yagna's
/// identity service.
fn builder(args: &NodeArgs) -> anyhow::Result<ClientBuilder> {
    let mut b = ClientBuilder::from_url(args.relay.clone())
        .crypto(FallbackCryptoProvider::default())
        .listen(args.bind.clone())
        .expire_session_after(args.session_expiration)
        .session_request_timeout(args.session_request_timeout)
        .connect(FailFast::No);
    if let Some(v) = args.tcp_rx_buffer {
        b = b.tcp_max_recv_buffer_size(v as usize)?;
    }
    if let Some(v) = args.tcp_tx_buffer {
        b = b.tcp_max_send_buffer_size(v as usize)?;
    }
    Ok(b)
}

/// Starts a node; also returns how long the client took to start, which
/// includes its session with the relay server and the registration.
async fn start(args: &NodeArgs) -> anyhow::Result<(Node, Duration)> {
    if args.counters {
        counters::install()?;
    }
    // The settings the client will use, read from a configuration built the
    // same way.
    let config = builder(args)?.build_config().await?;
    let s = &config.stack_config;
    let stack = json!({
        "mtu": s.max_transmission_unit,
        "mss": s.max_transmission_unit.saturating_sub(60),
        "rx_buffer": s.tcp_mem.rx.max,
        "tx_buffer": s.tcp_mem.tx.max,
        "cc": "none",
        "nagle": false,
        "ack_delay_ms": 40,
        "poll_ms": std::env::var("YA_NET_STACK_POLL_MS").ok().and_then(|v| v.parse::<u64>().ok()).filter(|v| *v > 0).unwrap_or(250),
    });
    let started = Instant::now();
    let client = builder(args)?.build().await?;
    let bound = started.elapsed();
    let receiver = client
        .forward_receiver()
        .await
        .context("the client gave no receiver")?;
    let (control_tx, control) = mpsc::unbounded_channel();
    let state = Rc::new(State {
        control: control_tx,
        rx: RefCell::new(None),
        requests: RefCell::new(None),
        responses: RefCell::new(None),
        vpn: RefCell::new(None),
    });
    tokio::task::spawn_local(dispatch(receiver, state.clone()));
    let bind_addr = client.bind_addr().await?;
    let set = args.udp_buffer.map(|b| b as usize);
    let udp_buffers = match counters::udp_buffers(bind_addr, set) {
        Ok((rcv, snd)) => json!({"set": set, "rcvbuf": rcv, "sndbuf": snd}),
        Err(e) if set.is_some() => return Err(e.context("setting the UDP buffers")),
        Err(e) => json!({"error": format!("{e:#}")}),
    };
    Ok((
        Node {
            client,
            state,
            control,
            stack,
            bind_addr,
            udp_buffers,
        },
        bound,
    ))
}

fn message(kind: u8, seq: u64, size: usize) -> Payload {
    let mut v = vec![0u8; size.max(9)];
    v[0] = kind;
    v[1..9].copy_from_slice(&seq.to_be_bytes());
    Payload::from(v)
}

async fn send_msg(s: &mut ForwardSender, m: &Msg) -> anyhow::Result<()> {
    let mut v = vec![K_CONTROL];
    v.extend(serde_json::to_vec(m)?);
    s.send(Payload::from(v))
        .await
        .map_err(|e| anyhow!("sending a control message: {e}"))
}

async fn recv_msg(
    control: &mut mpsc::UnboundedReceiver<(NodeId, Msg)>,
    wait: Duration,
) -> anyhow::Result<(NodeId, Msg)> {
    tokio::time::timeout(wait, control.recv())
        .await
        .context("timed out waiting for the peer")?
        .context("the control channel ended")
}

/// A sender on `channel` to `to`, connected (session and, for reliable
/// and transfer, the virtual TCP connection).
async fn channel_sender(
    client: &Client,
    to: NodeId,
    channel: Channel,
) -> anyhow::Result<ForwardSender> {
    let mut s = match channel {
        Channel::Reliable => client.forward_reliable(to).await?.framed(),
        Channel::Transfer => client.forward_transfer(to).await?.framed(),
        Channel::Unreliable => client.forward_unreliable(to).await?,
        Channel::None | Channel::Vpn => bail!("no channel"),
    };
    s.connect()
        .await
        .map_err(|e| anyhow!("connecting {channel:?} to {to}: {e}"))?;
    Ok(s)
}

/// Sends bulk data until the duration (or the amount) is reached, then an
/// end marker on reliable and transfer.
async fn bulk_send(mut sender: ForwardSender, spec: &RunSpec, clock: Instant) -> (ConnSide, u64) {
    let size = match spec.channel {
        Channel::Unreliable => spec.datagram,
        _ => spec.chunk,
    };
    let chunk = {
        let mut v = vec![0u8; size];
        v[0] = K_DATA;
        Bytes::from(v)
    };
    let deadline = clock + spec.duration();
    let amount = spec.amount.unwrap_or(u64::MAX);
    let mut c = ConnSide {
        first_s: Some(clock.elapsed().as_secs_f64()),
        ..ConnSide::default()
    };
    let mut messages = 0u64;
    while Instant::now() < deadline && c.bytes < amount {
        if let Err(e) = sender.send(Payload::from(chunk.clone())).await {
            c.error = Some(format!("sending: {e}"));
            break;
        }
        c.bytes += size as u64;
        messages += 1;
    }
    if spec.channel != Channel::Unreliable && c.error.is_none() {
        let mut end = vec![K_END];
        end.extend(c.bytes.to_be_bytes());
        if let Err(e) = sender.send(Payload::from(end)).await {
            c.error = Some(format!("sending the end: {e}"));
        }
    }
    c.last_s = Some(clock.elapsed().as_secs_f64());
    c.done = c.error.is_none();
    (c, messages)
}

/// Waits until the receiving end of a run is done; an error if it was not
/// in time.
async fn receive_done(
    spec: &RunSpec,
    clock: Instant,
    end: oneshot::Receiver<()>,
) -> Option<String> {
    match spec.channel {
        Channel::None | Channel::Vpn => None,
        Channel::Unreliable => {
            tokio::time::sleep_until((clock + spec.duration() + UNRELIABLE_TAIL).into()).await;
            None
        }
        _ => {
            let by = clock + spec.duration() + GRACE;
            match tokio::time::timeout_at(by.into(), end).await {
                Ok(Ok(())) => None,
                _ => Some("run did not complete in time".into()),
            }
        }
    }
}

/// Installs the receiving end of a run; returns the end marker's receiver.
fn receive(state: &State, clock: Instant) -> oneshot::Receiver<()> {
    let (tx, rx) = oneshot::channel();
    *state.rx.borrow_mut() = Some(RxRun {
        clock,
        conn: ConnSide::default(),
        messages: 0,
        end: Some(tx),
    });
    rx
}

/// The dialer's requests, one at a time, until `until`.
async fn request_loop(
    mut sender: ForwardSender,
    mut answers: mpsc::UnboundedReceiver<(u64, Instant)>,
    r: Requests,
    until: Instant,
) -> Value {
    let interval = Duration::from_secs_f64(r.interval_ms / 1000.0);
    let (mut ms, mut errors, mut sent) = (Vec::new(), 0u64, 0u64);
    let mut next = Instant::now();
    while next < until {
        tokio::time::sleep_until(next.into()).await;
        let t0 = Instant::now();
        next = t0 + interval;
        sent += 1;
        if let Err(e) = sender.send(message(K_REQUEST, sent, r.size)).await {
            log::warn!("request {sent}: {e}");
            errors += 1;
            continue;
        }
        let answered = loop {
            match tokio::time::timeout(REQUEST_TIMEOUT, answers.recv()).await {
                Ok(Some((s, at))) if s == sent => break Some(at),
                Ok(Some(_)) => continue,
                _ => break None,
            }
        };
        match answered {
            Some(at) => ms.push((at - t0).as_secs_f64() * 1000.0),
            None => errors += 1,
        }
        next = next.max(Instant::now());
    }
    report::latencies(ms, errors, sent)
}

/// The listener's answers, in the order the requests came.
async fn answer_loop(
    mut sender: ForwardSender,
    mut requests: mpsc::UnboundedReceiver<(NodeId, u64)>,
    size: usize,
) {
    while let Some((_, seq)) = requests.recv().await {
        if let Err(e) = sender.send(message(K_RESPONSE, seq, size)).await {
            log::warn!("answer {seq}: {e}");
        }
    }
}

async fn path(client: &Client, to: NodeId) -> &'static str {
    if client.is_p2p(to).await {
        "direct"
    } else {
        "relay"
    }
}

/// Runs a listener until `duration`, `runs` runs or SIGINT/SIGTERM. Prints
/// a `ready` line with its node ID. `vm_agent`: the Unix socket of the
/// VM's kernel agent, for VPN runs with `--vm kernel`.
pub async fn listen(
    args: &NodeArgs,
    runs: Option<u32>,
    duration: Option<Duration>,
    vm_agent: Option<PathBuf>,
) -> anyhow::Result<bool> {
    let (mut node, bound) = start(args).await?;
    let public = node.client.public_addr().await;
    println!(
        "{}",
        json!({
            "event": "ready",
            "role": "listener",
            "pid": std::process::id(),
            "node_id": node.client.node_id().to_string(),
            "bind": node.bind_addr,
            "public": public.is_some(),
            "start_ms": bound.as_millis(),
        })
    );
    let stop = async {
        match duration {
            Some(d) => tokio::time::sleep(d).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(stop);
    let mut senders: HashMap<NodeId, ForwardSender> = HashMap::new();
    let (mut served, mut all_ok) = (0u32, true);
    loop {
        let (from, msg) = tokio::select! {
            m = node.control.recv() => match m {
                Some(m) => m,
                None => break,
            },
            _ = &mut stop => break,
            _ = crate::shutdown_signal() => break,
        };
        let Msg::Spec(spec) = msg else {
            continue;
        };
        let ok = match serve_run(&mut node, &mut senders, from, spec, vm_agent.as_deref()).await {
            Ok(ok) => ok,
            Err(e) => {
                eprintln!("run failed: {e:#}");
                false
            }
        };
        all_ok &= ok;
        served += 1;
        if runs.is_some_and(|n| served >= n) {
            // Let the dialer read the last result before the sessions go.
            tokio::time::sleep(Duration::from_millis(500)).await;
            break;
        }
    }
    let _ = node.client.shutdown().await;
    Ok(all_ok && runs.is_none_or(|n| served >= n))
}

async fn serve_run(
    node: &mut Node,
    senders: &mut HashMap<NodeId, ForwardSender>,
    from: NodeId,
    spec: RunSpec,
    vm_agent: Option<&Path>,
) -> anyhow::Result<bool> {
    let mut control = match senders.get(&from) {
        Some(s) => s.clone(),
        None => {
            let s = channel_sender(&node.client, from, Channel::Reliable).await?;
            senders.insert(from, s.clone());
            s
        }
    };
    if let Err(e) = spec.check() {
        send_msg(&mut control, &Msg::Error(e.clone())).await?;
        bail!("refused run: {e}");
    }
    let sends = spec.bulk() && spec.direction == Direction::Download;
    let receives = spec.bulk() && spec.direction == Direction::Upload;
    let bulk = match (sends, spec.channel) {
        (false, _) => None,
        (true, Channel::Reliable) => Some(control.clone()),
        (true, c) => Some(channel_sender(&node.client, from, c).await?),
    };
    if let Some(r) = spec.requests {
        let (tx, rx) = mpsc::unbounded_channel();
        *node.state.requests.borrow_mut() = Some(tx);
        tokio::task::spawn_local(answer_loop(control.clone(), rx, r.response_size));
    }
    // The VM listens before the dialer may connect.
    let vm = match spec.vpn() {
        true => match vm_of(&spec, vm_agent).await {
            Ok(vm) => Some(vm),
            Err(e) => {
                let e = format!("{e:#}");
                send_msg(&mut control, &Msg::Error(e.clone())).await?;
                bail!("refused run: {e}");
            }
        },
        false => None,
    };
    eprintln!(
        "run {:016x}: {:?} {:?} connections={} requests={}",
        spec.run,
        spec.channel,
        spec.direction,
        spec.connections,
        spec.requests.is_some()
    );
    send_msg(&mut control, &Msg::Ok).await?;
    // The dialer sends nothing of the run before it has the answer.
    let clock = Instant::now();
    let end = receive(&node.state, clock);
    let cpu = CpuMeter::start();
    let counters0 = counters::snapshot();
    let drops0 = counters::socket_drops(node.bind_addr);
    let send = async {
        match bulk {
            Some(s) => Some(bulk_send(s, &spec, clock).await),
            None => None,
        }
    };
    let recv = async {
        match receives {
            true => receive_done(&spec, clock, end).await,
            false => None,
        }
    };
    let vpn_side = async {
        let vm = vm?;
        let out = vm.run(&node.client, from, &node.state.vpn, vpn_run(&spec, clock));
        Some(out.await)
    };
    let (sent, recv_error, vpn_out) = tokio::join!(send, recv, vpn_side);
    // The dialer's result comes when its part is done (with requests, when
    // the last one was answered).
    let peer = loop {
        match recv_msg(&mut node.control, spec.duration() + GRACE).await {
            Ok((f, Msg::Result(r))) if f == from => break r,
            Ok(_) => continue,
            Err(e) => {
                break SideResult {
                    error: Some(format!("{e:#}")),
                    ..SideResult::default()
                };
            }
        }
    };
    let cpu = cpu.read();
    *node.state.requests.borrow_mut() = None;
    let rx = node.state.rx.borrow_mut().take();
    let mut local = side_result(sent, rx, receives, recv_error);
    vpn_result(&mut local, vpn_out);
    local.cpu = cpu;
    local.memory = report::memory();
    local.counters = counters::delta(&counters0, &counters::snapshot());
    local.socket_drops = socket_drops_delta(drops0, node.bind_addr);
    local.udp_buffers = Some(node.udp_buffers.clone());
    send_msg(&mut control, &Msg::Result(local.clone())).await?;
    eprintln!(
        "run {:016x}: done, complete here {} and there {}",
        spec.run,
        local.complete(),
        peer.complete()
    );
    Ok(local.complete() && peer.complete())
}

/// The VM of a VPN run, listening.
async fn vm_of(spec: &RunSpec, agent: Option<&Path>) -> anyhow::Result<vpn::VmEnd> {
    Ok(match spec.vm {
        VmKind::StandIn => {
            vpn::VmEnd::StandIn(Box::new(vpn::Vm::new(spec.connections, spec.vm_ip_mtu())?))
        }
        VmKind::Kernel => {
            let agent = agent.context("--vm kernel: this listener has no --vm-agent")?;
            let upload = spec.direction == Direction::Upload;
            let vm = crate::vmkernel::KernelVm::open(
                agent,
                spec.connections,
                spec.vm_ip_mtu(),
                upload,
                spec.duration(),
            )
            .await?;
            vpn::VmEnd::Kernel(vm)
        }
    })
}

fn vpn_run(spec: &RunSpec, clock: Instant) -> vpn::Run {
    vpn::Run {
        connections: spec.connections,
        upload: spec.direction == Direction::Upload,
        duration: spec.duration(),
        chunk: spec.chunk,
        tx_buffer: spec.vpn_tx_buffer,
        clock,
    }
}

/// A VPN run's result at this end.
fn vpn_result(local: &mut SideResult, out: Option<vpn::SideOut>) {
    if let Some(v) = out {
        local.conns = v.conns;
        local.vpn = Some(v.stats);
        local.error = v.error;
    }
}

fn socket_drops_delta(before: Option<u64>, addr: SocketAddr) -> Option<u64> {
    Some(counters::socket_drops(addr)?.saturating_sub(before?))
}

/// This end's result from what it sent and received.
fn side_result(
    sent: Option<(ConnSide, u64)>,
    rx: Option<RxRun>,
    receives: bool,
    recv_error: Option<String>,
) -> SideResult {
    let mut r = SideResult::default();
    if let Some((c, n)) = sent {
        r.conns.push(c);
        r.messages = Some(n);
    }
    if receives && let Some(mut rx) = rx {
        if rx.conn.error.is_none() {
            rx.conn.error = recv_error;
        }
        // Unreliable messages have no end marker: what came is the
        // result.
        if rx.end.is_some() && rx.conn.error.is_none() {
            rx.conn.done = true;
        }
        r.conns.push(rx.conn);
        r.messages = Some(rx.messages);
    }
    r
}

/// Connects to the listener, makes one run and prints its report.
pub async fn dial(args: &DialArgs, run: &RunArgs) -> anyhow::Result<bool> {
    let spec = run.spec()?;
    let started = Instant::now();
    let (mut node, bound) = start(&args.node).await?;
    let to = args.to;
    let t = Instant::now();
    let mut control = channel_sender(&node.client, to, Channel::Reliable).await?;
    let connected = t.elapsed();
    let start_path = path(&node.client, to).await;
    let sends = spec.bulk() && spec.direction == Direction::Upload;
    let receives = spec.bulk() && spec.direction == Direction::Download;
    let t = Instant::now();
    let bulk = match (sends, spec.channel) {
        (false, _) => None,
        (true, Channel::Reliable) => Some(control.clone()),
        (true, c) => Some(channel_sender(&node.client, to, c).await?),
    };
    let bulk_connected = t.elapsed();
    eprintln!(
        "connected to {to} in {} ms, path {start_path}",
        connected.as_millis()
    );
    // The receiving end's clock starts when the run is asked for (the
    // listener's data cannot come earlier).
    let end = receive(&node.state, Instant::now());
    send_msg(&mut control, &Msg::Spec(spec.clone())).await?;
    loop {
        match recv_msg(&mut node.control, STEP_TIMEOUT).await? {
            (f, Msg::Ok) if f == to => break,
            (_, Msg::Error(e)) => bail!("the listener refused the run: {e}"),
            _ => continue,
        }
    }
    let clock = Instant::now();
    let cpu = CpuMeter::start();
    let counters0 = counters::snapshot();
    let drops0 = counters::socket_drops(node.bind_addr);
    let rx_clock = node
        .state
        .rx
        .borrow()
        .as_ref()
        .map(|r| r.clock)
        .unwrap_or(clock);
    let send = async {
        match bulk {
            Some(s) => Some(bulk_send(s, &spec, clock).await),
            None => None,
        }
    };
    let recv = async {
        match receives {
            true => receive_done(&spec, rx_clock, end).await,
            false => None,
        }
    };
    let requests = async {
        match spec.requests {
            Some(r) => {
                let (tx, rx) = mpsc::unbounded_channel();
                *node.state.responses.borrow_mut() = Some(tx);
                let until = clock + spec.duration();
                Some(request_loop(control.clone(), rx, r, until).await)
            }
            None => None,
        }
    };
    let vpn_side = async {
        if !spec.vpn() {
            return None;
        }
        let out = vpn::requestor(&node.client, to, &node.state.vpn, vpn_run(&spec, clock));
        Some(out.await)
    };
    let (sent, recv_error, requests, vpn_out) = tokio::join!(send, recv, requests, vpn_side);
    let cpu = cpu.read();
    *node.state.responses.borrow_mut() = None;
    let rx = node.state.rx.borrow_mut().take();
    let mut local = side_result(sent, rx, receives, recv_error);
    vpn_result(&mut local, vpn_out);
    local.cpu = cpu;
    local.memory = report::memory();
    local.counters = counters::delta(&counters0, &counters::snapshot());
    local.socket_drops = socket_drops_delta(drops0, node.bind_addr);
    local.udp_buffers = Some(node.udp_buffers.clone());
    local.requests = requests;
    send_msg(&mut control, &Msg::Result(local.clone())).await?;
    let peer = loop {
        match recv_msg(&mut node.control, GRACE).await {
            Ok((f, Msg::Result(r))) if f == to => break r,
            Ok(_) => continue,
            Err(e) => {
                break SideResult {
                    error: Some(format!("no result from the listener: {e:#}")),
                    ..SideResult::default()
                };
            }
        }
    };
    let end_path = path(&node.client, to).await;
    let path = json!({
        "start": start_path,
        "end": end_path,
        "bind_ms": bound.as_millis(),
        "connect_ms": connected.as_millis(),
        "bulk_connect_ms": bulk_connected.as_millis(),
        "total_ms": started.elapsed().as_millis(),
    });
    let v = report(&spec, run.label.clone(), &node.stack, path, &local, &peer);
    let complete = v["complete"] == json!(true);
    println!("{v}");
    eprintln!("{}", report::human(&v));
    let _ = node.client.shutdown().await;
    Ok(complete)
}

/// The run's report from both ends' results, with the field names of
/// `smoltcp-experiments`.
fn report(
    spec: &RunSpec,
    label: Option<String>,
    stack: &Value,
    path: Value,
    dialer: &SideResult,
    listener: &SideResult,
) -> Value {
    let (sender, receiver) = match spec.direction {
        Direction::Upload => (dialer, listener),
        Direction::Download => (listener, dialer),
    };
    let total = report::total(&receiver.conns);
    let conns: Vec<Value> = match spec.bulk() {
        _ if spec.vpn() => vpn_conns(spec, dialer, listener),
        false => Vec::new(),
        true => {
            let r = receiver.conns.first();
            let s = sender.conns.first();
            let seconds = r.and_then(|c| Some(c.last_s? - c.first_s?)).unwrap_or(0.0);
            let rb = r.map_or(0, |c| c.bytes);
            let (mib_s, gbit_s) = report::rate(rb, seconds);
            vec![json!({
                "index": 0,
                "bytes": rb,
                "seconds": report::round(seconds, 4),
                "mib_s": mib_s,
                "gbit_s": gbit_s,
                "sent_bytes": s.map(|c| c.bytes),
                "sender_seconds": s.and_then(|c| Some(report::round(c.last_s? - c.first_s?, 4))),
                "done": r.is_some_and(|c| c.done) && s.is_some_and(|c| c.done),
                "error": r.and_then(|c| c.error.clone()).or_else(|| s.and_then(|c| c.error.clone())),
            })]
        }
    };
    let unreliable = (spec.channel == Channel::Unreliable).then(|| {
        let (s, r) = (sender.messages.unwrap_or(0), receiver.messages.unwrap_or(0));
        json!({
            "datagram": spec.datagram,
            "sent": s,
            "received": r,
            "lost_pct": (s > 0).then(|| report::round(100.0 * (s.saturating_sub(r)) as f64 / s as f64, 3)),
        })
    });
    let tcp = matches!(spec.channel, Channel::Reliable | Channel::Transfer).then(|| stack.clone());
    // A VPN run is complete when both ends did their part; a connection
    // that failed or stalled is part of the result.
    let complete = match spec.vpn() {
        true => dialer.error.is_none() && listener.error.is_none() && listener.vpn.is_some(),
        false => {
            dialer.complete()
                && listener.complete()
                && (!spec.bulk() || conns.first().is_some_and(|c| c["done"] == json!(true)))
        }
    };
    json!({
        "event": "run",
        "time": report::unix_time(),
        "mode": "ya-relay",
        "label": label,
        "run": format!("{:016x}", spec.run),
        "carrier": spec.channel,
        "direction": spec.direction,
        "connections": if spec.vpn() { spec.connections } else { usize::from(spec.bulk()) },
        "vpn_tx_buffer": spec.vpn_tx_buffer,
        "requestor_ip_mtu": spec.vpn().then(vpn::requestor_ip_mtu),
        "vm_ip_mtu": spec.vpn().then(|| spec.vm_ip_mtu()),
        "vm": spec.vpn().then_some(spec.vm),
        "duration_s": spec.duration_s,
        "amount": spec.amount,
        "chunk": spec.chunk,
        "encryption": cfg!(feature = "encryption"),
        "tcp": tcp,
        "total": total,
        "conns": conns,
        "unreliable": unreliable,
        "requests": dialer.requests,
        "requests_spec": spec.requests,
        "cpu": {"dialer": dialer.cpu, "listener": listener.cpu},
        "memory": {"dialer": dialer.memory, "listener": listener.memory},
        "counters": {"dialer": dialer.counters, "listener": listener.counters},
        "socket_drops": {"dialer": dialer.socket_drops, "listener": listener.socket_drops},
        "udp_buffers": {"dialer": dialer.udp_buffers, "listener": listener.udp_buffers},
        "vpn": spec.vpn().then(|| json!({"requestor": dialer.vpn, "vm": listener.vpn})),
        "path": path,
        "complete": complete,
        "error": dialer.error.clone().or_else(|| listener.error.clone()),
    })
}

/// The connections of a VPN run, by the requestor's list (the dialer's,
/// in the order it connected them), with the VM's side found by port: the
/// receiver's bytes, times and bytes per second, the sender's bytes, and
/// both ends' TCP counters.
fn vpn_conns(spec: &RunSpec, dialer: &SideResult, listener: &SideResult) -> Vec<Value> {
    let upload = spec.direction == Direction::Upload;
    dialer
        .conns
        .iter()
        .map(|r| {
            let vm = r
                .port
                .and_then(|p| listener.conns.iter().find(|c| c.port == Some(p)));
            let (snd, rcv) = match upload {
                true => (Some(r), vm),
                false => (vm, Some(r)),
            };
            let rb = rcv.map_or(0, |c| c.bytes);
            let in_run: u64 = rcv.map_or(0, |c| {
                let whole = spec.duration_s.floor() as usize;
                c.per_second.iter().take(whole).sum()
            });
            let (mib_s, _) = report::rate(in_run, spec.duration_s.floor());
            json!({
                "index": r.index,
                "port": r.port,
                "established_s": r.established_s,
                "bytes": rb,
                "mib_s": mib_s,
                "first_s": rcv.and_then(|c| c.first_s),
                "last_s": rcv.and_then(|c| c.last_s),
                "stall_max_ms": rcv.and_then(|c| c.stall_max_ms),
                "per_second": rcv.map(|c| c.per_second.clone()).unwrap_or_default(),
                "sent_bytes": snd.map(|c| c.bytes),
                "tcp": snd.and_then(|c| c.tcp.clone()),
                "tcp_receiver": rcv.and_then(|c| c.tcp.clone()),
                "vm_kernel": vm.and_then(|c| c.kernel.clone()),
                "done": r.error.is_none() && vm.is_some(),
                "error": r.error.clone(),
            })
        })
        .collect()
}

fn parse_node_id(s: &str) -> Result<NodeId, String> {
    s.parse().map_err(|e| format!("invalid node ID {s:?}: {e}"))
}

/// Parses a byte count: a number with an optional unit, decimal (`k`, `M`,
/// `G`) or binary (`Ki`, `Mi`, `Gi`, also with a trailing `B`); the same
/// syntax as smoltcp-experiments.
pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let i = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(i);
    let factor: u64 = match unit.trim_end_matches('B') {
        "" => 1,
        "k" | "K" => 1_000,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        _ => return Err(format!("invalid size {s:?} (units: k, M, G, Ki, Mi, Gi)")),
    };
    num.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(|| format!("invalid size {s:?}"))
}

/// A random run ID (from the standard library's randomly keyed hasher).
fn rand_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_parse() {
        assert_eq!(parse_bytes("64KiB"), Ok(64 << 10));
        assert_eq!(parse_bytes("1300"), Ok(1300));
        assert!(parse_bytes("1.5M").is_err());
    }

    #[test]
    fn frames_are_split_per_message() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let state = State {
            control: tx,
            rx: RefCell::new(None),
            requests: RefCell::new(None),
            responses: RefCell::new(None),
            vpn: RefCell::new(None),
        };
        let end = receive(&state, Instant::now());
        state.received(60, false);
        state.received(40, true);
        let mut end_msg = vec![K_END];
        end_msg.extend(100u64.to_be_bytes());
        state.on_frame(NodeId::default(), &end_msg);
        let r = state.rx.borrow_mut().take().unwrap();
        assert_eq!((r.conn.bytes, r.conn.done, r.messages), (100, true, 1));
        assert!(end.blocking_recv().is_ok());
        let mut ctl = vec![K_CONTROL];
        ctl.extend(serde_json::to_vec(&Msg::Ok).unwrap());
        state.on_frame(NodeId::default(), &ctl);
        assert!(matches!(rx.try_recv(), Ok((_, Msg::Ok))));
    }
}
