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

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::{BufMut, Bytes, BytesMut};
use serde::Serialize;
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
    link::{FlowStats, Sniffer},
    scenario::{Limit, Tcp},
    spec::{self, Cc},
};

/// One TCP connection as this node sees it.
#[derive(Debug, Clone)]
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
}

/// What this end of a connection does.
#[derive(Debug, Clone, Copy)]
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
}

/// Bytes received per connection slot, for sampling.
pub type Meter = Arc<Vec<AtomicU64>>;

/// One connection at this end, at the end of the run.
#[derive(Debug, Clone, Default, Serialize)]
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
}

/// The device side of one peer and lane: packets taken from the carrier
/// and not yet given to smoltcp, packets smoltcp sent and not yet queued.
struct LaneIo {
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
        let packet = self.io.rx.pop_front()?;
        self.io.rx_used.0 += 1;
        self.io.rx_used.1 += packet.len();
        self.io.stats.packets_in += 1;
        self.io.stats.bytes_in += packet.len() as u64;
        self.sniffer.inbound(&packet);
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
        if self.io.backpressure && !self.io.has_room() {
            self.io.blocked = true;
            self.io.stats.tx_refused += 1;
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
        let io = self.io;
        let start = io.tx.len();
        if io.framed {
            io.tx.put_u32(len as u32);
        }
        let head = io.tx.len();
        io.tx.resize(head + len, 0);
        let packet = &mut io.tx[head..];
        let r = f(packet);
        self.sniffer.outbound(packet);
        io.tx_sizes.push(io.tx.len() - start);
        io.stats.packets_out += 1;
        io.stats.bytes_out += len as u64;
        r
    }
}

/// A lane: its sockets and its device side.
struct Lane {
    sockets: SocketSet<'static>,
    io: LaneIo,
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

struct Conn {
    plan: ConnPlan,
    key: (usize, u32),
    handle: Option<SocketHandle>,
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
    mut stop: watch::Receiver<bool>,
    done: oneshot::Sender<()>,
) -> NodeOutcome {
    let clock = Instant::now();
    let mut caps = DeviceCapabilities::default();
    caps.medium = Medium::Ip;
    caps.max_transmission_unit = plan.mtu;
    if !plan.tcp.checksums {
        caps.checksum = ChecksumCapabilities::ignored();
    }
    let new_io = |peer: usize, lane: u32| LaneIo {
        peer,
        lane,
        link: None,
        rx: VecDeque::new(),
        rx_used: (0, 0),
        tx: BytesMut::new(),
        tx_sizes: Vec::new(),
        framed: node.kind != crate::scenario::CarrierKind::Datagram,
        backpressure: node.kind != crate::scenario::CarrierKind::StreamDrop,
        limit: node.limit,
        blocked: false,
        stats: LaneOutcome {
            peer,
            lane,
            ..LaneOutcome::default()
        },
    };
    let mut sniffer = Sniffer::default();
    let mut config = Config::new(HardwareAddress::Ip);
    config.random_seed = plan.seed;
    let mut iface = {
        let mut io = new_io(usize::MAX, 0);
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

    let mut lanes: BTreeMap<(usize, u32), Lane> = BTreeMap::new();
    let mut out = NodeOutcome::default();
    let mut conns = Vec::new();
    for p in &plan.conns {
        let key = (p.peer, p.lane);
        lanes.entry(key).or_insert_with(|| Lane {
            sockets: SocketSet::new(Vec::new()),
            io: new_io(p.peer, p.lane),
        });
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
        let mut s = new_socket(&plan.tcp);
        out.socket_buffers += (plan.tcp.rx() + plan.tcp.tx()) as u64;
        if let Err(e) = s.listen(c.plan.local_port) {
            c.out.error = Some(format!("listen: {e}"));
            c.out.done = true;
        }
        c.handle = Some(lane.sockets.add(s));
    }

    let mut done = Some(done);
    let mut links_seen = u64::MAX;
    let mut zero_delays = 0;
    let mut waited = Duration::ZERO;
    let mut error = None;
    loop {
        tokio::task::coop::consume_budget().await;
        out.polls += 1;
        let now = Instant::now();
        let snow = smol_now(clock, now);
        sniffer.set_now(now);
        // Links the accept loop or a reader created since the last round.
        let v = node.links_version.load(Ordering::Acquire);
        if v != links_seen {
            links_seen = v;
            for l in node.links() {
                let lane = lanes.entry((l.peer, l.lane)).or_insert_with(|| Lane {
                    sockets: SocketSet::new(Vec::new()),
                    io: new_io(l.peer, l.lane),
                });
                lane.io.link.get_or_insert(l);
            }
        }
        iface.poll_maintenance(snow);
        for lane in lanes.values_mut() {
            lane.io.blocked = false;
            if let Some(l) = &lane.io.link {
                let mut got = Vec::new();
                l.inq.take_all(&mut got);
                lane.io.rx.extend(got);
            }
            if lane.io.rx.is_empty() {
                continue;
            }
            let mut dev = LaneDevice {
                caps: &caps,
                io: &mut lane.io,
                sniffer: &mut sniffer,
            };
            while iface.poll_ingress_single(snow, &mut dev, &mut lane.sockets)
                != PollIngressSingleResult::None
            {}
        }

        // The workload.
        let mut progress = false;
        for i in 0..conns.len() {
            progress |= step(
                &mut conns,
                i,
                &mut lanes,
                &mut iface,
                &plan,
                &meter,
                t0,
                now,
                &mut out.socket_buffers,
            );
        }

        for lane in lanes.values_mut() {
            if lane.sockets.iter().next().is_none() {
                lane.io.flush(&node);
                continue;
            }
            let mut dev = LaneDevice {
                caps: &caps,
                io: &mut lane.io,
                sniffer: &mut sniffer,
            };
            while iface.poll_egress(smol_now(clock, Instant::now()), &mut dev, &mut lane.sockets)
                != PollResult::None
            {}
            lane.io.flush(&node);
            if lane.io.blocked
                && let Some(l) = &lane.io.link
            {
                // Wait for room, unless some appeared meanwhile.
                l.out.want_room();
                if l.out.has_room(0, 0) {
                    progress = true;
                }
            }
        }

        if done.is_some() && conns.iter().all(|c| c.out.done) {
            let _ = done.take().expect("checked").send(());
        }
        if *stop.borrow() {
            break;
        }
        if let Some(e) = lanes
            .values()
            .filter_map(|l| l.io.link.as_ref())
            .find_map(|l| l.stats().error)
            && done.is_some()
        {
            error = Some(format!("carrier: {e}"));
            // Keep running: the run's timeout ends it and reports.
        }
        let pending_input = lanes
            .values()
            .any(|l| !l.io.rx.is_empty() || l.io.link.as_ref().is_some_and(|k| !k.inq.is_empty()));
        if progress || pending_input {
            continue;
        }

        // Nothing to do now: wait for a packet, room, a timer or the stop.
        let snow = smol_now(clock, Instant::now());
        let mut timer: Option<Duration> = None;
        let mut want_now = false;
        for lane in lanes.values() {
            match iface.poll_delay(snow, &lane.sockets) {
                None => {}
                Some(d) if d.total_micros() > 0 => {
                    let d = Duration::from_micros(d.total_micros());
                    timer = Some(timer.map_or(d, |t| t.min(d)));
                }
                // smoltcp wants to send but the carrier is full: wait for
                // room (the drain wakes us).
                Some(_) if lane.io.blocked => {}
                Some(_) => want_now = true,
            }
        }
        if want_now {
            zero_delays += 1;
            if zero_delays < 3 {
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
        tokio::select! {
            r = stop.changed() => if r.is_err() { break },
            _ = node.wake.notified() => {}
            _ = tokio::time::sleep(timer.unwrap_or_default()), if timer.is_some() => {}
            _ = tokio::time::sleep_until(deadline.unwrap_or(now).into()), if deadline.is_some() => {}
        }
        waited += wait_start.elapsed();
    }
    out.idle_s = secs(waited);
    out.busy_s = secs(clock.elapsed().saturating_sub(waited));
    out.error = error;
    for c in &mut conns {
        c.out.tcp = sniffer.flow_with(
            c.plan.peer_addr.octets(),
            c.plan.local_port,
            c.plan.remote_port,
        );
        if !c.out.done && c.out.error.is_none() {
            c.out.error = Some("not complete".into());
        }
    }
    out.conns = conns.into_iter().map(|c| c.out).collect();
    out.lanes = lanes.into_values().map(|l| l.io.stats).collect();
    out
}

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
fn next_deadline(c: &Conn, t0: Instant) -> Option<Instant> {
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

/// Moves the workload of connection `i` on; returns whether anything
/// changed.
#[allow(clippy::too_many_arguments)]
fn step(
    conns: &mut [Conn],
    i: usize,
    lanes: &mut BTreeMap<(usize, u32), Lane>,
    iface: &mut Interface,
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
        let mut s = new_socket(&plan.tcp);
        *socket_buffers += (plan.tcp.rx() + plan.tcp.tx()) as u64;
        let r = s.connect(
            iface.context(),
            (IpAddress::Ipv4(c.plan.peer_addr), c.plan.remote_port),
            c.plan.local_port,
        );
        if let Err(e) = r {
            c.out.error = Some(format!("connect: {e}"));
            c.out.done = true;
            return true;
        }
        c.handle = Some(lane.sockets.add(s));
        c.out.connect_s = at(now);
        return true;
    }
    let handle = conns[i].handle.expect("socket");
    let mut progress = false;
    if !conns[i].established {
        let s = lane.sockets.get_mut::<tcp::Socket>(handle);
        if !matches!(s.state(), State::Established | State::CloseWait) {
            if conns[i].plan.client && s.state() == State::Closed {
                conns[i].out.error = Some("connection refused".into());
                conns[i].out.done = true;
                return true;
            }
            return false;
        }
        // A server's sockets all listen on the transfer's port: take the
        // plan of the client port that connected.
        if !conns[i].plan.client
            && let Some(port) = s.remote_endpoint().map(|e| e.port)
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
    let s = lane.sockets.get_mut::<tcp::Socket>(handle);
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
                        let n = s
                            .send(|buf| {
                                let n = buf.len().min(remaining.try_into().unwrap_or(usize::MAX));
                                if plan.verify {
                                    spec::fill(&mut buf[..n], offset);
                                }
                                (n, n)
                            })
                            .unwrap_or(0);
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
                State::FinWait2 | State::TimeWait if c.closed => {
                    c.out.done = true;
                    c.out.last_s = at(now);
                    progress = true;
                }
                State::Closed => {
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
                let r = s.recv(|buf| {
                    let bad = if verify {
                        spec::mismatch(buf, offset)
                    } else {
                        None
                    };
                    (buf.len(), (buf.len(), bad))
                });
                let Ok((n, bad)) = r else { break };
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
                if s.state() == State::Closed && c.out.error.is_none() && !c.closed {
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
                let n = s.recv(|b| (b.len(), b.len())).unwrap_or(0);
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
                    && s.send_capacity() - s.send_queue() >= request
                {
                    let sent = s.send_slice(&vec![0x5a; request]).unwrap_or(0);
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
                State::FinWait2 | State::TimeWait if c.closed => {
                    c.out.done = true;
                    progress = true;
                }
                State::Closed => {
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
                let n = s.recv(|b| (b.len(), b.len())).unwrap_or(0);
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
                let n = s
                    .send(|buf| {
                        let n = buf.len().min(c.rr.to_send);
                        buf[..n].fill(0xa5);
                        (n, n)
                    })
                    .unwrap_or(0);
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
