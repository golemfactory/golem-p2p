//! The kernel's TCP_INFO of the namespace's sockets, over sock_diag
//! (`NETLINK_SOCK_DIAG`, as `ss -ti` reads it), and the namespace's
//! counters from `/proc/net`.
//!
//! The layouts are the uapi headers' (`linux/inet_diag.h`, `linux/tcp.h`,
//! `linux/sock_diag.h`); fields a kernel does not send read as absent.

use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddrV4},
    os::fd::OwnedFd,
    time::Duration,
};

use anyhow::{Context, bail};
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketType, netlink, sockopt};

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300;
const AF_INET: u8 = 2;
const IPPROTO_TCP: u8 = 6;
const INET_DIAG_INFO: u16 = 2;
const INET_DIAG_CONG: u16 = 4;
const INET_DIAG_SKMEMINFO: u16 = 7;

/// The TCP states (`include/net/tcp_states.h`).
pub const STATES: [&str; 13] = [
    "?",
    "ESTABLISHED",
    "SYN_SENT",
    "SYN_RECV",
    "FIN_WAIT1",
    "FIN_WAIT2",
    "TIME_WAIT",
    "CLOSE",
    "CLOSE_WAIT",
    "LAST_ACK",
    "LISTEN",
    "CLOSING",
    "NEW_SYN_RECV",
];
#[cfg(test)]
pub const ESTABLISHED: u8 = 1;
pub const FIN_WAIT2: u8 = 5;
pub const TIME_WAIT: u8 = 6;

/// One socket as sock_diag shows it.
#[derive(Debug, Clone, Default)]
pub struct Sock {
    pub local: Option<SocketAddrV4>,
    pub remote: Option<SocketAddrV4>,
    pub state: u8,
    /// Bytes queued to send: written and not acknowledged.
    pub wqueue: u32,
    pub info: Option<TcpInfo>,
    pub cc: Option<String>,
    /// `SK_MEMINFO_*`: rmem_alloc, rcvbuf, wmem_alloc, sndbuf, fwd_alloc,
    /// wmem_queued, optmem, backlog, drops.
    pub mem: Option<[u32; 9]>,
}

/// The fields of `struct tcp_info` used here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TcpInfo {
    pub state: u8,
    pub ca_state: u8,
    /// `tcpi_options` (`TCPI_OPT_*`: what the handshake agreed) and the
    /// window scales (send in the low four bits, receive in the high).
    pub options: u8,
    pub wscale: u8,
    pub rto_us: u32,
    pub snd_mss: u32,
    pub rcv_mss: u32,
    pub unacked: u32,
    pub sacked: u32,
    pub lost: u32,
    pub retrans: u32,
    pub rtt_us: u32,
    pub rttvar_us: u32,
    pub snd_ssthresh: u32,
    pub snd_cwnd: u32,
    pub reordering: u32,
    pub total_retrans: u32,
    pub pacing_rate: u64,
    pub bytes_acked: u64,
    pub bytes_received: u64,
    pub notsent_bytes: u32,
    pub min_rtt_us: u32,
    pub data_segs_in: u32,
    pub data_segs_out: u32,
    pub delivery_rate: u64,
    pub busy_us: u64,
    pub rwnd_limited_us: u64,
    pub sndbuf_limited_us: u64,
    pub bytes_sent: u64,
    pub bytes_retrans: u64,
    pub dsack_dups: u32,
    pub reord_seen: u32,
    pub rcv_ooopack: u32,
    pub snd_wnd: u32,
    pub rcv_wnd: u32,
    pub total_rto: u16,
    pub total_rto_recoveries: u16,
    pub total_rto_time_ms: u32,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map_or(0, |s| u16::from_ne_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map_or(0, |s| u32::from_ne_bytes(s.try_into().expect("4 bytes")))
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map_or(0, |s| u64::from_ne_bytes(s.try_into().expect("8 bytes")))
}

impl TcpInfo {
    /// Reads `struct tcp_info` (offsets of `linux/tcp.h`; a shorter one
    /// from an older kernel leaves the later fields 0).
    pub fn parse(b: &[u8]) -> Self {
        TcpInfo {
            state: b.first().copied().unwrap_or(0),
            ca_state: b.get(1).copied().unwrap_or(0),
            options: b.get(5).copied().unwrap_or(0),
            wscale: b.get(6).copied().unwrap_or(0),
            rto_us: u32_at(b, 8),
            snd_mss: u32_at(b, 16),
            rcv_mss: u32_at(b, 20),
            unacked: u32_at(b, 24),
            sacked: u32_at(b, 28),
            lost: u32_at(b, 32),
            retrans: u32_at(b, 36),
            rtt_us: u32_at(b, 68),
            rttvar_us: u32_at(b, 72),
            snd_ssthresh: u32_at(b, 76),
            snd_cwnd: u32_at(b, 80),
            reordering: u32_at(b, 88),
            total_retrans: u32_at(b, 100),
            pacing_rate: u64_at(b, 104),
            bytes_acked: u64_at(b, 120),
            bytes_received: u64_at(b, 128),
            notsent_bytes: u32_at(b, 144),
            min_rtt_us: u32_at(b, 148),
            data_segs_in: u32_at(b, 152),
            data_segs_out: u32_at(b, 156),
            delivery_rate: u64_at(b, 160),
            busy_us: u64_at(b, 168),
            rwnd_limited_us: u64_at(b, 176),
            sndbuf_limited_us: u64_at(b, 184),
            bytes_sent: u64_at(b, 200),
            bytes_retrans: u64_at(b, 208),
            dsack_dups: u32_at(b, 216),
            reord_seen: u32_at(b, 220),
            rcv_ooopack: u32_at(b, 224),
            snd_wnd: u32_at(b, 228),
            rcv_wnd: u32_at(b, 232),
            total_rto: u16_at(b, 240),
            total_rto_recoveries: u16_at(b, 242),
            total_rto_time_ms: u32_at(b, 244),
        }
    }
}

/// A netlink socket for sock_diag in the namespace of the process that
/// made it.
pub struct Diag {
    fd: OwnedFd,
    seq: u32,
    buf: Vec<u8>,
}

impl Diag {
    pub fn new() -> anyhow::Result<Self> {
        let fd = rustix::net::socket(
            AddressFamily::NETLINK,
            SocketType::DGRAM,
            Some(netlink::SOCK_DIAG),
        )
        .context("a sock_diag netlink socket")?;
        sockopt::set_socket_timeout(&fd, sockopt::Timeout::Recv, Some(Duration::from_secs(2)))?;
        Ok(Self {
            fd,
            seq: 0,
            buf: vec![0; 256 << 10],
        })
    }

    /// Every TCP/IPv4 socket of the namespace, in all states.
    pub fn dump(&mut self) -> anyhow::Result<Vec<Sock>> {
        self.query(None)
    }

    /// The socket between `local` and `remote`, if there is one with full
    /// state (a socket in TIME_WAIT has no TCP_INFO).
    pub fn lookup(
        &mut self,
        local: SocketAddrV4,
        remote: SocketAddrV4,
    ) -> anyhow::Result<Option<Sock>> {
        Ok(self.query(Some((local, remote)))?.into_iter().next())
    }

    fn query(&mut self, one: Option<(SocketAddrV4, SocketAddrV4)>) -> anyhow::Result<Vec<Sock>> {
        self.seq = self.seq.wrapping_add(1);
        let req = request(self.seq, one);
        rustix::net::send(&self.fd, &req, SendFlags::empty()).context("sock_diag request")?;
        let mut out = Vec::new();
        loop {
            let (n, _) = rustix::net::recv(&self.fd, &mut self.buf[..], RecvFlags::empty())
                .context("sock_diag answer")?;
            let mut msgs = &self.buf[..n];
            while msgs.len() >= 16 {
                let len = u32_at(msgs, 0) as usize;
                let kind = u16_at(msgs, 4);
                let seq = u32_at(msgs, 8);
                if len < 16 || len > msgs.len() {
                    bail!("a malformed netlink message");
                }
                let body = &msgs[16..len];
                msgs = &msgs[len.next_multiple_of(4).min(msgs.len())..];
                if seq != self.seq {
                    continue;
                }
                match kind {
                    NLMSG_DONE => return Ok(out),
                    NLMSG_ERROR => {
                        let errno = u32_at(body, 0) as i32;
                        if errno == 0 || (one.is_some() && errno == -2) {
                            // An acknowledgement, or no such socket.
                            return Ok(out);
                        }
                        bail!("sock_diag: error {errno}");
                    }
                    SOCK_DIAG_BY_FAMILY => {
                        out.push(parse_msg(body));
                        if one.is_some() {
                            return Ok(out);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// `nlmsghdr` and `inet_diag_req_v2` asking for TCP_INFO, the congestion
/// control and the socket's memory.
fn request(seq: u32, one: Option<(SocketAddrV4, SocketAddrV4)>) -> Vec<u8> {
    let mut r = Vec::with_capacity(72);
    let len = 16u32 + 56;
    r.extend_from_slice(&len.to_ne_bytes());
    r.extend_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    let flags = if one.is_some() {
        NLM_F_REQUEST
    } else {
        NLM_F_REQUEST | NLM_F_DUMP
    };
    r.extend_from_slice(&flags.to_ne_bytes());
    r.extend_from_slice(&seq.to_ne_bytes());
    r.extend_from_slice(&0u32.to_ne_bytes());
    // inet_diag_req_v2
    r.push(AF_INET);
    r.push(IPPROTO_TCP);
    let ext = (1u8 << (INET_DIAG_INFO - 1))
        | (1 << (INET_DIAG_CONG - 1))
        | (1 << (INET_DIAG_SKMEMINFO - 1));
    r.push(ext);
    r.push(0);
    r.extend_from_slice(&u32::MAX.to_ne_bytes()); // all states
    // inet_diag_sockid: ports and addresses in network order.
    let (l, rm) = one.unwrap_or((
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0),
    ));
    r.extend_from_slice(&l.port().to_be_bytes());
    r.extend_from_slice(&rm.port().to_be_bytes());
    r.extend_from_slice(&l.ip().octets());
    r.extend_from_slice(&[0; 12]);
    r.extend_from_slice(&rm.ip().octets());
    r.extend_from_slice(&[0; 12]);
    r.extend_from_slice(&0u32.to_ne_bytes()); // interface
    // No cookie (INET_DIAG_NOCOOKIE).
    r.extend_from_slice(&u32::MAX.to_ne_bytes());
    r.extend_from_slice(&u32::MAX.to_ne_bytes());
    debug_assert_eq!(r.len(), len as usize);
    r
}

/// `inet_diag_msg` and its attributes.
fn parse_msg(b: &[u8]) -> Sock {
    let addr = |port_at: usize, addr_at: usize| {
        let p = b.get(port_at..port_at + 2)?;
        let a = b.get(addr_at..addr_at + 4)?;
        Some(SocketAddrV4::new(
            Ipv4Addr::new(a[0], a[1], a[2], a[3]),
            u16::from_be_bytes([p[0], p[1]]),
        ))
    };
    let mut s = Sock {
        local: addr(4, 8),
        remote: addr(6, 24),
        state: b.get(1).copied().unwrap_or(0),
        wqueue: u32_at(b, 60),
        ..Sock::default()
    };
    let mut attrs = b.get(72..).unwrap_or_default();
    while attrs.len() >= 4 {
        let len = usize::from(u16_at(attrs, 0));
        let kind = u16_at(attrs, 2);
        if len < 4 || len > attrs.len() {
            break;
        }
        let data = &attrs[4..len];
        match kind {
            INET_DIAG_INFO => s.info = Some(TcpInfo::parse(data)),
            INET_DIAG_CONG => {
                let end = data.iter().position(|c| *c == 0).unwrap_or(data.len());
                s.cc = Some(String::from_utf8_lossy(&data[..end]).into_owned());
            }
            INET_DIAG_SKMEMINFO => {
                let mut m = [0u32; 9];
                for (i, v) in m.iter_mut().enumerate() {
                    *v = u32_at(data, i * 4);
                }
                s.mem = Some(m);
            }
            _ => {}
        }
        attrs = &attrs[len.next_multiple_of(4).min(attrs.len())..];
    }
    s
}

/// `/proc/net/netstat` and `/proc/net/snmp` of this process's namespace:
/// `TcpExt.TCPLossProbes` and the like.
pub fn counters() -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for f in ["/proc/net/netstat", "/proc/net/snmp"] {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        parse_counters(&text, &mut out);
    }
    out
}

/// Pairs of lines: `Group: name name ...`, `Group: value value ...`.
fn parse_counters(text: &str, out: &mut BTreeMap<String, i64>) {
    let lines: Vec<&str> = text.lines().collect();
    for pair in lines.chunks(2) {
        let [names, values] = pair else { continue };
        let (Some((g, names)), Some((g2, values))) =
            (names.split_once(':'), values.split_once(':'))
        else {
            continue;
        };
        if g != g2 {
            continue;
        }
        for (n, v) in names.split_whitespace().zip(values.split_whitespace()) {
            if let Ok(v) = v.parse::<i64>() {
                out.insert(format!("{g}.{n}"), v);
            }
        }
    }
}

/// `after - before` of the counters that changed.
pub fn delta(
    before: &BTreeMap<String, i64>,
    after: &BTreeMap<String, i64>,
) -> BTreeMap<String, i64> {
    after
        .iter()
        .filter_map(|(k, v)| {
            let d = v - before.get(k).copied().unwrap_or(0);
            (d != 0).then(|| (k.clone(), d))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_info_offsets() {
        let mut b = vec![0u8; 248];
        b[0] = 1;
        b[8..12].copy_from_slice(&204_000u32.to_ne_bytes());
        b[80..84].copy_from_slice(&10u32.to_ne_bytes());
        b[100..104].copy_from_slice(&7u32.to_ne_bytes());
        b[216..220].copy_from_slice(&3u32.to_ne_bytes());
        b[240..242].copy_from_slice(&2u16.to_ne_bytes());
        b[244..248].copy_from_slice(&450u32.to_ne_bytes());
        let i = TcpInfo::parse(&b);
        assert_eq!(
            (i.state, i.rto_us, i.snd_cwnd, i.total_retrans),
            (1, 204_000, 10, 7)
        );
        assert_eq!(
            (i.dsack_dups, i.total_rto, i.total_rto_time_ms),
            (3, 2, 450)
        );
        // An older kernel's shorter struct.
        let i = TcpInfo::parse(&b[..104]);
        assert_eq!((i.total_retrans, i.dsack_dups), (7, 0));
    }

    #[test]
    fn request_layout() {
        let r = request(
            9,
            Some((
                "10.99.0.2:5001".parse().unwrap(),
                "10.99.0.1:20000".parse().unwrap(),
            )),
        );
        assert_eq!(r.len(), 72);
        assert_eq!(u16_at(&r, 6), NLM_F_REQUEST);
        assert_eq!(&r[24..26], &5001u16.to_be_bytes());
        assert_eq!(&r[28..32], &[10, 99, 0, 2]);
        assert_eq!(&r[44..48], &[10, 99, 0, 1]);
        assert_eq!(u16_at(&request(1, None), 6), NLM_F_REQUEST | NLM_F_DUMP);
    }

    #[test]
    fn counters_parse() {
        let text = "TcpExt: TCPLossProbes TCPTimeouts\nTcpExt: 4 1\nIpExt: InOctets\nIpExt: 99\n";
        let mut a = BTreeMap::new();
        parse_counters(text, &mut a);
        assert_eq!(a["TcpExt.TCPLossProbes"], 4);
        assert_eq!(a["IpExt.InOctets"], 99);
        let mut b = a.clone();
        b.insert("TcpExt.TCPTimeouts".into(), 3);
        assert_eq!(
            delta(&a, &b).into_iter().collect::<Vec<_>>(),
            [("TcpExt.TCPTimeouts".to_string(), 2)]
        );
    }

    /// The namespace this test runs in has its own sockets: a listener on
    /// loopback shows up with its state.
    #[test]
    fn dump_sees_a_listener() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let mut d = Diag::new().unwrap();
        let socks = d.dump().unwrap();
        assert!(
            socks
                .iter()
                .any(|s| s.local.is_some_and(|a| a.port() == port)
                    && STATES[usize::from(s.state)] == "LISTEN"),
            "{socks:?}"
        );
        let c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (_a, _) = l.accept().unwrap();
        let local = match c.local_addr().unwrap() {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        let s = d
            .lookup(local, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
            .unwrap()
            .expect("the connection");
        assert_eq!(s.state, ESTABLISHED);
        let i = s.info.expect("TCP_INFO");
        assert!(i.snd_mss > 0 && i.snd_cwnd > 0, "{i:?}");
        assert!(s.cc.is_some());
    }
}
