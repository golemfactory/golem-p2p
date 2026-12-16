//! What `sim` (or `listen`, or `ya-relay-measure`'s listener) and a kernel
//! agent say over the agent's Unix socket: one JSON object per line, and
//! one byte carrying the device's descriptor (`SCM_RIGHTS`) before `Ready`.
//! `ya-relay-measure` (`src/vmkernel.rs`) has its own copy of the client's
//! side; the test `open_of_ya_relay_measure` below keeps the two in step.

use std::{
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    net::Ipv4Addr,
    os::fd::{BorrowedFd, OwnedFd},
    time::Duration,
};

use anyhow::{Context, bail};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    io::Interest,
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines},
    net::UnixStream,
};

use crate::router::{ConnOutcome, ConnPlan};

/// The node's part of the run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Open {
    pub node: usize,
    pub addr: Ipv4Addr,
    /// The device must have this MTU.
    pub mtu: usize,
    pub conns: Vec<ConnPlan>,
    pub verify: bool,
    pub stall: Duration,
    /// Congestion control for every socket (`None`: the namespace's
    /// default).
    pub cc: Option<String>,
    /// `TCP_NODELAY` on every socket.
    pub nodelay: bool,
    /// How often to sample TCP_INFO.
    pub sample: Duration,
    /// Set by the agent: the MSS its sockets are clamped to (a device MTU
    /// above the run's).
    #[serde(default)]
    pub mss_clamp: Option<u32>,
    /// A server connection takes the next connection accepted on its port,
    /// whatever the client's port (which the plan then does not know: a
    /// client whose stack picks its own ports). Default: the client's
    /// address and port must be the plan's.
    #[serde(default)]
    pub accept_any: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToAgent {
    Open(Box<Open>),
    /// Start the clock this long from now.
    Start {
        in_us: u64,
    },
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FromAgent {
    /// The device is open (its descriptor came just before), the listeners
    /// listen. What the namespace looks like.
    Ready(serde_json::Value),
    /// Bytes received so far by the receiving connections, by index in
    /// `Open::conns`.
    Progress(Vec<(usize, u64)>),
    /// Every connection finished its part.
    Done,
    /// After `Stop`: the connections, in the order of `Open::conns`, and
    /// the agent's report.
    Result {
        conns: Vec<ConnOutcome>,
        report: serde_json::Value,
    },
    Failed(String),
}

pub async fn write_line<T: Serialize>(
    w: &mut (impl AsyncWrite + Unpin),
    msg: &T,
) -> anyhow::Result<()> {
    let mut s = serde_json::to_vec(msg)?;
    s.push(b'\n');
    w.write_all(&s).await?;
    w.flush().await?;
    Ok(())
}

/// The next line, `None` at the end.
pub async fn read_line<T: DeserializeOwned>(
    r: &mut Lines<BufReader<impl AsyncRead + Unpin>>,
) -> anyhow::Result<Option<T>> {
    match r.next_line().await? {
        None => Ok(None),
        Some(l) => Ok(Some(serde_json::from_str(&l).context("a malformed line")?)),
    }
}

/// Sends `fd` with one byte.
pub async fn send_fd(s: &UnixStream, fd: BorrowedFd<'_>) -> anyhow::Result<()> {
    loop {
        s.writable().await?;
        let r = s.try_io(Interest::WRITABLE, || {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut cmsg = SendAncillaryBuffer::new(&mut space);
            let fds = [fd];
            if !cmsg.push(SendAncillaryMessage::ScmRights(&fds)) {
                return Err(io::Error::other("no room for the descriptor"));
            }
            Ok(rustix::net::sendmsg(
                s,
                &[IoSlice::new(b"F")],
                &mut cmsg,
                SendFlags::empty(),
            )?)
        });
        match r {
            Ok(1) => return Ok(()),
            Ok(n) => bail!("sending the descriptor: {n} bytes sent"),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

/// Tells the other end that no descriptor comes (a `Failed` line follows).
pub async fn send_no_fd(s: &mut (impl AsyncWrite + Unpin)) -> anyhow::Result<()> {
    s.write_all(b"N").await?;
    Ok(())
}

/// Receives the descriptor `send_fd` sent (and nothing after its byte), or
/// `None` after `send_no_fd`.
pub async fn recv_fd(s: &UnixStream) -> anyhow::Result<Option<OwnedFd>> {
    loop {
        s.readable().await?;
        let r = s.try_io(Interest::READABLE, || {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut cmsg = RecvAncillaryBuffer::new(&mut space);
            let mut b = [0u8; 1];
            let r = rustix::net::recvmsg(
                s,
                &mut [IoSliceMut::new(&mut b)],
                &mut cmsg,
                RecvFlags::CMSG_CLOEXEC,
            )?;
            let mut fd = None;
            for m in cmsg.drain() {
                if let RecvAncillaryMessage::ScmRights(fds) = m {
                    for f in fds {
                        fd.get_or_insert(f);
                    }
                }
            }
            Ok((r.bytes, b[0], fd))
        });
        match r {
            Ok((1, b'F', Some(fd))) => return Ok(Some(fd)),
            Ok((1, b'N', None)) => return Ok(None),
            Ok((0, _, _)) => bail!("the agent closed the socket instead of sending the device"),
            Ok(_) => bail!("no descriptor came with the byte"),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use tokio::io::AsyncBufReadExt;

    use super::*;

    #[tokio::test]
    async fn descriptor_and_lines_pass() {
        let (mut a, b) = UnixStream::pair().unwrap();
        let (r, mut w) = std::io::pipe().unwrap();
        send_fd(&a, std::os::fd::AsFd::as_fd(&r)).await.unwrap();
        drop(r);
        write_line(&mut a, &FromAgent::Progress(vec![(1, 2)]))
            .await
            .unwrap();
        let got = recv_fd(&b).await.unwrap().unwrap();
        let mut lines = BufReader::new(b).lines();
        let m: FromAgent = read_line(&mut lines).await.unwrap().unwrap();
        assert!(matches!(m, FromAgent::Progress(v) if v == [(1, 2)]));
        // The descriptor is the pipe's read end.
        w.write_all(b"x").unwrap();
        let mut f = std::fs::File::from(got);
        let mut x = [0u8; 1];
        f.read_exact(&mut x).unwrap();
        assert_eq!(&x, b"x");
        drop(a);
        assert!(read_line::<FromAgent>(&mut lines).await.unwrap().is_none());
    }

    /// The plan `ya-relay-measure`'s listener sends for its VM (a copy of
    /// the line its test `open_line` makes): five connections that send
    /// from port 5001 for 30 s to clients whose ports the plan does not
    /// know.
    pub(crate) const YA_RELAY_MEASURE_OPEN: &str = r#"{"Open":{"node":1,"addr":"192.168.8.2","mtu":1220,"conns":[{"slot":0,"transfer":0,"index":0,"peer":0,"peer_addr":"192.168.8.1","lane":0,"client":false,"local_port":5001,"remote_port":0,"start":{"secs":0,"nanos":0},"end":{"secs":30,"nanos":0},"work":{"Send":{"amount":18446744073709551615}}},{"slot":1,"transfer":0,"index":1,"peer":0,"peer_addr":"192.168.8.1","lane":0,"client":false,"local_port":5001,"remote_port":0,"start":{"secs":0,"nanos":0},"end":{"secs":30,"nanos":0},"work":"Receive"}],"verify":false,"stall":{"secs":0,"nanos":200000000},"cc":null,"nodelay":false,"sample":{"secs":0,"nanos":100000000},"accept_any":true}}"#;

    #[test]
    fn open_of_ya_relay_measure() {
        let m: ToAgent = serde_json::from_str(YA_RELAY_MEASURE_OPEN).unwrap();
        let ToAgent::Open(o) = m else {
            panic!("not an Open")
        };
        assert!(o.accept_any);
        assert_eq!((o.node, o.mtu, o.conns.len()), (1, 1220, 2));
        let c = &o.conns[0];
        assert_eq!(c.peer_addr, Ipv4Addr::new(192, 168, 8, 1));
        assert_eq!((c.local_port, c.remote_port, c.client), (5001, 0, false));
        assert_eq!(c.end, Duration::from_secs(30));
        assert!(matches!(
            c.work,
            crate::router::Work::Send { amount: u64::MAX }
        ));
        assert!(matches!(o.conns[1].work, crate::router::Work::Receive));
        assert_eq!(o.sample, Duration::from_millis(100));
        assert!(o.cc.is_none() && !o.nodelay && o.mss_clamp.is_none());
    }
}
