//! A VPN download of the shaped-line cells of `relay-compare.yml`, in
//! virtual time, with the two stacks of the `old` row linked in: the
//! requestor on `ya-smoltcp` 0.1.0 (smoltcp 0.8.1, yagna's VPN stack, set as
//! `ya-relay-stack` 0.5.0 sets it, polled on packets in and every 250 ms)
//! and the VM stand-in on smoltcp 0.14.0 (the crates.io release, as
//! `ya-relay-measure` pins it, Cubic, 4 MiB buffers, Nagle off, delayed ACK
//! 40 ms).
//!
//! Between them the router of `harness/relay-test/netns.sh`: per direction
//! netem's one-way delay, then tbf (rate, burst, byte limit). A frame
//! travels as ya-relay sends it: frame + 168 bytes of message + 51 of
//! encryption and header = UDP payload; on the wire + 8 UDP + 20 IP + 14
//! Ethernet, split into IP fragments above an MTU of 1500 (the receiving
//! kernel keeps a fragment whose partner was lost for 30 s, at most 4 MiB).
//! Each node handles one packet at a time, each costing it a processing
//! time (`--req-proc-us`, `--vm-proc-us`, varied by `--jitter`).
//!
//! The receiver checks every byte it reads. smoltcp's debug messages are
//! counted (a "too many holes" is a segment the receiver's assembler
//! discarded, whichever stack receives).
//! `--fix front,overlap,remove` (or the environment variables
//! `REPRO_FIX_FRONT`, `REPRO_FIX_OVERLAP`, `REPRO_FIX_REMOVE`) switches on
//! the patched old stack's fixes (README.md).

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};

// ---------------------------------------------------------------- logging

#[derive(Default)]
struct LogState {
    now_us: u64,
    holes: Vec<(u64, String)>,
    other: BTreeMap<String, u64>,
}

thread_local! {
    static LOGS: RefCell<LogState> = RefCell::new(LogState::default());
}

struct Logger;
impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Debug
    }
    fn log(&self, r: &log::Record) {
        let msg = format!("{}", r.args());
        LOGS.with(|l| {
            let mut l = l.borrow_mut();
            if msg.contains("too many holes") {
                let t = l.now_us;
                l.holes.push((t, msg));
            } else {
                // Message kind without the numbers.
                let kind: String = msg
                    .chars()
                    .map(|c| if c.is_ascii_digit() { '#' } else { c })
                    .collect();
                let key = format!("{}: {}", r.target().split("::").next().unwrap_or(""), kind);
                *l.other.entry(key).or_insert(0) += 1;
            }
        });
    }
    fn flush(&self) {}
}

fn set_log_now(t: u64) {
    LOGS.with(|l| l.borrow_mut().now_us = t);
}

// ---------------------------------------------------------------- packets

#[derive(Clone, Debug)]
struct Seg {
    src_port: u16,
    seq: u32,
    ack: Option<u32>,
    len: usize,
    syn: bool,
    fin: bool,
    win: u16,
}

fn parse(p: &[u8]) -> Option<Seg> {
    use smoltcp::wire::{Ipv4Packet, TcpPacket};
    let ip = Ipv4Packet::new_checked(p).ok()?;
    let tcp = TcpPacket::new_checked(ip.payload()).ok()?;
    Some(Seg {
        src_port: tcp.src_port(),
        seq: tcp.seq_number().0 as u32,
        ack: if tcp.ack() {
            Some(tcp.ack_number().0 as u32)
        } else {
            None
        },
        len: tcp.payload().len(),
        syn: tcp.syn(),
        fin: tcp.fin(),
        win: tcp.window_len(),
    })
}

// ---------------------------------------------------------------- the line

/// One direction of the router: netem's delay, then tbf.
struct Line {
    rate: f64, // bytes per µs
    delay: u64,
    burst: f64,
    limit: usize,
    /// Fragments on their way to tbf: (time they reach it, datagram id, wire bytes).
    netem: VecDeque<(u64, u64, usize)>,
    tokens: f64,
    tokens_at: u64,
    queue: VecDeque<(u64, usize)>,
    backlog: usize,
    drops: u64,
}

impl Line {
    fn new(rate_bps: f64, delay_us: u64, burst: usize, limit: usize) -> Self {
        Line {
            rate: rate_bps / 8.0 / 1e6,
            delay: delay_us,
            burst: burst as f64,
            limit,
            netem: VecDeque::new(),
            tokens: burst as f64,
            tokens_at: 0,
            queue: VecDeque::new(),
            backlog: 0,
            drops: 0,
        }
    }
    fn refill(&mut self, now: u64) {
        let dt = now.saturating_sub(self.tokens_at) as f64;
        self.tokens = (self.tokens + dt * self.rate).min(self.burst);
        self.tokens_at = now;
    }
    fn next_event(&self) -> Option<u64> {
        let a = self.netem.front().map(|x| x.0);
        let b = self.queue.front().map(|&(_, len)| {
            let need = len as f64 - self.tokens;
            if need <= 0.0 {
                self.tokens_at
            } else {
                self.tokens_at + (need / self.rate).ceil() as u64
            }
        });
        match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    /// Advances to `now`; returns the fragments that left tbf, and those
    /// it dropped.
    fn step(&mut self, now: u64, left: &mut Vec<(u64, u64)>, dropped: &mut Vec<u64>) {
        loop {
            // Earliest of: a fragment reaching tbf, the head leaving tbf.
            let arr = self.netem.front().map(|x| x.0).filter(|&t| t <= now);
            self.refill(arr.unwrap_or(now).min(now));
            let dep = self.queue.front().and_then(|&(_, len)| {
                let need = len as f64 - self.tokens;
                let t = if need <= 0.0 {
                    self.tokens_at
                } else {
                    self.tokens_at + (need / self.rate).ceil() as u64
                };
                (t <= now).then_some(t)
            });
            match (arr, dep) {
                (Some(a), Some(d)) if d <= a => self.depart(d, left),
                (_, Some(d)) if arr.is_none() => self.depart(d, left),
                (Some(a), _) => {
                    let (_, id, len) = self.netem.pop_front().unwrap();
                    self.refill(a);
                    if self.backlog + len > self.limit {
                        self.drops += 1;
                        dropped.push(id);
                    } else {
                        self.backlog += len;
                        self.queue.push_back((id, len));
                    }
                }
                _ => break,
            }
        }
        self.refill(now);
    }
    fn depart(&mut self, t: u64, left: &mut Vec<(u64, u64)>) {
        self.refill(t);
        let (id, len) = self.queue.pop_front().unwrap();
        self.tokens -= len as f64;
        self.backlog -= len;
        left.push((t, id));
    }
}

/// Wire bytes of the fragments of an IP packet of `ip` bytes sent by
/// ya-relay (frame + 168 + 51 = UDP payload).
fn fragments(ip: usize) -> Vec<usize> {
    let udp = ip + 14 + 168 + 51 + 8;
    if udp + 20 <= 1500 {
        vec![udp + 20 + 14]
    } else {
        let mut v = Vec::new();
        let mut rest = udp;
        while rest > 0 {
            let part = rest.min(1480);
            v.push(part + 20 + 14);
            rest -= part;
        }
        v
    }
}

// ---------------------------------------------------------------- stacks

/// The byte at stream offset `k`: the receiver checks every byte it reads.
fn pat(k: u64) -> u8 {
    (k.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as u8
}
static BAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FIRST_BAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
fn fill(b: &mut [u8], at: u64) {
    for (j, x) in b.iter_mut().enumerate() {
        *x = pat(at + j as u64);
    }
}
fn check(b: &[u8], at: u64) {
    let mut bad = 0;
    for (j, x) in b.iter().enumerate() {
        if *x != pat(at + j as u64) {
            if bad == 0 {
                FIRST_BAD.fetch_min(at + j as u64, std::sync::atomic::Ordering::Relaxed);
            }
            bad += 1;
        }
    }
    BAD.fetch_add(bad, std::sync::atomic::Ordering::Relaxed);
}

trait Node {
    fn deliver(&mut self, p: Vec<u8>);
    fn poll(&mut self, now: u64) -> Vec<Vec<u8>>;
    fn wake(&mut self, now: u64) -> Option<u64>;
    fn app(&mut self, now: u64) -> Vec<u64>;
}

mod n014 {
    use super::*;
    use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
    use smoltcp::phy::{self, DeviceCapabilities, Medium};
    use smoltcp::socket::tcp;
    use smoltcp::time::{Duration, Instant};
    use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, Ipv4Address};

    pub struct Dev {
        rx: VecDeque<Vec<u8>>,
        tx: Vec<Vec<u8>>,
        mtu: usize,
    }
    pub struct Rx(Vec<u8>);
    pub struct Tx<'a>(&'a mut Vec<Vec<u8>>);
    impl phy::Device for Dev {
        type RxToken<'a> = Rx;
        type TxToken<'a> = Tx<'a>;
        fn receive(&mut self, _: Instant) -> Option<(Rx, Tx<'_>)> {
            let p = self.rx.pop_front()?;
            Some((Rx(p), Tx(&mut self.tx)))
        }
        fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
            Some(Tx(&mut self.tx))
        }
        fn capabilities(&self) -> DeviceCapabilities {
            let mut c = DeviceCapabilities::default();
            c.medium = Medium::Ip;
            c.max_transmission_unit = self.mtu;
            c
        }
    }
    impl phy::RxToken for Rx {
        fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
            f(&self.0)
        }
    }
    impl phy::TxToken for Tx<'_> {
        fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
            let mut b = vec![0; len];
            let r = f(&mut b);
            self.0.push(b);
            r
        }
    }

    pub struct Node014 {
        dev: Dev,
        iface: Interface,
        sockets: SocketSet<'static>,
        handles: Vec<SocketHandle>,
        sender: bool,
        got: Vec<u64>,
        sent: Vec<u64>,
    }

    pub struct Opts {
        pub addr: [u8; 4],
        pub mtu: usize,
        pub sender: bool,
        pub listen: bool,
        pub conns: usize,
        pub peer: [u8; 4],
        pub cc: String,
        pub rx: usize,
        pub tx: usize,
        pub ack_delay_ms: u64,
        pub seed: u64,
    }

    impl Node014 {
        pub fn new(o: Opts) -> Self {
            let mut dev = Dev {
                rx: VecDeque::new(),
                tx: Vec::new(),
                mtu: o.mtu,
            };
            let mut config = Config::new(HardwareAddress::Ip);
            config.random_seed = o.seed;
            let mut iface = Interface::new(config, &mut dev, Instant::from_micros(0));
            let [a, b, c, d] = o.addr;
            iface.update_ip_addrs(|x| {
                x.push(IpCidr::new(
                    IpAddress::Ipv4(Ipv4Address::new(a, b, c, d)),
                    24,
                ))
                .unwrap();
            });
            let mut sockets = SocketSet::new(Vec::new());
            let mut handles = Vec::new();
            for i in 0..o.conns {
                let mut s = tcp::Socket::new(
                    tcp::SocketBuffer::new(vec![0; o.rx]),
                    tcp::SocketBuffer::new(vec![0; o.tx]),
                );
                s.set_congestion_control(match o.cc.as_str() {
                    "cubic" => tcp::CongestionControl::Cubic,
                    "reno" => tcp::CongestionControl::Reno,
                    _ => tcp::CongestionControl::None,
                });
                s.set_nagle_enabled(false);
                s.set_ack_delay(Some(Duration::from_millis(o.ack_delay_ms)));
                if o.listen {
                    s.listen(5000).unwrap();
                } else {
                    let [a, b, c, d] = o.peer;
                    s.connect(
                        iface.context(),
                        (IpAddress::Ipv4(Ipv4Address::new(a, b, c, d)), 5000),
                        40000 + i as u16,
                    )
                    .unwrap();
                }
                handles.push(sockets.add(s));
            }
            Node014 {
                dev,
                iface,
                sockets,
                handles,
                sender: o.sender,
                got: vec![0; o.conns],
                sent: vec![0; o.conns],
            }
        }
    }

    impl Node for Node014 {
        fn deliver(&mut self, p: Vec<u8>) {
            self.dev.rx.push_back(p);
        }
        fn poll(&mut self, now: u64) -> Vec<Vec<u8>> {
            let t = Instant::from_micros(now as i64);
            for _ in 0..1000 {
                self.app(now);
                let r = self.iface.poll(t, &mut self.dev, &mut self.sockets);
                self.app(now);
                let more = self.iface.poll_at(t, &self.sockets).is_some_and(|x| x <= t);
                if matches!(r, smoltcp::iface::PollResult::None) && !more && self.dev.rx.is_empty()
                {
                    break;
                }
            }
            std::mem::take(&mut self.dev.tx)
        }
        fn wake(&mut self, now: u64) -> Option<u64> {
            self.iface
                .poll_at(Instant::from_micros(now as i64), &self.sockets)
                .map(|x| x.total_micros().max(0) as u64)
        }
        fn app(&mut self, _now: u64) -> Vec<u64> {
            for (i, h) in self.handles.iter().enumerate() {
                let s = self.sockets.get_mut::<tcp::Socket>(*h);
                if self.sender {
                    if s.may_send() {
                        let at = self.sent[i];
                        if let Ok(n) = s.send(|b| {
                            fill(b, at);
                            (b.len(), b.len())
                        }) {
                            self.sent[i] += n as u64;
                        }
                    }
                } else if s.can_recv() {
                    let at = self.got[i];
                    if let Ok(n) = s.recv(|b| {
                        check(b, at);
                        (b.len(), b.len())
                    }) {
                        self.got[i] += n as u64;
                    }
                }
            }
            self.got.clone()
        }
    }
}

mod n081 {
    use super::*;
    use smoltcp_081::iface::{Interface, InterfaceBuilder, SocketHandle};
    use smoltcp_081::phy::{self, DeviceCapabilities, Medium};
    use smoltcp_081::socket::TcpSocket;
    use smoltcp_081::socket::TcpSocketBuffer;
    use smoltcp_081::time::{Duration, Instant};
    use smoltcp_081::wire::{IpAddress, IpCidr, Ipv4Address};

    pub struct Dev {
        rx: VecDeque<Vec<u8>>,
        tx: Vec<Vec<u8>>,
        mtu: usize,
    }
    pub struct Rx(Vec<u8>);
    pub struct Tx<'a>(&'a mut Vec<Vec<u8>>);
    impl<'a> phy::Device<'a> for Dev {
        type RxToken = Rx;
        type TxToken = Tx<'a>;
        fn receive(&'a mut self) -> Option<(Rx, Tx<'a>)> {
            let p = self.rx.pop_front()?;
            Some((Rx(p), Tx(&mut self.tx)))
        }
        fn transmit(&'a mut self) -> Option<Tx<'a>> {
            Some(Tx(&mut self.tx))
        }
        fn capabilities(&self) -> DeviceCapabilities {
            let mut c = DeviceCapabilities::default();
            c.medium = Medium::Ip;
            c.max_transmission_unit = self.mtu;
            c
        }
    }
    impl phy::RxToken for Rx {
        fn consume<R, F>(mut self, _: Instant, f: F) -> smoltcp_081::Result<R>
        where
            F: FnOnce(&mut [u8]) -> smoltcp_081::Result<R>,
        {
            f(&mut self.0)
        }
    }
    impl phy::TxToken for Tx<'_> {
        fn consume<R, F>(self, _: Instant, len: usize, f: F) -> smoltcp_081::Result<R>
        where
            F: FnOnce(&mut [u8]) -> smoltcp_081::Result<R>,
        {
            let mut b = vec![0; len];
            let r = f(&mut b);
            self.0.push(b);
            r
        }
    }

    pub struct Node081 {
        iface: Interface<'static, Dev>,
        handles: Vec<SocketHandle>,
        sender: bool,
        got: Vec<u64>,
        sent: Vec<u64>,
        /// Polled on packets in and on this tick (yagna: 250 ms), not on
        /// its own timers.
        tick: u64,
    }

    impl Node081 {
        pub fn new(o: n014::Opts, tick_us: u64) -> Self {
            let dev = Dev {
                rx: VecDeque::new(),
                tx: Vec::new(),
                mtu: o.mtu,
            };
            let [a, b, c, d] = o.addr;
            let mut iface = InterfaceBuilder::new(dev, vec![])
                .random_seed(o.seed)
                .ip_addrs(vec![IpCidr::new(
                    IpAddress::Ipv4(Ipv4Address([a, b, c, d])),
                    24,
                )])
                .finalize();
            let mut handles = Vec::new();
            for i in 0..o.conns {
                let mut s = TcpSocket::new(
                    TcpSocketBuffer::new(vec![0; o.rx]),
                    TcpSocketBuffer::new(vec![0; o.tx]),
                );
                // ya-relay-stack 0.5.0 `socket.rs:372-375` with its defaults.
                s.set_nagle_enabled(false);
                s.set_timeout(Some(Duration::from_secs(120)));
                s.set_keep_alive(Some(Duration::from_secs(30)));
                s.set_ack_delay(Some(Duration::from_millis(o.ack_delay_ms)));
                let h = iface.add_socket(s);
                let (s, cx) = iface.get_socket_and_context::<TcpSocket>(h);
                if o.listen {
                    s.listen(5000).unwrap();
                } else {
                    let [a, b, c, d] = o.peer;
                    s.connect(
                        cx,
                        (IpAddress::Ipv4(Ipv4Address([a, b, c, d])), 5000),
                        40000 + i as u16,
                    )
                    .unwrap();
                }
                handles.push(h);
            }
            Node081 {
                iface,
                handles,
                sender: o.sender,
                got: vec![0; o.conns],
                sent: vec![0; o.conns],
                tick: tick_us,
            }
        }
    }

    impl Node for Node081 {
        fn deliver(&mut self, p: Vec<u8>) {
            self.iface.device_mut().rx.push_back(p);
        }
        fn poll(&mut self, now: u64) -> Vec<Vec<u8>> {
            let t = Instant::from_micros(now as i64);
            for _ in 0..1000 {
                self.app(now);
                let r = self.iface.poll(t);
                self.app(now);
                let busy = matches!(r, Ok(true)) || !self.iface.device().rx.is_empty();
                if !busy {
                    break;
                }
            }
            std::mem::take(&mut self.iface.device_mut().tx)
        }
        fn wake(&mut self, now: u64) -> Option<u64> {
            match now.checked_div(self.tick) {
                Some(ticks) => Some((ticks + 1) * self.tick),
                None => self
                    .iface
                    .poll_at(Instant::from_micros(now as i64))
                    .map(|x| x.total_micros().max(0) as u64),
            }
        }
        fn app(&mut self, _now: u64) -> Vec<u64> {
            for (i, h) in self.handles.iter().enumerate() {
                let s = self.iface.get_socket::<TcpSocket>(*h);
                if self.sender {
                    if s.may_send() {
                        let at = self.sent[i];
                        if let Ok(n) = s.send(|b| {
                            fill(b, at);
                            (b.len(), b.len())
                        }) {
                            self.sent[i] += n as u64;
                        }
                    }
                } else if s.can_recv() {
                    let at = self.got[i];
                    if let Ok(n) = s.recv(|b| {
                        check(b, at);
                        (b.len(), b.len())
                    }) {
                        self.got[i] += n as u64;
                    }
                }
            }
            self.got.clone()
        }
    }
}

// ---------------------------------------------------------------- the run

struct Args {
    rate: f64,
    rtt_ms: f64,
    queue: Option<usize>,
    vm_mtu: usize,
    req_mtu: usize,
    conns: usize,
    secs: u64,
    receiver: String,
    vm_cc: String,
    seed: u64,
    trace: bool,
    upload: bool,
    reasm: bool,
    req_proc: f64,
    vm_proc: f64,
    jitter: f64,
}

fn args() -> Args {
    let mut a = Args {
        rate: 100e6,
        rtt_ms: 36.0,
        queue: None,
        vm_mtu: 1220,
        req_mtu: 1386,
        conns: 1,
        secs: 30,
        receiver: "081".into(),
        vm_cc: "cubic".into(),
        seed: 1,
        trace: false,
        upload: false,
        reasm: true,
        req_proc: 0.0,
        vm_proc: 0.0,
        jitter: 0.0,
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    if v.iter().any(|x| x == "-h" || x == "--help") {
        print!("{USAGE}");
        std::process::exit(0);
    }
    let mut i = 0;
    while i < v.len() {
        let k = v[i].as_str();
        let val = v.get(i + 1).cloned().unwrap_or_default();
        match k {
            "--rate-mbit" => a.rate = val.parse::<f64>().unwrap() * 1e6,
            "--rtt-ms" => a.rtt_ms = val.parse().unwrap(),
            "--queue" => a.queue = Some(val.parse().unwrap()),
            "--vm-mtu" => a.vm_mtu = val.parse().unwrap(),
            "--req-mtu" => a.req_mtu = val.parse().unwrap(),
            "--conns" => a.conns = val.parse().unwrap(),
            "--secs" => a.secs = val.parse().unwrap(),
            "--receiver" => a.receiver = val.clone(),
            "--vm-cc" => a.vm_cc = val.clone(),
            "--seed" => a.seed = val.parse().unwrap(),
            "--req-proc-us" => a.req_proc = val.parse().unwrap(),
            "--vm-proc-us" => a.vm_proc = val.parse().unwrap(),
            "--jitter" => a.jitter = val.parse().unwrap(),
            // The patched old stack reads its switches from the environment
            // when its code first runs, after this.
            "--fix" => {
                for f in val.split(',') {
                    std::env::set_var(fix_var(f), "1");
                }
            }
            "--trace" => {
                a.trace = true;
                i -= 1;
            }
            "--upload" => {
                a.upload = true;
                i -= 1;
            }
            "--no-reasm-limit" => {
                a.reasm = false;
                i -= 1;
            }
            _ => panic!("unknown argument {k} (--help)"),
        }
        i += 2;
    }
    a
}

const USAGE: &str = "\
vpn-download-sim [OPTIONS]: one simulated VPN download (or upload), 30 s

  --rate-mbit N      the line's rate each way (100)
  --rtt-ms N         round trip; netem delays each way by half (36)
  --queue BYTES      tbf's queue (one bandwidth-delay product)
  --vm-mtu N         the VM's IP MTU (1220; its MSS is 40 less)
  --req-mtu N        the requestor's IP MTU (1386, yagna's)
  --conns N          TCP connections (1)
  --secs N           length of the run (30)
  --receiver 081|014 the requestor's TCP: ya-smoltcp 0.1.0 or smoltcp 0.14
  --vm-cc cubic|reno|none  the VM's congestion control (cubic)
  --seed N           seed of the stacks and the jitter (1)
  --req-proc-us X    the requestor's time per packet in or out (0)
  --vm-proc-us X     the VM's time per packet in or out (0)
  --jitter F         each processing time times 1 +- F, uniform (0)
  --fix LIST         switches of the old stack: front, overlap, remove
  --upload           the requestor sends
  --no-reasm-limit   no limit on the requestor's reassembly memory
  --trace            every data segment, ACK and drop, after the summary
";

/// The environment variable of one of the patched old stack's switches.
fn fix_var(name: &str) -> &'static str {
    match name {
        "front" => "REPRO_FIX_FRONT",
        "overlap" => "REPRO_FIX_OVERLAP",
        "remove" => "REPRO_FIX_REMOVE",
        f => panic!("--fix {f}: front, overlap or remove"),
    }
}

const REQ: [u8; 4] = [10, 0, 0, 1];
const VM: [u8; 4] = [10, 0, 0, 2];

/// A datagram on its way: its IP packet and how many fragments are still
/// expected at the far end.
struct Dgram {
    pkt: Vec<u8>,
    left: usize,
    lost: bool,
    to_req: bool,
    sent: u64,
}

fn main() {
    log::set_boxed_logger(Box::new(Logger)).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let a = args();
    let one_way = (a.rtt_ms * 500.0) as u64;
    let bdp = (a.rate / 8.0 * a.rtt_ms / 1000.0) as usize;
    let queue = a.queue.unwrap_or(bdp);
    let burst = ((a.rate / 8.0 / 1000.0) as usize).max(2 * 1514);
    // Towards the requestor and towards the VM.
    let mut lines = [
        Line::new(a.rate, one_way, burst, queue),
        Line::new(a.rate, one_way, burst, queue),
    ];

    let vm_sends = !a.upload;
    let vm_opts = n014::Opts {
        addr: VM,
        mtu: a.vm_mtu,
        sender: vm_sends,
        listen: true,
        conns: a.conns,
        peer: REQ,
        cc: a.vm_cc.clone(),
        rx: 4 << 20,
        tx: 4 << 20,
        ack_delay_ms: 40,
        seed: a.seed.wrapping_mul(7) + 3,
    };
    let req_opts = n014::Opts {
        addr: REQ,
        mtu: a.req_mtu,
        sender: !vm_sends,
        listen: false,
        conns: a.conns,
        peer: VM,
        cc: "none".into(),
        rx: 4 << 20,
        tx: 128 << 10,
        ack_delay_ms: 40,
        seed: a.seed.wrapping_mul(13) + 5,
    };
    let mut vm: Box<dyn Node> = Box::new(n014::Node014::new(vm_opts));
    let mut req: Box<dyn Node> = match a.receiver.as_str() {
        "081" => Box::new(n081::Node081::new(req_opts, 250_000)),
        "014" => Box::new(n014::Node014::new(req_opts)),
        r => panic!("receiver {r}"),
    };

    let end = a.secs * 1_000_000;
    let mut dgrams: BTreeMap<u64, Dgram> = BTreeMap::new();
    let mut next_id = 0u64;
    let mut per_sec: Vec<Vec<u64>> = Vec::new();
    let mut last_got = vec![0u64; a.conns];
    let mut sec_mark = 1_000_000u64;
    // Reassembly memory at the requestor (truesize of held fragments) and
    // when each held one expires.
    let mut held: VecDeque<(u64, usize)> = VecDeque::new();
    let mut held_bytes = 0usize;
    let mut refused = 0u64;
    let mut sent_data = 0u64;
    let mut trace_out: Vec<String> = Vec::new();
    // Initial polls: the requestor connects.
    let mut out_req = req.poll(0);
    let mut out_vm = vm.poll(0);
    let mut now = 0u64;
    let mut req_got = vec![0u64; a.conns];
    // One thread per node: every packet in or out costs it `proc` µs
    // (times 1 ± jitter), one after the other.
    let mut rng = a.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut rand = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        (rng >> 11) as f64 / (1u64 << 53) as f64
    };
    let cost =
        |base: f64, r: f64| -> u64 { (base * (1.0 + a.jitter * (2.0 * r - 1.0))).max(0.0) as u64 };
    let mut req_busy = 0u64;
    let mut vm_busy = 0u64;
    let mut req_in: VecDeque<(u64, Vec<u8>)> = VecDeque::new();
    let mut vm_in: VecDeque<(u64, Vec<u8>)> = VecDeque::new();
    loop {
        // Hand what the stacks sent to the lines.
        for (to_req, pkts) in [
            (true, std::mem::take(&mut out_vm)),
            (false, std::mem::take(&mut out_req)),
        ] {
            for p in pkts {
                if a.trace {
                    if let Some(s) = parse(&p) {
                        if s.len > 0 || s.syn || s.fin {
                            trace_out.push(format!(
                                "{now} {} seq {} len {}{}{}",
                                if to_req { "vm>" } else { "req>" },
                                s.seq,
                                s.len,
                                if s.syn { " SYN" } else { "" },
                                if s.fin { " FIN" } else { "" }
                            ));
                        } else if let Some(ack) = s.ack {
                            trace_out.push(format!(
                                "{now} {} ack {} win {} port {}",
                                if to_req { "vm>" } else { "req>" },
                                ack,
                                s.win,
                                s.src_port
                            ));
                        }
                    }
                }
                if to_req == vm_sends {
                    if let Some(s) = parse(&p) {
                        sent_data += s.len as u64;
                    }
                }
                let frags = fragments(p.len());
                let id = next_id;
                next_id += 1;
                // The sending node's thread hands it to its socket.
                let out_at = if to_req {
                    vm_busy = vm_busy.max(now) + cost(a.vm_proc, rand());
                    vm_busy
                } else {
                    req_busy = req_busy.max(now) + cost(a.req_proc, rand());
                    req_busy
                };
                let line = &mut lines[if to_req { 0 } else { 1 }];
                for f in &frags {
                    line.netem.push_back((out_at + line.delay, id, *f));
                }
                dgrams.insert(
                    id,
                    Dgram {
                        pkt: p,
                        left: frags.len(),
                        lost: false,
                        to_req,
                        sent: now,
                    },
                );
            }
        }
        // The next event.
        let mut t = end;
        for l in &lines {
            if let Some(x) = l.next_event() {
                t = t.min(x.max(now));
            }
        }
        if let Some(x) = vm.wake(now) {
            t = t.min(x.max(now));
        }
        if let Some(x) = req.wake(now) {
            t = t.min(x.max(now + 1));
        }
        if let Some(x) = req_in.front() {
            t = t.min(x.0.max(now));
        }
        if let Some(x) = vm_in.front() {
            t = t.min(x.0.max(now));
        }
        t = t.min(sec_mark);
        if t >= end && now >= end {
            break;
        }
        now = t.max(now);
        set_log_now(now);
        while now >= sec_mark {
            let got = req.app(now);
            let got = if vm_sends { got } else { vm.app(now) };
            per_sec.push(got.iter().zip(&last_got).map(|(g, l)| g - l).collect());
            last_got = got.clone();
            sec_mark += 1_000_000;
        }
        while held.front().is_some_and(|h| h.0 <= now) {
            let (_, b) = held.pop_front().unwrap();
            held_bytes -= b;
        }
        // Advance the lines; deliver complete datagrams.
        let mut arrived_req = Vec::new();
        let mut arrived_vm = Vec::new();
        for (li, line) in lines.iter_mut().enumerate() {
            let mut left = Vec::new();
            let mut dropped = Vec::new();
            line.step(now, &mut left, &mut dropped);
            for id in dropped {
                if let Some(d) = dgrams.get_mut(&id) {
                    if a.trace && d.to_req == vm_sends {
                        if let Some(s) = parse(&d.pkt) {
                            trace_out.push(format!("{now} drop seq {} len {}", s.seq, s.len));
                        }
                    }
                    d.left -= 1;
                    if !d.lost && d.left > 0 && li == 0 && a.reasm {
                        // The other fragment arrives and is held for 30 s.
                        held.push_back((now + 30_000_000, 2304));
                        held_bytes += 2304;
                    }
                    d.lost = true;
                    if d.left == 0 {
                        dgrams.remove(&id);
                    }
                }
            }
            for (_, id) in left {
                let Some(d) = dgrams.get_mut(&id) else {
                    continue;
                };
                // A fragment the requestor's kernel refuses (memory full).
                if li == 0 && a.reasm && d.left > 1 && !d.lost && held_bytes > 4 << 20 {
                    refused += 1;
                    d.lost = true;
                }
                d.left -= 1;
                if d.left == 0 {
                    let d = dgrams.remove(&id).unwrap();
                    if !d.lost {
                        if li == 0 {
                            arrived_req.push(d.pkt);
                        } else {
                            arrived_vm.push(d.pkt);
                        }
                    }
                    let _ = d.sent;
                }
            }
        }
        for p in arrived_vm {
            vm_busy = vm_busy.max(now) + cost(a.vm_proc, rand());
            vm_in.push_back((vm_busy, p));
        }
        for p in arrived_req {
            req_busy = req_busy.max(now) + cost(a.req_proc, rand());
            req_in.push_back((req_busy, p));
        }
        while vm_in.front().is_some_and(|x| x.0 <= now) {
            let (_, p) = vm_in.pop_front().unwrap();
            vm.deliver(p);
            out_vm.extend(vm.poll(now));
        }
        let mut ready_req = Vec::new();
        while req_in.front().is_some_and(|x| x.0 <= now) {
            ready_req.push(req_in.pop_front().unwrap().1);
        }
        for p in ready_req {
            if a.trace {
                if let Some(s) = parse(&p) {
                    if s.len > 0 {
                        let before = LOGS.with(|l| l.borrow().holes.len());
                        req.deliver(p);
                        out_req.extend(req.poll(now));
                        let after = LOGS.with(|l| l.borrow().holes.len());
                        trace_out.push(format!(
                            "{now} at-req seq {} len {}{}",
                            s.seq,
                            s.len,
                            if after > before {
                                " DISCARDED (too many holes)"
                            } else {
                                ""
                            }
                        ));
                        continue;
                    }
                }
            }
            req.deliver(p);
            out_req.extend(req.poll(now));
        }
        // Timers and ticks.
        if vm.wake(now).is_some_and(|w| w <= now) {
            out_vm.extend(vm.poll(now));
        }
        if req.wake(now.saturating_sub(1)).is_some_and(|w| w <= now) {
            out_req.extend(req.poll(now));
        }
        req_got = if vm_sends { req.app(now) } else { vm.app(now) };
        if now >= end {
            break;
        }
    }
    let total: u64 = req_got.iter().sum();
    let mib = total as f64 / (1u64 << 20) as f64;
    let (holes, other) = LOGS.with(|l| {
        let l = l.borrow();
        (l.holes.clone(), l.other.clone())
    });
    println!(
        "rate {} Mbit/s rtt {} ms queue {} vm_mtu {} req_mtu {} conns {} receiver {} vm_cc {} seed {} upload {}",
        a.rate / 1e6,
        a.rtt_ms,
        queue,
        a.vm_mtu,
        a.req_mtu,
        a.conns,
        a.receiver,
        a.vm_cc,
        a.seed,
        a.upload
    );
    println!(
        "delivered {:.2} MiB in {} s = {:.3} MiB/s; per conn MiB {:?}; data sent {:.2} MiB; bottleneck drops to req {} to vm {}; fragments refused {}",
        mib,
        a.secs,
        mib / a.secs as f64,
        req_got.iter().map(|g| (*g as f64 / 1048576.0 * 100.0).round() / 100.0).collect::<Vec<_>>(),
        sent_data as f64 / 1048576.0,
        lines[0].drops,
        lines[1].drops,
        refused
    );
    let ps: Vec<String> = per_sec
        .iter()
        .map(|v| format!("{:.2}", v.iter().sum::<u64>() as f64 / 1048576.0))
        .collect();
    println!("per second MiB: {}", ps.join(" "));
    println!(
        "too many holes (an assembler discarded a segment): {}",
        holes.len()
    );
    let fb = FIRST_BAD.load(std::sync::atomic::Ordering::Relaxed);
    println!(
        "bytes read that differ from what was sent: {}{}",
        BAD.load(std::sync::atomic::Ordering::Relaxed),
        if fb == u64::MAX {
            String::new()
        } else {
            format!(" (first at stream offset {fb})")
        }
    );
    println!(
        "switches: front {} overlap {} remove {}; front-partial takes {}; removals with every slot full {}",
        smoltcp_081::repro::fix_front(),
        smoltcp_081::repro::fix_overlap(),
        smoltcp_081::repro::fix_remove(),
        smoltcp_081::repro::front_used(),
        smoltcp_081::repro::full_removes()
    );
    if let Some(first) = holes.first() {
        println!("  first at {:.3} s: {}", first.0 as f64 / 1e6, first.1);
    }
    if let Some(last) = holes.last() {
        println!("  last at {:.3} s: {}", last.0 as f64 / 1e6, last.1);
    }
    for (k, v) in &other {
        println!("log {v:>8}  {k}");
    }
    if a.trace {
        for l in trace_out {
            println!("T {l}");
        }
    }
}
