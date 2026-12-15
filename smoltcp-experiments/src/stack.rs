//! One end of the virtual link: a smoltcp interface with the run's TCP
//! sockets, driven by a tokio task.
//!
//! smoltcp is synchronous; [`run`] polls the interface whenever something
//! can change: a packet arrived from the carrier, the carrier took queued
//! packets after smoltcp was refused a transmit token, or a smoltcp timer
//! (`Interface::poll_delay`: delayed ACK, retransmission) or a sender's
//! deadline is due. Between those it sleeps; it never spins. Each round
//! processes every packet that arrived, lets the workload move data in and
//! out of the sockets, then sends; while that makes progress the loop goes
//! round again at once (yielding to the runtime when its cooperative budget
//! is used up).

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use smoltcp::{
    iface::{Config, Interface, PollIngressSingleResult, PollResult, SocketHandle, SocketSet},
    socket::tcp::{self, CongestionControl, State},
    time::{Duration as SmolDuration, Instant as SmolInstant},
    wire::{HardwareAddress, IpAddress, IpCidr, Ipv4Address},
};
use tokio::sync::{oneshot, watch};

use crate::{
    link::{LinkDevice, Queue},
    report::{ConnSide, SideResult, secs},
    spec::{self, Cc, RunSpec},
};

/// Addresses on the virtual link. The dialer connects from ports
/// `FIRST_PORT + index` to the listener's `PORT`.
const DIALER_ADDR: Ipv4Address = Ipv4Address::new(10, 0, 0, 1);
const LISTENER_ADDR: Ipv4Address = Ipv4Address::new(10, 0, 0, 2);
const PORT: u16 = 5001;
const FIRST_PORT: u16 = 49152;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Dialer,
    Listener,
}

/// A TCP connection of the workload.
struct Conn {
    handle: SocketHandle,
    /// Index of the connection: the dialer's local port minus `FIRST_PORT`
    /// (the listener learns it from the remote port).
    index: Option<usize>,
    sends: bool,
    established: bool,
    /// Bytes still to send (sender).
    remaining: u64,
    deadline: Option<Instant>,
    closed: bool,
    side: ConnSide,
}

/// Runs one end until `stop` turns true. Sends a snapshot of the result to
/// `done` once this end's part of the workload is complete (the sender's
/// data and FIN are acknowledged, or the receiver has every byte and the
/// FIN), then goes on serving the link (acknowledging the peer's FIN) until
/// stopped. Returns the final result.
pub async fn run(
    role: Role,
    spec: RunSpec,
    out: Arc<Queue>,
    inq: Arc<Queue>,
    done: oneshot::Sender<SideResult>,
    mut stop: watch::Receiver<bool>,
) -> SideResult {
    let t = &spec.tcp;
    let clock = Instant::now();
    let smol_now = || SmolInstant::from_micros(clock.elapsed().as_micros() as i64);
    let mut device = LinkDevice::new(t.mtu, t.checksums, out.clone(), inq.clone());
    let mut config = Config::new(HardwareAddress::Ip);
    config.random_seed = spec.run ^ (role as u64 + 1);
    let mut iface = Interface::new(config, &mut device, smol_now());
    let (local, remote) = match role {
        Role::Dialer => (DIALER_ADDR, LISTENER_ADDR),
        Role::Listener => (LISTENER_ADDR, DIALER_ADDR),
    };
    iface.update_ip_addrs(|a| {
        a.push(IpCidr::new(IpAddress::Ipv4(local), 24))
            .expect("one address");
    });
    let mut sockets = SocketSet::new(Vec::new());
    let sends = (role == Role::Dialer) == (spec.direction == spec::Direction::Upload);
    let mut conns = Vec::new();
    for i in 0..spec.connections {
        let mut s = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; t.rx_buffer]),
            tcp::SocketBuffer::new(vec![0; t.tx_buffer]),
        );
        s.set_congestion_control(match t.cc {
            Cc::None => CongestionControl::None,
            Cc::Reno => CongestionControl::Reno,
            Cc::Cubic => CongestionControl::Cubic,
        });
        s.set_nagle_enabled(t.nagle);
        s.set_ack_delay(t.ack_delay_ms.map(SmolDuration::from_millis));
        let index = match role {
            Role::Dialer => {
                let r = s.connect(
                    iface.context(),
                    (IpAddress::Ipv4(remote), PORT),
                    FIRST_PORT + i as u16,
                );
                if let Err(e) = r {
                    return failed(format!("connect: {e}"));
                }
                Some(i)
            }
            Role::Listener => {
                if let Err(e) = s.listen(PORT) {
                    return failed(format!("listen: {e}"));
                }
                None
            }
        };
        conns.push(Conn {
            handle: sockets.add(s),
            index,
            sends,
            established: false,
            remaining: 0,
            deadline: None,
            closed: false,
            side: ConnSide::default(),
        });
    }

    let mut done = Some(done);
    let mut error = None;
    let mut zero_delays = 0;
    let mut waited = Duration::ZERO;
    loop {
        tokio::task::coop::consume_budget().await;
        device.stats.polls += 1;
        // `Interface::poll` in three parts, with the workload between
        // receiving and sending: the ACKs then advertise the window after
        // the application has read, and new data goes out at once.
        device.begin();
        let t = smol_now();
        iface.poll_maintenance(t);
        while iface.poll_ingress_single(t, &mut device, &mut sockets)
            != PollIngressSingleResult::None
        {}
        let now = Instant::now();
        let mut progress = false;
        for c in &mut conns {
            let s = sockets.get_mut::<tcp::Socket>(c.handle);
            progress |= step(c, s, &spec, clock, now);
        }
        while iface.poll_egress(smol_now(), &mut device, &mut sockets) != PollResult::None {}
        device.flush();

        if done.is_some() && conns.iter().all(|c| c.side.done) {
            let snapshot = result(&conns, &device, None, role);
            let _ = done.take().expect("checked").send(snapshot);
        }
        if *stop.borrow() {
            break;
        }
        if done.is_some() && (out.is_closed() || inq.is_closed()) {
            error = Some("the carrier closed before the run was complete".to_string());
            break;
        }
        if progress || device.has_input() {
            continue;
        }

        // Nothing to do now: wait for the carrier, a timer or the stop.
        let timer = match iface.poll_delay(smol_now(), &sockets) {
            None => None,
            Some(d) if d.total_micros() > 0 => Some(Duration::from_micros(d.total_micros())),
            // smoltcp wants to send but the carrier is full: wait for room.
            Some(_) if device.blocked => None,
            // smoltcp asks to be polled again at once although it sent what
            // it could; poll again, but do not spin if it keeps asking.
            Some(_) => {
                zero_delays += 1;
                if zero_delays < 3 {
                    continue;
                }
                device.stats.spin_guards += 1;
                Some(Duration::from_millis(1))
            }
        };
        zero_delays = 0;
        let deadline = conns
            .iter()
            .filter(|c| c.sends && !c.closed)
            .filter_map(|c| c.deadline)
            .min();
        device.stats.waits += 1;
        let wait_start = Instant::now();
        tokio::select! {
            r = stop.changed() => if r.is_err() { break },
            _ = inq.filled() => {}
            _ = out.drained(), if device.blocked => {}
            _ = tokio::time::sleep(timer.unwrap_or_default()), if timer.is_some() => {}
            _ = tokio::time::sleep_until(deadline.unwrap_or(now).into()), if deadline.is_some() => {}
        }
        waited += wait_start.elapsed();
        device.stats.idle_s = secs(waited);
        device.stats.busy_s = secs(clock.elapsed().saturating_sub(waited));
    }
    out.close();
    result(&conns, &device, error, role)
}

fn failed(error: String) -> SideResult {
    SideResult {
        error: Some(error),
        ..SideResult::default()
    }
}

/// Moves data in or out of one socket; returns whether anything changed.
fn step(c: &mut Conn, s: &mut tcp::Socket, spec: &RunSpec, clock: Instant, now: Instant) -> bool {
    if c.side.done {
        return false;
    }
    let at = || Some(secs(now - clock));
    let mut progress = false;
    if !c.established {
        if !matches!(s.state(), State::Established | State::CloseWait) {
            // The dialer's connect was refused (the listener's sockets
            // listen from the start, so this should not happen).
            if c.index.is_some() && s.state() == State::Closed {
                c.side.index = c.index.unwrap_or(0);
                c.side.done = true;
                c.side.error = Some("connection refused".into());
                return true;
            }
            return false;
        }
        c.established = true;
        progress = true;
        if c.index.is_none() {
            c.index = s
                .remote_endpoint()
                .map(|e| usize::from(e.port.wrapping_sub(FIRST_PORT)));
        }
        let index = c.index.unwrap_or(0);
        c.side.index = index;
        if c.sends {
            c.remaining = spec.amount_of(index);
            c.deadline = Some(now + spec.duration());
            c.side.first_s = at();
        }
    }
    if c.sends {
        if !c.closed {
            if c.remaining == 0 || c.deadline.is_some_and(|d| now >= d) {
                s.close();
                c.closed = true;
                progress = true;
            } else {
                while s.can_send() && c.remaining > 0 {
                    let offset = c.side.bytes;
                    let n = s
                        .send(|buf| {
                            let n = buf.len().min(c.remaining.try_into().unwrap_or(usize::MAX));
                            if spec.verify {
                                spec::fill(&mut buf[..n], offset);
                            }
                            (n, n)
                        })
                        .unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    c.side.bytes += n as u64;
                    c.remaining -= n as u64;
                    progress = true;
                }
            }
        }
        match s.state() {
            // The FIN (and so everything before it) is acknowledged.
            State::FinWait2 | State::TimeWait if c.closed => {
                c.side.done = true;
                c.side.last_s = at();
                progress = true;
            }
            State::Closed => {
                c.side.done = true;
                c.side.error = Some("connection reset".into());
                progress = true;
            }
            _ => {}
        }
    } else {
        while s.can_recv() {
            let offset = c.side.bytes;
            let verify = spec.verify;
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
                c.side.error = Some(format!("received data differs at offset {at_offset}"));
            }
            c.side.bytes += n as u64;
            if c.side.first_s.is_none() {
                c.side.first_s = at();
            }
            c.side.last_s = at();
            c.side.received_at(secs(now - clock));
            progress = true;
        }
        if !s.may_recv() {
            // The FIN arrived and everything before it was read.
            c.side.done = true;
            if s.state() == State::Closed && c.side.error.is_none() {
                c.side.error = Some("connection reset".into());
            }
            if c.side.last_s.is_none() {
                c.side.last_s = at();
            }
            s.close();
            progress = true;
        }
    }
    progress
}

fn result(conns: &[Conn], device: &LinkDevice, error: Option<String>, role: Role) -> SideResult {
    SideResult {
        conns: conns
            .iter()
            .map(|c| {
                let mut side = c.side.clone();
                if let Some(i) = c.index {
                    let (local, remote) = match role {
                        Role::Dialer => (FIRST_PORT + i as u16, PORT),
                        Role::Listener => (PORT, FIRST_PORT + i as u16),
                    };
                    side.index = i;
                    side.tcp = device.sniffer.flow(local, remote);
                }
                side
            })
            .collect(),
        link: Some(device.stats.clone()),
        error,
        ..SideResult::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        local,
        spec::{Carrier, Direction, Tcp},
    };

    fn spec(direction: Direction, mtu: usize, buffer: usize, queue: usize) -> RunSpec {
        RunSpec {
            run: 7,
            carrier: Carrier::Pipe,
            direction,
            connections: 3,
            duration_s: 30.0,
            amount: Some(3 * 1_000_003),
            verify: true,
            tcp: Tcp {
                mtu,
                rx_buffer: buffer,
                tx_buffer: buffer,
                cc: Cc::Reno,
                nagle: true,
                ack_delay_ms: Some(10),
                checksums: true,
                queue,
            },
            requests: None,
            router: None,
        }
    }

    /// Short transfers over the in-memory pipe, with and without delay,
    /// with a small carrier queue: every byte arrives, in order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn local_transfers_arrive_intact() {
        for (direction, mtu, buffer, queue, delay) in [
            (Direction::Upload, 1500, 64 << 10, 4 << 10, 0),
            (Direction::Download, 9000, 256 << 10, 16 << 10, 5),
            (Direction::Upload, 65535, 512 << 10, 256 << 10, 2),
        ] {
            let spec = spec(direction, mtu, buffer, queue);
            let run = local::run(spec.clone(), Duration::from_millis(delay), 64 << 10).await;
            let receiver = match direction {
                Direction::Upload => &run.listener,
                Direction::Download => &run.dialer,
            };
            assert!(run.dialer.complete(), "{:?}", run.dialer);
            assert!(run.listener.complete(), "{:?}", run.listener);
            let mut indexes: Vec<usize> = receiver.conns.iter().map(|c| c.index).collect();
            indexes.sort();
            assert_eq!(indexes, vec![0, 1, 2]);
            for c in &receiver.conns {
                assert_eq!(c.bytes, spec.amount_of(c.index), "{c:?}");
            }
            // Nothing is dropped, so nothing is sent twice.
            for side in [&run.dialer, &run.listener] {
                for c in &side.conns {
                    assert_eq!(c.tcp.as_ref().map(|t| t.retransmits), Some(0), "{c:?}");
                }
            }
        }
    }
}
