//! `fake-vm-agent`: a stand-in for the kernel agent of `--vm kernel`, for
//! tests on loopback only, where no network namespace and no TAP device
//! can be made (`harness/relay-test`, `RC_LOOPBACK=1`). It speaks the
//! agent's protocol (`vmkernel.rs`; `smoltcp-experiments/src/kernel/
//! proto.rs`) on its Unix socket, but instead of a TAP device it passes one
//! end of a Unix datagram socket pair (a frame per datagram), and instead of
//! Linux's TCP the smoltcp stand-in of `vpn.rs` (`Vm`) answers on the other
//! end, running the plan's work. It reports no kernel counters. Its figures
//! measure nothing; it lets the listener's side of `--vm kernel` (and of
//! `smoltcp-experiments listen --kernel-agent`) run end to end.

use std::net::Ipv4Addr;
use std::os::fd::AsFd;
use std::os::unix::net::UnixDatagram as StdDatagram;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use smoltcp::socket::tcp;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixDatagram, UnixListener, UnixStream};

use crate::vpn::{Vm, smol_now};

#[derive(Debug, Deserialize)]
enum ToAgent {
    Open(Box<Open>),
    Start { in_us: u64 },
    Stop,
}

/// The fields of the agent's plan used here.
#[derive(Debug, Deserialize)]
struct Open {
    addr: Ipv4Addr,
    mtu: usize,
    conns: Vec<Conn>,
    #[serde(default)]
    accept_any: bool,
}

#[derive(Debug, Deserialize)]
struct Conn {
    slot: usize,
    transfer: usize,
    index: usize,
    local_port: u16,
    remote_port: u16,
    end: Duration,
    work: Work,
}

#[derive(Debug, Clone, Copy, Deserialize)]
enum Work {
    Send { amount: u64 },
    Receive,
}

/// One connection's state here.
#[derive(Debug, Default)]
struct State {
    peer_port: Option<u16>,
    bytes: u64,
    established_s: Option<f64>,
    first_s: Option<f64>,
    last_s: Option<f64>,
    last_rx: Option<Instant>,
    stall_max_ms: f64,
    done: bool,
}

/// Serves sessions on `socket` until killed.
pub async fn serve(socket: &Path, pid_file: Option<PathBuf>) -> anyhow::Result<()> {
    let _ = std::fs::remove_file(socket);
    let l =
        UnixListener::bind(socket).with_context(|| format!("listening on {}", socket.display()))?;
    if let Some(p) = pid_file {
        std::fs::write(p, format!("{}\n", std::process::id()))?;
    }
    eprintln!("fake VM agent (smoltcp, no kernel) on {}", socket.display());
    loop {
        let (s, _) = l.accept().await?;
        if let Err(e) = session(s).await {
            eprintln!("fake VM agent: session failed: {e:#}");
        }
    }
}

async fn line(
    lines: &mut tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
) -> anyhow::Result<Option<ToAgent>> {
    match lines.next_line().await? {
        None => Ok(None),
        Some(l) => Ok(Some(serde_json::from_str(&l).context("a malformed line")?)),
    }
}

async fn write(w: &mut tokio::net::unix::OwnedWriteHalf, v: &Value) -> anyhow::Result<()> {
    let mut s = serde_json::to_vec(v)?;
    s.push(b'\n');
    w.write_all(&s).await?;
    Ok(())
}

/// Sends `fd` with the byte `F`, as the agent does.
async fn send_fd(s: &UnixStream, fd: std::os::fd::BorrowedFd<'_>) -> anyhow::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    use std::mem::MaybeUninit;
    loop {
        s.writable().await?;
        let r = s.try_io(tokio::io::Interest::WRITABLE, || {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut cmsg = SendAncillaryBuffer::new(&mut space);
            let fds = [fd];
            if !cmsg.push(SendAncillaryMessage::ScmRights(&fds)) {
                return Err(std::io::Error::other("no room for the descriptor"));
            }
            Ok(rustix::net::sendmsg(
                s,
                &[std::io::IoSlice::new(b"F")],
                &mut cmsg,
                SendFlags::empty(),
            )?)
        });
        match r {
            Ok(1) => return Ok(()),
            Ok(n) => bail!("sending the descriptor: {n} bytes sent"),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

async fn session(s: UnixStream) -> anyhow::Result<()> {
    let (rd, mut wr) = s.into_split();
    let mut lines = BufReader::new(rd).lines();
    let Some(ToAgent::Open(open)) = line(&mut lines).await? else {
        bail!("expected the run's plan");
    };
    let port = open.conns.first().map_or(5001, |c| c.local_port);
    if open.conns.iter().any(|c| c.local_port != port) {
        bail!("the fake VM agent listens on one port only");
    }
    let mut vm = Vm::at(open.addr.octets(), 16, port, open.conns.len(), open.mtu)?;
    let (mine, theirs) = StdDatagram::pair()?;
    send_fd(wr.as_ref(), theirs.as_fd()).await?;
    drop(theirs);
    mine.set_nonblocking(true)?;
    let dgram = UnixDatagram::from_std(mine)?;
    let [a, b, c, d] = open.addr.octets();
    write(
        &mut wr,
        &json!({"Ready": {
            "fake": "smoltcp 0.14 stand-in on a socket pair, no kernel",
            "tap": true,
            "mac": format!("a0:13:{a:02x}:{b:02x}:{c:02x}:{d:02x}"),
            "mtu": open.mtu,
            "accept_any": open.accept_any,
        }}),
    )
    .await?;
    let in_us = match line(&mut lines).await? {
        Some(ToAgent::Start { in_us }) => in_us,
        _ => return Ok(()),
    };
    let t0 = Instant::now() + Duration::from_micros(in_us);
    let at = |t: Instant| Some((t.saturating_duration_since(t0).as_secs_f64() * 1e6).round() / 1e6);
    let n = open.conns.len();
    let mut st: Vec<State> = (0..n).map(|_| State::default()).collect();
    // The connection each socket serves, once it has a peer.
    let mut owner: Vec<Option<usize>> = vec![None; vm.handles.len()];
    let zeros = vec![0u8; 64 << 10];
    let mut buf = vec![0u8; 1 << 16];
    let mut sent = vec![0u64; n];
    let mut next_progress = t0;
    let mut done_sent = false;
    let started = Instant::now();
    loop {
        let now = Instant::now();
        while let Ok(k) = dgram.try_recv(&mut buf) {
            vm.dev.rx.push_back(buf[..k].to_vec());
        }
        let snow = smol_now(vm.clock0, now);
        vm.iface.poll(snow, &mut vm.dev, &mut vm.sockets);
        let mut moved = false;
        for (k, h) in vm.handles.iter().enumerate() {
            let s = vm.sockets.get_mut::<tcp::Socket>(*h);
            if owner[k].is_none()
                && let Some(r) = s.remote_endpoint()
            {
                let taken: Vec<usize> = owner.iter().flatten().copied().collect();
                owner[k] = (0..n).find(|i| {
                    !taken.contains(i) && (open.accept_any || open.conns[*i].remote_port == r.port)
                });
                if let Some(i) = owner[k] {
                    st[i].peer_port = Some(r.port);
                }
            }
            let Some(i) = owner[k] else { continue };
            let (c, p) = (&mut st[i], &open.conns[i]);
            if c.established_s.is_none() && s.may_send() {
                c.established_s = at(now);
            }
            if c.established_s.is_none() || c.done {
                continue;
            }
            match p.work {
                Work::Send { amount } => {
                    if now < t0 + p.end && c.bytes < amount {
                        c.first_s.get_or_insert(at(now).unwrap_or(0.0));
                        while s.can_send() && c.bytes < amount {
                            let most = (amount - c.bytes).min(zeros.len() as u64) as usize;
                            let k = s.send_slice(&zeros[..most]).unwrap_or(0);
                            if k == 0 {
                                break;
                            }
                            c.bytes += k as u64;
                            moved = true;
                        }
                    } else if s.send_queue() == 0 {
                        s.close();
                        c.done = true;
                        c.last_s = at(now);
                    }
                }
                Work::Receive => {
                    while s.can_recv() {
                        let k = s.recv_slice(&mut buf).unwrap_or(0);
                        if k == 0 {
                            break;
                        }
                        if let Some(l) = c.last_rx {
                            c.stall_max_ms = c
                                .stall_max_ms
                                .max(now.duration_since(l).as_secs_f64() * 1e3);
                        }
                        c.last_rx = Some(now);
                        c.bytes += k as u64;
                        c.first_s.get_or_insert(at(now).unwrap_or(0.0));
                        c.last_s = at(now);
                        moved = true;
                    }
                    if !s.may_recv() {
                        s.close();
                        c.done = true;
                    }
                }
            }
        }
        if moved {
            vm.iface.poll(snow, &mut vm.dev, &mut vm.sockets);
        }
        for f in std::mem::take(&mut vm.dev.tx) {
            send_reading(&dgram, &f, &mut buf, &mut vm.dev.rx).await?;
        }
        if now >= next_progress {
            next_progress = now + Duration::from_millis(10);
            let mut changed: Vec<(usize, u64)> = Vec::new();
            for i in 0..n {
                if matches!(open.conns[i].work, Work::Receive) && st[i].bytes != sent[i] {
                    sent[i] = st[i].bytes;
                    changed.push((i, st[i].bytes));
                }
            }
            if !changed.is_empty() {
                write(&mut wr, &json!({ "Progress": changed })).await?;
            }
            if !done_sent && st.iter().all(|c| c.done) {
                done_sent = true;
                write(&mut wr, &json!("Done")).await?;
            }
        }
        if moved {
            tokio::task::yield_now().await;
            continue;
        }
        let mut until = next_progress;
        if let Some(d) = vm
            .iface
            .poll_delay(smol_now(vm.clock0, Instant::now()), &vm.sockets)
        {
            until = until.min(Instant::now() + Duration::from_micros(d.total_micros()));
        }
        tokio::select! {
            _ = dgram.readable() => {}
            _ = tokio::time::sleep_until(until.into()) => {}
            l = line(&mut lines) => match l {
                Ok(Some(ToAgent::Stop)) | Ok(None) | Err(_) => break,
                Ok(Some(_)) => {}
            },
        }
    }
    let conns: Vec<Value> = open
        .conns
        .iter()
        .zip(&st)
        .map(|(p, c)| {
            json!({
                "slot": p.slot,
                "transfer": p.transfer,
                "index": p.index,
                "client": false,
                "sends": matches!(p.work, Work::Send { .. }),
                "bytes": c.bytes,
                "established_s": c.established_s,
                "first_s": c.first_s,
                "last_s": c.last_s,
                "done": c.done,
                "error": (!c.done).then_some("not complete"),
                "stall_max_ms": (c.stall_max_ms * 10.0).round() / 10.0,
                "peer_port": if open.accept_any { c.peer_port } else { None },
            })
        })
        .collect();
    let report = json!({
        "fake": "smoltcp 0.14 stand-in on a socket pair, no kernel",
        "wall_s": (started.elapsed().as_secs_f64() * 1e3).round() / 1e3,
        "counters": {},
        "device": {},
    });
    write(
        &mut wr,
        &json!({"Result": {"conns": conns, "report": report}}),
    )
    .await?;
    Ok(())
}

/// Sends one frame to the listener, reading what the listener writes while
/// the socket pair is full. A TAP device never makes either side wait for
/// the other; a socket pair does, and the listener, which stops reading
/// while its carrier is full, waits to write too: had this side stopped
/// reading while it waited, each would wait for the other for good.
async fn send_reading(
    dgram: &UnixDatagram,
    frame: &[u8],
    buf: &mut [u8],
    rx: &mut std::collections::VecDeque<Vec<u8>>,
) -> std::io::Result<()> {
    loop {
        match dgram.try_send(frame) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        tokio::select! {
            r = dgram.writable() => r?,
            r = dgram.readable() => {
                r?;
                while let Ok(k) = dgram.try_recv(buf) {
                    rx.push_back(buf[..k].to_vec());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full socket pair: the frame waits, and what the other end writes
    /// meanwhile is read; once the other end reads, the frame goes.
    #[tokio::test]
    async fn a_full_pair_is_read_while_a_frame_waits() {
        let (a, b) = UnixDatagram::pair().unwrap();
        let frame = vec![7u8; 1200];
        let mut queued = 0;
        while a.try_send(&frame).is_ok() {
            queued += 1;
        }
        assert!(queued > 0, "the pair took no frame");
        let mut buf = vec![0u8; 1 << 16];
        let mut rx = std::collections::VecDeque::new();
        let peer = async {
            b.send(b"ack").await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut got = vec![0u8; 1 << 16];
            for _ in 0..=queued {
                b.recv(&mut got).await.unwrap();
            }
        };
        let (sent, ()) = tokio::join!(send_reading(&a, &frame, &mut buf, &mut rx), peer);
        sent.unwrap();
        assert_eq!(rx.len(), 1);
        assert_eq!(rx[0], b"ack");
    }

    /// A session without a peer: the plan in, a descriptor and `Ready`
    /// out, then `Start`, `Stop` and a result for every connection.
    #[tokio::test]
    async fn a_session_ends_with_a_result() {
        let dir = std::env::temp_dir().join(format!("fakevm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("agent.sock");
        let path = sock.clone();
        let srv = tokio::spawn(async move { serve(&path, None).await });
        for _ in 0..100 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let s = UnixStream::connect(&sock).await.unwrap();
        let conn = |i: usize, work: Value| {
            json!({"slot": i, "transfer": 0, "index": i, "peer": 0,
                   "peer_addr": "192.168.8.1", "lane": 0, "client": false,
                   "local_port": 5001, "remote_port": 0,
                   "start": {"secs": 0, "nanos": 0}, "end": {"secs": 1, "nanos": 0},
                   "work": work})
        };
        let open = json!({"Open": {
            "node": 1, "addr": "192.168.8.2", "mtu": 1220,
            "conns": [conn(0, json!("Receive")), conn(1, json!({"Send": {"amount": 10}}))],
            "verify": false, "stall": {"secs": 0, "nanos": 200_000_000},
            "cc": null, "nodelay": false, "sample": {"secs": 0, "nanos": 100_000_000},
            "accept_any": true}});
        let (rd, mut wr) = s.into_split();
        write(&mut wr, &open).await.unwrap();
        let fd = crate::vmkernel::recv_fd(rd.as_ref()).await.unwrap();
        assert!(fd.is_some(), "a descriptor");
        let mut lines = BufReader::new(rd).lines();
        let ready: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(ready["Ready"]["tap"], json!(true));
        assert_eq!(ready["Ready"]["mac"], json!("a0:13:c0:a8:08:02"));
        write(&mut wr, &json!({"Start": {"in_us": 0}}))
            .await
            .unwrap();
        write(&mut wr, &json!("Stop")).await.unwrap();
        let result = loop {
            let l = lines.next_line().await.unwrap().unwrap();
            let v: Value = serde_json::from_str(&l).unwrap();
            if v.get("Result").is_some() {
                break v;
            }
        };
        let conns = result["Result"]["conns"].as_array().unwrap();
        assert_eq!(conns.len(), 2);
        assert_eq!(conns[1]["sends"], json!(true));
        assert_eq!(conns[0]["error"], json!("not complete"));
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
