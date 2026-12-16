//! `sim`'s side of a kernel node (and `listen`'s, for the router carrier's
//! far end): the session with the node's agent, and the pump that moves IP
//! packets between the node's device and the carriers.
//!
//! The device is a TUN device (IP packets) or a TAP device (Ethernet
//! frames, a VM's interface). On a TAP device the pump takes the Ethernet
//! header off what the kernel sends and puts one on what it writes (to the
//! device's address, from `PEER_MAC`), and answers the kernel's address
//! resolution for the peers' addresses with `PEER_MAC`; any other frame is
//! counted (`not_ipv4`) and dropped.
//!
//! A packet the kernel sends goes to the peer owning its destination
//! address, on the lane of its ports (the run's plan; anything else on lane
//! 0), framed for the stream carriers as a smoltcp node's. With a carrier
//! that pushes back (stream, datagram), a packet that finds its link's
//! queue full is held and the device is not read until there is room: the
//! kernel's packets then wait in the device's queue (`txqueuelen` packets),
//! and the device drops what does not fit (a TUN device never stops its
//! queue, so the queue discipline holds nothing). That is back-pressure per
//! device, not per peer or lane as for a smoltcp node: one full lane stops
//! the node's other lanes too. With `stream-drop` the link's queue drops
//! instead.

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use bytes::{BufMut, Bytes, BytesMut};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{oneshot, watch},
};
use tokio_tun::TunQueue;

use super::proto::{FromAgent, Open, ToAgent, read_line, recv_fd, write_line};
use crate::{
    carrier::{NodeShared, PairLink},
    link::Sniffer,
    router::{ConnOutcome, LaneOutcome, Meter, NodeOutcome, NodePlan},
    scenario::TcpStack,
    spec::Cc,
};

/// The namespace (and device) of node `i`.
pub fn namespace(i: usize) -> String {
    format!("gp2pk{i}")
}

/// The Ethernet address the pump answers for every peer on a TAP device
/// (locally administered).
const PEER_MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
const ETHER_HEADER: usize = 14;

/// An agent ready for the run: the plan is in, the device open.
pub struct Session {
    node: usize,
    tun: TunQueue,
    /// A TAP device: its Ethernet address.
    tap: Option<[u8; 6]>,
    lines: Lines<BufReader<OwnedReadHalf>>,
    wr: OwnedWriteHalf,
    open: Open,
    ready: Value,
    /// The agent's socket.
    path: PathBuf,
}

impl Session {
    /// Hands node `node`'s plan to its agent (`$GP2PK_DIR/gp2pk<node>.sock`)
    /// and takes the TUN device it opens.
    pub async fn open(node: usize, plan: &NodePlan, sample: Duration) -> anyhow::Result<Session> {
        let dir = PathBuf::from(std::env::var_os("GP2PK_DIR").context(
            "a kernel node needs GP2PK_DIR, the directory of the agents of kernel-netns.sh",
        )?);
        let path = dir.join(format!("{}.sock", namespace(node)));
        Self::open_at(&path, node, plan, sample)
            .await
            .with_context(|| format!("(kernel-netns.sh up {} --bin ...)", node + 1))
    }

    /// The same with the agent's socket at `path` (`listen --kernel-agent`).
    pub async fn open_at(
        path: &Path,
        node: usize,
        plan: &NodePlan,
        sample: Duration,
    ) -> anyhow::Result<Session> {
        let ns = path.display();
        let s = UnixStream::connect(path)
            .await
            .with_context(|| format!("no agent at {}", path.display()))?;
        let (rd, mut wr) = s.into_split();
        let open = Open {
            node,
            addr: plan.addr,
            mtu: plan.mtu,
            conns: plan.conns.clone(),
            verify: plan.verify,
            stall: plan.stall,
            cc: match plan.tcp.cc {
                Cc::None => None,
                Cc::Reno => Some("reno".into()),
                Cc::Cubic => Some("cubic".into()),
            },
            nodelay: !plan.tcp.nagle,
            sample,
            mss_clamp: None,
            accept_any: false,
        };
        write_line(&mut wr, &ToAgent::Open(Box::new(open.clone()))).await?;
        // The device comes first, alone (or the news that it does not).
        let fd = recv_fd(wr.as_ref()).await?;
        let mut lines = BufReader::new(rd).lines();
        let ready = match read_line(&mut lines).await? {
            Some(FromAgent::Ready(v)) => v,
            Some(FromAgent::Failed(e)) => bail!("the agent of {ns}: {e}"),
            _ => bail!("the agent of {ns} did not answer"),
        };
        let fd = fd.with_context(|| format!("the agent of {ns} sent no device"))?;
        let tun = TunQueue::new(fd).context("the device's descriptor")?;
        let tap = match ready["tap"].as_bool() {
            Some(true) => Some(
                ready["mac"]
                    .as_str()
                    .and_then(parse_mac)
                    .context("the agent gave no Ethernet address of its TAP device")?,
            ),
            _ => None,
        };
        Ok(Session {
            node,
            tun,
            tap,
            lines,
            wr,
            open,
            ready,
            path: path.to_path_buf(),
        })
    }
}

/// `aa:bb:cc:dd:ee:ff`.
fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut m = [0u8; 6];
    let mut parts = s.split(':');
    for b in &mut m {
        *b = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(m)
}

/// The pump's counters.
#[derive(Debug, Default, Clone, serde::Serialize)]
struct PumpStats {
    /// Packets read from the device and written to it.
    packets_from_kernel: u64,
    bytes_from_kernel: u64,
    packets_to_kernel: u64,
    bytes_to_kernel: u64,
    /// Not IPv4, or to an address no node has.
    unroutable: u64,
    /// A TAP device: the kernel's address resolution answered, and frames
    /// that were neither IPv4 nor such a request.
    #[serde(skip_serializing_if = "Option::is_none")]
    arp_replies: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    not_ipv4: Option<u64>,
    /// Times a packet found its link's queue full and the device was not
    /// read until there was room, and the time that took in all, and the
    /// longest.
    held: u64,
    held_s: f64,
    held_max_ms: f64,
    /// Packets dropped by a full queue (stream-drop).
    dropped: u64,
    write_errors: u64,
}

/// Runs a kernel node until `stop`: the pump here, the workload in the
/// agent.
pub async fn run_node(
    session: Session,
    node: Arc<NodeShared>,
    plan: NodePlan,
    t0: Instant,
    meter: Meter,
    stop: watch::Receiver<bool>,
    done: oneshot::Sender<()>,
) -> NodeOutcome {
    let Session {
        node: index,
        tun,
        tap,
        mut lines,
        mut wr,
        open,
        ready,
        path,
    } = session;
    let mut out = NodeOutcome::default();
    let in_us = t0
        .saturating_duration_since(Instant::now())
        .as_micros()
        .try_into()
        .unwrap_or(0);
    if let Err(e) = write_line(&mut wr, &ToAgent::Start { in_us }).await {
        out.error = Some(format!("the agent: {e:#}"));
        return out;
    }

    // The agent's messages: progress into the meter, `Done`, the result.
    let slots: Vec<usize> = open.conns.iter().map(|c| c.slot).collect();
    let (result_tx, result_rx) = oneshot::channel();
    let reader = tokio::spawn(async move {
        let mut done = Some(done);
        loop {
            match read_line::<FromAgent>(&mut lines).await {
                Ok(Some(FromAgent::Progress(v))) => {
                    for (i, bytes) in v {
                        if let Some(m) = slots.get(i).and_then(|s| meter.get(*s)) {
                            m.store(bytes, Ordering::Relaxed);
                        }
                    }
                }
                Ok(Some(FromAgent::Done)) => {
                    if let Some(d) = done.take() {
                        let _ = d.send(());
                    }
                }
                Ok(Some(FromAgent::Result { conns, report })) => {
                    let _ = result_tx.send(Ok((conns, report)));
                    return;
                }
                Ok(Some(FromAgent::Failed(e))) => {
                    let _ = result_tx.send(Err(e));
                    return;
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    let _ = result_tx.send(Err("the agent closed the session".into()));
                    return;
                }
                Err(e) => {
                    let _ = result_tx.send(Err(format!("{e:#}")));
                    return;
                }
            }
        }
    });

    let clock = Instant::now();
    let mut pump = Pump::new(&node, &plan, tun, tap);
    let waited = pump.run(stop).await;
    out.idle_s = waited.as_secs_f64();
    out.busy_s = clock.elapsed().saturating_sub(waited).as_secs_f64();

    let _ = write_line(&mut wr, &ToAgent::Stop).await;
    let result = match tokio::time::timeout(Duration::from_secs(20), result_rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Err("the agent's reader ended".into()),
        Err(_) => Err("no result from the agent within 20 s".into()),
    };
    reader.abort();
    let (conns, report) = match result {
        Ok(r) => r,
        Err(e) => {
            out.error = Some(format!("the agent at {}: {e}", path.display()));
            (
                open.conns
                    .iter()
                    .map(|c| ConnOutcome {
                        slot: c.slot,
                        transfer: c.transfer,
                        index: c.index,
                        client: c.client,
                        error: Some("no result from the agent".into()),
                        ..ConnOutcome::default()
                    })
                    .collect(),
                Value::Null,
            )
        }
    };
    out.conns = conns;
    for (c, p) in out.conns.iter_mut().zip(&open.conns) {
        c.tcp = pump
            .sniffer
            .flow_with(p.peer_addr.octets(), p.local_port, p.remote_port);
    }
    out.lanes = pump.lanes.into_values().collect();
    out.kernel = Some(json!({
        "node": index,
        // The socket's name (kernel-netns.sh's: the namespace's).
        "agent_socket": path.file_name().map(|d| d.to_string_lossy().into_owned()),
        "ready": ready,
        "pump": pump.stats,
        "agent": report,
    }));
    out
}

enum Ev {
    Stop,
    Nothing,
    Packet(usize),
}

struct Pump {
    node: Arc<NodeShared>,
    tun: TunQueue,
    /// A TAP device: its address, and a frame being built.
    tap: Option<([u8; 6], Vec<u8>)>,
    /// Node of each address.
    routes: HashMap<Ipv4Addr, usize>,
    /// Lane by (peer address, local port, remote port).
    lane_of: HashMap<(Ipv4Addr, u16, u16), u32>,
    links: HashMap<(usize, u32), Arc<PairLink>>,
    links_seen: u64,
    framed: bool,
    backpressure: bool,
    /// A packet whose link was full, framed.
    held: Option<(Arc<PairLink>, Bytes, Instant)>,
    sniffer: Sniffer,
    lanes: HashMap<(usize, u32), LaneOutcome>,
    stats: PumpStats,
    buf: Vec<u8>,
}

impl Pump {
    fn new(node: &Arc<NodeShared>, plan: &NodePlan, tun: TunQueue, tap: Option<[u8; 6]>) -> Self {
        let mut routes = HashMap::new();
        let mut lane_of = HashMap::new();
        for c in &plan.conns {
            routes.insert(c.peer_addr, c.peer);
            lane_of.insert((c.peer_addr, c.local_port, c.remote_port), c.lane);
        }
        let stats = PumpStats {
            arp_replies: tap.map(|_| 0),
            not_ipv4: tap.map(|_| 0),
            ..PumpStats::default()
        };
        Pump {
            node: node.clone(),
            tun,
            tap: tap.map(|m| (m, Vec::with_capacity(65536 + ETHER_HEADER))),
            routes,
            lane_of,
            links: HashMap::new(),
            links_seen: u64::MAX,
            framed: !node.kind.is_datagram(),
            backpressure: node.kind.backpressure(),
            held: None,
            sniffer: Sniffer::new(TcpStack::Kernel),
            lanes: HashMap::new(),
            stats,
            buf: vec![0u8; 65536 + 4],
        }
    }

    fn lane_stats(&mut self, peer: usize, lane: u32) -> &mut LaneOutcome {
        self.lanes.entry((peer, lane)).or_insert(LaneOutcome {
            peer,
            lane,
            ..LaneOutcome::default()
        })
    }

    /// Moves packets until `stop`; returns the time spent waiting.
    async fn run(&mut self, mut stop: watch::Receiver<bool>) -> Duration {
        let mut waited = Duration::ZERO;
        loop {
            tokio::task::coop::consume_budget().await;
            let mut progress = self.inbound().await;
            progress |= self.outbound();
            if *stop.borrow() {
                break;
            }
            if progress {
                continue;
            }
            let w = Instant::now();
            let read = self.held.is_none();
            let mut buf = std::mem::take(&mut self.buf);
            let ev = tokio::select! {
                r = stop.changed() => if r.is_err() { Ev::Stop } else { Ev::Nothing },
                _ = self.node.wake.notified() => Ev::Nothing,
                r = self.tun.recv(&mut buf), if read => match r {
                    Ok(p) => Ev::Packet(p.len()),
                    Err(e) => {
                        tracing::debug!("reading the TUN device: {e}");
                        Ev::Nothing
                    }
                },
            };
            waited += w.elapsed();
            if let Ev::Packet(n) = ev {
                self.route(&buf[..n]);
            }
            self.buf = buf;
            if let Ev::Stop = ev {
                break;
            }
        }
        if let Some((_, _, since)) = self.held.take() {
            self.count_held(since);
        }
        waited
    }

    fn refresh_links(&mut self) {
        let v = self.node.links_version.load(Ordering::Acquire);
        if v != self.links_seen {
            self.links_seen = v;
            for l in self.node.links() {
                self.links.entry((l.peer, l.lane)).or_insert(l);
            }
        }
    }

    /// Packets from the carriers into the device (and the device's answers
    /// out of it in between).
    async fn inbound(&mut self) -> bool {
        self.refresh_links();
        let mut any = false;
        let links: Vec<Arc<PairLink>> = self.links.values().cloned().collect();
        let mut got = Vec::new();
        for l in links {
            got.clear();
            let (n, b) = l.inq.take_all(&mut got);
            if n == 0 {
                continue;
            }
            any = true;
            self.sniffer.set_now(Instant::now());
            for (k, p) in got.iter().enumerate() {
                // What the kernel sends in answer (an ACK can release a
                // burst of segments) is taken out of the device between
                // the packets written, as a network card's transmit queue
                // is drained while packets arrive, so that only a held
                // packet (back-pressure) lets the device's queue fill.
                if k % 4 == 3 {
                    self.outbound();
                }
                self.sniffer.inbound(p);
                let frame = framed(&mut self.tap, p);
                let r = match self.tun.try_send(frame) {
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        self.tun.send(frame).await
                    }
                    r => r,
                };
                if r.is_err() {
                    self.stats.write_errors += 1;
                }
            }
            self.stats.packets_to_kernel += n as u64;
            self.stats.bytes_to_kernel += b as u64;
            let ls = self.lane_stats(l.peer, l.lane);
            ls.packets_in += n as u64;
            ls.bytes_in += b as u64;
            l.inq.release(n, b);
        }
        any
    }

    fn count_held(&mut self, since: Instant) {
        let d = since.elapsed().as_secs_f64();
        self.stats.held_s += d;
        self.stats.held_max_ms = self.stats.held_max_ms.max(d * 1e3);
    }

    /// Packets from the device to the carriers, until the device is empty
    /// or a link is full.
    fn outbound(&mut self) -> bool {
        let mut any = false;
        if let Some((l, p, since)) = self.held.take() {
            if !l.out.has_room(0, 0) {
                l.out.want_room();
                if !l.out.has_room(0, 0) {
                    self.held = Some((l, p, since));
                    return false;
                }
            }
            self.count_held(since);
            l.out.push([p], false);
            any = true;
        }
        let mut buf = std::mem::take(&mut self.buf);
        for _ in 0..1024 {
            let n = match self.tun.try_recv(&mut buf) {
                Ok(p) => p.len(),
                Err(_) => break,
            };
            any = true;
            self.route(&buf[..n]);
            if self.held.is_some() {
                break;
            }
        }
        self.buf = buf;
        any
    }

    /// One packet (or frame) the kernel sent: to its peer's link (held if
    /// full).
    fn route(&mut self, p: &[u8]) {
        self.stats.packets_from_kernel += 1;
        self.stats.bytes_from_kernel += p.len() as u64;
        let p = if self.tap.is_none() {
            p
        } else {
            match p.get(12..14) {
                Some([0x08, 0x00]) => &p[ETHER_HEADER..],
                Some([0x08, 0x06]) => {
                    self.answer_arp(p);
                    return;
                }
                _ => {
                    *self.stats.not_ipv4.get_or_insert(0) += 1;
                    return;
                }
            }
        };
        if p.len() < 20 || p[0] >> 4 != 4 {
            self.stats.unroutable += 1;
            return;
        }
        let dst = Ipv4Addr::new(p[16], p[17], p[18], p[19]);
        let Some(&peer) = self.routes.get(&dst) else {
            self.stats.unroutable += 1;
            return;
        };
        let ihl = usize::from(p[0] & 0x0f) * 4;
        let lane = if p[9] == 6 && p.len() >= ihl + 4 {
            let sport = u16::from_be_bytes([p[ihl], p[ihl + 1]]);
            let dport = u16::from_be_bytes([p[ihl + 2], p[ihl + 3]]);
            self.lane_of.get(&(dst, sport, dport)).copied().unwrap_or(0)
        } else {
            0
        };
        self.sniffer.set_now(Instant::now());
        self.sniffer.outbound(p);
        let node = self.node.clone();
        let link = self
            .links
            .entry((peer, lane))
            .or_insert_with(|| node.ensure_link(peer, lane, true))
            .clone();
        let mut b = BytesMut::with_capacity(p.len() + 4);
        if self.framed {
            b.put_u32(p.len() as u32);
        }
        b.extend_from_slice(p);
        let b = b.freeze();
        let backpressure = self.backpressure;
        let ls = self.lane_stats(peer, lane);
        ls.packets_out += 1;
        ls.bytes_out += p.len() as u64;
        if backpressure && !link.out.has_room(0, 0) {
            link.out.want_room();
            if !link.out.has_room(0, 0) {
                ls.tx_refused += 1;
                self.stats.held += 1;
                self.held = Some((link, b, Instant::now()));
                return;
            }
        }
        let dropped = link.out.push([b], !backpressure) as u64;
        self.lane_stats(peer, lane).dropped += dropped;
        self.stats.dropped += dropped;
    }

    /// The kernel asks for a peer's Ethernet address: `PEER_MAC`. Anything
    /// else in ARP counts as `not_ipv4`.
    fn answer_arp(&mut self, f: &[u8]) {
        match arp_reply(f, |ip| self.routes.contains_key(&ip)) {
            Some(r) => {
                if self.tun.try_send(&r).is_err() {
                    self.stats.write_errors += 1;
                }
                *self.stats.arp_replies.get_or_insert(0) += 1;
            }
            None => *self.stats.not_ipv4.get_or_insert(0) += 1,
        }
    }
}

/// `p` as the device takes it: on a TAP device behind an Ethernet header to
/// the device, from `PEER_MAC`.
fn framed<'a>(tap: &'a mut Option<([u8; 6], Vec<u8>)>, p: &'a [u8]) -> &'a [u8] {
    match tap {
        None => p,
        Some((mac, buf)) => {
            buf.clear();
            buf.extend_from_slice(mac);
            buf.extend_from_slice(&PEER_MAC);
            buf.extend_from_slice(&[0x08, 0x00]);
            buf.extend_from_slice(p);
            buf
        }
    }
}

/// The reply to an Ethernet frame `f` with an ARP request for an IPv4
/// address `ours` accepts: that address is at `PEER_MAC`.
fn arp_reply(f: &[u8], ours: impl Fn(Ipv4Addr) -> bool) -> Option<Vec<u8>> {
    let a = f.get(ETHER_HEADER..ETHER_HEADER + 28)?;
    // Ethernet, IPv4, 6 and 4 bytes of address, a request.
    if a[..8] != [0, 1, 8, 0, 6, 4, 0, 1] {
        return None;
    }
    let (sha, spa, tpa) = (&a[8..14], &a[14..18], &a[24..28]);
    if !ours(Ipv4Addr::new(tpa[0], tpa[1], tpa[2], tpa[3])) {
        return None;
    }
    let mut r = Vec::with_capacity(ETHER_HEADER + 28);
    r.extend_from_slice(sha);
    r.extend_from_slice(&PEER_MAC);
    r.extend_from_slice(&[0x08, 0x06, 0, 1, 8, 0, 6, 4, 0, 2]);
    r.extend_from_slice(&PEER_MAC);
    r.extend_from_slice(tpa);
    r.extend_from_slice(sha);
    r.extend_from_slice(spa);
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macs_parse() {
        assert_eq!(parse_mac("02:00:0a:ff:00:01"), Some([2, 0, 10, 255, 0, 1]));
        assert_eq!(parse_mac("02:00:0a:ff:00"), None);
        assert_eq!(parse_mac("02:00:0a:ff:00:01:02"), None);
    }

    #[test]
    fn frames_carry_ipv4_to_the_device() {
        let mut tap = Some(([2, 0, 0, 0, 0, 9], Vec::new()));
        let f = framed(&mut tap, &[0x45, 0, 0, 20]).to_vec();
        assert_eq!(&f[..6], &[2, 0, 0, 0, 0, 9]);
        assert_eq!(&f[6..12], &PEER_MAC);
        assert_eq!(&f[12..], &[0x08, 0x00, 0x45, 0, 0, 20]);
        assert_eq!(framed(&mut None, &[1, 2]), &[1, 2]);
    }

    #[test]
    fn arp_requests_for_peers_are_answered() {
        let kernel = [2, 0, 0, 0, 0, 9];
        let mut req = vec![0xff; 6];
        req.extend_from_slice(&kernel);
        req.extend_from_slice(&[0x08, 0x06, 0, 1, 8, 0, 6, 4, 0, 1]);
        req.extend_from_slice(&kernel);
        req.extend_from_slice(&[10, 99, 0, 2]);
        req.extend_from_slice(&[0; 6]);
        req.extend_from_slice(&[10, 99, 0, 1]);
        let peer = |ip: Ipv4Addr| ip == Ipv4Addr::new(10, 99, 0, 1);
        let r = arp_reply(&req, peer).unwrap();
        assert_eq!(&r[..6], &kernel);
        assert_eq!(&r[6..12], &PEER_MAC);
        assert_eq!(&r[12..22], &[0x08, 0x06, 0, 1, 8, 0, 6, 4, 0, 2]);
        assert_eq!(&r[22..28], &PEER_MAC);
        assert_eq!(&r[28..32], &[10, 99, 0, 1]);
        assert_eq!(&r[32..38], &kernel);
        assert_eq!(&r[38..42], &[10, 99, 0, 2]);
        // Not a peer's address, or not a request: no answer.
        assert!(arp_reply(&req, |_| false).is_none());
        req[21] = 2;
        assert!(arp_reply(&req, peer).is_none());
    }
}
