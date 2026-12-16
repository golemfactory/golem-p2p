//! `--vm kernel`: the provider's VM of a VPN run is Linux's TCP behind a
//! TAP device instead of the smoltcp stand-in (`vpn.rs`, `Vm`).
//!
//! The device is in a network namespace of its own, the VM's, made by
//! `harness/relay-test/netns.sh`, with the VM's address and the IP MTU of a
//! VM's VPN interface. There an agent of `smoltcp-experiments`
//! (`kernel-agent`, `smoltcp-experiments/src/kernel/agent.rs`) runs as the
//! normal user. For each run this listener sends it the VM's part over the
//! agent's Unix socket (`listen --vm-agent`): one listening port (`PORT`)
//! and as many connections as the run has, each sending (download) or
//! receiving (upload) as the stand-in's application does, from any client
//! port (the requestor's stack picks them). The agent opens the device,
//! listens, and passes the device's descriptor back (`SCM_RIGHTS`). This
//! end then moves the VM's frames where the stand-in's interface took and
//! gave them: frames that arrive through the VPN path are written into the
//! device, frames read from it leave as the stand-in's do. Linux handles a
//! frame written into a TAP device in the writer's context: the VM's
//! receiving TCP runs on this process's thread, as the stand-in did.
//!
//! The agent reports every 10 ms the bytes each connection received (the
//! per-second figures here), and at the end each connection's result with
//! the kernel's own counters (TCP_INFO), the namespace's (`/proc/net/netstat`
//! and `snmp`, as `nstat` reads them) and the device's (its drops).
//!
//! The messages are those of `smoltcp-experiments/src/kernel/proto.rs`,
//! copied for the client's side so that this crate stays out of the
//! workspace; the test `open_line` and its twin there keep them in step.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, IoSliceMut};
use std::mem::MaybeUninit;
use std::net::Ipv4Addr;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use futures::FutureExt;
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Interest, Lines,
};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Notify;
use tokio_tun::TunQueue;
use ya_relay_client::Client;
use ya_relay_client::model::NodeId;

use crate::TcpStack;
use crate::report::{ConnSide, round};
use crate::sniffer::Sniffer;
use crate::vpn::{
    Deliver, NetIn, NetOut, PORT, PathStats, REQUESTOR_IP, Run, SideOut, TAIL, VM_IP, ip_of,
};

/// How often the agent samples TCP_INFO, and the gap it counts as a stall.
const SAMPLE: Duration = Duration::from_millis(100);
const STALL: Duration = Duration::from_millis(200);
/// How long the agent may take for its result after the stop.
const RESULT_TIMEOUT: Duration = Duration::from_secs(20);

/// One connection of the agent's plan (`router::ConnPlan` there).
#[derive(Debug, Serialize)]
struct ConnPlan {
    slot: usize,
    transfer: usize,
    index: usize,
    peer: usize,
    peer_addr: Ipv4Addr,
    lane: u32,
    client: bool,
    local_port: u16,
    remote_port: u16,
    start: Duration,
    end: Duration,
    work: Work,
}

#[derive(Debug, Serialize)]
enum Work {
    Send { amount: u64 },
    Receive,
}

/// The VM's part of the run (`proto::Open` there).
#[derive(Debug, Serialize)]
struct Open {
    node: usize,
    addr: Ipv4Addr,
    mtu: usize,
    conns: Vec<ConnPlan>,
    verify: bool,
    stall: Duration,
    cc: Option<String>,
    nodelay: bool,
    sample: Duration,
    accept_any: bool,
}

#[derive(Debug, Serialize)]
enum ToAgent {
    Open(Box<Open>),
    Start { in_us: u64 },
    Stop,
}

#[derive(Debug, Deserialize)]
enum FromAgent {
    Ready(Value),
    Progress(Vec<(usize, u64)>),
    Done,
    Result { conns: Vec<Outcome>, report: Value },
    Failed(String),
}

/// What the agent says of one connection (`router::ConnOutcome` there; the
/// fields used here).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Outcome {
    bytes: u64,
    established_s: Option<f64>,
    first_s: Option<f64>,
    last_s: Option<f64>,
    error: Option<String>,
    stall_max_ms: f64,
    kernel: Option<Value>,
    peer_port: Option<u16>,
}

/// The VM's part: `connections` connections on `PORT`, the VM's address
/// and an interface of `ip_mtu`, sending until `duration` (download) or
/// receiving (upload), with Linux's defaults (the namespace's congestion
/// control, Nagle on).
fn plan(connections: usize, ip_mtu: usize, upload: bool, duration: Duration) -> Open {
    let [a, b, c, d] = REQUESTOR_IP;
    let [e, f, g, h] = VM_IP;
    Open {
        node: 1,
        addr: Ipv4Addr::new(e, f, g, h),
        mtu: ip_mtu,
        conns: (0..connections)
            .map(|i| ConnPlan {
                slot: i,
                transfer: 0,
                index: i,
                peer: 0,
                peer_addr: Ipv4Addr::new(a, b, c, d),
                lane: 0,
                client: false,
                local_port: PORT,
                remote_port: 0,
                start: Duration::ZERO,
                end: duration,
                work: match upload {
                    true => Work::Receive,
                    false => Work::Send { amount: u64::MAX },
                },
            })
            .collect(),
        verify: false,
        stall: STALL,
        cc: None,
        nodelay: false,
        sample: SAMPLE,
        accept_any: true,
    }
}

async fn write_line<T: Serialize>(
    w: &mut (impl AsyncWrite + Unpin),
    msg: &T,
) -> anyhow::Result<()> {
    let mut s = serde_json::to_vec(msg)?;
    s.push(b'\n');
    w.write_all(&s).await?;
    w.flush().await?;
    Ok(())
}

async fn read_line(
    r: &mut Lines<BufReader<impl AsyncRead + Unpin>>,
) -> anyhow::Result<Option<FromAgent>> {
    match r.next_line().await? {
        None => Ok(None),
        Some(l) => Ok(Some(
            serde_json::from_str(&l).context("a malformed line from the VM's agent")?,
        )),
    }
}

/// The descriptor the agent sends with one byte (`F`), or `None` if it
/// sends `N` (a `Failed` line follows).
pub(crate) async fn recv_fd(s: &UnixStream) -> anyhow::Result<Option<std::os::fd::OwnedFd>> {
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
            Ok((0, _, _)) => {
                bail!("the VM's agent closed the socket instead of sending the device")
            }
            Ok(_) => bail!("no descriptor came with the VM's agent's byte"),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

/// Frames this end moved, and what went wrong with the device.
#[derive(Debug, Default, Serialize)]
struct PumpStats {
    frames_to_vm: u64,
    bytes_to_vm: u64,
    frames_from_vm: u64,
    bytes_from_vm: u64,
    write_errors: u64,
    read_errors: u64,
}

/// A VM whose agent took the run: its device, its session.
pub struct KernelVm {
    tap: TunQueue,
    lines: Lines<BufReader<OwnedReadHalf>>,
    wr: OwnedWriteHalf,
    ready: Value,
    connections: usize,
}

impl KernelVm {
    /// Hands the VM's part to the agent at `agent` and takes its device;
    /// its sockets listen from now on.
    pub async fn open(
        agent: &Path,
        connections: usize,
        ip_mtu: usize,
        upload: bool,
        duration: Duration,
    ) -> anyhow::Result<Self> {
        let mut s = UnixStream::connect(agent)
            .await
            .with_context(|| format!("no VM agent at {}", agent.display()))?;
        let open = plan(connections, ip_mtu, upload, duration);
        write_line(&mut s, &ToAgent::Open(Box::new(open))).await?;
        // The device comes first, alone (or the news that it does not).
        let fd = recv_fd(&s).await?;
        let (rd, wr) = s.into_split();
        let mut lines = BufReader::new(rd).lines();
        let ready = match read_line(&mut lines).await? {
            Some(FromAgent::Ready(v)) => v,
            Some(FromAgent::Failed(e)) => bail!("the VM's agent: {e}"),
            _ => bail!("the VM's agent did not answer"),
        };
        let fd = fd.context("the VM's agent sent no device")?;
        if ready["tap"] != json!(true) {
            bail!("the VM's device is not a TAP device");
        }
        let tap = TunQueue::new(fd).context("the VM's device")?;
        Ok(Self {
            tap,
            lines,
            wr,
            ready,
            connections,
        })
    }

    /// Serves the run that starts at `clock`, as `Vm::run` does: frames
    /// until `clock + duration` (receiving: `TAIL` more), then the agent's
    /// result.
    pub async fn run(
        self,
        client: &Client,
        from: NodeId,
        inbound: &RefCell<Option<NetIn>>,
        run: Run,
    ) -> SideOut {
        let Self {
            tap,
            mut lines,
            mut wr,
            ready,
            connections,
        } = self;
        let Run {
            upload,
            duration,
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

        let end = clock + duration + if upload { TAIL } else { Duration::ZERO };
        let t = |now: Instant| now.saturating_duration_since(clock).as_secs_f64();
        let mut sniffer = Sniffer::new(TcpStack::Kernel);
        let mut pump = PumpStats::default();
        // The receivers' bytes so far and per second, by the agent's index.
        let mut seen = vec![ConnSide::default(); connections];
        let mut error = None;
        let in_us =
            u64::try_from(clock.saturating_duration_since(Instant::now()).as_micros()).unwrap_or(0);
        if let Err(e) = write_line(&mut wr, &ToAgent::Start { in_us }).await {
            error = Some(format!("the VM's agent: {e:#}"));
        }
        let mut buf = vec![0u8; 1 << 16];
        while error.is_none() && Instant::now() < end {
            // Frames that arrived through the VPN path, into the device.
            loop {
                let next = queue.borrow_mut().pop_front();
                let Some(f) = next else { break };
                if let Some(ip) = ip_of(&f) {
                    sniffer.inbound(ip);
                }
                match write_frame(&tap, &f).await {
                    Ok(()) => {
                        pump.frames_to_vm += 1;
                        pump.bytes_to_vm += f.len() as u64;
                    }
                    Err(_) => pump.write_errors += 1,
                }
            }
            let ev = tokio::select! {
                _ = tokio::time::sleep_until(end.into()) => Ev::Nothing,
                _ = wake.notified() => Ev::Nothing,
                r = tap.recv(&mut buf) => match r {
                    Ok(p) => Ev::Frame(p.len()),
                    Err(e) => Ev::DeviceError(e),
                },
                l = lines.next_line() => Ev::Line(l),
            };
            match ev {
                Ev::Nothing => {}
                Ev::Frame(0) => error = Some("the VM's device closed".into()),
                Ev::Frame(n) => {
                    // The VM's frames, as many as it has (at most a batch
                    // before the arrivals' turn).
                    from_vm(&buf[..n], &mut sniffer, &mut pump, &out);
                    for _ in 0..255 {
                        let n = match tap.try_recv(&mut buf) {
                            Ok(p) if !p.is_empty() => p.len(),
                            _ => break,
                        };
                        from_vm(&buf[..n], &mut sniffer, &mut pump, &out);
                    }
                    tokio::task::yield_now().await;
                }
                Ev::DeviceError(e) => {
                    pump.read_errors += 1;
                    error = Some(format!("the VM's device: {e}"));
                }
                Ev::Line(l) => match l {
                    Ok(Some(l)) => match serde_json::from_str::<FromAgent>(&l) {
                        Ok(FromAgent::Progress(v)) => {
                            let now = t(Instant::now());
                            for (i, bytes) in v {
                                if let Some(c) = seen.get_mut(i) {
                                    count(c, now, bytes);
                                }
                            }
                        }
                        Ok(FromAgent::Failed(e)) => error = Some(format!("the VM's agent: {e}")),
                        Ok(_) => {}
                        Err(e) => error = Some(format!("the VM's agent: {e}")),
                    },
                    Ok(None) => error = Some("the VM's agent went away".into()),
                    Err(e) => error = Some(format!("the VM's agent: {e}")),
                },
            }
        }
        *inbound.borrow_mut() = None;
        let _ = write_line(&mut wr, &ToAgent::Stop).await;
        let result = tokio::time::timeout(RESULT_TIMEOUT, async {
            loop {
                match read_line(&mut lines).await {
                    Ok(Some(FromAgent::Result { conns, report })) => return Ok((conns, report)),
                    Ok(Some(FromAgent::Failed(e))) => return Err(e),
                    Ok(Some(_)) => {}
                    Ok(None) => return Err("the VM's agent closed the session".to_string()),
                    Err(e) => return Err(format!("{e:#}")),
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err("no result from the VM's agent in time".into()));
        let (outcomes, report) = match result {
            Ok(r) => r,
            Err(e) => {
                error.get_or_insert(e);
                (Vec::new(), Value::Null)
            }
        };
        let mut conns: Vec<ConnSide> = outcomes
            .into_iter()
            .zip(seen)
            .filter(|(o, _)| o.peer_port.is_some())
            .map(|(o, s)| conn_side(o, s, upload, &sniffer))
            .collect();
        conns.sort_by_key(|c| c.port);
        SideOut {
            conns,
            stats: json!({
                "stack": "Linux (the runner's kernel) behind a TAP device, the agent's sockets",
                "kernel_vm": true,
                "path": stats.json(),
                "pump": pump,
                "agent": {"ready": ready, "report": report},
            }),
            error,
        }
    }
}

/// What woke the loop of `KernelVm::run`.
enum Ev {
    Nothing,
    /// A frame of this many bytes from the device (0: the device closed).
    Frame(usize),
    DeviceError(io::Error),
    Line(io::Result<Option<String>>),
}

/// A frame the VM sent: counted, and on its way as the stand-in's.
fn from_vm(f: &[u8], sniffer: &mut Sniffer, pump: &mut PumpStats, out: &NetOut) {
    if let Some(ip) = ip_of(f) {
        sniffer.outbound(ip);
    }
    pump.frames_from_vm += 1;
    pump.bytes_from_vm += f.len() as u64;
    out.push(f);
}

/// A receiver's bytes so far (`bytes`) at `t` seconds: the second's share
/// and the progress.
fn count(c: &mut ConnSide, t: f64, bytes: u64) {
    let new = bytes.saturating_sub(c.bytes);
    let s = t.max(0.0) as usize;
    if c.per_second.len() <= s {
        c.per_second.resize(s + 1, 0);
    }
    c.per_second[s] += new;
    c.bytes = bytes;
    c.received_at(t);
}

/// The VM's side of one connection as the stand-in reports it.
fn conn_side(o: Outcome, seen: ConnSide, upload: bool, sniffer: &Sniffer) -> ConnSide {
    ConnSide {
        index: usize::MAX,
        bytes: o.bytes,
        first_s: o.first_s,
        last_s: o.last_s,
        // A connection still sending or receiving at the stop is not an
        // error here (the stand-in stops the same way).
        done: true,
        error: o.error.filter(|e| e != "not complete"),
        progress: seen.progress,
        port: o.peer_port,
        established_s: o.established_s.map(|t| round(t, 4)),
        stall_max_ms: upload.then(|| round(o.stall_max_ms, 1)),
        per_second: if upload { seen.per_second } else { Vec::new() },
        tcp: o
            .peer_port
            .and_then(|p| sniffer.flow_with(REQUESTOR_IP, PORT, p))
            .and_then(|f| serde_json::to_value(f).ok()),
        kernel: o.kernel,
    }
}

async fn write_frame(tap: &TunQueue, f: &[u8]) -> io::Result<()> {
    match tap.try_send(f) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => tap.send(f).await,
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line `smoltcp-experiments/src/kernel/proto.rs` checks it can
    /// read (`YA_RELAY_MEASURE_OPEN`, test `open_of_ya_relay_measure`).
    const OPEN_LINE: &str = r#"{"Open":{"node":1,"addr":"192.168.8.2","mtu":1220,"conns":[{"slot":0,"transfer":0,"index":0,"peer":0,"peer_addr":"192.168.8.1","lane":0,"client":false,"local_port":5001,"remote_port":0,"start":{"secs":0,"nanos":0},"end":{"secs":30,"nanos":0},"work":{"Send":{"amount":18446744073709551615}}},{"slot":1,"transfer":0,"index":1,"peer":0,"peer_addr":"192.168.8.1","lane":0,"client":false,"local_port":5001,"remote_port":0,"start":{"secs":0,"nanos":0},"end":{"secs":30,"nanos":0},"work":"Receive"}],"verify":false,"stall":{"secs":0,"nanos":200000000},"cc":null,"nodelay":false,"sample":{"secs":0,"nanos":100000000},"accept_any":true}}"#;

    #[test]
    fn open_line() {
        let mut o = plan(2, 1220, false, Duration::from_secs(30));
        o.conns[1].work = Work::Receive;
        let line = serde_json::to_string(&ToAgent::Open(Box::new(o))).unwrap();
        assert_eq!(line, OPEN_LINE);
    }

    #[test]
    fn plans_follow_the_direction() {
        let o = plan(5, 1220, true, Duration::from_secs(5));
        assert_eq!(o.conns.len(), 5);
        assert!(o.conns.iter().all(|c| matches!(c.work, Work::Receive)));
        assert!(o.conns.iter().all(|c| c.local_port == PORT && !c.client));
        let o = plan(1, 1220, false, Duration::from_secs(5));
        assert!(matches!(o.conns[0].work, Work::Send { amount: u64::MAX }));
    }

    #[test]
    fn agent_lines_parse() {
        let p: FromAgent = serde_json::from_str(r#"{"Progress":[[0,1460],[2,0]]}"#).unwrap();
        assert!(matches!(p, FromAgent::Progress(v) if v == [(0, 1460), (2, 0)]));
        let r: FromAgent = serde_json::from_str(
            r#"{"Result":{"conns":[{"slot":0,"bytes":7,"done":false,"error":"not complete","peer_port":40001,"stall_max_ms":12.5,"kernel":{"cc":"cubic","sack":true}}],"report":{"wall_s":1.0}}}"#,
        )
        .unwrap();
        let FromAgent::Result { conns, report } = r else {
            panic!("not a result")
        };
        assert_eq!(report["wall_s"], json!(1.0));
        let c = conn_side(
            conns.into_iter().next().unwrap(),
            ConnSide::default(),
            true,
            &Sniffer::new(TcpStack::Kernel),
        );
        assert_eq!((c.port, c.bytes, c.error), (Some(40001), 7, None));
        assert_eq!(c.stall_max_ms, Some(12.5));
        assert_eq!(c.kernel.unwrap()["sack"], json!(true));
    }

    #[test]
    fn seconds_count_what_arrived() {
        let mut c = ConnSide::default();
        count(&mut c, 0.5, 100);
        count(&mut c, 0.9, 250);
        count(&mut c, 2.1, 400);
        assert_eq!(c.per_second, [250, 0, 150]);
        assert_eq!(c.bytes, 400);
    }

    /// The descriptor and the lines after it, as the agent sends them.
    #[tokio::test]
    async fn descriptor_then_lines() {
        use std::io::{Read, Write};
        let (a, b) = UnixStream::pair().unwrap();
        let (r, mut w) = std::io::pipe().unwrap();
        // The agent's side (`proto::send_fd`), by hand.
        {
            let fds = [std::os::fd::AsFd::as_fd(&r)];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut cmsg = rustix::net::SendAncillaryBuffer::new(&mut space);
            assert!(cmsg.push(rustix::net::SendAncillaryMessage::ScmRights(&fds)));
            a.writable().await.unwrap();
            rustix::net::sendmsg(
                &a,
                &[io::IoSlice::new(b"F")],
                &mut cmsg,
                rustix::net::SendFlags::empty(),
            )
            .unwrap();
        }
        drop(r);
        let (_, mut aw) = a.into_split();
        aw.write_all(b"{\"Ready\":{\"tap\":true}}\n").await.unwrap();
        let got = recv_fd(&b).await.unwrap().unwrap();
        let mut lines = BufReader::new(b).lines();
        let m = read_line(&mut lines).await.unwrap().unwrap();
        assert!(matches!(m, FromAgent::Ready(v) if v["tap"] == json!(true)));
        w.write_all(b"x").unwrap();
        let mut f = std::fs::File::from(got);
        let mut x = [0u8; 1];
        f.read_exact(&mut x).unwrap();
        assert_eq!(&x, b"x");
    }
}
