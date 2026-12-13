//! The virtual link between a smoltcp interface and its carrier.
//!
//! ```text
//!  smoltcp ── LinkDevice ── out: Queue ──> write_frames ──> byte stream ──> read_frames ──> in: Queue ── LinkDevice ── smoltcp
//! ```
//!
//! Every IP packet travels as a 4-byte big-endian length and the packet.
//! Nothing is dropped: the device hands out transmit tokens only while its
//! outgoing [`Queue`] holds less than its limit, so a full carrier leaves the
//! data in the TCP sockets' buffers, and `read_frames` stops reading while
//! the incoming queue is full, so the byte stream's own flow control slows
//! the sender. Memory stays bounded by the two limits (plus one packet each,
//! and the replies to packets being processed).

use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use serde::{Deserialize, Serialize};
use smoltcp::{
    phy::{self, ChecksumCapabilities, DeviceCapabilities, Medium},
    time::Instant as SmolInstant,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Notify, mpsc},
};

/// Packets or framed bytes on their way between a stack and its carrier,
/// with a byte limit. One producer and one consumer.
#[derive(Debug)]
pub struct Queue {
    items: Mutex<VecDeque<Bytes>>,
    /// Bytes pushed and not released yet (the consumer releases them once
    /// they are written or processed).
    bytes: AtomicUsize,
    max_bytes: AtomicUsize,
    limit: usize,
    closed: AtomicBool,
    /// Wakes the consumer: something was pushed, or the queue was closed.
    filled: Notify,
    /// Wakes the producer: bytes were released, or the queue was closed.
    drained: Notify,
}

impl Queue {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            items: Mutex::new(VecDeque::new()),
            bytes: AtomicUsize::new(0),
            max_bytes: AtomicUsize::new(0),
            limit,
            closed: AtomicBool::new(false),
            filled: Notify::new(),
            drained: Notify::new(),
        })
    }

    pub fn push(&self, items: impl IntoIterator<Item = Bytes>) {
        let mut n = 0;
        {
            let mut q = self.items.lock().expect("poisoned");
            for b in items {
                n += b.len();
                q.push_back(b);
            }
        }
        let now = self.bytes.fetch_add(n, Ordering::AcqRel) + n;
        self.max_bytes.fetch_max(now, Ordering::Relaxed);
        self.filled.notify_one();
    }

    /// Moves every queued item to `into`; returns how many bytes.
    pub fn take_all(&self, into: &mut VecDeque<Bytes>) -> usize {
        let mut q = self.items.lock().expect("poisoned");
        let n = q.iter().map(Bytes::len).sum();
        into.extend(q.drain(..));
        n
    }

    pub fn release(&self, n: usize) {
        self.bytes.fetch_sub(n, Ordering::AcqRel);
        self.drained.notify_one();
    }

    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Acquire)
    }

    pub fn is_full(&self) -> bool {
        self.bytes() >= self.limit
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes.load(Ordering::Relaxed)
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.filled.notify_one();
        self.drained.notify_one();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Resolves after the next push or close (or at once if one happened
    /// since the last call).
    pub async fn filled(&self) {
        self.filled.notified().await
    }

    /// Resolves after the next release or close (or at once if one happened
    /// since the last call).
    pub async fn drained(&self) {
        self.drained.notified().await
    }
}

/// Counters of one end of the link.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LinkStats {
    pub packets_out: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub bytes_in: u64,
    /// Transmit tokens refused because the outgoing queue was full.
    pub tx_refused: u64,
    /// Largest number of bytes in the outgoing and incoming queues.
    pub max_out_queue: usize,
    pub max_in_queue: usize,
    /// Iterations of the poll loop, and how many of them waited.
    pub polls: u64,
    pub waits: u64,
    /// Waits of 1 ms because smoltcp asked to be polled at once without
    /// anything to do (should stay 0).
    pub spin_guards: u64,
    /// Seconds the poll loop spent waiting, and the rest of its time (on
    /// the CPU or waiting to be scheduled).
    pub idle_s: f64,
    pub busy_s: f64,
}

/// The smoltcp device of one end: IP packets (`Medium::Ip`) from and to the
/// carrier queues.
pub struct LinkDevice {
    caps: DeviceCapabilities,
    out: Arc<Queue>,
    inq: Arc<Queue>,
    /// Packets taken from `inq`, not yet given to smoltcp.
    rx: VecDeque<Bytes>,
    /// Bytes of packets given to smoltcp since the last flush.
    rx_consumed: usize,
    /// Framed packets from smoltcp, not yet pushed to `out`.
    tx: BytesMut,
    /// smoltcp was refused a transmit token since the last `begin`.
    pub blocked: bool,
    pub stats: LinkStats,
    pub sniffer: Sniffer,
}

impl LinkDevice {
    pub fn new(mtu: usize, checksums: bool, out: Arc<Queue>, inq: Arc<Queue>) -> Self {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = mtu;
        if !checksums {
            caps.checksum = ChecksumCapabilities::ignored();
        }
        Self {
            caps,
            out,
            inq,
            rx: VecDeque::new(),
            rx_consumed: 0,
            tx: BytesMut::new(),
            blocked: false,
            stats: LinkStats::default(),
            sniffer: Sniffer::default(),
        }
    }

    /// Takes the packets that arrived; call before `Interface::poll`.
    pub fn begin(&mut self) {
        self.blocked = false;
        self.inq.take_all(&mut self.rx);
    }

    /// Gives what smoltcp sent to the carrier and frees the queue space of
    /// what it received; call after `Interface::poll`.
    pub fn flush(&mut self) {
        if !self.tx.is_empty() {
            self.out.push([self.tx.split().freeze()]);
        }
        if self.rx_consumed > 0 {
            self.inq.release(std::mem::take(&mut self.rx_consumed));
        }
        self.stats.max_out_queue = self.out.max_bytes();
        self.stats.max_in_queue = self.inq.max_bytes();
    }

    /// Packets arrived that smoltcp has not seen yet.
    pub fn has_input(&self) -> bool {
        !self.rx.is_empty() || self.inq.bytes() > self.rx_consumed
    }
}

impl phy::Device for LinkDevice {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _now: SmolInstant) -> Option<(RxToken, TxToken<'_>)> {
        let packet = self.rx.pop_front()?;
        self.rx_consumed += packet.len();
        self.stats.packets_in += 1;
        self.stats.bytes_in += packet.len() as u64;
        self.sniffer.inbound(&packet);
        // A reply to a received packet is always allowed: it is small, and
        // refusing it could leave the packet unprocessed.
        let tx = TxToken {
            buf: &mut self.tx,
            stats: &mut self.stats,
            sniffer: &mut self.sniffer,
        };
        Some((RxToken(packet), tx))
    }

    fn transmit(&mut self, _now: SmolInstant) -> Option<TxToken<'_>> {
        if self.out.bytes() + self.tx.len() >= self.out.limit {
            self.blocked = true;
            self.stats.tx_refused += 1;
            return None;
        }
        Some(TxToken {
            buf: &mut self.tx,
            stats: &mut self.stats,
            sniffer: &mut self.sniffer,
        })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        self.caps.clone()
    }
}

pub struct RxToken(Bytes);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

pub struct TxToken<'a> {
    buf: &'a mut BytesMut,
    stats: &'a mut LinkStats,
    sniffer: &'a mut Sniffer,
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let start = self.buf.len();
        self.buf.put_u32(len as u32);
        self.buf.resize(start + 4 + len, 0);
        let packet = &mut self.buf[start + 4..];
        let r = f(packet);
        self.sniffer.outbound(packet);
        self.stats.packets_out += 1;
        self.stats.bytes_out += len as u64;
        r
    }
}

/// Writes the framed packets of `out` to `w` until `out` is closed and
/// empty, then shuts `w` down (finishes the stream).
pub async fn write_frames<W: AsyncWrite + Unpin>(out: Arc<Queue>, mut w: W) -> io::Result<()> {
    let mut batch = VecDeque::new();
    let result = async {
        loop {
            let n = out.take_all(&mut batch);
            if batch.is_empty() {
                if out.is_closed() {
                    return w.shutdown().await;
                }
                out.filled().await;
                continue;
            }
            for b in batch.drain(..) {
                w.write_all(&b).await?;
            }
            out.release(n);
        }
    }
    .await;
    out.close();
    result
}

/// Bytes read from the carrier at once (at most).
const READ_CHUNK: usize = 256 * 1024;

/// Reads length-prefixed packets from `r` into `inq` until the end of the
/// stream, stopping while `inq` is full. Packets larger than `max_packet`
/// are an error. Closes `inq` at the end.
pub async fn read_frames<R: AsyncRead + Unpin>(
    inq: Arc<Queue>,
    mut r: R,
    max_packet: usize,
) -> io::Result<()> {
    let mut buf = BytesMut::new();
    let result = async {
        loop {
            let mut packets = Vec::new();
            while let Some(p) = next_frame(&mut buf, max_packet)? {
                packets.push(p);
            }
            if !packets.is_empty() {
                inq.push(packets);
            }
            while inq.is_full() && !inq.is_closed() {
                inq.drained().await;
            }
            if inq.is_closed() {
                return Ok(());
            }
            if buf.capacity() - buf.len() < max_packet.min(READ_CHUNK / 4) + 4 {
                buf.reserve(READ_CHUNK);
            }
            if r.read_buf(&mut buf).await? == 0 {
                return if buf.is_empty() {
                    Ok(())
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "stream ended inside a packet",
                    ))
                };
            }
        }
    }
    .await;
    inq.close();
    result
}

/// The next complete packet at the start of `buf`, if any.
fn next_frame(buf: &mut BytesMut, max_packet: usize) -> io::Result<Option<Bytes>> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes(buf[..4].try_into().expect("4 bytes")) as usize;
    if len == 0 || len > max_packet {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("packet of {len} bytes (MTU {max_packet})"),
        ));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    buf.advance(4);
    Ok(Some(buf.split_to(len).freeze()))
}

/// Copies `r` to `w`, each chunk `delay` after it was read: a one-way delay
/// without a bandwidth limit (everything in flight is held in memory).
pub async fn delay_line<R, W>(mut r: R, mut w: W, delay: Duration) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<(tokio::time::Instant, Bytes)>();
    let read = async move {
        let mut buf = BytesMut::new();
        loop {
            buf.reserve(READ_CHUNK);
            if r.read_buf(&mut buf).await? == 0 {
                return Ok::<_, io::Error>(());
            }
            let due = tokio::time::Instant::now() + delay;
            if tx.send((due, buf.split().freeze())).is_err() {
                return Ok(());
            }
        }
    };
    let write = async move {
        while let Some((due, b)) = rx.recv().await {
            tokio::time::sleep_until(due).await;
            w.write_all(&b).await?;
        }
        w.shutdown().await
    };
    tokio::try_join!(read, write).map(|_| ())
}

/// TCP counters of one connection, from the packets that pass the device.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FlowStats {
    /// Segments sent, and those of them without data (pure ACKs and window
    /// updates).
    pub segments_out: u64,
    pub acks_out: u64,
    /// Payload bytes sent, retransmissions included.
    pub data_bytes_out: u64,
    /// Segments sent again (their sequence number was sent before), and
    /// their bytes.
    pub retransmits: u64,
    pub retransmitted_bytes: u64,
    /// Largest number of bytes sent and not acknowledged, seen when sending
    /// (the window actually used).
    pub max_inflight: u64,
    /// Largest receive window the peer advertised (scaled).
    pub max_peer_window: u64,
    /// Segments from the peer advertising a zero window.
    pub zero_windows_in: u64,
}

#[derive(Default)]
struct Flow {
    stats: FlowStats,
    /// Highest sequence number sent (the end of the highest segment).
    snd_max: Option<u32>,
    /// Highest acknowledgement received.
    snd_una: Option<u32>,
    local_scale: bool,
    peer_scale: Option<u8>,
}

/// Reads the TCP headers of the packets that pass a device.
#[derive(Default)]
pub struct Sniffer {
    /// By (local port, remote port).
    flows: HashMap<(u16, u16), Flow>,
}

struct Segment {
    src: u16,
    dst: u16,
    seq: u32,
    ack: Option<u32>,
    syn: bool,
    fin: bool,
    window: u16,
    window_scale: Option<u8>,
    payload: usize,
}

/// `a < b` in sequence number space.
fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn parse_tcp(p: &[u8]) -> Option<Segment> {
    if p.len() < 20 || p[0] >> 4 != 4 || p[9] != 6 {
        return None;
    }
    let ihl = usize::from(p[0] & 0x0f) * 4;
    let total = usize::from(u16::from_be_bytes([p[2], p[3]])).min(p.len());
    let t = p.get(ihl..total)?;
    if t.len() < 20 {
        return None;
    }
    let be16 = |i: usize| u16::from_be_bytes([t[i], t[i + 1]]);
    let be32 = |i: usize| u32::from_be_bytes([t[i], t[i + 1], t[i + 2], t[i + 3]]);
    let off = usize::from(t[12] >> 4) * 4;
    let flags = t[13];
    let mut window_scale = None;
    let mut opts = t.get(20..off)?;
    while let Some((&kind, rest)) = opts.split_first() {
        match kind {
            0 => break,
            1 => opts = rest,
            _ => {
                let len = usize::from(*rest.first()?);
                if len < 2 || len > opts.len() {
                    break;
                }
                if kind == 3 && len == 3 {
                    window_scale = Some(opts[2]);
                }
                opts = &opts[len..];
            }
        }
    }
    Some(Segment {
        src: be16(0),
        dst: be16(2),
        seq: be32(4),
        ack: (flags & 0x10 != 0).then(|| be32(8)),
        syn: flags & 0x02 != 0,
        fin: flags & 0x01 != 0,
        window: be16(14),
        window_scale,
        payload: t.len().saturating_sub(off),
    })
}

impl Sniffer {
    fn outbound(&mut self, packet: &[u8]) {
        let Some(s) = parse_tcp(packet) else { return };
        let f = self.flows.entry((s.src, s.dst)).or_default();
        f.stats.segments_out += 1;
        if s.syn {
            f.local_scale = s.window_scale.is_some();
        }
        if s.payload == 0 {
            f.stats.acks_out += 1;
        }
        f.stats.data_bytes_out += s.payload as u64;
        let len = s.payload as u32 + u32::from(s.syn) + u32::from(s.fin);
        let end = s.seq.wrapping_add(len);
        if len > 0
            && let Some(max) = f.snd_max
            && seq_lt(s.seq, max)
        {
            f.stats.retransmits += 1;
            f.stats.retransmitted_bytes += u64::from(len.min(max.wrapping_sub(s.seq)));
        }
        if f.snd_max.is_none_or(|m| seq_lt(m, end)) {
            f.snd_max = Some(end);
        }
        if let (Some(max), Some(una)) = (f.snd_max, f.snd_una) {
            let inflight = u64::from(max.wrapping_sub(una));
            if inflight < 1 << 31 {
                f.stats.max_inflight = f.stats.max_inflight.max(inflight);
            }
        }
    }

    fn inbound(&mut self, packet: &[u8]) {
        let Some(s) = parse_tcp(packet) else { return };
        let f = self.flows.entry((s.dst, s.src)).or_default();
        if s.syn {
            f.peer_scale = s.window_scale;
        }
        if let Some(ack) = s.ack
            && f.snd_una.is_none_or(|u| seq_lt(u, ack))
        {
            f.snd_una = Some(ack);
        }
        // Windows in SYN segments are never scaled.
        let shift = match (s.syn, f.local_scale, f.peer_scale) {
            (false, true, Some(p)) => p.min(14),
            _ => 0,
        };
        f.stats.max_peer_window = f.stats.max_peer_window.max(u64::from(s.window) << shift);
        if s.window == 0 && !s.syn {
            f.stats.zero_windows_in += 1;
        }
    }

    /// The counters of the connection between these ports.
    pub fn flow(&self, local_port: u16, remote_port: u16) -> Option<FlowStats> {
        self.flows
            .get(&(local_port, remote_port))
            .map(|f| f.stats.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_with_back_pressure() {
        let out = Queue::new(1024);
        let inq = Queue::new(1024);
        let (r, w) = tokio::io::simplex(100);
        let writer = tokio::spawn(write_frames(out.clone(), w));
        let reader = tokio::spawn(read_frames(inq.clone(), r, 1500));
        let packets: Vec<Bytes> = (0..200u32)
            .map(|i| Bytes::from(vec![i as u8; 1 + (i as usize * 7) % 1500]))
            .collect();
        let mut framed = BytesMut::new();
        for p in &packets {
            framed.put_u32(p.len() as u32);
            framed.extend_from_slice(p);
        }
        out.push([framed.freeze()]);
        out.close();

        // Nobody consumes: the reader stops near the limit (it reads at most
        // 100 bytes at a time here), and the writer waits.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            (1024..1024 + 1500 + 100).contains(&inq.bytes()),
            "{}",
            inq.bytes()
        );
        assert!(out.bytes() > 0);

        let mut got = VecDeque::new();
        while got.len() < packets.len() {
            let n = inq.take_all(&mut got);
            inq.release(n);
            if got.len() < packets.len() {
                inq.filled().await;
            }
        }
        assert!(got.iter().eq(packets.iter()));
        writer.await.unwrap().unwrap();
        reader.await.unwrap().unwrap();
        assert_eq!((out.bytes(), inq.bytes()), (0, 0));
    }

    #[test]
    fn oversized_frame_is_an_error() {
        let mut buf = BytesMut::new();
        buf.put_u32(9001);
        assert!(next_frame(&mut buf, 9000).is_err());
    }
}
