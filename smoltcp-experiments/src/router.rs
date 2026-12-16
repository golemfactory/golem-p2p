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
    residency::{self, Regions},
    scenario::{Buffers, Limit, Tcp, TcpStack},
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
    /// until `end`; 0: nothing until `end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_rate: Option<u64>,
    /// The socket's receive and send buffer (smoltcp nodes; `tcp.buffers`).
    #[serde(default)]
    pub buffers: (usize, usize),
    /// Requester: its first request, from the start of the run (default:
    /// as soon as the connection is established); the connection is idle
    /// until then (`mem-run`'s phases).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_request: Option<Duration>,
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
    /// Keep the connection open without data until `end`, then close.
    Idle,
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
    /// Where the node records its socket buffers, for the sampler to see
    /// how much of them is in memory.
    pub regions: Regions,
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
    /// A kernel node's server that took any client (`accept_any`): the
    /// client's port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_port: Option<u16>,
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
    /// Bytes of those buffers in memory right after each socket was made
    /// (summed over the sockets), and at the end of the run (Linux
    /// `/proc/self/pagemap`; `None` elsewhere).
    pub buffers_resident_new: Option<u64>,
    pub buffers_resident_end: Option<u64>,
    /// The most data the node's sockets held at once (unacknowledged in
    /// the send buffers plus unread in the receive buffers), checked every
    /// round of the loop.
    pub held_max: u64,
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
    Listen,
    /// Any other state.
    Other,
}

/// The calls the workload makes on a TCP socket, for both versions.
pub(crate) trait TcpOps {
    fn state(&self) -> TcpState;
    /// Limits unread data plus the advertised window (`tcp.buffers =
    /// "shared"`); only smoltcp 0.14 with the receive-limit patch does.
    fn set_recv_limit(&mut self, _limit: Option<usize>) {}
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
    /// A listening socket with receive and send buffers of `buffers`; the
    /// handle even if listening failed.
    fn listen(
        &mut self,
        lane: &mut Self::Lane,
        port: u16,
        buffers: (usize, usize),
    ) -> (Self::Handle, Result<(), String>);
    /// A client socket, connecting.
    fn connect(
        &mut self,
        lane: &mut Self::Lane,
        peer: Ipv4Address,
        remote_port: u16,
        local_port: u16,
        buffers: (usize, usize),
    ) -> Result<Self::Handle, String>;
    /// The regions of memory of the socket buffers made so far.
    fn regions(&self) -> &Regions;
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
    regions: Regions,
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
            regions: plan.regions.clone(),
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

    fn listen(
        &mut self,
        lane: &mut Lane014,
        port: u16,
        buffers: (usize, usize),
    ) -> (SocketHandle, Result<(), String>) {
        let mut s = new_socket(&self.tcp, buffers, &self.regions);
        let r = s.listen(port).map_err(|e| e.to_string());
        (lane.sockets.add(s), r)
    }

    fn connect(
        &mut self,
        lane: &mut Lane014,
        peer: Ipv4Address,
        remote_port: u16,
        local_port: u16,
        buffers: (usize, usize),
    ) -> Result<SocketHandle, String> {
        let mut s = new_socket(&self.tcp, buffers, &self.regions);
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

    fn regions(&self) -> &Regions {
        &self.regions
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
    fn set_recv_limit(&mut self, limit: Option<usize>) {
        set_recv_limit(self, limit);
    }

    fn state(&self) -> TcpState {
        match tcp::Socket::state(self) {
            State::Closed => TcpState::Closed,
            State::Established => TcpState::Established,
            State::CloseWait => TcpState::CloseWait,
            State::FinWait2 => TcpState::FinWait2,
            State::TimeWait => TcpState::TimeWait,
            State::Listen => TcpState::Listen,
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
    /// A slow reader: when it may read next.
    next_read: Option<Instant>,
    /// When data was last read.
    last_read: Option<Instant>,
    /// Under a shared send budget: the most its send buffer may hold
    /// (`usize::MAX`: no limit).
    send_cap: usize,
    /// Under a shared receive budget: the receive limit set last.
    recv_limit: Option<usize>,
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
            next_read: None,
            last_read: None,
            send_cap: usize::MAX,
            recv_limit: None,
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
        let made = stack.regions().lock().expect("poisoned").len();
        let (handle, r) = stack.listen(lane, c.plan.local_port, c.plan.buffers);
        add_resident(&mut out.buffers_resident_new, stack.regions(), made);
        out.socket_buffers += (c.plan.buffers.0 + c.plan.buffers.1) as u64;
        if let Err(e) = r {
            c.out.error = Some(format!("listen: {e}"));
            c.out.done = true;
        }
        c.handle = Some(handle);
    }

    let poll_tick = plan.tcp.poll_tick().ok().flatten();
    let mut peers = Vec::new();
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
        out.held_max = out.held_max.max(budget_round::<S>(
            &mut conns, &mut lanes, &plan.tcp, &mut peers, now,
        ));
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
                &mut conns, i, &mut lanes, &mut stack, &plan, &meter, t0, now, &mut out,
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
    out.buffers_resident_end = residency::resident(&stack.regions().lock().expect("poisoned"));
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

/// Whether smoltcp 0.14 has the receive-limit patch
/// (`patches/smoltcp-0.14.0-recv-limit.diff`), with
/// `Socket::set_recv_limit`: false here; a measurement build sets it and
/// makes [`set_recv_limit`] call it (`patches/add-smoltcp-settings.py
/// --recv-limit`). The scenario refuses `tcp.buffers = "shared"` without
/// it.
pub const SMOLTCP_RECV_LIMIT: bool = false;

/// Limits the receive window of `s` (smoltcp with the receive-limit
/// patch; nothing here).
#[allow(unused_variables, clippy::needless_pass_by_ref_mut)]
fn set_recv_limit(s: &mut tcp::Socket<'static>, limit: Option<usize>) {}

/// A socket with receive and send buffers of `(rx, tx)` bytes; their
/// memory is recorded in `regions`.
fn new_socket(t: &Tcp, (rx, tx): (usize, usize), regions: &Regions) -> tcp::Socket<'static> {
    let rxb = vec![0; rx];
    let txb = vec![0; tx];
    regions
        .lock()
        .expect("poisoned")
        .extend([residency::region(&rxb), residency::region(&txb)]);
    let mut s = tcp::Socket::new(tcp::SocketBuffer::new(rxb), tcp::SocketBuffer::new(txb));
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
        Work::Send { .. } | Work::Idle if !c.closed => Some(t0 + c.plan.end),
        // A slow or stalled reader: its next read, or the end.
        Work::Receive => match c.plan.read_rate {
            Some(0) => Some(t0 + c.plan.end),
            Some(_) => c.next_read.filter(|t| *t < t0 + c.plan.end),
            None => None,
        },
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
    node: &mut NodeOutcome,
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
        node.socket_buffers += (c.plan.buffers.0 + c.plan.buffers.1) as u64;
        let made = stack.regions().lock().expect("poisoned").len();
        let r = stack.connect(
            lane,
            c.plan.peer_addr,
            c.plan.remote_port,
            c.plan.local_port,
            c.plan.buffers,
        );
        add_resident(&mut node.buffers_resident_new, stack.regions(), made);
        match r {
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
            Work::Requester { .. } => {
                c.rr.next_at = Some(c.plan.first_request.map_or(now, |d| now.max(t0 + d)));
            }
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
                        let room = c.send_cap.saturating_sub(s.queues().0);
                        if room == 0 {
                            break;
                        }
                        let n = s.send_with(|buf| {
                            let n = buf
                                .len()
                                .min(room)
                                .min(remaining.try_into().unwrap_or(usize::MAX));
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
            // A slow reader (`read-rate`, until the end) reads at most
            // 1/100 s of its rate at a time and then waits as long as those
            // bytes take at the rate; after waiting for data it catches up
            // by at most READ_SLACK. A stalled one (0) reads nothing.
            let rate = c.plan.read_rate.filter(|_| now < end);
            while s.can_recv() && rate != Some(0) {
                let most = match rate {
                    Some(r) => {
                        if c.next_read.is_some_and(|t| now < t) {
                            break;
                        }
                        (r / 100).clamp(1024, 256 << 10) as usize
                    }
                    None => usize::MAX,
                };
                let offset = c.out.bytes;
                let verify = plan.verify;
                let r = s.recv_with(|buf| {
                    let buf = &buf[..buf.len().min(most)];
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
                c.last_read = Some(now);
                if let Some(r) = rate {
                    let floor = now.checked_sub(READ_SLACK).unwrap_or(now);
                    let from = c.next_read.map_or(now, |t| t.max(floor));
                    c.next_read = Some(from + Duration::from_secs_f64(n as f64 / r as f64));
                }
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
                c.last_read = Some(now);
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
                    && c.send_cap.saturating_sub(s.queues().0) >= request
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
                c.last_read = Some(now);
                c.rr.request_bytes += n;
                while c.rr.request_bytes >= request {
                    c.rr.request_bytes -= request;
                    c.rr.to_send += response;
                }
                progress = true;
            }
            while c.rr.to_send > 0 && s.can_send() {
                let room = c.send_cap.saturating_sub(s.queues().0);
                if room == 0 {
                    break;
                }
                let n = s.send_with(|buf| {
                    let n = buf.len().min(c.rr.to_send).min(room);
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
        Work::Idle => {
            if !c.closed && (now >= end || !s.may_recv()) {
                s.close();
                c.closed = true;
                progress = true;
            }
            if c.closed && !s.may_recv() || s.state() == TcpState::Closed {
                c.out.done = true;
                if !c.closed {
                    c.out.error.get_or_insert_with(|| "connection reset".into());
                }
                progress = true;
            }
        }
    }
    progress
}

/// How far a slow reader (`read-rate`) may catch up after waiting for
/// data.
const READ_SLACK: Duration = Duration::from_millis(10);

/// How long a connection counts as receiving after it last read data
/// (`tcp.buffers = "shared"`).
const RECEIVING: Duration = Duration::from_millis(500);

/// Adds what is in memory of the regions from `from` on to `sum`.
fn add_resident(sum: &mut Option<u64>, regions: &Regions, from: usize) {
    let r = regions.lock().expect("poisoned");
    if let Some(b) = residency::resident(&r[from.min(r.len())..]) {
        *sum = Some(sum.unwrap_or(0) + b);
    }
}

/// The share of a budget `b` among `n` connections, at least `floor`.
pub fn share(b: u64, n: usize, floor: u64) -> usize {
    (b / n.max(1) as u64).max(floor) as usize
}

/// Once a round: the data the sockets hold now (returned), and under a
/// shared budget (`tcp.buffers`) each connection's share of it, per peer.
/// Sending, a connection counts if it has data in its send buffer or more
/// to write (also while it connects); receiving, if it has unread data or
/// read some within `RECEIVING`. A connection that does not count on a
/// side gets the share it would have as one more, so it can start.
fn budget_round<S: NodeStack>(
    conns: &mut [Conn<S::Handle>],
    lanes: &mut BTreeMap<(usize, u32), S::Lane>,
    tcp: &Tcp,
    peers: &mut Vec<(usize, usize)>,
    now: Instant,
) -> u64 {
    let mut held = 0u64;
    let shared = tcp.buffers.shares_send();
    if shared {
        peers.clear();
    }
    let mut active = Vec::with_capacity(if shared { conns.len() } else { 0 });
    for c in conns.iter() {
        let Some(h) = c.handle else {
            active.push((false, false));
            continue;
        };
        let lane = lanes.get_mut(&c.key).expect("lane");
        let s = S::socket(lane, h);
        let (sq, rq) = s.queues();
        held += (sq + rq) as u64;
        if !shared {
            continue;
        }
        // A sender that is still connecting counts: its first write waits
        // for the handshake (else all that connect in one round would
        // each take the whole budget).
        let connecting =
            !c.established && !matches!(s.state(), TcpState::Listen | TcpState::Closed);
        let writing = !c.out.done
            && match c.plan.work {
                Work::Send { amount } if connecting => amount > 0,
                Work::Send { .. } => c.established && !c.closed && c.remaining > 0,
                Work::Responder { .. } => c.rr.to_send > 0,
                Work::Requester { .. } => {
                    connecting
                        || c.rr.outstanding.is_none() && c.rr.next_at.is_some_and(|t| now >= t)
                }
                _ => false,
            };
        let sending = sq > 0 || writing;
        let receiving = rq > 0 || c.last_read.is_some_and(|t| now < t + RECEIVING);
        if peers.len() <= c.plan.peer {
            peers.resize(c.plan.peer + 1, (0, 0));
        }
        let p = &mut peers[c.plan.peer];
        p.0 += usize::from(sending);
        p.1 += usize::from(receiving);
        active.push((sending, receiving));
    }
    if !shared {
        return held;
    }
    let b = tcp.budget.unwrap_or(0);
    let floor = tcp.budget_floor;
    for (c, (sending, receiving)) in conns.iter_mut().zip(active) {
        let (n_send, n_recv) = peers.get(c.plan.peer).copied().unwrap_or((0, 0));
        // A connection that does not count yet would be one more.
        c.send_cap = share(b, if sending { n_send } else { n_send + 1 }, floor);
        if tcp.buffers != Buffers::Shared {
            continue;
        }
        let Some(h) = c.handle else { continue };
        let limit = Some(share(b, if receiving { n_recv } else { n_recv + 1 }, floor));
        if c.recv_limit != limit {
            c.recv_limit = limit;
            let lane = lanes.get_mut(&c.key).expect("lane");
            S::socket(lane, h).set_recv_limit(limit);
        }
    }
    held
}
