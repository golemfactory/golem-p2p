//! golem-p2p's custom transport over the simulator: each endpoint owns one
//! [`gns::UdpSocket`] on its host, and a [`Registry`] shared by all
//! endpoints of the process maps endpoint IDs to their socket addresses.
//!
//! The custom address of an endpoint is its simulated socket address
//! (`TRANSPORT_ID` and 6 bytes for IPv4, 18 for IPv6), so sending and
//! receiving need no table lookup: only dialing consults the registry, to
//! turn the endpoint ID of a record into an address.
//!
//! Copies: a transmit is copied once into the simulator (it holds the
//! datagrams while they are queued and in flight, and iroh's buffer is only
//! borrowed); its segments are slices of that one copy. A received datagram
//! is copied once, from the simulator into iroh's receive buffer, as a
//! kernel socket does.

use std::{
    collections::HashMap,
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroUsize,
    sync::{Arc, RwLock, Weak},
    task::{Context, Poll},
};

use gns::{Network, UdpSocket};
use golem_p2p::{
    CustomTransportProvider,
    iroh::{
        EndpointId, TransportAddr,
        endpoint::transports::{CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit},
    },
};
use iroh_base::CustomAddr;

/// Custom transport ID of the simulator's sockets ("GNS").
pub const TRANSPORT_ID: u64 = 0x47_4e_53;

/// The custom address of a simulated socket address.
pub fn custom_addr(addr: SocketAddr) -> CustomAddr {
    let mut data = [0u8; 18];
    let n = match addr.ip() {
        IpAddr::V4(ip) => {
            data[..4].copy_from_slice(&ip.octets());
            4
        }
        IpAddr::V6(ip) => {
            data[..16].copy_from_slice(&ip.octets());
            16
        }
    };
    data[n..n + 2].copy_from_slice(&addr.port().to_be_bytes());
    CustomAddr::from_parts(TRANSPORT_ID, &data[..n + 2])
}

/// The simulated socket address of a custom address of this transport.
pub fn socket_addr(addr: &CustomAddr) -> Option<SocketAddr> {
    if addr.id() != TRANSPORT_ID {
        return None;
    }
    let d = addr.data();
    let (ip, port) = match d.len() {
        6 => (
            IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&d[..4]).ok()?)),
            &d[4..],
        ),
        18 => (
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&d[..16]).ok()?)),
            &d[16..],
        ),
        _ => return None,
    };
    Some(SocketAddr::new(ip, u16::from_be_bytes([port[0], port[1]])))
}

/// Endpoint ID to simulated socket address, for every endpoint bound on the
/// simulator in this process. Clones share the table.
#[derive(Debug, Clone, Default)]
pub struct Registry(Arc<RwLock<HashMap<EndpointId, SocketAddr>>>);

impl Registry {
    /// The address of `endpoint`, if it is bound.
    pub fn get(&self, endpoint: &EndpointId) -> Option<SocketAddr> {
        self.0.read().expect("poisoned").get(endpoint).copied()
    }

    /// Number of bound endpoints.
    pub fn len(&self) -> usize {
        self.0.read().expect("poisoned").len()
    }

    /// `true` if no endpoint is bound.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn insert(&self, endpoint: EndpointId, addr: SocketAddr) {
        self.0.write().expect("poisoned").insert(endpoint, addr);
    }

    /// Removes `endpoint` if it is still registered at `addr`.
    fn remove(&self, endpoint: &EndpointId, addr: SocketAddr) {
        let mut map = self.0.write().expect("poisoned");
        if map.get(endpoint) == Some(&addr) {
            map.remove(endpoint);
        }
    }
}

/// golem-p2p's [`CustomTransportProvider`] for one endpoint: it binds
/// `local` on `host` of the simulated network and finds peers in the
/// registry.
#[derive(Clone)]
pub struct GnsProvider {
    net: Weak<Network>,
    registry: Registry,
    host: String,
    local: SocketAddr,
    recv_buffer: Option<usize>,
}

impl fmt::Debug for GnsProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GnsProvider")
            .field("host", &self.host)
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

impl GnsProvider {
    /// A provider for an endpoint on `host` at `local` (an address of the
    /// host and a port). `recv_buffer` sets the socket's receive buffer in
    /// payload bytes (default [`gns::DEFAULT_RECV_BUFFER`]).
    pub fn new(
        net: &Arc<Network>,
        registry: Registry,
        host: &str,
        local: SocketAddr,
        recv_buffer: Option<usize>,
    ) -> Self {
        Self {
            net: Arc::downgrade(net),
            registry,
            host: host.to_string(),
            local,
            recv_buffer,
        }
    }
}

impl CustomTransportProvider for GnsProvider {
    fn transport(&self, endpoint: EndpointId) -> Arc<dyn CustomTransport> {
        Arc::new(GnsTransport {
            provider: self.clone(),
            endpoint,
        })
    }

    fn addr(&self, endpoint: EndpointId) -> Option<TransportAddr> {
        self.registry
            .get(&endpoint)
            .map(|a| TransportAddr::Custom(custom_addr(a)))
    }
}

/// The iroh custom transport of one endpoint: binds its simulated socket.
#[derive(Debug)]
struct GnsTransport {
    provider: GnsProvider,
    endpoint: EndpointId,
}

impl CustomTransport for GnsTransport {
    fn bind(&self) -> io::Result<Box<dyn CustomEndpoint>> {
        let p = &self.provider;
        let net = p.net.upgrade().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "the simulated network is gone")
        })?;
        let sock = net.bind(&p.host, p.local)?;
        if let Some(n) = p.recv_buffer {
            sock.set_recv_buffer_size(n);
        }
        let local = sock.local_addr()?;
        p.registry.insert(self.endpoint, local);
        Ok(Box::new(GnsEndpoint {
            sock: Arc::new(sock),
            addrs: n0_watcher::Watchable::new(vec![custom_addr(local)]),
            metas: vec![gns::RecvMeta::default(); noq_udp::BATCH_SIZE],
            registry: p.registry.clone(),
            endpoint: self.endpoint,
            local,
        }))
    }
}

/// A bound simulated socket, as iroh's custom endpoint.
struct GnsEndpoint {
    sock: Arc<UdpSocket>,
    addrs: n0_watcher::Watchable<Vec<CustomAddr>>,
    /// The simulator's receive metadata of one batch.
    metas: Vec<gns::RecvMeta>,
    registry: Registry,
    endpoint: EndpointId,
    local: SocketAddr,
}

impl fmt::Debug for GnsEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GnsEndpoint({} at {})", self.sock.host(), self.local)
    }
}

impl Drop for GnsEndpoint {
    fn drop(&mut self) {
        self.registry.remove(&self.endpoint, self.local);
    }
}

impl CustomEndpoint for GnsEndpoint {
    fn watch_local_addrs(&self) -> n0_watcher::Direct<Vec<CustomAddr>> {
        self.addrs.watch()
    }

    fn create_sender(&self) -> Arc<dyn CustomSender> {
        Arc::new(GnsSender {
            sock: self.sock.clone(),
        })
    }

    fn poll_recv(
        &mut self,
        cx: &mut Context,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
        recv_infos: &mut [RecvInfo],
    ) -> Poll<io::Result<usize>> {
        let n = bufs
            .len()
            .min(metas.len())
            .min(recv_infos.len())
            .min(self.metas.len());
        // The simulator registers the waker under the lock its workers
        // deliver under, so no wake-up is lost.
        let k = match self
            .sock
            .poll_recv(cx, &mut bufs[..n], &mut self.metas[..n])
        {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(k)) => k,
        };
        for (i, m) in self.metas[..k].iter().enumerate() {
            let out = &mut metas[i];
            out.addr = m.addr;
            out.len = m.len;
            out.stride = m.len;
            out.ecn = m
                .ecn
                .and_then(|e| noq_udp::EcnCodepoint::from_bits(e.bits()));
            out.dst_ip = None;
            out.interface_index = None;
            out.timestamp = None;
            recv_infos[i] = RecvInfo::new(custom_addr(m.addr), None);
        }
        Poll::Ready(Ok(k))
    }

    fn max_transmit_segments(&self) -> NonZeroUsize {
        NonZeroUsize::new(gns::MAX_SEGMENTS).expect("non-zero")
    }
}

/// Sends through the endpoint's simulated socket. Never waits: the
/// simulator accepts every datagram or drops and counts it.
struct GnsSender {
    sock: Arc<UdpSocket>,
}

impl fmt::Debug for GnsSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GnsSender({})", self.sock.host())
    }
}

impl CustomSender for GnsSender {
    fn is_valid_send_addr(&self, addr: &CustomAddr) -> bool {
        socket_addr(addr).is_some()
    }

    fn poll_send(
        &self,
        _cx: &mut Context,
        dst: &CustomAddr,
        _src: Option<&CustomAddr>,
        transmit: &Transmit<'_>,
    ) -> Poll<io::Result<()>> {
        let Some(destination) = socket_addr(dst) else {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not an address of the simulator",
            )));
        };
        // iroh does not expose the ECN codepoint of a transmit to custom
        // transports; QUIC's ECN validation then simply finds no marks.
        let t = gns::Transmit {
            destination,
            ecn: None,
            contents: transmit.contents,
            segment_size: transmit.segment_size,
            src_ip: None,
        };
        Poll::Ready(self.sock.send_transmit(&t).map(|_| ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_round_trip() {
        for a in ["10.0.0.1:4433", "[fd00::1]:65535", "0.0.0.0:0"] {
            let a: SocketAddr = a.parse().unwrap();
            let c = custom_addr(a);
            assert!(c.data().len() <= 30);
            assert_eq!(socket_addr(&c), Some(a));
        }
        assert_eq!(socket_addr(&CustomAddr::from_parts(1, &[0; 6])), None);
        assert_eq!(
            socket_addr(&CustomAddr::from_parts(TRANSPORT_ID, &[0; 5])),
            None
        );
    }
}
