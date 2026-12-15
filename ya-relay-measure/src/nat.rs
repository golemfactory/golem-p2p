//! A port-restricted NAT for one node, to force the relayed path on one
//! machine.
//!
//! ya-relay uses a direct path when the relay server can reach a node at
//! the address it registered from: the server pings that address from
//! another socket (`server/src/server/ip_checker.rs`), and a node that
//! answers is "public". On loopback every node answers, and the client has
//! no setting to skip the direct path. So, for relayed runs, each node
//! talks to the server through this NAT: the node is given the NAT's inside
//! address as its relay address, and the NAT sends everything on to the
//! server from one outside socket that is connected to the server, so the
//! kernel delivers to it only datagrams from the server. The server's ping
//! from its other socket does not reach the node, the node is not public,
//! and two such nodes talk through the server. Neither the library nor the
//! server is changed.
//!
//! The NAT is a process of its own (two threads, one per direction), so its
//! CPU time is not counted as the node's. It adds one user-space hop per
//! direction at each node.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use serde_json::json;

pub fn run(listen: SocketAddr, server: SocketAddr, buffer: usize) -> anyhow::Result<()> {
    let inside = bind(listen, buffer)?;
    let outside = bind(SocketAddr::new(listen.ip(), 0), buffer)?;
    outside.connect(server)?;
    println!(
        "{}",
        json!({
            "event": "ready",
            "role": "nat",
            "pid": std::process::id(),
            "inside": inside.local_addr()?,
            "outside": outside.local_addr()?,
            "server": server,
        })
    );
    let node: Arc<OnceLock<SocketAddr>> = Arc::default();
    let (up, down) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let up_thread = {
        let (inside, outside, node, up) = (
            inside.try_clone()?,
            outside.try_clone()?,
            node.clone(),
            up.clone(),
        );
        std::thread::Builder::new().name("nat-up".into()).spawn(
            move || -> std::io::Result<()> {
                let mut buf = vec![0u8; 65536];
                loop {
                    let (n, from) = inside.recv_from(&mut buf)?;
                    // The first sender is the node; nobody else is let in.
                    if *node.get_or_init(|| from) != from {
                        continue;
                    }
                    if outside.send(&buf[..n]).is_ok() {
                        up.fetch_add(1, Ordering::Relaxed);
                    }
                }
            },
        )?
    };
    let down_thread = std::thread::Builder::new().name("nat-down".into()).spawn(
        move || -> std::io::Result<()> {
            let mut buf = vec![0u8; 65536];
            loop {
                let n = match outside.recv(&mut buf) {
                    Ok(n) => n,
                    // A connected UDP socket reports ICMP errors of earlier
                    // sends here; they are not datagrams.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => continue,
                    Err(e) => return Err(e),
                };
                if let Some(node) = node.get() {
                    if inside.send_to(&buf[..n], node).is_ok() {
                        down.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        },
    )?;
    let r = up_thread.join();
    let _ = down_thread.join();
    match r {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => anyhow::bail!("the NAT thread panicked"),
    }
}

fn bind(addr: SocketAddr, buffer: usize) -> anyhow::Result<UdpSocket> {
    let domain = socket2::Domain::for_address(addr);
    let s = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // The kernel caps these at net.core.rmem_max and wmem_max.
    s.set_recv_buffer_size(buffer)?;
    s.set_send_buffer_size(buffer)?;
    s.bind(&addr.into())?;
    Ok(s.into())
}
