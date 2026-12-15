//! A `sim` node on smoltcp 0.8.1 (`ya-smoltcp` 0.1.0, the fork yagna's VPN
//! links), for `tcp.stack = "0.8.1"`.
//!
//! smoltcp 0.8.1's `Interface` owns its device and its sockets, and has one
//! `poll` that takes in every packet the device offers and then sends what
//! the sockets have. The node therefore has one interface per peer and
//! lane, each owning that lane's device side (`LaneIo`), a sniffer and the
//! lane's sockets: back-pressure stays per peer, as with 0.14's socket set
//! per lane.
//!
//! The loop of `router.rs` drives both versions the same way. The ingress
//! step polls with a device that hands out the packets and the reply token
//! that comes with each, and refuses every other transmit token, so the
//! sockets send nothing else yet (smoltcp 0.8.1 changes a socket's state
//! only after its packet was taken; a retransmission timer that expired
//! rewinds the socket here instead of in the egress step of the same
//! round). After the workload, the egress step polls with the device
//! taking packets while the carrier has room.
//!
//! smoltcp 0.8.1 hands the received packet to the stack as `&mut [u8]`, so
//! each one is copied once (0.14 reads it in place).

use std::time::{Duration, Instant};

use bytes::Bytes;
use smoltcp_081::{
    Error as Error081,
    iface::{Interface, InterfaceBuilder, SocketHandle},
    phy::{self, ChecksumCapabilities, DeviceCapabilities, Medium},
    socket::{TcpSocket, TcpSocketBuffer, TcpState as State081},
    time::{Duration as Duration081, Instant as Instant081},
    wire::{IpAddress, IpCidr, Ipv4Address as Ipv4Address081},
};

use crate::{
    link::{FlowGlance, FlowStats, Sniffer},
    residency::{self, Regions},
    router::{LaneIo, NodePlan, NodeStack, TcpOps, TcpState},
    scenario::{Tcp, TcpStack},
    spec::Cc,
};

/// A node on smoltcp 0.8.1: the settings of new interfaces and sockets.
pub(crate) struct Smol081 {
    caps: DeviceCapabilities,
    addr: Ipv4Address081,
    seed: u64,
    lanes: u64,
    clock: Instant,
    /// The time of this round, for the sniffers.
    now: Instant,
    tcp: Tcp,
    /// The sniffers look at no packet (`run.sniffer = false`).
    sniffer_off: bool,
    /// Errors `poll` returned (smoltcp 0.8.1 reports a packet it could not
    /// send as an error of the whole poll), and the first one.
    errors: u64,
    first_error: Option<String>,
    regions: Regions,
}

/// A lane: an interface with its device and sockets.
pub(crate) struct Lane081 {
    iface: Interface<'static, Device081>,
}

/// The device of one lane.
pub(crate) struct Device081 {
    caps: DeviceCapabilities,
    io: LaneIo,
    sniffer: Sniffer,
    /// Refuse transmit tokens (the ingress step).
    ingress_only: bool,
}

impl<'a> phy::Device<'a> for Device081 {
    type RxToken = RxToken;
    type TxToken = TxToken<'a>;

    fn receive(&'a mut self) -> Option<(RxToken, TxToken<'a>)> {
        let packet = self.io.take_packet(&mut self.sniffer)?;
        // A reply to a received packet is always allowed (as with 0.14).
        Some((
            RxToken(packet),
            TxToken {
                io: &mut self.io,
                sniffer: &mut self.sniffer,
            },
        ))
    }

    fn transmit(&'a mut self) -> Option<TxToken<'a>> {
        if self.ingress_only || !self.io.may_transmit() {
            return None;
        }
        Some(TxToken {
            io: &mut self.io,
            sniffer: &mut self.sniffer,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        self.caps.clone()
    }
}

pub(crate) struct RxToken(Bytes);

impl phy::RxToken for RxToken {
    fn consume<R, F>(self, _timestamp: Instant081, f: F) -> smoltcp_081::Result<R>
    where
        F: FnOnce(&mut [u8]) -> smoltcp_081::Result<R>,
    {
        let mut packet = self.0.to_vec();
        f(&mut packet)
    }
}

pub(crate) struct TxToken<'a> {
    io: &'a mut LaneIo,
    sniffer: &'a mut Sniffer,
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F>(self, _timestamp: Instant081, len: usize, f: F) -> smoltcp_081::Result<R>
    where
        F: FnOnce(&mut [u8]) -> smoltcp_081::Result<R>,
    {
        self.io.put_packet(len, self.sniffer, f)
    }
}

fn smol_now(clock: Instant, now: Instant) -> Instant081 {
    Instant081::from_micros(now.saturating_duration_since(clock).as_micros() as i64)
}

impl Smol081 {
    pub(crate) fn new(plan: &NodePlan, clock: Instant) -> Self {
        // `Tcp::check` refuses what 0.8.1 does not have.
        debug_assert!(plan.tcp.cc == Cc::None);
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = plan.mtu;
        if !plan.tcp.checksums {
            caps.checksum = ChecksumCapabilities::ignored();
        }
        Self {
            caps,
            addr: Ipv4Address081(plan.addr.octets()),
            seed: plan.seed,
            lanes: 0,
            clock,
            now: clock,
            tcp: plan.tcp.clone(),
            sniffer_off: !plan.sniffer,
            errors: 0,
            first_error: None,
            regions: plan.regions.clone(),
        }
    }

    fn new_socket(&self, (rx, tx): (usize, usize)) -> TcpSocket<'static> {
        let t = &self.tcp;
        let rxb = vec![0; rx];
        let txb = vec![0; tx];
        self.regions
            .lock()
            .expect("poisoned")
            .extend([residency::region(&rxb), residency::region(&txb)]);
        let mut s = TcpSocket::new(TcpSocketBuffer::new(rxb), TcpSocketBuffer::new(txb));
        s.set_nagle_enabled(t.nagle);
        s.set_ack_delay(
            t.ack_delay()
                .unwrap_or(Some(Duration::from_millis(10)))
                .map(|d| Duration081::from_micros(d.as_micros() as u64)),
        );
        s
    }

    /// Polls until smoltcp has nothing more to do or reports no error.
    fn poll(&mut self, lane: &mut Lane081, now: Instant) {
        // A poll that fails stops at the failing packet; the next one goes
        // on from there.
        for _ in 0..64 {
            match lane.iface.poll(smol_now(self.clock, now)) {
                Ok(_) => return,
                // Nothing to send, or the device refused.
                Err(Error081::Exhausted) => return,
                Err(e) => {
                    self.errors += 1;
                    self.first_error.get_or_insert_with(|| e.to_string());
                }
            }
        }
    }
}

impl NodeStack for Smol081 {
    type Lane = Lane081;
    type Handle = SocketHandle;
    type Socket = TcpSocket<'static>;

    fn new_lane(&mut self, io: LaneIo) -> Lane081 {
        let dev = Device081 {
            caps: self.caps.clone(),
            io,
            sniffer: Sniffer::new(TcpStack::V081).switched_off(self.sniffer_off),
            ingress_only: false,
        };
        // A seed of its own per interface (0.8.1 draws initial sequence
        // numbers from it).
        self.lanes += 1;
        let seed = self
            .seed
            .wrapping_add(self.lanes.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let iface = InterfaceBuilder::new(dev, vec![])
            .random_seed(seed)
            .ip_addrs(vec![IpCidr::new(IpAddress::Ipv4(self.addr), 16)])
            .finalize();
        Lane081 { iface }
    }

    fn io(lane: &mut Lane081) -> &mut LaneIo {
        &mut lane.iface.device_mut().io
    }

    fn has_sockets(lane: &Lane081) -> bool {
        lane.iface.sockets().next().is_some()
    }

    fn begin(&mut self, now: Instant) {
        self.now = now;
    }

    fn ingress(&mut self, lane: &mut Lane081, now: Instant) {
        let dev = lane.iface.device_mut();
        dev.sniffer.set_now(self.now);
        dev.ingress_only = true;
        self.poll(lane, now);
        lane.iface.device_mut().ingress_only = false;
    }

    fn egress(&mut self, lane: &mut Lane081) {
        lane.iface.device_mut().sniffer.set_now(self.now);
        self.poll(lane, Instant::now());
    }

    fn poll_delay(&mut self, lane: &mut Lane081, now: Instant) -> Option<Duration> {
        lane.iface
            .poll_delay(smol_now(self.clock, now))
            .map(|d| Duration::from_micros(d.total_micros()))
    }

    fn listen(
        &mut self,
        lane: &mut Lane081,
        port: u16,
        buffers: (usize, usize),
    ) -> (SocketHandle, Result<(), String>) {
        let mut s = self.new_socket(buffers);
        let r = s.listen(port).map_err(|e| e.to_string());
        (lane.iface.add_socket(s), r)
    }

    fn connect(
        &mut self,
        lane: &mut Lane081,
        peer: std::net::Ipv4Addr,
        remote_port: u16,
        local_port: u16,
        buffers: (usize, usize),
    ) -> Result<SocketHandle, String> {
        // 0.8.1 connects a socket that is in the interface.
        let handle = lane.iface.add_socket(self.new_socket(buffers));
        let (s, cx) = lane.iface.get_socket_and_context::<TcpSocket>(handle);
        let peer = IpAddress::Ipv4(Ipv4Address081(peer.octets()));
        if let Err(e) = s.connect(cx, (peer, remote_port), local_port) {
            lane.iface.remove_socket(handle);
            return Err(e.to_string());
        }
        Ok(handle)
    }

    fn socket(lane: &mut Lane081, handle: SocketHandle) -> &mut TcpSocket<'static> {
        lane.iface.get_socket::<TcpSocket>(handle)
    }

    fn regions(&self) -> &Regions {
        &self.regions
    }

    fn flow(&self, lane: &Lane081, peer: [u8; 4], local: u16, remote: u16) -> Option<FlowStats> {
        lane.iface.device().sniffer.flow_with(peer, local, remote)
    }

    fn glance(&self, lane: &Lane081, peer: [u8; 4], local: u16, remote: u16) -> Option<FlowGlance> {
        lane.iface.device().sniffer.glance(peer, local, remote)
    }

    fn error(&self) -> Option<String> {
        self.first_error.as_ref().map(|e| {
            format!(
                "smoltcp 0.8.1 poll failed {} times, first: {e}",
                self.errors
            )
        })
    }
}

impl TcpOps for TcpSocket<'static> {
    fn state(&self) -> TcpState {
        match TcpSocket::state(self) {
            State081::Closed => TcpState::Closed,
            State081::Established => TcpState::Established,
            State081::CloseWait => TcpState::CloseWait,
            State081::FinWait2 => TcpState::FinWait2,
            State081::TimeWait => TcpState::TimeWait,
            State081::Listen => TcpState::Listen,
            _ => TcpState::Other,
        }
    }

    fn remote_port(&self) -> Option<u16> {
        let e = TcpSocket::remote_endpoint(self);
        e.is_specified().then_some(e.port)
    }

    fn close(&mut self) {
        TcpSocket::close(self)
    }

    fn can_send(&self) -> bool {
        TcpSocket::can_send(self)
    }

    fn can_recv(&self) -> bool {
        TcpSocket::can_recv(self)
    }

    fn may_recv(&self) -> bool {
        TcpSocket::may_recv(self)
    }

    fn send_room(&self) -> usize {
        self.send_capacity() - self.send_queue()
    }

    fn queues(&self) -> (usize, usize) {
        (self.send_queue(), self.recv_queue())
    }

    fn send_with(&mut self, f: impl FnOnce(&mut [u8]) -> usize) -> usize {
        TcpSocket::send(self, |buf| {
            let n = f(buf);
            (n, n)
        })
        .unwrap_or(0)
    }

    fn send_slice(&mut self, data: &[u8]) -> usize {
        TcpSocket::send_slice(self, data).unwrap_or(0)
    }

    fn recv_with<R>(&mut self, f: impl FnOnce(&mut [u8]) -> (usize, R)) -> Option<R> {
        TcpSocket::recv(self, f).ok()
    }
}
