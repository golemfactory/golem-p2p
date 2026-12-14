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
    time::{Duration, Instant},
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

use crate::scenario::TcpStack;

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
pub(crate) fn next_frame(buf: &mut BytesMut, max_packet: usize) -> io::Result<Option<Bytes>> {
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

/// A connection's state at one moment, from the packets that passed the
/// device (the per-second series, `run.series`). Counters are totals so
/// far.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct FlowGlance {
    /// Highest acknowledgement received, end of the highest segment sent,
    /// and the next byte expected from the peer (raw sequence numbers).
    pub snd_una: u32,
    pub snd_max: u32,
    pub rcv_nxt: u32,
    /// Bytes sent and not acknowledged (`snd_max - snd_una`).
    pub inflight: u64,
    /// Segments in the sniffer's list of segments not acknowledged yet.
    pub unacked: usize,
    pub segments_out: u64,
    pub retransmits: u64,
    pub hole_retransmits: u64,
    pub rto_events: u64,
    pub dup_acks_in: u64,
    /// The peer's last window, and this end's last advertised window
    /// (both scaled).
    pub peer_window: u64,
    pub window_out: u64,
    pub acks_out: u64,
    pub data_segments_in: u64,
    pub ooo_segments_in: u64,
    /// SACK blocks of the last ACK this end sent, and the bytes from the
    /// next expected byte to the highest SACK edge in it (the receiver's
    /// out-of-order span).
    pub sack_blocks_out: u8,
    pub ooo_span: u64,
    /// The emulated smoothed RTT, ms.
    pub srtt_ms: u32,
}

/// TCP counters of one connection, from the packets that pass the device.
///
/// The sending side's counters (retransmissions, duplicate ACKs received,
/// fast retransmits, timeouts, RTT) describe the data this end sends; the
/// receiving side's (segments in, out of order, duplicates, duplicate ACKs
/// sent) the data it receives. smoltcp 0.14 does not expose its own
/// counters, so these are inferred from the packets with smoltcp's rules
/// (see `Sniffer`).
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
    /// Duplicate ACKs received, as smoltcp counts them (no data, same
    /// acknowledgement and window as the previous segment, data
    /// outstanding).
    #[serde(default)]
    pub dup_acks_in: u64,
    /// Retransmissions of the first unacknowledged segment right after the
    /// third duplicate ACK (smoltcp's fast retransmit: one segment).
    #[serde(default)]
    pub fast_retransmits: u64,
    /// Retransmission timeouts: a retransmission of the first
    /// unacknowledged segment without three duplicate ACKs shortly before
    /// it. After one, smoltcp sends everything from that segment again.
    #[serde(default)]
    pub rto_events: u64,
    /// Third duplicate ACKs not followed by a fast retransmit within
    /// `FAST_RETRANSMIT_WITHIN` (the next retransmission came from a
    /// timeout). smoltcp 0.14 loses the fast retransmit when the device
    /// refuses to take the segment at that moment; 0.8.1 when it can send
    /// new data first (its retransmission timer then replaces the fast
    /// retransmit), or delays it while the device refuses.
    #[serde(default)]
    pub fast_retransmits_missed: u64,
    /// Retransmissions of the first unacknowledged segment without a fresh
    /// third duplicate ACK, too soon after the last progress (a new ACK or
    /// the previous retransmission of it) for a timeout (0.9 of the minimum
    /// RTO): a fast retransmit the device refused and that went out later,
    /// or SACK recovery resending a retransmission it found lost. Counted in
    /// `fast_retransmits` too (smoltcp 0.14 only).
    #[serde(default)]
    pub fast_retransmits_unarmed: u64,
    /// Retransmissions above the first unacknowledged segment that do not
    /// continue what was sent since the last rewind: the holes SACK
    /// recovery fills (and data skipped after a timeout).
    #[serde(default)]
    pub hole_retransmits: u64,
    /// Segments this end sent with a zero window.
    #[serde(default)]
    pub zero_windows_out: u64,
    /// Data segments received; of them, out of order (beyond the next
    /// expected byte) and duplicates (entirely acknowledged before: a
    /// spurious retransmission, or one after a lost ACK).
    #[serde(default)]
    pub data_segments_in: u64,
    #[serde(default)]
    pub ooo_segments_in: u64,
    #[serde(default)]
    pub dup_segments_in: u64,
    #[serde(default)]
    pub dup_bytes_in: u64,
    /// Out-of-order data segments this end did not answer before the next
    /// segment arrived: smoltcp acknowledges an out-of-order segment at
    /// once, unless it discards it (0.14: its assembler holds the most
    /// ranges it can, `assembler-max-segment-count`). Inferred from the
    /// packets; an ACK the device refused counts too.
    #[serde(default)]
    pub ooo_unanswered_in: u64,
    /// Pure ACKs sent that repeat the previous acknowledgement and window
    /// (this end reporting a hole or a duplicate).
    #[serde(default)]
    pub dup_acks_out: u64,
    /// Round-trip times of this end's data (every segment sent once, from
    /// sending to the first ACK covering it), ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<RttSummary>,
    /// smoltcp's retransmission timeout, emulated from the same samples
    /// smoltcp takes (one segment per round trip, RFC 6298, at least 1 s):
    /// at the end and the largest, ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rto_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rto_max_ms: Option<f64>,
    /// smoltcp's smoothed RTT and its variation (emulated), ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srtt_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rttvar_ms: Option<f64>,
    /// Largest data in flight in each second since this end first sent
    /// data: the congestion window in use, as far as the packets show it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inflight_per_s: Vec<u64>,
}

/// Percentiles of round-trip samples.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RttSummary {
    pub samples: u64,
    pub min: f64,
    pub p50: f64,
    pub p90: f64,
    pub p99: f64,
    pub max: f64,
    /// Samples of 1 s or more (smoltcp's minimum RTO).
    pub over_1s: u64,
}

/// Round-trip samples in buckets 2 % wide from 10 µs, enough for
/// percentiles without keeping every sample.
#[derive(Debug, Clone, Default)]
struct RttHistogram {
    buckets: Vec<u64>,
    count: u64,
    min: f64,
    max: f64,
    over_1s: u64,
}

const RTT_BASE_MS: f64 = 0.01;
const RTT_STEP: f64 = 1.02;

impl RttHistogram {
    fn add(&mut self, ms: f64) {
        let i = if ms <= RTT_BASE_MS {
            0
        } else {
            ((ms / RTT_BASE_MS).ln() / RTT_STEP.ln()) as usize + 1
        };
        if self.buckets.len() <= i {
            self.buckets.resize(i + 1, 0);
        }
        self.buckets[i] += 1;
        if self.count == 0 || ms < self.min {
            self.min = ms;
        }
        self.max = self.max.max(ms);
        self.count += 1;
        if ms >= 1000.0 {
            self.over_1s += 1;
        }
    }

    fn quantile(&self, q: f64) -> f64 {
        let target = ((self.count as f64 - 1.0) * q).round() as u64;
        let mut seen = 0;
        for (i, n) in self.buckets.iter().enumerate() {
            seen += n;
            if seen > target {
                // The bucket's upper bound, within the observed range.
                let upper = RTT_BASE_MS * RTT_STEP.powi(i as i32);
                return upper.clamp(self.min, self.max);
            }
        }
        self.max
    }

    fn summary(&self) -> Option<RttSummary> {
        if self.count == 0 {
            return None;
        }
        let r = |v: f64| (v * 100.0).round() / 100.0;
        Some(RttSummary {
            samples: self.count,
            min: r(self.min),
            p50: r(self.quantile(0.5)),
            p90: r(self.quantile(0.9)),
            p99: r(self.quantile(0.99)),
            max: r(self.max),
            over_1s: self.over_1s,
        })
    }
}

/// smoltcp's retransmission timer (`RttEstimator` in its `socket/tcp.rs`),
/// fed with the same events: one timed segment at a time, sampling
/// abandoned on any retransmission. 0.14 (RFC 6298): the first sample sets
/// the estimate, the RTO is 1 to 60 s and doubles on each expiry. 0.8.1:
/// the estimate starts at 300 ms with a deviation of 100 ms, the RTO is 10
/// ms to 10 s and does not double; after three retransmissions without a
/// sample the RTT estimate doubles instead.
#[derive(Debug, Clone)]
struct RtoEmulation {
    have: bool,
    srtt: u32,
    rttvar: u32,
    rto: u32,
    timing: Option<(Instant, u32)>,
    max_seq_sent: Option<u32>,
    rto_count: u8,
    rto_max: u32,
    v081: bool,
    /// Lower bound of the RTO (0.14), ms.
    min: u32,
}

impl Default for RtoEmulation {
    fn default() -> Self {
        Self {
            have: false,
            srtt: 0,
            rttvar: 0,
            rto: 1000,
            timing: None,
            max_seq_sent: None,
            rto_count: 0,
            rto_max: 1000,
            v081: false,
            min: 1000,
        }
    }
}

/// smoltcp 0.8.1's RTO from its estimate, ms.
fn rto_081(srtt: u32, rttvar: u32) -> u32 {
    (srtt + 5u32.max(rttvar * 4)).clamp(10, 10_000)
}

impl RtoEmulation {
    fn new(rules: TcpStack) -> Self {
        match rules {
            // Not used for the kernel (see `Sniffer`).
            TcpStack::V014 | TcpStack::Kernel => Self::default(),
            TcpStack::V081 => Self {
                have: true,
                srtt: 300,
                rttvar: 100,
                rto: rto_081(300, 100),
                rto_max: rto_081(300, 100),
                v081: true,
                ..Self::default()
            },
        }
    }

    fn sample(&mut self, rtt: u32) {
        if self.v081 {
            // 0.8.1 updates the deviation from the new average.
            self.srtt = (self.srtt * 7 + rtt).div_ceil(8);
            let diff = (self.srtt as i32 - rtt as i32).unsigned_abs();
            self.rttvar = (self.rttvar * 3 + diff).div_ceil(4);
            self.rto = rto_081(self.srtt, self.rttvar);
            self.rto_max = self.rto_max.max(self.rto);
            self.rto_count = 0;
            return;
        }
        if self.have {
            let diff = (self.srtt as i32 - rtt as i32).unsigned_abs();
            self.rttvar = (self.rttvar * 3 + diff).div_ceil(4);
            self.srtt = (self.srtt * 7 + rtt).div_ceil(8);
        } else {
            self.have = true;
            self.srtt = rtt;
            self.rttvar = rtt / 2;
        }
        let margin = 5u32.max(self.rttvar * 4);
        self.rto = (self.srtt + margin).clamp(self.min, 60_000);
        self.rto_max = self.rto_max.max(self.rto);
        self.rto_count = 0;
    }

    fn on_send(&mut self, now: Instant, end: u32) {
        if self.max_seq_sent.is_none_or(|m| seq_lt(m, end)) {
            self.max_seq_sent = Some(end);
            if self.timing.is_none() {
                self.timing = Some((now, end));
            }
        }
    }

    fn on_ack(&mut self, now: Instant, ack: u32) {
        if let Some((t, seq)) = self.timing
            && !seq_lt(ack, seq)
        {
            self.sample(now.saturating_duration_since(t).as_millis() as u32);
            self.timing = None;
        }
    }

    fn on_rto(&mut self) {
        if self.v081 {
            // 0.8.1 does not back off the timer (see `on_retransmit`).
            return;
        }
        self.rto = (self.rto * 2).min(60_000);
        self.rto_max = self.rto_max.max(self.rto);
        self.rto_count += 1;
        if self.rto_count >= 3 {
            self.rto_count = 0;
            self.have = false;
        }
    }

    /// Any retransmission, fast or after a timeout.
    fn on_retransmit(&mut self) {
        self.timing = None;
        if self.v081 {
            self.rto_count += 1;
            if self.rto_count >= 3 {
                self.rto_count = 0;
                self.srtt = (self.srtt * 2).min(10_000);
                self.rto = rto_081(self.srtt, self.rttvar);
                self.rto_max = self.rto_max.max(self.rto);
            }
        }
    }
}

/// A retransmission of the first unacknowledged segment this soon after
/// the third duplicate ACK is a fast retransmit; later, it comes from the
/// retransmission timer (at least 1 s in smoltcp 0.14, unless lowered;
/// 10 ms to 10 s in 0.8.1).
const FAST_RETRANSMIT_WITHIN: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Flow {
    stats: FlowStats,
    /// Highest sequence number sent (the end of the highest segment).
    snd_max: Option<u32>,
    /// Highest acknowledgement received.
    snd_una: Option<u32>,
    /// smoltcp's `remote_last_seq`: the end of the highest segment sent
    /// since the last timeout (a timeout rewinds it to `snd_una`). An ACK
    /// below it with data outstanding can be a duplicate.
    rls: Option<u32>,
    local_scale: bool,
    peer_scale: Option<u8>,
    /// Acknowledgement and (scaled) window of the last segment received,
    /// and the duplicate ACKs counted since the last new acknowledgement.
    last_ack_in: Option<u32>,
    last_win_in: Option<u64>,
    dup_acks: u32,
    /// When the third duplicate ACK arrived, if no retransmission followed
    /// yet.
    fast_armed: Option<Instant>,
    /// Acknowledgement and window of the last segment sent.
    last_ack_out: Option<u32>,
    /// The next byte expected from the peer: the end of the in-order data
    /// received, or this end's latest acknowledgement if higher (a filled
    /// hole).
    rcv_nxt: Option<u32>,
    last_win_out: Option<u16>,
    /// This end's window scale (from its SYN), and the SACK blocks of the
    /// last segment it sent with their highest right edge.
    local_shift: u8,
    sack_blocks_out: u8,
    sack_max_out: Option<u32>,
    /// Segments sent once and not yet acknowledged: end sequence number,
    /// time sent, whether sent again since.
    unacked: VecDeque<(u32, Instant, bool)>,
    rtt: RttHistogram,
    rto: RtoEmulation,
    first_send: Option<Instant>,
    /// The last progress of the retransmission timer (0.14 restarts it on
    /// a new ACK and on a retransmission of the first unacknowledged
    /// segment): no timeout comes sooner than the minimum RTO after it.
    progress_at: Option<Instant>,
    /// An out-of-order data segment received and not answered yet.
    ooo_pending: bool,
}

/// Reads the TCP headers of the packets that pass a device, and classifies
/// them with the rules of the smoltcp version that sends them:
///
/// * a duplicate ACK has no data, repeats the previous acknowledgement and
///   is below the end of what was sent since the last rewind; 0.14 also
///   requires the same window, 0.8.1 does not;
/// * a retransmission of the first unacknowledged segment within
///   `FAST_RETRANSMIT_WITHIN` of the third duplicate ACK is a fast
///   retransmit, any other one a timeout (after which both versions send
///   everything from there on again). 0.14's fast retransmit resends that
///   one segment; 0.8.1's rewinds like a timeout (go-back-N);
/// * the RTO is emulated with the version's estimator (`RtoEmulation`).
///
/// Linux's TCP (`TcpStack::Kernel`) recovers with SACK, RACK and tail loss
/// probes, which these rules do not describe: for a kernel node the sniffer
/// counts retransmissions, duplicate ACKs and the rest, but classifies no
/// retransmission as fast or as a timeout and emulates no RTO (the
/// kernel's own counters, TCP_INFO, say that instead).
#[derive(Default)]
pub struct Sniffer {
    /// By (remote IPv4 address, local port, remote port).
    flows: HashMap<(u32, u16, u16), Flow>,
    /// The time of the packets now passing (the stack's clock of this
    /// round); `None`: read the clock per packet.
    now: Option<Instant>,
    rules: TcpStack,
    /// The stack's minimum RTO if set (0.14 with the SACK-recovery patch;
    /// 1 s otherwise).
    min_rto: Option<Duration>,
    /// Look at no packet (`run.sniffer = false`): no TCP counters.
    off: bool,
}

struct Segment {
    src_ip: u32,
    dst_ip: u32,
    src: u16,
    dst: u16,
    seq: u32,
    ack: Option<u32>,
    syn: bool,
    fin: bool,
    window: u16,
    window_scale: Option<u8>,
    /// SACK blocks, and the highest right edge of them.
    sack_blocks: u8,
    sack_max: Option<u32>,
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
    let ip32 = |i: usize| u32::from_be_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
    let off = usize::from(t[12] >> 4) * 4;
    let flags = t[13];
    let mut window_scale = None;
    let (mut sack_blocks, mut sack_max) = (0u8, None);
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
                if kind == 5 && len >= 10 {
                    for b in opts[2..len].chunks_exact(8) {
                        let right = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
                        sack_blocks += 1;
                        if sack_max.is_none_or(|m| seq_lt(m, right)) {
                            sack_max = Some(right);
                        }
                    }
                }
                opts = &opts[len..];
            }
        }
    }
    Some(Segment {
        src_ip: ip32(12),
        dst_ip: ip32(16),
        src: be16(0),
        dst: be16(2),
        seq: be32(4),
        ack: (flags & 0x10 != 0).then(|| be32(8)),
        syn: flags & 0x02 != 0,
        fin: flags & 0x01 != 0,
        window: be16(14),
        window_scale,
        sack_blocks,
        sack_max,
        payload: t.len().saturating_sub(off),
    })
}

impl Sniffer {
    /// A sniffer classifying with the rules of smoltcp `rules` (the default
    /// is 0.14).
    pub fn new(rules: TcpStack) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    /// The sniffer of a stack whose minimum RTO is `min_rto` (`None`:
    /// smoltcp's own).
    pub fn with_min_rto(mut self, min_rto: Option<Duration>) -> Self {
        self.min_rto = min_rto;
        self
    }

    /// A sniffer that looks at no packet (`off`): it reports no flow.
    pub fn switched_off(mut self, off: bool) -> Self {
        self.off = off;
        self
    }

    /// Sets the time of the packets that pass until the next call.
    pub fn set_now(&mut self, now: Instant) {
        self.now = Some(now);
    }

    fn now(&self) -> Instant {
        self.now.unwrap_or_else(Instant::now)
    }

    fn flow_mut(&mut self, key: (u32, u16, u16)) -> &mut Flow {
        let rules = self.rules;
        let min = self.min_rto.map(|d| d.as_millis() as u32);
        self.flows.entry(key).or_insert_with(|| {
            let mut rto = RtoEmulation::new(rules);
            if let (Some(m), TcpStack::V014) = (min, rules) {
                rto.min = m;
                rto.rto = rto.rto.max(m);
            }
            Flow {
                rto,
                ..Flow::default()
            }
        })
    }

    /// The least time between the retransmission timer's last progress
    /// and a timeout, taken as one (0.14).
    fn rto_floor(&self) -> Duration {
        self.min_rto.unwrap_or(Duration::from_secs(1)).mul_f64(0.9)
    }

    pub(crate) fn outbound(&mut self, packet: &[u8]) {
        if self.off {
            return;
        }
        let Some(s) = parse_tcp(packet) else { return };
        let now = self.now();
        let v081 = self.rules == TcpStack::V081;
        let v014 = self.rules == TcpStack::V014;
        let kernel = self.rules == TcpStack::Kernel;
        let rto_floor = self.rto_floor();
        let f = self.flow_mut((s.dst_ip, s.src, s.dst));
        if s.ack.is_some() {
            f.ooo_pending = false;
        }
        f.stats.segments_out += 1;
        if s.syn {
            f.local_scale = s.window_scale.is_some();
            f.local_shift = s.window_scale.unwrap_or(0).min(14);
        }
        if s.ack.is_some() {
            f.sack_blocks_out = s.sack_blocks;
            f.sack_max_out = s.sack_max;
        }
        if s.window == 0 && !s.syn {
            f.stats.zero_windows_out += 1;
        }
        if s.payload == 0 {
            f.stats.acks_out += 1;
            if !s.syn
                && !s.fin
                && s.ack.is_some()
                && s.ack == f.last_ack_out
                && Some(s.window) == f.last_win_out
            {
                f.stats.dup_acks_out += 1;
            }
        }
        if let Some(ack) = s.ack {
            f.last_ack_out = Some(ack);
            f.last_win_out = Some(s.window);
            if f.rcv_nxt.is_none_or(|n| seq_lt(n, ack)) {
                f.rcv_nxt = Some(ack);
            }
        }
        f.stats.data_bytes_out += s.payload as u64;
        let len = s.payload as u32 + u32::from(s.syn) + u32::from(s.fin);
        let end = s.seq.wrapping_add(len);
        if len > 0 {
            f.first_send.get_or_insert(now);
            f.progress_at.get_or_insert(now);
            f.rto.on_send(now, end);
        }
        if len > 0
            && let Some(max) = f.snd_max
            && seq_lt(s.seq, max)
        {
            f.stats.retransmits += 1;
            f.stats.retransmitted_bytes += u64::from(len.min(max.wrapping_sub(s.seq)));
            // Classify as smoltcp decides: the fast retransmit resends the
            // first unacknowledged segment once, right after the third
            // duplicate ACK; a timeout resends from there on.
            if Some(s.seq) == f.snd_una && !kernel {
                let armed = f.fast_armed.take();
                let since = f
                    .progress_at
                    .map_or(Duration::MAX, |t| now.saturating_duration_since(t));
                f.progress_at = Some(now);
                if armed.is_some_and(|t| now.saturating_duration_since(t) <= FAST_RETRANSMIT_WITHIN)
                {
                    f.stats.fast_retransmits += 1;
                    if v081 {
                        // 0.8.1 rewinds as for a timeout.
                        f.rls = Some(s.seq);
                    }
                } else if v014 && since < rto_floor {
                    // Too soon for a timeout: a late or repeated fast
                    // retransmit (it rewinds nothing).
                    f.stats.fast_retransmits += 1;
                    f.stats.fast_retransmits_unarmed += 1;
                } else {
                    if armed.is_some() {
                        f.stats.fast_retransmits_missed += 1;
                    }
                    f.stats.rto_events += 1;
                    f.rto.on_rto();
                    f.rls = Some(s.seq);
                }
                f.rto.on_retransmit();
            } else if !kernel && f.snd_una.is_some_and(|u| seq_lt(u, s.seq)) && Some(s.seq) != f.rls
            {
                f.stats.hole_retransmits += 1;
            }
            // Segments sent again give no RTT sample (Karn).
            for u in f.unacked.iter_mut() {
                if seq_lt(s.seq, u.0) && !seq_lt(end, u.0.wrapping_sub(1)) {
                    u.2 = true;
                }
            }
        } else if len > 0 && f.snd_max.is_none_or(|m| seq_lt(m, end)) {
            f.unacked.push_back((end, now, false));
        }
        if f.snd_max.is_none_or(|m| seq_lt(m, end)) {
            f.snd_max = Some(end);
        }
        if len > 0 && f.rls.is_none_or(|r| seq_lt(r, end)) {
            f.rls = Some(end);
        }
        if let (Some(max), Some(una)) = (f.snd_max, f.snd_una) {
            let inflight = u64::from(max.wrapping_sub(una));
            if inflight < 1 << 31 {
                f.stats.max_inflight = f.stats.max_inflight.max(inflight);
                if let Some(t0) = f.first_send {
                    let sec = now.saturating_duration_since(t0).as_secs() as usize;
                    if sec < 3600 {
                        let v = &mut f.stats.inflight_per_s;
                        if v.len() <= sec {
                            v.resize(sec + 1, 0);
                        }
                        v[sec] = v[sec].max(inflight);
                    }
                }
            }
        }
    }

    pub(crate) fn inbound(&mut self, packet: &[u8]) {
        if self.off {
            return;
        }
        let Some(s) = parse_tcp(packet) else { return };
        let now = self.now();
        let v081 = self.rules == TcpStack::V081;
        let f = self.flow_mut((s.src_ip, s.dst, s.src));
        if s.syn {
            f.peer_scale = s.window_scale;
        }
        // Windows in SYN segments are never scaled.
        let shift = match (s.syn, f.local_scale, f.peer_scale) {
            (false, true, Some(p)) => p.min(14),
            _ => 0,
        };
        let win = u64::from(s.window) << shift;
        if let Some(ack) = s.ack {
            // smoltcp's duplicate ACK: no data, the same acknowledgement as
            // the last one, data outstanding, and (0.14 only) the window
            // unchanged.
            let dup = s.payload == 0
                && Some(ack) == f.last_ack_in
                && f.rls.is_some_and(|m| seq_lt(ack, m))
                && (v081 || Some(win) == f.last_win_in);
            if dup {
                f.stats.dup_acks_in += 1;
                f.dup_acks += 1;
                if f.dup_acks == 3 {
                    f.fast_armed = Some(now);
                }
            } else {
                f.dup_acks = 0;
                f.last_ack_in = Some(ack);
            }
            if f.rls.is_some_and(|r| seq_lt(r, ack)) {
                f.rls = Some(ack);
            }
            if f.snd_una.is_none_or(|u| seq_lt(u, ack)) {
                f.snd_una = Some(ack);
                f.progress_at = Some(now);
                f.fast_armed = None;
                f.rto.on_ack(now, ack);
                while let Some(&(end, sent, again)) = f.unacked.front() {
                    if seq_lt(ack, end) {
                        break;
                    }
                    if !again {
                        f.rtt
                            .add(now.saturating_duration_since(sent).as_secs_f64() * 1e3);
                    }
                    f.unacked.pop_front();
                }
            }
        }
        f.last_win_in = Some(win);
        f.stats.max_peer_window = f.stats.max_peer_window.max(win);
        if s.window == 0 && !s.syn {
            f.stats.zero_windows_in += 1;
        }
        let start = s.seq.wrapping_add(u32::from(s.syn));
        let end = start.wrapping_add(s.payload as u32);
        if s.syn {
            f.rcv_nxt = Some(end);
        } else if s.payload > 0 {
            f.stats.data_segments_in += 1;
            if std::mem::take(&mut f.ooo_pending) {
                f.stats.ooo_unanswered_in += 1;
            }
            match f.rcv_nxt {
                Some(next) if !seq_lt(next, end) => {
                    f.stats.dup_segments_in += 1;
                    f.stats.dup_bytes_in += s.payload as u64;
                }
                Some(next) if seq_lt(next, start) => {
                    f.stats.ooo_segments_in += 1;
                    f.ooo_pending = true;
                }
                _ => f.rcv_nxt = Some(end),
            }
        }
    }

    fn finish(&self, f: &Flow) -> FlowStats {
        let mut st = f.stats.clone();
        st.rtt_ms = f.rtt.summary();
        if self.rules == TcpStack::Kernel {
            return st;
        }
        if f.rto.have {
            st.rto_ms = Some(f64::from(f.rto.rto));
            st.srtt_ms = Some(f64::from(f.rto.srtt));
            st.rttvar_ms = Some(f64::from(f.rto.rttvar));
        }
        if f.first_send.is_some() {
            st.rto_max_ms = Some(f64::from(f.rto.rto_max));
        }
        st
    }

    /// The counters of the connection between these ports (any peer).
    pub fn flow(&self, local_port: u16, remote_port: u16) -> Option<FlowStats> {
        self.flows
            .iter()
            .find(|((_, l, r), _)| *l == local_port && *r == remote_port)
            .map(|(_, f)| self.finish(f))
    }

    /// The state of the connection with `remote` between these ports now
    /// (the per-second series).
    pub fn glance(&self, remote: [u8; 4], local_port: u16, remote_port: u16) -> Option<FlowGlance> {
        let f = self
            .flows
            .get(&(u32::from_be_bytes(remote), local_port, remote_port))?;
        let st = &f.stats;
        let inflight = match (f.snd_max, f.snd_una) {
            (Some(m), Some(u)) => u64::from(m.wrapping_sub(u)),
            _ => 0,
        };
        let ooo_span = match (f.rcv_nxt, f.sack_max_out) {
            (Some(n), Some(m)) if seq_lt(n, m) => u64::from(m.wrapping_sub(n)),
            _ => 0,
        };
        let window_out = f.last_win_out.map_or(0, |w| {
            let shift = if f.local_scale && f.peer_scale.is_some() {
                f.local_shift
            } else {
                0
            };
            u64::from(w) << shift
        });
        Some(FlowGlance {
            snd_una: f.snd_una.unwrap_or(0),
            snd_max: f.snd_max.unwrap_or(0),
            rcv_nxt: f.rcv_nxt.unwrap_or(0),
            inflight,
            unacked: f.unacked.len(),
            segments_out: st.segments_out,
            retransmits: st.retransmits,
            hole_retransmits: st.hole_retransmits,
            rto_events: st.rto_events,
            dup_acks_in: st.dup_acks_in,
            peer_window: f.last_win_in.unwrap_or(0),
            window_out,
            acks_out: st.acks_out,
            data_segments_in: st.data_segments_in,
            ooo_segments_in: st.ooo_segments_in,
            sack_blocks_out: f.sack_blocks_out,
            ooo_span,
            srtt_ms: f.rto.srtt,
        })
    }

    /// The counters of the connection with `remote` between these ports.
    pub fn flow_with(
        &self,
        remote: [u8; 4],
        local_port: u16,
        remote_port: u16,
    ) -> Option<FlowStats> {
        self.flows
            .get(&(u32::from_be_bytes(remote), local_port, remote_port))
            .map(|f| self.finish(f))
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

    /// An IPv4 TCP packet from `src` to `dst` (addresses 10.0.0.x, ports
    /// 1000 + x) without checksums.
    fn tcp(src: u8, dst: u8, seq: u32, ack: Option<u32>, flags: u8, payload: usize) -> Vec<u8> {
        let mut p = vec![0u8; 40 + payload];
        let total = p.len() as u16;
        p[0] = 0x45;
        p[2..4].copy_from_slice(&total.to_be_bytes());
        p[9] = 6;
        p[12..16].copy_from_slice(&[10, 0, 0, src]);
        p[16..20].copy_from_slice(&[10, 0, 0, dst]);
        let t = &mut p[20..];
        t[0..2].copy_from_slice(&(1000 + u16::from(src)).to_be_bytes());
        t[2..4].copy_from_slice(&(1000 + u16::from(dst)).to_be_bytes());
        t[4..8].copy_from_slice(&seq.to_be_bytes());
        t[8..12].copy_from_slice(&ack.unwrap_or(0).to_be_bytes());
        t[12] = 5 << 4;
        t[13] = flags | if ack.is_some() { 0x10 } else { 0 };
        t[14..16].copy_from_slice(&1000u16.to_be_bytes());
        p
    }

    #[test]
    fn sniffer_tells_fast_retransmits_from_timeouts() {
        const SYN: u8 = 0x02;
        let (mut snd, mut rcv) = (Sniffer::default(), Sniffer::default());
        // A packet both ends see.
        fn pass(snd: &mut Sniffer, rcv: &mut Sniffer, p: Vec<u8>, from_sender: bool) {
            if from_sender {
                snd.outbound(&p);
                rcv.inbound(&p);
            } else {
                rcv.outbound(&p);
                snd.inbound(&p);
            }
        }
        macro_rules! both {
            ($p:expr, $from_sender:expr) => {
                pass(&mut snd, &mut rcv, $p, $from_sender)
            };
        }
        let t0 = Instant::now();
        snd.set_now(t0);
        rcv.set_now(t0);
        both!(tcp(1, 2, 99, None, SYN, 0), true);
        both!(tcp(2, 1, 499, Some(100), SYN, 0), false);
        // Five segments of 100 bytes; the first is lost.
        for i in 0..5 {
            snd.outbound(&tcp(1, 2, 100 + i * 100, Some(500), 0, 100));
            if i > 0 {
                rcv.inbound(&tcp(1, 2, 100 + i * 100, Some(500), 0, 100));
            }
        }
        // Four duplicate ACKs, then the fast retransmit, which fills the
        // hole.
        for _ in 0..4 {
            both!(tcp(2, 1, 500, Some(100), 0, 0), false);
        }
        both!(tcp(1, 2, 100, Some(500), 0, 100), true);
        both!(tcp(2, 1, 500, Some(600), 0, 0), false);
        // The next segment is lost and resent after a timeout, together
        // with the one after it (go-back-N): the receiver gets the second
        // one twice.
        snd.outbound(&tcp(1, 2, 600, Some(500), 0, 100));
        both!(tcp(1, 2, 700, Some(500), 0, 100), true);
        both!(tcp(2, 1, 500, Some(600), 0, 0), false);
        snd.set_now(t0 + Duration::from_millis(1200));
        rcv.set_now(t0 + Duration::from_millis(1200));
        both!(tcp(1, 2, 600, Some(500), 0, 100), true);
        both!(tcp(2, 1, 500, Some(800), 0, 0), false);
        both!(tcp(1, 2, 700, Some(500), 0, 100), true);
        both!(tcp(2, 1, 500, Some(800), 0, 0), false);

        let s = snd.flow(1001, 1002).unwrap();
        assert_eq!(s.dup_acks_in, 5);
        assert_eq!(s.fast_retransmits, 1);
        assert_eq!(s.rto_events, 1);
        assert_eq!(s.retransmits, 3);
        assert_eq!(s.rto_max_ms, Some(2000.0));
        let r = rcv.flow(1002, 1001).unwrap();
        assert_eq!(r.data_segments_in, 8);
        assert_eq!(r.ooo_segments_in, 5);
        assert_eq!(r.dup_segments_in, 1);
        // Four for the first hole, one for the second, one answering the
        // duplicate.
        assert_eq!(r.dup_acks_out, 6);

        // A third loss: three duplicate ACKs, but no fast retransmit (the
        // device refused it); the timeout resends 1.2 s later.
        let t = t0 + Duration::from_millis(2000);
        snd.set_now(t);
        for i in 0..4 {
            snd.outbound(&tcp(1, 2, 800 + i * 100, Some(500), 0, 100));
        }
        for _ in 0..3 {
            snd.inbound(&tcp(2, 1, 500, Some(800), 0, 0));
        }
        snd.set_now(t + Duration::from_millis(1200));
        snd.outbound(&tcp(1, 2, 800, Some(500), 0, 100));
        let s = snd.flow(1001, 1002).unwrap();
        assert_eq!(s.dup_acks_in, 8);
        assert_eq!(s.fast_retransmits, 1);
        assert_eq!(s.fast_retransmits_missed, 1);
        assert_eq!(s.rto_events, 2);
    }

    #[test]
    fn sniffer_with_sack_recovery_and_a_lower_min_rto() {
        const SYN: u8 = 0x02;
        let min_rto = Some(Duration::from_millis(200));
        let (mut snd, mut rcv) = (Sniffer::default().with_min_rto(min_rto), Sniffer::default());
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        snd.set_now(t0);
        rcv.set_now(t0);
        snd.outbound(&tcp(1, 2, 99, None, SYN, 0));
        rcv.inbound(&tcp(1, 2, 99, None, SYN, 0));
        rcv.outbound(&tcp(2, 1, 499, Some(100), SYN, 0));
        snd.inbound(&tcp(2, 1, 499, Some(100), SYN, 0));
        // Eight segments; the first and the fourth are lost. The receiver
        // answers the first out-of-order segment and discards the next
        // one without an answer (its assembler is full).
        for i in 0..8 {
            snd.outbound(&tcp(1, 2, 100 + i * 100, Some(500), 0, 100));
        }
        rcv.inbound(&tcp(1, 2, 200, Some(500), 0, 100));
        rcv.outbound(&tcp(2, 1, 500, Some(100), 0, 0));
        rcv.inbound(&tcp(1, 2, 300, Some(500), 0, 100));
        rcv.inbound(&tcp(1, 2, 500, Some(500), 0, 100));
        rcv.outbound(&tcp(2, 1, 500, Some(100), 0, 0));
        for _ in 0..4 {
            snd.inbound(&tcp(2, 1, 500, Some(100), 0, 0));
        }
        // The fast retransmit and the hole SACK reported.
        snd.set_now(at(10));
        snd.outbound(&tcp(1, 2, 100, Some(500), 0, 100));
        snd.outbound(&tcp(1, 2, 400, Some(500), 0, 100));
        // The retransmission is lost too; SACK recovery resends it within
        // a round trip, without three new duplicate ACKs.
        snd.set_now(at(120));
        snd.outbound(&tcp(1, 2, 100, Some(500), 0, 100));
        // That one arrives; the hole's retransmission does not, and the
        // timeout resends it 250 ms after the last progress.
        snd.inbound(&tcp(2, 1, 500, Some(400), 0, 0));
        snd.set_now(at(370));
        snd.outbound(&tcp(1, 2, 400, Some(500), 0, 100));
        let s = snd.flow(1001, 1002).unwrap();
        assert_eq!(
            (s.fast_retransmits, s.fast_retransmits_unarmed, s.rto_events),
            (2, 1, 1)
        );
        assert_eq!((s.retransmits, s.hole_retransmits), (4, 1));
        // The emulated RTO: the handshake's sample (0 ms) gives the minimum,
        // doubled by the timeout.
        assert_eq!(s.rto_ms, Some(400.0));
        let r = rcv.flow(1002, 1001).unwrap();
        assert_eq!((r.ooo_segments_in, r.ooo_unanswered_in), (3, 1));
    }

    #[test]
    fn sniffer_rules_of_081() {
        const SYN: u8 = 0x02;
        let mut v081 = Sniffer::new(TcpStack::V081);
        let mut v014 = Sniffer::default();
        let t0 = Instant::now();
        for (i, s) in [&mut v081, &mut v014].into_iter().enumerate() {
            s.set_now(t0);
            s.outbound(&tcp(1, 2, 99, None, SYN, 0));
            s.inbound(&tcp(2, 1, 499, Some(100), SYN, 0));
            for i in 0..5 {
                s.outbound(&tcp(1, 2, 100 + i * 100, Some(500), 0, 100));
            }
            // Three duplicate ACKs, each with a smaller window.
            for w in 0..3u16 {
                let mut p = tcp(2, 1, 500, Some(100), 0, 0);
                p[34..36].copy_from_slice(&(900 - w * 100).to_be_bytes());
                s.inbound(&p);
            }
            // The first segment again (from 0.14 a second later, as its
            // timeout would be), then (0.8.1 rewinds) the second.
            if i == 1 {
                s.set_now(t0 + Duration::from_millis(1000));
            }
            s.outbound(&tcp(1, 2, 100, Some(500), 0, 100));
            s.outbound(&tcp(1, 2, 200, Some(500), 0, 100));
        }
        // 0.8.1 ignores the window: three duplicates, a fast retransmit.
        let s = v081.flow(1001, 1002).unwrap();
        assert_eq!((s.dup_acks_in, s.fast_retransmits, s.rto_events), (3, 1, 0));
        assert_eq!(s.retransmits, 2);
        // 0.8.1 blends the first sample (the handshake's, 0 ms here) into
        // its start values of 300 ms and 100 ms: RTT 263 ms, deviation 141
        // ms, RTO 263 + 4 x 141 ms; not doubled by the retransmission.
        assert_eq!(s.srtt_ms, Some(263.0));
        assert_eq!(s.rto_max_ms, Some(827.0));
        // 0.14 sees window updates, so the resend came from a timeout.
        let s = v014.flow(1001, 1002).unwrap();
        assert_eq!((s.dup_acks_in, s.fast_retransmits, s.rto_events), (0, 0, 1));
    }

    #[test]
    fn oversized_frame_is_an_error() {
        let mut buf = BytesMut::new();
        buf.put_u32(9001);
        assert!(next_frame(&mut buf, 9000).is_err());
    }
}
