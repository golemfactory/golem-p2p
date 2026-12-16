//! `--channel vpn`: TCP connections of yagna's VPN between a requestor (the
//! dialer) and a provider's VM (the listener), carried the way yagna main
//! carries them. `docs/ya-relay-comparison.md`, section 11, cites the
//! source of every step.
//!
//! The requestor runs yagna's VPN stack (`ya-relay-stack` 0.5.0 at the
//! revision yagna pins, smoltcp 0.8.1) set up as `core/vpn/src/network.rs`
//! sets it up: `StackConfig::default()` (receive buffer 4 MiB, send buffer
//! 128 KiB per connection, MTU 1400 on a TAP interface), the stack polled
//! after every packet in and every 250 ms. Its packets go the way yagna's do:
//!
//! ```text
//! stack ─ egress events ─ VPN actor (one at a time) ─ net service: GSB envelope,
//!   a task per packet ─ ya-relay unreliable channel (encrypted, one UDP datagram)
//! ya-relay receiver ─ a task per packet ─ queue of 8 ─ GSB decode ─ a task per
//!   packet ─ VPN actor ─ stack.receive + poll ─ ingress events ─ application
//! ```
//!
//! The provider's VM is a stand-in: smoltcp 0.14 with Cubic and 4 MiB
//! buffers, polled on its own timers, behind the provider's net service
//! (the same envelope and tasks); or, with `--vm kernel`, Linux's TCP
//! behind a TAP device in a namespace of its own (`vmkernel.rs`), at the
//! same place. The exe unit, the runtime and the VM's virtio device are not
//! there.
//!
//! The sending application waits for room in TCP's send buffer. yagna's
//! WebSocket path does not (`core/vpn/src/requestor.rs:258-273`,
//! `network.rs:565-590`: the actor spawns the write and answers at once),
//! so there an application faster than the network queues without bound.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::future::LocalBoxFuture;
use futures::{FutureExt, SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use ya_relay_client::Client;
use ya_relay_client::model::{NodeId, Payload};

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::socket::tcp::{self, CongestionControl};
use smoltcp::time::{Duration as SmolDuration, Instant as SmolInstant};
use vpn_stack::ya_smoltcp::iface::Route;
use vpn_stack::ya_smoltcp::wire as w081;
use vpn_stack::{IngressEvent, Network, Stack, StackConfig, interface};

use crate::TcpStack;
use crate::report::ConnSide;
use crate::sniffer::Sniffer;

/// The virtual network: the requestor, the VM, the port the VM listens on.
pub const REQUESTOR_IP: [u8; 4] = [192, 168, 8, 1];
pub const VM_IP: [u8; 4] = [192, 168, 8, 2];
pub const PORT: u16 = 5001;
/// A network ID as yagna makes them (32 hex digits); part of every packet's
/// GSB address.
const NET_ID: &str = "5c4e2b9f0d1a4e7b8c3f6a2d9e1b7c40";
/// yagna's timeout of a VPN connection's handshake (`ya-relay-stack`
/// `socket.rs:17`, `TCP_CONN_TIMEOUT`, used by `core/vpn/src/network.rs:436`):
/// a connection not established by then fails.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The VM stand-in: buffers, delayed ACK.
const VM_BUFFER: usize = 4 << 20;
const VM_ACK_DELAY_MS: u64 = 40;
/// The IP MTU of the VM's VPN interface as ya-runtime-vm sets it (`MTU_VPN`
/// in `runtime/init-container/src/init.c`, 1220 since v0.2.12); its frames
/// are `ETHER_HEADER` bytes more. The requestor's stack keeps yagna's MTU
/// (frames of 1400 bytes), and each end sends segments of at most the MSS
/// the other advertises, so neither end's frames exceed 1234 bytes.
pub const VM_IP_MTU: usize = 1220;

/// The IP MTU of the requestor's interface as yagna configures it
/// (`StackConfig::default`: frames of 1400 bytes).
pub fn requestor_ip_mtu() -> usize {
    StackConfig::default().max_transmission_unit - ETHER_HEADER
}
/// Ethernet header before the IP packet of every frame.
const ETHER_HEADER: usize = 14;
/// Bytes of a `Forward` packet of the unreliable channel around the
/// message: header 23 (with the tag), nonce and authentication tag 28
/// (`docs/ya-relay-comparison.md`, section 2).
pub const FORWARD_OVERHEAD: usize = 51;
/// How long a receiving end counts after the sender's duration (data in
/// flight, resent segments).
pub const TAIL: Duration = Duration::from_secs(2);
/// ya-relay's soft maximum of a UDP payload (`udp_sink`,
/// `crates/core/src/udp_stream.rs:78-104`, from `resolve_max_payload_size`;
/// 1426 bytes here): it logs a warning for every larger packet and sends it
/// anyway.
const SOFT_MAX: usize = 1426;
/// The largest UDP payload of an IPv4 packet of 1500 bytes: larger ones are
/// sent in IP fragments on such a path.
const UNFRAGMENTED_MAX: usize = 1472;

fn varint_len(mut x: usize) -> usize {
    let mut n = 1;
    while x >= 0x80 {
        x >>= 7;
        n += 1;
    }
    n
}

fn put_varint(v: &mut Vec<u8>, mut x: usize) {
    while x >= 0x80 {
        v.push((x as u8) | 0x80);
        x >>= 7;
    }
    v.push(x as u8);
}

fn put_field(v: &mut Vec<u8>, key: u8, b: &[u8]) {
    v.push(key);
    put_varint(v, b.len());
    v.extend_from_slice(b);
}

/// A GSB push as yagna's net service sends it to the peer: a 4-byte
/// big-endian length, then the protobuf `Packet { call_request:
/// CallRequest { caller, address, request_id, data, no_reply: true } }`
/// (`core/net/src/hybrid/codec.rs:8-20`, `:71-86`; `ya-sb-proto`
/// `gsb_api.proto`). Encoded by hand, in prost's field order.
pub fn gsb_push(caller: &str, address: &str, request_id: &str, data: &[u8]) -> Vec<u8> {
    let f = |n: usize| 1 + varint_len(n) + n;
    let req = f(caller.len()) + f(address.len()) + f(request_id.len()) + f(data.len()) + 2;
    let packet = f(req);
    let mut v = Vec::with_capacity(4 + packet);
    v.extend_from_slice(&(packet as u32).to_be_bytes());
    v.push(0x32);
    put_varint(&mut v, req);
    put_field(&mut v, 0x0a, caller.as_bytes());
    put_field(&mut v, 0x12, address.as_bytes());
    put_field(&mut v, 0x1a, request_id.as_bytes());
    put_field(&mut v, 0x22, data);
    v.extend_from_slice(&[0x28, 1]);
    v
}

fn read_varint(b: &[u8]) -> Option<(usize, &[u8])> {
    let mut x = 0usize;
    for (i, &c) in b.iter().enumerate().take(10) {
        x |= usize::from(c & 0x7f) << (7 * i);
        if c & 0x80 == 0 {
            return Some((x, &b[i + 1..]));
        }
    }
    None
}

/// The data of a GSB push (`codec::decode_message`, then the request's
/// `data`); `None` if it is not one.
pub fn gsb_data(msg: &[u8]) -> Option<&[u8]> {
    let len = u32::from_be_bytes(msg.get(..4)?.try_into().ok()?) as usize;
    let p = msg.get(4..4 + len)?;
    let (&key, rest) = p.split_first()?;
    if key != 0x32 {
        return None;
    }
    let (l, rest) = read_varint(rest)?;
    let mut r = rest.get(..l)?;
    let mut data = None;
    while !r.is_empty() {
        let (key, rest) = read_varint(r)?;
        r = match key & 7 {
            0 => read_varint(rest)?.1,
            2 => {
                let (l, rest) = read_varint(rest)?;
                if key >> 3 == 4 {
                    data = Some(rest.get(..l)?);
                }
                rest.get(l..)?
            }
            _ => return None,
        };
    }
    data
}

/// yagna's request IDs (`core/net/src/hybrid/service.rs:1467-1471`): 53
/// random bits, in decimal.
fn request_id(state: &Cell<u64>) -> String {
    // xorshift64
    let mut x = state.get();
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    state.set(x);
    (x & 0x001f_ffff_ffff_ffff).to_string()
}

/// Counters of one end's VPN path.
#[derive(Default)]
pub(crate) struct PathStats {
    /// Frames the stack emitted and the net service sent, their bytes, and
    /// the largest message handed to ya-relay (envelope and frame).
    frames_out: Cell<u64>,
    bytes_out: Cell<u64>,
    message_max: Cell<usize>,
    /// Send tasks spawned and not finished (the queue between the stack
    /// and the UDP socket), now and at most.
    sending: Cell<u64>,
    sending_max: Cell<u64>,
    send_errors: Cell<u64>,
    /// Messages whose UDP payload (the message and `FORWARD_OVERHEAD`) is
    /// above ya-relay's soft maximum (a warning each), and above what fits
    /// into a 1500-byte IPv4 packet.
    over_soft_max: Cell<u64>,
    over_1472: Cell<u64>,
    /// Messages that arrived, their frames given to the stack, and
    /// messages that were not a GSB push.
    messages_in: Cell<u64>,
    frames_in: Cell<u64>,
    not_push: Cell<u64>,
    /// Arrived messages waiting for the queue of 8 or decoded and waiting
    /// to reach the stack, now and at most.
    arriving: Cell<u64>,
    arriving_max: Cell<u64>,
}

fn bump(c: &Cell<u64>, max: &Cell<u64>) {
    c.set(c.get() + 1);
    max.set(max.get().max(c.get()));
}

fn drop1(c: &Cell<u64>) {
    c.set(c.get().saturating_sub(1));
}

impl PathStats {
    pub(crate) fn json(&self) -> Value {
        json!({
            "frames_out": self.frames_out.get(),
            "bytes_out": self.bytes_out.get(),
            "message_max": self.message_max.get(),
            "udp_payload_max": self.message_max.get() + FORWARD_OVERHEAD,
            "sending_max": self.sending_max.get(),
            "send_errors": self.send_errors.get(),
            "over_soft_max": self.over_soft_max.get(),
            "over_1472": self.over_1472.get(),
            "messages_in": self.messages_in.get(),
            "frames_in": self.frames_in.get(),
            "not_push": self.not_push.get(),
            "arriving_max": self.arriving_max.get(),
        })
    }
}

/// The net service's way out for the VPN's frames (`push_bus_to_net`,
/// `core/net/src/hybrid/service.rs:642-685`): the GSB envelope, then a task
/// per packet that takes the peer's unreliable sender and sends on it.
#[derive(Clone)]
pub(crate) struct NetOut {
    client: Client,
    to: NodeId,
    caller: Rc<str>,
    address: Rc<str>,
    ids: Rc<Cell<u64>>,
    stats: Rc<PathStats>,
}

impl NetOut {
    pub(crate) fn new(client: &Client, to: NodeId, stats: Rc<PathStats>) -> Self {
        Self {
            client: client.clone(),
            to,
            caller: client.node_id().to_string().into(),
            // What `parse_net_to_addr` makes of `/udp/net/{to}/vpn/{net}/raw`
            // (`service.rs:1424-1440`).
            address: format!("/udp/net/{to}/vpn/{NET_ID}/raw").into(),
            ids: Rc::new(Cell::new(
                0x9e37_79b9_7f4a_7c15 ^ u64::from(std::process::id()),
            )),
            stats,
        }
    }

    pub(crate) fn push(&self, frame: &[u8]) {
        let msg = gsb_push(&self.caller, &self.address, &request_id(&self.ids), frame);
        let s = &self.stats;
        s.frames_out.set(s.frames_out.get() + 1);
        s.bytes_out.set(s.bytes_out.get() + frame.len() as u64);
        s.message_max.set(s.message_max.get().max(msg.len()));
        let udp = msg.len() + FORWARD_OVERHEAD;
        if udp > SOFT_MAX {
            s.over_soft_max.set(s.over_soft_max.get() + 1);
        }
        if udp > UNFRAGMENTED_MAX {
            s.over_1472.set(s.over_1472.get() + 1);
        }
        bump(&s.sending, &s.sending_max);
        let (client, to, stats) = (self.client.clone(), self.to, self.stats.clone());
        tokio::task::spawn_local(async move {
            let sent = match client.forward_unreliable(to).await {
                Ok(mut sink) => sink.send(Payload::from(msg)).await.is_ok(),
                Err(_) => false,
            };
            if !sent {
                stats.send_errors.set(stats.send_errors.get() + 1);
            }
            drop1(&stats.sending);
        });
    }
}

/// The net service's way in for VPN packets (`forward_handler`,
/// `inbound_handler`, `handle_push`; `core/net/src/hybrid/service.rs:769-
/// 905`): a task per arrived packet puts it into the peer's queue of 8
/// (each task with its own sender, so none waits), one loop decodes them in
/// order and spawns a task per packet that hands the frame on.
pub struct NetIn {
    tx: futures::channel::mpsc::Sender<Payload>,
    stats: Rc<PathStats>,
    task: JoinHandle<()>,
}

pub(crate) type Deliver = Rc<dyn Fn(Vec<u8>) -> LocalBoxFuture<'static, ()>>;

impl NetIn {
    pub(crate) fn new(stats: Rc<PathStats>, deliver: Deliver) -> Self {
        let (tx, rx) = futures::channel::mpsc::channel::<Payload>(8);
        let st = stats.clone();
        let task = tokio::task::spawn_local(rx.for_each(move |p| {
            let (st, deliver) = (st.clone(), deliver.clone());
            async move {
                match gsb_data(p.as_ref()) {
                    Some(data) => {
                        st.frames_in.set(st.frames_in.get() + 1);
                        let fut = deliver(data.to_vec());
                        tokio::task::spawn_local(async move {
                            fut.await;
                            drop1(&st.arriving);
                        });
                    }
                    None => {
                        st.not_push.set(st.not_push.get() + 1);
                        drop1(&st.arriving);
                    }
                }
            }
        }));
        Self { tx, stats, task }
    }

    /// A message of the unreliable channel arrived from the peer.
    pub fn on_payload(&self, p: Payload) {
        let s = &self.stats;
        s.messages_in.set(s.messages_in.get() + 1);
        bump(&s.arriving, &s.arriving_max);
        let mut tx = self.tx.clone();
        tokio::task::spawn_local(async move {
            let _ = tx.send(p).await;
        });
    }
}

impl Drop for NetIn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The IP packet of an Ethernet frame (none for ARP).
pub(crate) fn ip_of(frame: &[u8]) -> Option<&[u8]> {
    match frame.get(12..14)? {
        [0x08, 0x00] => frame.get(ETHER_HEADER..),
        _ => None,
    }
}

/// What a receiving end of one connection saw.
fn receive(c: &mut ConnSide, t: f64, n: u64) {
    if let Some(last) = c.last_s {
        let gap = (t - last) * 1000.0;
        if gap > c.stall_max_ms.unwrap_or(0.0) {
            c.stall_max_ms = Some(crate::report::round(gap, 1));
        }
    }
    c.bytes += n;
    c.first_s.get_or_insert(t);
    c.last_s = Some(t);
    let s = t.max(0.0) as usize;
    if c.per_second.len() <= s {
        c.per_second.resize(s + 1, 0);
    }
    c.per_second[s] += n;
    c.received_at(t);
}

/// What both ends of a VPN run do: `connections` connections from the
/// requestor, data one way from `clock` (each end's own start) for
/// `duration`, the application writing `chunk` bytes at a time.
pub struct Run {
    pub connections: usize,
    pub upload: bool,
    pub duration: Duration,
    pub chunk: usize,
    /// The requestor's TCP send buffer, if not as shipped.
    pub tx_buffer: Option<usize>,
    pub clock: Instant,
}

/// One end's part of a VPN run.
pub struct SideOut {
    pub conns: Vec<ConnSide>,
    pub stats: Value,
    pub error: Option<String>,
}

/// Messages of the requestor's VPN actor (`core/vpn/src/network.rs`, `Vpn`).
enum ActorMsg {
    /// A frame from the network (`Handler<RpcRawCall>`, `:612-694`).
    Raw(Vec<u8>),
    /// A frame of the stack (`Handler<Egress>`, `:754-797`).
    Egress(Box<[u8]>, oneshot::Sender<()>),
    /// Data or an event of a connection (`Handler<Ingress>`, `:697-751`).
    Ingress(IngressEvent, oneshot::Sender<()>),
}

/// Connections of the requestor by local port: the application's channel
/// of one (`network.rs:443-449`), or what arrived before it was there.
#[derive(Default)]
struct Apps {
    channels: HashMap<u16, mpsc::Sender<Vec<u8>>>,
    early: HashMap<u16, Vec<Vec<u8>>>,
}

/// The requestor's stack as `create_stack_network` makes it
/// (`core/vpn/src/network.rs:943-963`, `:928-941`).
fn requestor_network(tx_buffer: Option<usize>) -> anyhow::Result<Network> {
    let mut config = StackConfig::default();
    if let Some(b) = tx_buffer {
        config
            .tcp_mem
            .tx
            .set_max(b)
            .map_err(|e| anyhow::anyhow!("send buffer: {e}"))?;
    }
    let config = Rc::new(config);
    let [a, b, c, d] = REQUESTOR_IP;
    let mac = w081::EthernetAddress([0xA0, 0x13, a, b, c, d]);
    let mut iface = interface::tap_iface(
        w081::HardwareAddress::Ethernet(mac),
        config.max_transmission_unit,
    );
    interface::add_iface_address(
        &mut iface,
        w081::IpCidr::new(w081::IpAddress::v4(a, b, c, d), 24),
    );
    interface::add_iface_route(
        &mut iface,
        w081::IpCidr::new(w081::IpAddress::v4(a, b, c, 0), 24),
        Route::new_ipv4_gateway(w081::Ipv4Address::new(a, b, c, 1)),
    );
    let stack = Stack::new(iface, config.clone());
    Ok(Network::new("vpn", config, stack))
}

async fn vpn_actor(
    mut rx: mpsc::Receiver<ActorMsg>,
    network: Network,
    out: NetOut,
    sniffer: Rc<RefCell<Sniffer>>,
    apps: Rc<RefCell<Apps>>,
) {
    while let Some(m) = rx.recv().await {
        match m {
            ActorMsg::Raw(frame) => {
                if let Some(ip) = ip_of(&frame) {
                    sniffer.borrow_mut().inbound(ip);
                }
                network.receive(frame);
                network.poll();
            }
            ActorMsg::Egress(frame, reply) => {
                if let Some(ip) = ip_of(&frame) {
                    sniffer.borrow_mut().outbound(ip);
                }
                out.push(&frame);
                let _ = reply.send(());
            }
            ActorMsg::Ingress(IngressEvent::Packet { desc, payload }, reply) => {
                let port = desc.local.ip_endpoint().map(|e| e.port).unwrap_or(0);
                let tx = {
                    let mut a = apps.borrow_mut();
                    match a.channels.get(&port) {
                        Some(tx) => Some(tx.clone()),
                        None => {
                            a.early.entry(port).or_default().push(payload.clone());
                            None
                        }
                    }
                };
                match tx {
                    Some(tx) => {
                        tokio::task::spawn_local(async move {
                            let _ = tx.send(payload).await;
                            let _ = reply.send(());
                        });
                    }
                    None => {
                        let _ = reply.send(());
                    }
                }
            }
            ActorMsg::Ingress(_, reply) => {
                let _ = reply.send(());
            }
        }
    }
}

/// The requestor (dialer) of a VPN run: connects `connections` TCP
/// connections to the VM at `clock` and sends (upload) or receives
/// (download) until `clock + duration` (receiving: `TAIL` more).
pub async fn requestor(
    client: &Client,
    to: NodeId,
    inbound: &RefCell<Option<NetIn>>,
    run: Run,
) -> SideOut {
    let Run {
        connections,
        upload,
        duration,
        chunk,
        tx_buffer,
        clock,
    } = run;
    let stats = Rc::new(PathStats::default());
    let network = match requestor_network(tx_buffer) {
        Ok(n) => n,
        Err(e) => {
            return SideOut {
                conns: Vec::new(),
                stats: Value::Null,
                error: Some(format!("{e:#}")),
            };
        }
    };
    // The poll every 250 ms (`YA_NET_STACK_POLL_MS`; `Vpn::started`,
    // `network.rs:244`).
    network.spawn_local();
    let sniffer = Rc::new(RefCell::new(Sniffer::new(TcpStack::V081)));
    let apps = Rc::new(RefCell::new(Apps::default()));
    // The actor's mailbox: actix's default capacity, 16.
    let (actor_tx, actor_rx) = mpsc::channel(16);
    let mut tasks = vec![tokio::task::spawn_local(vpn_actor(
        actor_rx,
        network.clone(),
        NetOut::new(client, to, stats.clone()),
        sniffer.clone(),
        apps.clone(),
    ))];
    let a = actor_tx.clone();
    let deliver: Deliver = Rc::new(move |frame| {
        let a = a.clone();
        async move {
            let _ = a.send(ActorMsg::Raw(frame)).await;
        }
        .boxed_local()
    });
    *inbound.borrow_mut() = Some(NetIn::new(stats.clone(), deliver));
    // `vpn_egress_handler` and `vpn_ingress_handler` (`network.rs:817-876`):
    // each event waits for the actor's answer before the next.
    let mut egress = network.egress_receiver().expect("a new network");
    let a = actor_tx.clone();
    tasks.push(tokio::task::spawn_local(async move {
        while let Some(ev) = egress.recv().await {
            let (t, r) = oneshot::channel();
            if a.send(ActorMsg::Egress(ev.payload, t)).await.is_err() {
                break;
            }
            let _ = r.await;
        }
    }));
    let mut ingress = network.ingress_receiver().expect("a new network");
    let a = actor_tx.clone();
    tasks.push(tokio::task::spawn_local(async move {
        while let Some(ev) = ingress.recv().await {
            let (t, r) = oneshot::channel();
            if a.send(ActorMsg::Ingress(ev, t)).await.is_err() {
                break;
            }
            let _ = r.await;
        }
    }));

    let deadline = clock + duration;
    let end = deadline + if upload { Duration::ZERO } else { TAIL };
    let t = move || clock.elapsed().as_secs_f64();
    let remote = w081::IpEndpoint::new(
        w081::IpAddress::v4(VM_IP[0], VM_IP[1], VM_IP[2], VM_IP[3]),
        PORT,
    );
    // One message of the application, as the WebSocket hands it on
    // (`requestor.rs:315`: a `Vec` per message).
    let data = vec![0u8; chunk];
    let conns: Vec<_> = (0..connections)
        .map(|index| {
            let (network, apps, data) = (network.clone(), apps.clone(), data.clone());
            async move {
                let mut c = ConnSide {
                    index,
                    ..ConnSide::default()
                };
                let conn = match network.connect(remote, CONNECT_TIMEOUT).await {
                    Ok(conn) => conn,
                    Err(e) => {
                        c.error = Some(format!("connecting: {e}"));
                        return c;
                    }
                };
                c.established_s = Some(crate::report::round(t(), 4));
                let port = conn.meta.local.port;
                c.port = Some(port);
                if upload {
                    c.first_s = Some(t());
                    while Instant::now() < deadline {
                        let send = network.send(data.clone(), conn);
                        match tokio::time::timeout_at(deadline.into(), send).await {
                            Ok(Ok(())) => c.bytes += data.len() as u64,
                            Ok(Err(e)) => {
                                c.error = Some(format!("sending: {e}"));
                                break;
                            }
                            Err(_) => break,
                        }
                    }
                    c.last_s = Some(t());
                    c.done = c.error.is_none();
                    return c;
                }
                let (tx, mut rx) = mpsc::channel::<Vec<u8>>(1);
                let early = {
                    let mut a = apps.borrow_mut();
                    a.channels.insert(port, tx);
                    a.early.remove(&port).unwrap_or_default()
                };
                for p in early {
                    receive(&mut c, t(), p.len() as u64);
                }
                while let Ok(Some(p)) = tokio::time::timeout_at(end.into(), rx.recv()).await {
                    receive(&mut c, t(), p.len() as u64);
                }
                c.done = true;
                c
            }
        })
        .collect();
    let mut conns = futures::future::join_all(conns).await;
    if upload {
        // Let the last segments reach the VM before the results.
        tokio::time::sleep_until((deadline + TAIL).into()).await;
    }
    let s = sniffer.borrow();
    for c in &mut conns {
        if let Some(port) = c.port {
            c.tcp = s
                .flow_with(VM_IP, port, PORT)
                .and_then(|f| serde_json::to_value(f).ok());
        }
    }
    drop(s);
    for h in tasks {
        h.abort();
    }
    *inbound.borrow_mut() = None;
    SideOut {
        conns,
        stats: json!({
            "stack": "ya-relay-stack 0.5.0 (smoltcp 0.8.1)",
            "path": stats.json(),
        }),
        error: None,
    }
}

/// The VM stand-in's device: frames from the network, frames to send.
pub(crate) struct VmDevice {
    pub(crate) rx: VecDeque<Vec<u8>>,
    pub(crate) tx: Vec<Vec<u8>>,
    caps: DeviceCapabilities,
    sniffer: Sniffer,
}

impl phy::Device for VmDevice {
    type RxToken<'a>
        = VmRx
    where
        Self: 'a;
    type TxToken<'a>
        = VmTx<'a>
    where
        Self: 'a;

    fn receive(&mut self, _now: SmolInstant) -> Option<(VmRx, VmTx<'_>)> {
        let frame = self.rx.pop_front()?;
        if let Some(ip) = ip_of(&frame) {
            self.sniffer.inbound(ip);
        }
        Some((
            VmRx(frame),
            VmTx {
                tx: &mut self.tx,
                sniffer: &mut self.sniffer,
            },
        ))
    }

    fn transmit(&mut self, _now: SmolInstant) -> Option<VmTx<'_>> {
        Some(VmTx {
            tx: &mut self.tx,
            sniffer: &mut self.sniffer,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        self.caps.clone()
    }
}

pub(crate) struct VmRx(Vec<u8>);

impl phy::RxToken for VmRx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

pub(crate) struct VmTx<'a> {
    tx: &'a mut Vec<Vec<u8>>,
    sniffer: &'a mut Sniffer,
}

impl phy::TxToken for VmTx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0u8; len];
        let r = f(&mut frame);
        if let Some(ip) = ip_of(&frame) {
            self.sniffer.outbound(ip);
        }
        self.tx.push(frame);
        r
    }
}

/// The VM of a run, waiting for its connections: the stand-in, or Linux's
/// TCP (`--vm kernel`).
pub enum VmEnd {
    StandIn(Box<Vm>),
    Kernel(crate::vmkernel::KernelVm),
}

impl VmEnd {
    /// Serves the run that starts at `clock` (`Vm::run`).
    pub async fn run(
        self,
        client: &Client,
        from: NodeId,
        inbound: &RefCell<Option<NetIn>>,
        run: Run,
    ) -> SideOut {
        match self {
            VmEnd::StandIn(vm) => vm.run(client, from, inbound, run).await,
            VmEnd::Kernel(vm) => vm.run(client, from, inbound, run).await,
        }
    }
}

/// A VM stand-in waiting for a run's connections.
pub struct Vm {
    pub(crate) iface: Interface,
    pub(crate) dev: VmDevice,
    pub(crate) sockets: SocketSet<'static>,
    pub(crate) handles: Vec<SocketHandle>,
    pub(crate) clock0: Instant,
}

pub(crate) fn smol_now(clock0: Instant, now: Instant) -> SmolInstant {
    SmolInstant::from_micros(now.saturating_duration_since(clock0).as_micros() as i64)
}

impl Vm {
    /// The VM's interface with an IP MTU of `ip_mtu` (smoltcp counts an
    /// Ethernet device's MTU with the header) and `connections` sockets
    /// listening on `PORT`.
    pub fn new(connections: usize, ip_mtu: usize) -> anyhow::Result<Self> {
        Self::at(VM_IP, 24, PORT, connections, ip_mtu)
    }

    /// The same at address `ip`/`prefix`, listening on `port`.
    pub(crate) fn at(
        ip: [u8; 4],
        prefix: u8,
        port: u16,
        connections: usize,
        ip_mtu: usize,
    ) -> anyhow::Result<Self> {
        let clock0 = Instant::now();
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = ip_mtu + ETHER_HEADER;
        let mut dev = VmDevice {
            rx: VecDeque::new(),
            tx: Vec::new(),
            caps,
            sniffer: Sniffer::new(TcpStack::V014),
        };
        let [a, b, c, d] = ip;
        let mac = smoltcp::wire::EthernetAddress([0xA0, 0x13, a, b, c, d]);
        let mut config = Config::new(smoltcp::wire::HardwareAddress::Ethernet(mac));
        config.random_seed = u64::from(std::process::id()) ^ 0x5DEE_CE66;
        let mut iface = Interface::new(config, &mut dev, smol_now(clock0, Instant::now()));
        iface.update_ip_addrs(|addrs| {
            addrs
                .push(smoltcp::wire::IpCidr::new(
                    smoltcp::wire::IpAddress::v4(a, b, c, d),
                    prefix,
                ))
                .expect("one address");
        });
        let mut sockets = SocketSet::new(Vec::new());
        let mut handles = Vec::new();
        for _ in 0..connections {
            let mut s = tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; VM_BUFFER]),
                tcp::SocketBuffer::new(vec![0; VM_BUFFER]),
            );
            s.set_congestion_control(CongestionControl::Cubic);
            s.set_nagle_enabled(false);
            s.set_ack_delay(Some(SmolDuration::from_millis(VM_ACK_DELAY_MS)));
            s.listen(port)
                .map_err(|e| anyhow::anyhow!("listening: {e}"))?;
            handles.push(sockets.add(s));
        }
        Ok(Self {
            iface,
            dev,
            sockets,
            handles,
            clock0,
        })
    }

    /// Serves the run that starts at `clock`: receives (upload) or sends
    /// (download) until `clock + duration` (receiving: `TAIL` more).
    pub async fn run(
        mut self,
        client: &Client,
        from: NodeId,
        inbound: &RefCell<Option<NetIn>>,
        run: Run,
    ) -> SideOut {
        let Run {
            upload,
            duration,
            chunk,
            clock,
            ..
        } = run;
        let stats = Rc::new(PathStats::default());
        let out = NetOut::new(client, from, stats.clone());
        let queue: Rc<RefCell<VecDeque<Vec<u8>>>> = Rc::default();
        let wake = Rc::new(Notify::new());
        let (q, wk) = (queue.clone(), wake.clone());
        let deliver: Deliver = Rc::new(move |frame| {
            q.borrow_mut().push_back(frame);
            wk.notify_one();
            futures::future::ready(()).boxed_local()
        });
        *inbound.borrow_mut() = Some(NetIn::new(stats.clone(), deliver));

        let deadline = clock + duration;
        let end = deadline + if upload { TAIL } else { Duration::ZERO };
        let t = |now: Instant| now.saturating_duration_since(clock).as_secs_f64();
        let data = vec![0u8; chunk];
        // By the requestor's port.
        let mut conns: HashMap<u16, ConnSide> = HashMap::new();
        let mut buf = vec![0u8; 1 << 16];
        let (mut polls, mut waits) = (0u64, 0u64);
        loop {
            let now = Instant::now();
            if now >= end {
                break;
            }
            let snow = smol_now(self.clock0, now);
            self.dev.rx.extend(queue.borrow_mut().drain(..));
            self.iface.poll(snow, &mut self.dev, &mut self.sockets);
            polls += 1;
            // The application.
            let mut moved = false;
            for h in &self.handles {
                let s = self.sockets.get_mut::<tcp::Socket>(*h);
                let Some(remote) = s.remote_endpoint() else {
                    continue;
                };
                let c = conns.entry(remote.port).or_insert_with(|| ConnSide {
                    index: usize::MAX,
                    port: Some(remote.port),
                    ..ConnSide::default()
                });
                if c.established_s.is_none() && s.may_send() {
                    c.established_s = Some(crate::report::round(t(now), 4));
                }
                if upload {
                    while s.can_recv() {
                        let n = s.recv_slice(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        receive(c, t(Instant::now()), n as u64);
                        moved = true;
                    }
                } else if now < deadline && s.may_send() {
                    c.first_s.get_or_insert(t(now));
                    while s.can_send() {
                        let n = s.send_slice(&data).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        c.bytes += n as u64;
                        moved = true;
                    }
                    c.last_s = Some(t(now));
                }
            }
            if moved {
                self.iface.poll(snow, &mut self.dev, &mut self.sockets);
            }
            for f in self.dev.tx.drain(..) {
                out.push(&f);
            }
            if !queue.borrow().is_empty() {
                tokio::task::yield_now().await;
                continue;
            }
            // Until a frame arrives, smoltcp's next timer, the end of
            // sending, or the end.
            let now = Instant::now();
            let mut until = end;
            if !upload && now < deadline {
                until = until.min(deadline);
            }
            if let Some(d) = self
                .iface
                .poll_delay(smol_now(self.clock0, now), &self.sockets)
            {
                until = until.min(now + Duration::from_micros(d.total_micros()));
            }
            waits += 1;
            tokio::select! {
                _ = wake.notified() => {}
                _ = tokio::time::sleep_until(until.into()) => {}
            }
        }
        *inbound.borrow_mut() = None;
        let mut conns: Vec<ConnSide> = conns.into_values().collect();
        conns.sort_by_key(|c| c.port);
        for c in &mut conns {
            if let Some(port) = c.port {
                c.tcp = self
                    .dev
                    .sniffer
                    .flow_with(REQUESTOR_IP, PORT, port)
                    .and_then(|f| serde_json::to_value(f).ok());
            }
            c.done = true;
        }
        SideOut {
            conns,
            stats: json!({
                "stack": "smoltcp 0.14.0, Cubic, 4 MiB buffers, Nagle off, delayed ACK 40 ms, own timers",
                "path": stats.json(),
                "polls": polls,
                "waits": waits,
            }),
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gsb_push_round_trips() {
        let data = vec![7u8; 1400];
        let m = gsb_push("0xabc", "/udp/net/0xdef/vpn/n/raw", "12345", &data);
        assert_eq!(gsb_data(&m), Some(&data[..]));
        let len = u32::from_be_bytes(m[..4].try_into().unwrap()) as usize;
        assert_eq!(m.len(), 4 + len);
        assert!(gsb_data(&m[..m.len() - 1]).is_none());
    }

    #[test]
    fn gsb_push_is_protobuf() {
        // Packet { call_request (6): { caller (1): "a", address (2): "b",
        // request_id (3): "1", data (4): [9], no_reply (5): true } }
        let m = gsb_push("a", "b", "1", &[9]);
        assert_eq!(
            m,
            [
                0, 0, 0, 16, 0x32, 14, 0x0a, 1, b'a', 0x12, 1, b'b', 0x1a, 1, b'1', 0x22, 1, 9,
                0x28, 1
            ]
        );
    }

    #[test]
    fn request_ids_have_53_bits() {
        let s = Cell::new(1);
        for _ in 0..100 {
            assert!(request_id(&s).parse::<u64>().unwrap() < 1 << 53);
        }
    }
}
