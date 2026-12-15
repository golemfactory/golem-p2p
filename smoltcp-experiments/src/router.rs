//! One node of a `sim` run: a smoltcp interface with one IPv4 address, the
//! node's TCP connections, and the routing step that hands each IP packet
//! to the carrier of the peer owning its destination address.
//!
//! The sockets are kept in one `SocketSet` per peer and lane. smoltcp asks
//! its device for a transmit token before it builds a packet, so a device
//! cannot refuse by destination; polling each peer's sockets with a device
//! that writes to that peer's carrier makes back-pressure per peer: a full
//! carrier to one peer stops only the sockets talking to that peer, and
//! their data stays in their TCP buffers. Inbound packets of a peer are fed
//! with that peer's set. Every socket talks to one peer, so this is the
//! same as one set; listening sockets are placed in the set of the client
//! the scenario says will connect.
//!
//! The loop is the one of `stack.rs`: process what arrived, let the
//! workload move data, send, and go round again while that makes progress;
//! otherwise sleep until a packet arrives, a carrier has room again,
//! smoltcp's next timer, or a workload deadline.
//!
//! The loop and the workload are written once, over [`NodeStack`]; this file
//! implements it for smoltcp 0.14 (one interface, a socket set per lane),
//! `router081.rs` for smoltcp 0.8.1 (an interface per lane, which owns its
//! device and sockets there). Both are driven the same way: all packets
//! that arrived are processed before the workload runs, and only then do
//! the stacks send.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::{BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use smoltcp::{
    iface::{Config, Interface, PollIngressSingleResult, PollResult, SocketHandle, SocketSet},
    phy::{self, ChecksumCapabilities, DeviceCapabilities, Medium},
    socket::tcp::{self, CongestionControl, State},
    time::{Duration as SmolDuration, Instant as SmolInstant},
    wire::{HardwareAddress, IpAddress, IpCidr, Ipv4Address},
};
use tokio::sync::{oneshot, watch};

use crate::{
    carrier::{NodeShared, PairLink},
    link::{FlowGlance, FlowStats, Sniffer},
    scenario::{Limit, Tcp, TcpStack},
    spec::{self, Cc},
};

/// One TCP connection as this node sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnPlan {
    /// Index of the connection in the run (the meter's slot).
    pub slot: usize,
    pub transfer: usize,
    pub index: usize,
    pub peer: usize,
    pub peer_addr: Ipv4Address,
    pub lane: u32,
    pub client: bool,
    pub local_port: u16,
    pub remote_port: u16,
    /// Client: when to connect, from the start of the run.
    pub start: Duration,
    /// When sending (or requesting) stops, from the start of the run.
    pub end: Duration,
    pub work: Work,
    /// Receiving bulk data: the most the application reads per second
    /// (kernel nodes only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_rate: Option<u64>,
}

/// What this end of a connection does.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Work {
    /// Send up to this many bytes until the end.
    Send {
        amount: u64,
    },
    Receive,
    /// Send a request every `every`, time the answers.
    Requester {
        every: Duration,
        request: usize,
        response: usize,
    },
    /// Answer each request of `request` bytes with `response` bytes.
    Responder {
        request: usize,
        response: usize,
    },
}

/// Everything a node's stack needs.
#[derive(Debug, Clone)]
pub struct NodePlan {
    pub addr: Ipv4Address,
    pub tcp: Tcp,
    pub mtu: usize,
    pub conns: Vec<ConnPlan>,
    pub verify: bool,
    pub stall: Duration,
    pub seed: u64,
    /// Record the per-second series (`run.series`).
    pub series: bool,
    /// Classify the TCP packets (`run.sniffer`).
    pub sniffer: bool,
}

/// Bytes received per connection slot, for sampling.
pub type Meter = Arc<Vec<AtomicU64>>;

/// One connection at this end, at the end of the run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnOutcome {
    pub slot: usize,
    pub transfer: usize,
    pub index: usize,
    pub client: bool,
    pub sends: bool,
    /// Bytes sent (handed to TCP) or received.
    pub bytes: u64,
    /// Seconds from the start of the run: the client's connect, the
    /// connection established, the first and last byte (receiver) or the
    /// first send and the acknowledgement of everything (sender).
    pub connect_s: Option<f64>,
    pub established_s: Option<f64>,
    pub first_s: Option<f64>,
    pub last_s: Option<f64>,
    pub done: bool,
    pub error: Option<String>,
    /// Receiver: the longest time without new data between the first and
    /// the last byte, and the gaps longer than the stall threshold.
    pub stall_max_ms: f64,
    pub stalls: u64,
    /// The first of those gaps: seconds from the start of the run to the
    /// gap's end, and its length in ms.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stall_gaps: Vec<(f64, f64)>,
    /// Requester: time from each request to the whole answer, ms.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub latencies_ms: Vec<f64>,
    /// Requester: requests sent later than scheduled (the previous answer
    /// had not arrived).
    pub late_requests: u64,
    pub tcp: Option<FlowStats>,
    /// A kernel node: the kernel's own view of the connection (TCP_INFO).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<crate::kernel::KernelTcp>,
}

/// The device side of one peer and lane.
#[derive(Debug, Clone, Default, Serialize)]
pub struct LaneOutcome {
    pub peer: usize,
    pub lane: u32,
    pub packets_out: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub bytes_in: u64,
    /// Transmit tokens refused because the carrier's queue was full
    /// (back-pressure).
    pub tx_refused: u64,
    /// Packets the queue dropped (stream-drop).
    pub dropped: u64,
}

/// A node at the end of the run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NodeOutcome {
    pub conns: Vec<ConnOutcome>,
    pub lanes: Vec<LaneOutcome>,
    /// Bytes of TCP socket buffers allocated.
    pub socket_buffers: u64,
    pub polls: u64,
    pub waits: u64,
    /// Waits of 1 ms because smoltcp asked to be polled at once without
    /// anything to do (should stay near 0).
    pub spin_guards: u64,
    pub busy_s: f64,
    pub idle_s: f64,
    pub error: Option<String>,
    /// A kernel node: its namespace, device and agent (`kernel::run_node`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel: Option<serde_json::Value>,
    /// The loop second by second (`run.series`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<NodeSecond>,
}

/// A node's loop at the end of one second of the run (`run.series`).
/// Counters are totals from the start.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NodeSecond {
    /// Seconds from the start of the run.
    pub t: u64,
    pub polls: u64,
    pub waits: u64,
    /// Time in the loop's rounds (not waiting, not yielding to the
    /// runtime), and in its parts: packets in, the workload, packets out
    /// (ms).
    pub work_ms: f64,
    pub ingress_ms: f64,
    pub step_ms: f64,
    pub egress_ms: f64,
    pub packets_in: u64,
    pub packets_out: u64,
    pub refused: u64,
    /// Carrier queues now: packets to send, packets received and not
    /// processed yet.
    pub out_packets: usize,
    pub in_packets: usize,
    pub conns: Vec<ConnSecond>,
}

/// A TCP connection at the end of one second.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ConnSecond {
    pub slot: usize,
    /// Bytes in the send buffer (not acknowledged) and the receive buffer
    /// (not read).
    pub send_queue: usize,
    pub recv_queue: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp: Option<FlowGlance>,
}

/// The device side of one peer and lane: packets taken from the carrier
/// and not yet given to smoltcp, packets smoltcp sent and not yet queued.
pub(crate) struct LaneIo {
    peer: usize,
    lane: u32,
    link: Option<Arc<PairLink>>,
    rx: VecDeque<Bytes>,
    rx_used: (usize, usize),
    /// Packets from smoltcp, back to back (with the length prefix of the
    /// stream carriers), and their sizes.
    tx: BytesMut,
    tx_sizes: Vec<usize>,
    framed: bool,
    /// Refuse tokens when the carrier queue is full (else: the queue drops).
    backpressure: bool,
    limit: Limit,
    blocked: bool,
    stats: LaneOutcome,
}

impl LaneIo {
    fn new(node: &NodeShared, peer: usize, lane: u32) -> Self {
        LaneIo {
            peer,
            lane,
            link: None,
            rx: VecDeque::new(),
            rx_used: (0, 0),
            tx: BytesMut::new(),
            tx_sizes: Vec::new(),
            framed: !node.kind.is_datagram(),
            backpressure: node.kind.backpressure(),
            limit: node.limit,
            blocked: false,
            stats: LaneOutcome {
                peer,
                lane,
                ..LaneOutcome::default()
            },
        }
    }

    fn has_room(&self) -> bool {
        let (n, b) = (self.tx_sizes.len(), self.tx.len());
        match &self.link {
            Some(l) => l.out.has_room(n, b),
            None => match self.limit {
                Limit::Packets(max) => n < max,
                Limit::Bytes(max) => b < max,
            },
        }
    }

    /// The next packet from the carrier for smoltcp, counted and shown to
    /// the sniffer.
    pub(crate) fn take_packet(&mut self, sniffer: &mut Sniffer) -> Option<Bytes> {
        let packet = self.rx.pop_front()?;
        self.rx_used.0 += 1;
        self.rx_used.1 += packet.len();
        self.stats.packets_in += 1;
        self.stats.bytes_in += packet.len() as u64;
        sniffer.inbound(&packet);
        Some(packet)
    }

    /// Whether smoltcp may send a packet now (a transmit token): with
    /// back-pressure, only while the carrier's queue has room.
    pub(crate) fn may_transmit(&mut self) -> bool {
        if self.backpressure && !self.has_room() {
            self.blocked = true;
            self.stats.tx_refused += 1;
            return false;
        }
        true
    }

    /// Lets `f` write a packet of `len` bytes, behind the length prefix of
    /// the stream carriers, and shows it to the sniffer.
    pub(crate) fn put_packet<R>(
        &mut self,
        len: usize,
        sniffer: &mut Sniffer,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> R {
        let start = self.tx.len();
        if self.framed {
            self.tx.put_u32(len as u32);
        }
        let head = self.tx.len();
        self.tx.resize(head + len, 0);
        let packet = &mut self.tx[head..];
        let r = f(packet);
        sniffer.outbound(packet);
        self.tx_sizes.push(self.tx.len() - start);
        self.stats.packets_out += 1;
        self.stats.bytes_out += len as u64;
        r
    }

    /// Hands the packets smoltcp sent to the carrier (creating it when
    /// this is the first packet to the peer) and frees what was received.
    fn flush(&mut self, node: &Arc<NodeShared>) {
        if !self.tx_sizes.is_empty() {
            let link = self
                .link
                .get_or_insert_with(|| node.ensure_link(self.peer, self.lane, true));
            let mut packets = Vec::with_capacity(self.tx_sizes.len());
            for n in self.tx_sizes.drain(..) {
                packets.push(self.tx.split_to(n).freeze());
            }
            self.stats.dropped += link.out.push(packets, !self.backpressure) as u64;
        }
        if self.rx_used != (0, 0)
            && let Some(l) = &self.link
        {
            let (n, b) = std::mem::take(&mut self.rx_used);
            l.inq.release(n, b);
        }
    }
}

/// A TCP connection's state as the workload needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TcpState {
    Closed,
    Established,
    CloseWait,
    FinWait2,
    TimeWait,
    /// Any other state.
    Other,
}

/// The calls the workload makes on a TCP socket, for both versions.
pub(crate) trait TcpOps {
    fn state(&self) -> TcpState;
    /// The remote port, once connected.
    fn remote_port(&self) -> Option<u16>;
    fn close(&mut self);
    fn can_send(&self) -> bool;
    fn can_recv(&self) -> bool;
    fn may_recv(&self) -> bool;
    /// Free room in the send buffer.
    fn send_room(&self) -> usize;
    /// Bytes in the send buffer (not acknowledged yet) and in the receive
    /// buffer (not read yet).
    fn queues(&self) -> (usize, usize);
    /// Lets `f` fill the free send buffer (one contiguous piece); `f`
    /// returns how many bytes it wrote. 0 on an error.
    fn send_with(&mut self, f: impl FnOnce(&mut [u8]) -> usize) -> usize;
    fn send_slice(&mut self, data: &[u8]) -> usize;
    /// Lets `f` take from the received data (one contiguous piece); `f`
    /// returns how many bytes it took. `None` on an error.
    fn recv_with<R>(&mut self, f: impl FnOnce(&mut [u8]) -> (usize, R)) -> Option<R>;
}

/// What the node's loop needs from a smoltcp version.
pub(crate) trait NodeStack {
    /// The sockets and device side of one peer and lane.
    type Lane;
    type Handle: Copy;
    type Socket: TcpOps;

    fn new_lane(&mut self, io: LaneIo) -> Self::Lane;
    fn io(lane: &mut Self::Lane) -> &mut LaneIo;
    fn has_sockets(lane: &Self::Lane) -> bool;
    /// The start of a round of the loop at `now`, before any packet is
    /// processed.
    fn begin(&mut self, now: Instant);
    /// Processes every packet in the lane's `rx` (the replies they cause
    /// are sent), sends nothing else.
    fn ingress(&mut self, lane: &mut Self::Lane, now: Instant);
    /// Sends what the lane's sockets have to send, while the device takes
    /// it.
    fn egress(&mut self, lane: &mut Self::Lane);
    /// How long until the lane's sockets need a poll without a packet.
    fn poll_delay(&mut self, lane: &mut Self::Lane, now: Instant) -> Option<Duration>;
    /// A listening socket; the handle even if listening failed.
    fn listen(&mut self, lane: &mut Self::Lane, port: u16) -> (Self::Handle, Result<(), String>);
    /// A client socket, connecting.
    fn connect(
        &mut self,
        lane: &mut Self::Lane,
        peer: Ipv4Address,
        remote_port: u16,
        local_port: u16,
    ) -> Result<Self::Handle, String>;
    fn socket(lane: &mut Self::Lane, handle: Self::Handle) -> &mut Self::Socket;
    /// What the packets showed of a connection.
    fn flow(&self, lane: &Self::Lane, peer: [u8; 4], local: u16, remote: u16) -> Option<FlowStats>;
    /// What the packets show of a connection now.
    fn glance(
        &self,
        lane: &Self::Lane,
        peer: [u8; 4],
        local: u16,
        remote: u16,
    ) -> Option<FlowGlance>;
    /// An error of the stack over the run, if any.
    fn error(&self) -> Option<String> {
        None
    }
}

struct LaneDevice<'a> {
    caps: &'a DeviceCapabilities,
    io: &'a mut LaneIo,
    sniffer: &'a mut Sniffer,
}

impl phy::Device for LaneDevice<'_> {
    type RxToken<'a>
        = RxToken
    where
        Self: 'a;
    type TxToken<'a>
        = TxToken<'a>
    where
        Self: 'a;

    fn receive(&mut self, _now: SmolInstant) -> Option<(RxToken, TxToken<'_>)> {
        let packet = self.io.take_packet(self.sniffer)?;
        // A reply to a received packet is always allowed: it is small, and
        // refusing it could leave the packet unprocessed.
        Some((
            RxToken(packet),
            TxToken {
                io: self.io,
                sniffer: self.sniffer,
            },
        ))
    }

    fn transmit(&mut self, _now: SmolInstant) -> Option<TxToken<'_>> {
        if !self.io.may_transmit() {
            return None;
        }
        Some(TxToken {
            io: self.io,
            sniffer: self.sniffer,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        self.caps.clone()
    }
}

struct RxToken(Bytes);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

struct TxToken<'a> {
    io: &'a mut LaneIo,
    sniffer: &'a mut Sniffer,
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        self.io.put_packet(len, self.sniffer, f)
    }
}

/// smoltcp 0.14: one interface for the node, a socket set per lane, one
/// sniffer for all packets.
struct Smol014 {
    iface: Interface,
    caps: DeviceCapabilities,
    sniffer: Sniffer,
    clock: Instant,
    tcp: Tcp,
}

/// A lane of smoltcp 0.14: its sockets and its device side.
struct Lane014 {
    sockets: SocketSet<'static>,
    io: LaneIo,
}

impl Smol014 {
    fn new(node: &NodeShared, plan: &NodePlan, clock: Instant) -> Self {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = plan.mtu;
        if !plan.tcp.checksums {
            caps.checksum = ChecksumCapabilities::ignored();
        }
        let mut sniffer = Sniffer::default()
            .with_min_rto(plan.tcp.min_rto().ok().flatten())
            .switched_off(!plan.sniffer);
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed = plan.seed;
        let mut iface = {
            let mut io = LaneIo::new(node, usize::MAX, 0);
            let mut dev = LaneDevice {
                caps: &caps,
                io: &mut io,
                sniffer: &mut sniffer,
            };
            Interface::new(config, &mut dev, smol_now(clock, Instant::now()))
        };
        iface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(plan.addr), 16))
                .expect("one address");
        });
        Self {
            iface,
            caps,
            sniffer,
            clock,
            tcp: plan.tcp.clone(),
        }
    }
}

impl NodeStack for Smol014 {
    type Lane = Lane014;
    type Handle = SocketHandle;
    type Socket = tcp::Socket<'static>;

    fn new_lane(&mut self, io: LaneIo) -> Lane014 {
        Lane014 {
            sockets: SocketSet::new(Vec::new()),
            io,
        }
    }

    fn io(lane: &mut Lane014) -> &mut LaneIo {
        &mut lane.io
    }

    fn has_sockets(lane: &Lane014) -> bool {
        lane.sockets.iter().next().is_some()
    }

    fn begin(&mut self, now: Instant) {
        self.sniffer.set_now(now);
        self.iface.poll_maintenance(smol_now(self.clock, now));
    }

    fn ingress(&mut self, lane: &mut Lane014, now: Instant) {
        let snow = smol_now(self.clock, now);
        let mut dev = LaneDevice {
            caps: &self.caps,
            io: &mut lane.io,
            sniffer: &mut self.sniffer,
        };
        while self
            .iface
            .poll_ingress_single(snow, &mut dev, &mut lane.sockets)
            != PollIngressSingleResult::None
        {}
    }

    fn egress(&mut self, lane: &mut Lane014) {
        let mut dev = LaneDevice {
            caps: &self.caps,
            io: &mut lane.io,
            sniffer: &mut self.sniffer,
        };
        while self.iface.poll_egress(
            smol_now(self.clock, Instant::now()),
            &mut dev,
            &mut lane.sockets,
        ) != PollResult::None
        {}
    }

    fn poll_delay(&mut self, lane: &mut Lane014, now: Instant) -> Option<Duration> {
        self.iface
            .poll_delay(smol_now(self.clock, now), &lane.sockets)
            .map(|d| Duration::from_micros(d.total_micros()))
    }

    fn listen(&mut self, lane: &mut Lane014, port: u16) -> (SocketHandle, Result<(), String>) {
        let mut s = new_socket(&self.tcp);
        let r = s.listen(port).map_err(|e| e.to_string());
        (lane.sockets.add(s), r)
    }

    fn connect(
        &mut self,
        lane: &mut Lane014,
        peer: Ipv4Address,
        remote_port: u16,
        local_port: u16,
    ) -> Result<SocketHandle, String> {
        let mut s = new_socket(&self.tcp);
        s.connect(
            self.iface.context(),
            (IpAddress::Ipv4(peer), remote_port),
            local_port,
        )
        .map_err(|e| e.to_string())?;
        Ok(lane.sockets.add(s))
    }

    fn socket(lane: &mut Lane014, handle: SocketHandle) -> &mut tcp::Socket<'static> {
        lane.sockets.get_mut::<tcp::Socket>(handle)
    }

    fn flow(&self, _lane: &Lane014, peer: [u8; 4], local: u16, remote: u16) -> Option<FlowStats> {
        self.sniffer.flow_with(peer, local, remote)
    }

    fn glance(
        &self,
        _lane: &Lane014,
        peer: [u8; 4],
        local: u16,
        remote: u16,
    ) -> Option<FlowGlance> {
        self.sniffer.glance(peer, local, remote)
    }
}

impl TcpOps for tcp::Socket<'static> {
    fn state(&self) -> TcpState {
        match tcp::Socket::state(self) {
            State::Closed => TcpState::Closed,
            State::Established => TcpState::Established,
            State::CloseWait => TcpState::CloseWait,
            State::FinWait2 => TcpState::FinWait2,
            State::TimeWait => TcpState::TimeWait,
            _ => TcpState::Other,
        }
    }

    fn remote_port(&self) -> Option<u16> {
        tcp::Socket::remote_endpoint(self).map(|e| e.port)
    }

    fn close(&mut self) {
        tcp::Socket::close(self)
    }

    fn can_send(&self) -> bool {
        tcp::Socket::can_send(self)
    }

    fn can_recv(&self) -> bool {
        tcp::Socket::can_recv(self)
    }

    fn may_recv(&self) -> bool {
        tcp::Socket::may_recv(self)
    }

    fn send_room(&self) -> usize {
        self.send_capacity() - self.send_queue()
    }

    fn queues(&self) -> (usize, usize) {
        (self.send_queue(), self.recv_queue())
    }

    fn send_with(&mut self, f: impl FnOnce(&mut [u8]) -> usize) -> usize {
        tcp::Socket::send(self, |buf| {
            let n = f(buf);
            (n, n)
        })
        .unwrap_or(0)
    }

    fn send_slice(&mut self, data: &[u8]) -> usize {
        tcp::Socket::send_slice(self, data).unwrap_or(0)
    }

    fn recv_with<R>(&mut self, f: impl FnOnce(&mut [u8]) -> (usize, R)) -> Option<R> {
        tcp::Socket::recv(self, f).ok()
    }
}

/// State of a requester or responder.
#[derive(Debug, Default)]
struct Rr {
    next_at: Option<Instant>,
    /// Sent at, bytes of the answer received.
    outstanding: Option<(Instant, usize)>,
    /// Responder: request bytes received, answer bytes still to send.
    request_bytes: usize,
    to_send: usize,
}

struct Conn<H> {
    plan: ConnPlan,
    key: (usize, u32),
    handle: Option<H>,
    established: bool,
    remaining: u64,
    closed: bool,
    sent_offset: u64,
    last_progress: Option<Instant>,
    rr: Rr,
    out: ConnOutcome,
}

/// Stall gaps kept per connection.
const MAX_GAPS: usize = 100;

fn smol_now(clock: Instant, now: Instant) -> SmolInstant {
    SmolInstant::from_micros(now.saturating_duration_since(clock).as_micros() as i64)
}

fn secs(d: Duration) -> f64 {
    (d.as_secs_f64() * 1e6).round() / 1e6
}

/// Runs one node until `stop` turns true. Signals `done` once all of its
/// connections finished their part (then keeps serving, to acknowledge
/// the peers' last segments).
pub async fn run(
    node: Arc<NodeShared>,
    plan: NodePlan,
    t0: Instant,
    meter: Meter,
    stop: watch::Receiver<bool>,
    done: oneshot::Sender<()>,
) -> NodeOutcome {
    let clock = Instant::now();
    match plan.tcp.stack {
        TcpStack::V014 => {
            let stack = Smol014::new(&node, &plan, clock);
            run_with(stack, node, plan, clock, t0, meter, stop, done).await
        }
        TcpStack::V081 => {
            let stack = crate::router081::Smol081::new(&plan, clock);
            run_with(stack, node, plan, clock, t0, meter, stop, done).await
        }
        // `sim` runs kernel nodes with `kernel::run_node`.
        TcpStack::Kernel => NodeOutcome {
            error: Some("a kernel node has no smoltcp stack".into()),
            ..NodeOutcome::default()
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_with<S: NodeStack>(
    mut stack: S,
    node: Arc<NodeShared>,
    plan: NodePlan,
    clock: Instant,
    t0: Instant,
    meter: Meter,
    mut stop: watch::Receiver<bool>,
    done: oneshot::Sender<()>,
) -> NodeOutcome {
    let mut lanes: BTreeMap<(usize, u32), S::Lane> = BTreeMap::new();
    let mut out = NodeOutcome::default();
    let mut conns: Vec<Conn<S::Handle>> = Vec::new();
    for p in &plan.conns {
        let key = (p.peer, p.lane);
        lanes
            .entry(key)
            .or_insert_with(|| stack.new_lane(LaneIo::new(&node, p.peer, p.lane)));
        conns.push(Conn {
            plan: p.clone(),
            key,
            handle: None,
            established: false,
            remaining: 0,
            closed: false,
            sent_offset: 0,
            last_progress: None,
            rr: Rr::default(),
            out: ConnOutcome {
                slot: p.slot,
                transfer: p.transfer,
                index: p.index,
                client: p.client,
                sends: matches!(p.work, Work::Send { .. }),
                ..ConnOutcome::default()
            },
        });
    }
    // Servers listen from the start.
    for c in conns.iter_mut().filter(|c| !c.plan.client) {
        let lane = lanes.get_mut(&c.key).expect("lane");
        let (handle, r) = stack.listen(lane, c.plan.local_port);
        out.socket_buffers += (plan.tcp.rx() + plan.tcp.tx()) as u64;
        if let Err(e) = r {
            c.out.error = Some(format!("listen: {e}"));
            c.out.done = true;
        }
        c.handle = Some(handle);
    }

    let poll_tick = plan.tcp.poll_tick().ok().flatten();
    let mut done = Some(done);
    let mut links_seen = u64::MAX;
    let mut zero_delays = 0;
    let mut waited = Duration::ZERO;
    let mut error = None;
    // The series: the loop's time in rounds and their parts, and the
    // second recorded last.
    let mut sec = Seconds::default();
    loop {
        tokio::task::coop::consume_budget().await;
        out.polls += 1;
        let now = Instant::now();
        let round_start = now;
        if plan.series {
            sec.record(now, t0, &out, &conns, &mut lanes, &stack);
        }
        // Links the accept loop or a reader created since the last round.
        let v = node.links_version.load(Ordering::Acquire);
        if v != links_seen {
            links_seen = v;
            for l in node.links() {
                let lane = lanes
                    .entry((l.peer, l.lane))
                    .or_insert_with(|| stack.new_lane(LaneIo::new(&node, l.peer, l.lane)));
                S::io(lane).link.get_or_insert(l);
            }
        }
        stack.begin(now);
        for lane in lanes.values_mut() {
            let io = S::io(lane);
            io.blocked = false;
            if let Some(l) = &io.link {
                let mut got = Vec::new();
                l.inq.take_all(&mut got);
                io.rx.extend(got);
            }
            if io.rx.is_empty() {
                continue;
            }
            stack.ingress(lane, now);
        }
        let t_ingress = Instant::now();

        // The workload.
        let mut progress = false;
        for i in 0..conns.len() {
            progress |= step(
                &mut conns,
                i,
                &mut lanes,
                &mut stack,
                &plan,
                &meter,
                t0,
                now,
                &mut out.socket_buffers,
            );
        }
        let t_step = Instant::now();

        for lane in lanes.values_mut() {
            if !S::has_sockets(lane) {
                S::io(lane).flush(&node);
                continue;
            }
            stack.egress(lane);
            let io = S::io(lane);
            io.flush(&node);
            if io.blocked
                && let Some(l) = &io.link
            {
                // Wait for room, unless some appeared meanwhile.
                l.out.want_room();
                if l.out.has_room(0, 0) {
                    progress = true;
                }
            }
        }
        if plan.series {
            let e = Instant::now();
            sec.ingress += t_ingress - now;
            sec.step += t_step - t_ingress;
            sec.egress += e - t_step;
        }

        if done.is_some() && conns.iter().all(|c| c.out.done) {
            let _ = done.take().expect("checked").send(());
        }
        if *stop.borrow() {
            break;
        }
        if let Some(e) = lanes
            .values_mut()
            .filter_map(|l| S::io(l).link.as_ref())
            .find_map(|l| l.error())
            && done.is_some()
        {
            error = Some(format!("carrier: {e}"));
            // Keep running: the run's timeout ends it and reports.
        }
        let pending_input = lanes.values_mut().any(|l| {
            let io = S::io(l);
            !io.rx.is_empty() || io.link.as_ref().is_some_and(|k| !k.inq.is_empty())
        });
        if progress || pending_input {
            if plan.series {
                sec.work += round_start.elapsed();
            }
            continue;
        }

        // Nothing to do now: wait for a packet, room, a timer or the stop.
        let pnow = Instant::now();
        let mut timer: Option<Duration> = None;
        let mut want_now = false;
        if let Some(tick) = poll_tick {
            // smoltcp's timers wait for the next tick.
            let since = pnow.saturating_duration_since(clock).as_nanos();
            let left = tick.as_nanos() - since % tick.as_nanos();
            timer = Some(Duration::from_nanos(left as u64));
        } else {
            for lane in lanes.values_mut() {
                match stack.poll_delay(lane, pnow) {
                    None => {}
                    Some(d) if !d.is_zero() => {
                        timer = Some(timer.map_or(d, |t| t.min(d)));
                    }
                    // smoltcp wants to send but the carrier is full: wait
                    // for room (the drain wakes us).
                    Some(_) if S::io(lane).blocked => {}
                    Some(_) => want_now = true,
                }
            }
        }
        if want_now {
            zero_delays += 1;
            if zero_delays < 3 {
                if plan.series {
                    sec.work += round_start.elapsed();
                }
                continue;
            }
            out.spin_guards += 1;
            timer = Some(timer.map_or(Duration::from_millis(1), |t| {
                t.min(Duration::from_millis(1))
            }));
        } else {
            zero_delays = 0;
        }
        let now = Instant::now();
        let deadline = conns
            .iter()
            .filter_map(|c| next_deadline(c, t0))
            .filter(|d| *d > now)
            .min();
        out.waits += 1;
        let wait_start = Instant::now();
        if plan.series {
            sec.work += wait_start.saturating_duration_since(round_start);
        }
        tokio::select! {
            r = stop.changed() => if r.is_err() { break },
            _ = node.wake.notified() => {}
            _ = tokio::time::sleep(timer.unwrap_or_default()), if timer.is_some() => {}
            _ = tokio::time::sleep_until(deadline.unwrap_or(now).into()), if deadline.is_some() => {}
        }
        waited += wait_start.elapsed();
    }
    if plan.series {
        sec.record(
            Instant::now() + Duration::from_secs(1),
            t0,
            &out,
            &conns,
            &mut lanes,
            &stack,
        );
        out.series = std::mem::take(&mut sec.points);
    }
    out.idle_s = secs(waited);
    out.busy_s = secs(clock.elapsed().saturating_sub(waited));
    out.error = error.or_else(|| stack.error());
    for c in &mut conns {
        c.out.tcp = lanes.get(&c.key).and_then(|l| {
            stack.flow(
                l,
                c.plan.peer_addr.octets(),
                c.plan.local_port,
                c.plan.remote_port,
            )
        });
        if !c.out.done && c.out.error.is_none() {
            c.out.error = Some("not complete".into());
        }
    }
    out.conns = conns.into_iter().map(|c| c.out).collect();
    out.lanes = lanes
        .into_values()
        .map(|mut l| std::mem::take(&mut S::io(&mut l).stats))
        .collect();
    out
}

/// Whether smoltcp 0.14 is the one with the SACK-recovery patch
/// (`patches/smoltcp-0.14.0-sack-recovery-2.diff`), which has
/// `Socket::set_sack_recovery` and `Socket::set_min_rto`: false here; a
/// measurement build sets it and calls both in `new_socket`
/// (`patches/add-smoltcp-settings.py`). The scenario refuses
/// `tcp.sack-recovery` and `tcp.min-rto` without it.
pub const SMOLTCP_PATCHED: bool = false;

fn new_socket(t: &Tcp) -> tcp::Socket<'static> {
    let mut s = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; t.rx()]),
        tcp::SocketBuffer::new(vec![0; t.tx()]),
    );
    s.set_congestion_control(match t.cc {
        Cc::None => CongestionControl::None,
        Cc::Reno => CongestionControl::Reno,
        Cc::Cubic => CongestionControl::Cubic,
    });
    s.set_nagle_enabled(t.nagle);
    s.set_ack_delay(
        t.ack_delay()
            .unwrap_or(Some(Duration::from_millis(10)))
            .map(|d| SmolDuration::from_micros(d.as_micros() as u64)),
    );
    s
}

/// The next time connection `c` needs the loop without any packet.
fn next_deadline<H>(c: &Conn<H>, t0: Instant) -> Option<Instant> {
    if c.out.done {
        return None;
    }
    if c.plan.client && c.handle.is_none() {
        return Some(t0 + c.plan.start);
    }
    if !c.established {
        return None;
    }
    match c.plan.work {
        Work::Send { .. } if !c.closed => Some(t0 + c.plan.end),
        Work::Requester { .. } if !c.closed => {
            let end = t0 + c.plan.end;
            Some(match (c.rr.outstanding, c.rr.next_at) {
                (None, Some(n)) => n.min(end),
                _ => end,
            })
        }
        _ => None,
    }
}

/// The series of a node's loop (`run.series`).
#[derive(Default)]
struct Seconds {
    work: Duration,
    ingress: Duration,
    step: Duration,
    egress: Duration,
    /// The second recorded last (`None`: none yet).
    last: Option<u64>,
    points: Vec<NodeSecond>,
}

impl Seconds {
    /// Records the state once per second of the run, at the first call
    /// after the second ended (a second without a call has no point).
    fn record<S: NodeStack>(
        &mut self,
        now: Instant,
        t0: Instant,
        out: &NodeOutcome,
        conns: &[Conn<S::Handle>],
        lanes: &mut BTreeMap<(usize, u32), S::Lane>,
        stack: &S,
    ) {
        let Some(since) = now.checked_duration_since(t0) else {
            return;
        };
        let s = since.as_secs();
        if s == 0 || self.last.is_some_and(|l| l + 1 >= s) {
            return;
        }
        self.last = Some(s - 1);
        let ms = |d: Duration| round3(d.as_secs_f64() * 1e3);
        let mut p = NodeSecond {
            t: s,
            polls: out.polls,
            waits: out.waits,
            work_ms: ms(self.work),
            ingress_ms: ms(self.ingress),
            step_ms: ms(self.step),
            egress_ms: ms(self.egress),
            ..NodeSecond::default()
        };
        for lane in lanes.values_mut() {
            let io = S::io(lane);
            p.packets_in += io.stats.packets_in;
            p.packets_out += io.stats.packets_out;
            p.refused += io.stats.tx_refused;
            if let Some(l) = &io.link {
                p.out_packets += l.out.occupancy().0;
                p.in_packets += l.inq.occupancy().0 + io.rx.len();
            }
        }
        for c in conns {
            let Some(lane) = lanes.get_mut(&c.key) else {
                continue;
            };
            let tcp = stack.glance(
                lane,
                c.plan.peer_addr.octets(),
                c.plan.local_port,
                c.plan.remote_port,
            );
            let (send_queue, recv_queue) = c.handle.map_or((0, 0), |h| S::socket(lane, h).queues());
            p.conns.push(ConnSecond {
                slot: c.plan.slot,
                send_queue,
                recv_queue,
                tcp,
            });
        }
        self.points.push(p);
    }
}

fn round3(x: f64) -> f64 {
    (x * 1e3).round() / 1e3
}

/// Moves the workload of connection `i` on; returns whether anything
/// changed.
#[allow(clippy::too_many_arguments)]
fn step<S: NodeStack>(
    conns: &mut [Conn<S::Handle>],
    i: usize,
    lanes: &mut BTreeMap<(usize, u32), S::Lane>,
    stack: &mut S,
    plan: &NodePlan,
    meter: &Meter,
    t0: Instant,
    now: Instant,
    socket_buffers: &mut u64,
) -> bool {
    let at = |t: Instant| Some(secs(t.saturating_duration_since(t0)));
    if conns[i].out.done {
        return false;
    }
    let key = conns[i].key;
    let lane = lanes.get_mut(&key).expect("lane of the connection");
    // A client connects at its start time.
    if conns[i].handle.is_none() {
        let c = &mut conns[i];
        if now < t0 + c.plan.start {
            return false;
        }
        *socket_buffers += (plan.tcp.rx() + plan.tcp.tx()) as u64;
        match stack.connect(
            lane,
            c.plan.peer_addr,
            c.plan.remote_port,
            c.plan.local_port,
        ) {
            Err(e) => {
                c.out.error = Some(format!("connect: {e}"));
                c.out.done = true;
                return true;
            }
            Ok(h) => c.handle = Some(h),
        }
        c.out.connect_s = at(now);
        return true;
    }
    let handle = conns[i].handle.expect("socket");
    let mut progress = false;
    if !conns[i].established {
        let s = S::socket(lane, handle);
        if !matches!(s.state(), TcpState::Established | TcpState::CloseWait) {
            if conns[i].plan.client && s.state() == TcpState::Closed {
                conns[i].out.error = Some("connection refused".into());
                conns[i].out.done = true;
                return true;
            }
            return false;
        }
        // A server's sockets all listen on the transfer's port: take the
        // plan of the client port that connected.
        if !conns[i].plan.client
            && let Some(port) = s.remote_port()
            && port != conns[i].plan.remote_port
        {
            let j = conns.iter().position(|o| {
                o.key == key
                    && !o.plan.client
                    && !o.established
                    && o.plan.local_port == conns[i].plan.local_port
                    && o.plan.remote_port == port
            });
            match j {
                Some(j) => {
                    let (a, b) = (conns[i].plan.clone(), conns[j].plan.clone());
                    conns[i].plan = b;
                    conns[j].plan = a;
                    for k in [i, j] {
                        let c = &mut conns[k];
                        let p = &c.plan;
                        c.out.slot = p.slot;
                        c.out.transfer = p.transfer;
                        c.out.index = p.index;
                        c.out.sends = matches!(p.work, Work::Send { .. });
                    }
                }
                None => {
                    conns[i].out.error = Some(format!("unexpected client port {port}"));
                }
            }
        }
        let c = &mut conns[i];
        c.established = true;
        c.out.established_s = at(now);
        progress = true;
        match c.plan.work {
            Work::Send { amount } => {
                c.remaining = amount;
                c.out.first_s = at(now);
            }
            Work::Requester { .. } => c.rr.next_at = Some(now),
            _ => {}
        }
    }
    let c = &mut conns[i];
    let s = S::socket(lane, handle);
    let end = t0 + c.plan.end;
    match c.plan.work {
        Work::Send { .. } => {
            if !c.closed {
                if c.remaining == 0 || now >= end {
                    s.close();
                    c.closed = true;
                    progress = true;
                } else {
                    while s.can_send() && c.remaining > 0 {
                        let offset = c.sent_offset;
                        let remaining = c.remaining;
                        let n = s.send_with(|buf| {
                            let n = buf.len().min(remaining.try_into().unwrap_or(usize::MAX));
                            if plan.verify {
                                spec::fill(&mut buf[..n], offset);
                            }
                            n
                        });
                        if n == 0 {
                            break;
                        }
                        c.sent_offset += n as u64;
                        c.out.bytes += n as u64;
                        c.remaining -= n as u64;
                        progress = true;
                    }
                }
            }
            match s.state() {
                TcpState::FinWait2 | TcpState::TimeWait if c.closed => {
                    c.out.done = true;
                    c.out.last_s = at(now);
                    progress = true;
                }
                TcpState::Closed => {
                    c.out.done = true;
                    c.out.error.get_or_insert_with(|| "connection reset".into());
                    progress = true;
                }
                _ => {}
            }
        }
        Work::Receive => {
            while s.can_recv() {
                let offset = c.out.bytes;
                let verify = plan.verify;
                let r = s.recv_with(|buf| {
                    let bad = if verify {
                        spec::mismatch(buf, offset)
                    } else {
                        None
                    };
                    (buf.len(), (buf.len(), bad))
                });
                let Some((n, bad)) = r else { break };
                if n == 0 {
                    break;
                }
                if let Some(at_offset) = bad {
                    c.out.error.get_or_insert_with(|| {
                        format!("received data differs at offset {at_offset}")
                    });
                }
                c.out.bytes += n as u64;
                if let Some(m) = meter.get(c.plan.slot) {
                    m.fetch_add(n as u64, Ordering::Relaxed);
                }
                if let Some(last) = c.last_progress {
                    let gap = now.saturating_duration_since(last);
                    if gap > plan.stall {
                        c.out.stalls += 1;
                        if c.out.stall_gaps.len() < MAX_GAPS {
                            let end = secs(now.saturating_duration_since(t0));
                            let ms = (gap.as_secs_f64() * 1e4).round() / 10.0;
                            c.out.stall_gaps.push((end, ms));
                        }
                    }
                    c.out.stall_max_ms = c.out.stall_max_ms.max(gap.as_secs_f64() * 1e3);
                }
                c.last_progress = Some(now);
                if c.out.first_s.is_none() {
                    c.out.first_s = at(now);
                }
                c.out.last_s = at(now);
                progress = true;
            }
            if !s.may_recv() {
                c.out.done = true;
                if s.state() == TcpState::Closed && c.out.error.is_none() && !c.closed {
                    c.out.error = Some("connection reset".into());
                }
                s.close();
                c.closed = true;
                progress = true;
            }
        }
        Work::Requester {
            every,
            request,
            response,
        } => {
            while s.can_recv() {
                let n = s.recv_with(|b| (b.len(), b.len())).unwrap_or(0);
                if n == 0 {
                    break;
                }
                c.out.bytes += n as u64;
                progress = true;
                if let Some((sent, got)) = &mut c.rr.outstanding {
                    *got += n;
                    if *got >= response {
                        c.out
                            .latencies_ms
                            .push(now.saturating_duration_since(*sent).as_secs_f64() * 1e3);
                        c.rr.outstanding = None;
                    }
                }
            }
            if !c.closed {
                if now >= end && c.rr.outstanding.is_none() {
                    s.close();
                    c.closed = true;
                    progress = true;
                } else if c.rr.outstanding.is_none()
                    && let Some(next) = c.rr.next_at
                    && now >= next
                    && now < end
                    && s.send_room() >= request
                {
                    let sent = s.send_slice(&vec![0x5a; request]);
                    if sent == request {
                        if now.saturating_duration_since(next) > Duration::from_millis(1) {
                            c.out.late_requests += 1;
                        }
                        c.rr.outstanding = Some((now, 0));
                        let mut n = next + every;
                        while n <= now {
                            n += every;
                        }
                        c.rr.next_at = Some(n);
                        progress = true;
                    }
                }
            }
            match s.state() {
                TcpState::FinWait2 | TcpState::TimeWait if c.closed => {
                    c.out.done = true;
                    progress = true;
                }
                TcpState::Closed => {
                    c.out.done = true;
                    if !c.closed {
                        c.out.error.get_or_insert_with(|| "connection reset".into());
                    }
                    progress = true;
                }
                _ => {}
            }
        }
        Work::Responder { request, response } => {
            while s.can_recv() {
                let n = s.recv_with(|b| (b.len(), b.len())).unwrap_or(0);
                if n == 0 {
                    break;
                }
                c.out.bytes += n as u64;
                c.rr.request_bytes += n;
                while c.rr.request_bytes >= request {
                    c.rr.request_bytes -= request;
                    c.rr.to_send += response;
                }
                progress = true;
            }
            while c.rr.to_send > 0 && s.can_send() {
                let n = s.send_with(|buf| {
                    let n = buf.len().min(c.rr.to_send);
                    buf[..n].fill(0xa5);
                    n
                });
                if n == 0 {
                    break;
                }
                c.rr.to_send -= n;
                progress = true;
            }
            if !s.may_recv() && c.rr.to_send == 0 {
                c.out.done = true;
                s.close();
                c.closed = true;
                progress = true;
            }
        }
    }
    progress
}
