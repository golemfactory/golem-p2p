//! Carriers between the nodes of a `sim` run: what takes a node's IP
//! packets to another node over the one golem-p2p (QUIC) connection of the
//! pair.
//!
//! ```text
//!  stack ─► PairLink.out ─► writer task ─► QUIC stream or datagrams ─► reader task ─► PairLink.in ─► stack
//! ```
//!
//! A [`PairLink`] exists per node, peer and lane (lanes > 1 only for stream
//! carriers with several streams per pair). It is created on demand: by
//! the node's stack when it first sends to the peer (then the node also
//! opens the carrier), or by the node's accept loop or datagram reader when
//! the peer's carrier arrives first.
//!
//! * `stream`: packets with a 4-byte length prefix on one bidirectional
//!   stream. The stack is refused transmit tokens while `out` is full, so
//!   nothing is dropped and TCP keeps unsent data in its buffers.
//! * `stream-drop`: the same stream, but `out` drops the newest packet when
//!   full (the stack is never refused).
//! * `datagram`: each packet in one QUIC datagram, sent with
//!   `send_datagram_wait` (back-pressure from QUIC's datagram send buffer);
//!   packets larger than the connection's datagram limit are dropped and
//!   counted.
//! * `datagram-drop`: the same datagrams without waiting: a packet that
//!   finds the queue limit's number of packets handed to QUIC and not yet
//!   sent, or no room for itself in QUIC's datagram send buffer, is
//!   dropped, and the stack is never refused.
//!
//! The datagram carriers sample their counters every millisecond, for the
//! time packets wait in the carrier and in QUIC's datagram send buffer
//! ([`DatagramWait`]). A packet larger than QUIC's datagram limit at the
//! moment (QUIC lowered the path MTU) is dropped, or with
//! `carrier.oversized = "stream"` sent on a stream of the same connection
//! ([`DatagramOptions`]).
//!
//! Readers stop reading while `in` is full (a stream's flow control then
//! pushes back; datagrams wait in QUIC's receive buffer, which drops the
//! oldest when it overflows).
//!
//! When both nodes open a stream for the same lane at once, the stream
//! opened by the node with the lower index carries the lane both ways: each
//! node sends on that one and finishes the other, and reads both until they
//! end.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

use bytes::{Bytes, BytesMut};
use golem_p2p::{
    Connection, Endpoint, NodeId, RecvStream, SendStream, iroh::endpoint::SendDatagramError,
};
use serde::Serialize;
use tokio::{
    io::AsyncReadExt,
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
};

use crate::{
    link::next_frame,
    scenario::{CarrierKind, Limit, Oversized},
};

/// First byte of a carrier stream; then the lane (4 bytes, big endian).
pub const TAG_CARRIER: u8 = b'T';

/// First byte of the stream a datagram carrier sends the packets on that
/// no longer fit into a datagram (`Oversized::Stream`); then the lane.
pub const TAG_OVERSIZED: u8 = b'O';

/// Settings of the datagram carriers.
#[derive(Debug, Clone, Copy)]
pub struct DatagramOptions {
    /// Part of QUIC's datagram send buffer left unused by batches (see
    /// [`datagram_margin`]).
    pub margin: usize,
    pub oversized: Oversized,
    /// The most bytes per second the reader takes from QUIC (a slow
    /// reader); `None`: as fast as the stack takes them.
    pub read_rate: Option<u64>,
    /// The writer's pacer (`datagram` only); `None`: off.
    pub pace: Option<Pace>,
}

impl Default for DatagramOptions {
    fn default() -> Self {
        Self {
            margin: DATAGRAM_MARGIN,
            oversized: Oversized::Drop,
            read_rate: None,
            pace: None,
        }
    }
}

/// The datagram writer's pacer (`carrier.pace`): the packets it hands to
/// QUIC, retransmissions and ACKs alike, in order, take credit that comes
/// at QUIC's congestion window per round trip of the selected path, the
/// round trip at least `floor`. The credit kept is at most `burst` full
/// datagrams plus what the rate brings in a millisecond: the timer wakes
/// on whole milliseconds, and with less the timer, not the rate, would
/// limit the writer (two datagrams a millisecond, 19 Mbit/s). An idle
/// writer saves no more, and a late wake brings no more. One pacer per
/// QUIC connection, shared by its writers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    pub floor: std::time::Duration,
    pub burst: u32,
}

/// What a datagram takes in QUIC's congestion window beyond the packet it
/// carries: the short header, the DATAGRAM frame and the AEAD tag (about
/// 25 bytes). The pacer charges each packet that much more.
const DATAGRAM_FRAMING: usize = 25;

/// The granularity of the pacer's timer (tokio's).
const PACE_TICK: std::time::Duration = std::time::Duration::from_millis(1);

/// The pacer's rate, bytes per second: the window over the round trip, the
/// round trip at least `floor`. `None` without a window, or without a
/// round trip and a floor (before QUIC measured one).
fn pace_rate(cwnd: u64, rtt: std::time::Duration, floor: std::time::Duration) -> Option<f64> {
    let d = rtt.max(floor);
    if cwnd == 0 || d.is_zero() {
        return None;
    }
    Some(cwnd as f64 / d.as_secs_f64())
}

/// The most credit a pacer keeps at `rate` (bytes): `burst` datagrams of
/// `full` bytes and a timer tick's worth of the rate.
fn pace_cap(burst: u32, full: usize, rate: f64) -> f64 {
    f64::from(burst) * full as f64 + rate * PACE_TICK.as_secs_f64()
}

/// A pacer's credit in bytes.
#[derive(Debug, Default)]
struct Credit {
    bytes: f64,
    /// When it was last brought up to date; `None` before the first use
    /// (it starts full).
    at: Option<std::time::Instant>,
}

impl Credit {
    /// Adds what `rate` (bytes per second) brought since the last call,
    /// keeping at most `cap`.
    fn refill(&mut self, now: std::time::Instant, rate: f64, cap: f64) {
        self.bytes = match self.at {
            None => cap,
            Some(at) => {
                let earned = rate * now.saturating_duration_since(at).as_secs_f64();
                (self.bytes + earned).min(cap)
            }
        };
        self.at = Some(now);
    }

    /// Takes the credit of the leading `charges` it covers, in order (none
    /// past the first it does not cover); returns how many.
    fn take(&mut self, charges: impl IntoIterator<Item = usize>) -> usize {
        let mut n = 0;
        for c in charges {
            if self.bytes < c as f64 {
                break;
            }
            self.bytes -= c as f64;
            n += 1;
        }
        n
    }

    /// Returns `bytes` taken but not used.
    fn give_back(&mut self, bytes: usize) {
        self.bytes += bytes as f64;
    }

    /// How long until the credit covers `charge` at `rate`.
    fn wait_for(&self, charge: usize, rate: f64) -> std::time::Duration {
        let short = charge as f64 - self.bytes;
        if short <= 0.0 {
            return std::time::Duration::ZERO;
        }
        std::time::Duration::from_secs_f64(short / rate)
    }
}

/// The selected path's congestion window and round trip, as QUIC reports
/// them (`Quic::of`).
fn selected_path(ic: &golem_p2p::iroh::endpoint::Connection) -> Option<(u64, std::time::Duration)> {
    let paths = ic.paths();
    let p = paths.iter().find(|p| p.is_selected())?.stats();
    Some((p.cwnd, p.rtt))
}

/// One QUIC connection's pacer ([`Pace`]): the credit its writers share,
/// and its counters.
pub struct ConnPacer {
    pace: Pace,
    /// A full datagram's charge: the carrier's largest packet and the
    /// framing.
    full: usize,
    credit: Mutex<Credit>,
    waits: AtomicU64,
    waited_ns: AtomicU64,
    /// Packets let through without credit: QUIC gave no rate.
    unpaced: AtomicU64,
    /// The rate (bytes per second), window and round trip (ns) of the last
    /// computation, and how many there were.
    rate: AtomicU64,
    cwnd: AtomicU64,
    rtt_ns: AtomicU64,
    rates: AtomicU64,
}

/// A snapshot of a pacer's counters.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct PaceStats {
    /// Times the writer waited for credit, and the time it waited (ms).
    pub waits: u64,
    pub waited_ms: f64,
    /// Packets let through without credit (QUIC gave no rate).
    pub unpaced: u64,
    /// The last rate (Mbit/s), window (bytes) and round trip (ms) it
    /// worked with, and how many times it computed one.
    pub rate_mbit: f64,
    pub cwnd: u64,
    pub rtt_ms: f64,
    pub rates: u64,
}

impl PaceStats {
    /// Counters added up (the last values: the largest).
    pub fn sum(all: impl IntoIterator<Item = PaceStats>) -> Self {
        all.into_iter()
            .fold(PaceStats::default(), |a, s| PaceStats {
                waits: a.waits + s.waits,
                waited_ms: a.waited_ms + s.waited_ms,
                unpaced: a.unpaced + s.unpaced,
                rate_mbit: a.rate_mbit.max(s.rate_mbit),
                cwnd: a.cwnd.max(s.cwnd),
                rtt_ms: a.rtt_ms.max(s.rtt_ms),
                rates: a.rates + s.rates,
            })
    }
}

impl ConnPacer {
    fn new(pace: Pace, mtu: usize) -> Self {
        Self {
            pace,
            full: mtu + DATAGRAM_FRAMING,
            credit: Mutex::new(Credit::default()),
            waits: AtomicU64::new(0),
            waited_ns: AtomicU64::new(0),
            unpaced: AtomicU64::new(0),
            rate: AtomicU64::new(0),
            cwnd: AtomicU64::new(0),
            rtt_ns: AtomicU64::new(0),
            rates: AtomicU64::new(0),
        }
    }

    pub fn stats(&self) -> PaceStats {
        let l = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let r = |x: f64, d: f64| (x * d).round() / d;
        PaceStats {
            waits: l(&self.waits),
            waited_ms: r(l(&self.waited_ns) as f64 / 1e6, 1e3),
            unpaced: l(&self.unpaced),
            rate_mbit: r(l(&self.rate) as f64 * 8.0 / 1e6, 1e3),
            cwnd: l(&self.cwnd),
            rtt_ms: r(l(&self.rtt_ns) as f64 / 1e6, 1e3),
            rates: l(&self.rates),
        }
    }

    /// Waits until the credit covers the first of `packets` (which is no
    /// larger than QUIC's datagram limit `max`), then takes the credit of
    /// as many of them as it covers, in order, up to the first larger than
    /// `max`. Returns how many (at least one), and whether they took
    /// credit: without a rate from QUIC all of them go, uncharged.
    async fn admit(
        &self,
        ic: &golem_p2p::iroh::endpoint::Connection,
        packets: &[Bytes],
        max: usize,
    ) -> (usize, bool) {
        let charges = || {
            packets
                .iter()
                .take_while(|p| p.len() <= max)
                .map(|p| p.len() + DATAGRAM_FRAMING)
        };
        let first = charges().next().unwrap_or(self.full);
        loop {
            let path = selected_path(ic);
            let rate = path.and_then(|(cwnd, rtt)| pace_rate(cwnd, rtt, self.pace.floor));
            let (Some((cwnd, rtt)), Some(rate)) = (path, rate) else {
                self.unpaced
                    .fetch_add(packets.len() as u64, Ordering::Relaxed);
                return (packets.len(), false);
            };
            self.rate.store(rate as u64, Ordering::Relaxed);
            self.cwnd.store(cwnd, Ordering::Relaxed);
            self.rtt_ns.store(rtt.as_nanos() as u64, Ordering::Relaxed);
            self.rates.fetch_add(1, Ordering::Relaxed);
            let wait = {
                let mut c = self.credit.lock().expect("poisoned");
                let now = std::time::Instant::now();
                let cap = pace_cap(self.pace.burst, self.full, rate).max(first as f64);
                c.refill(now, rate, cap);
                let n = c.take(charges());
                if n > 0 {
                    return (n, true);
                }
                c.wait_for(first, rate)
            };
            self.waits.fetch_add(1, Ordering::Relaxed);
            let t = std::time::Instant::now();
            tokio::time::sleep(wait).await;
            self.waited_ns
                .fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
    }

    /// Returns the credit of packets admitted but not handed to QUIC.
    fn give_back(&self, packets: &[Bytes]) {
        let b = packets.iter().map(|p| p.len() + DATAGRAM_FRAMING).sum();
        self.credit.lock().expect("poisoned").give_back(b);
    }
}

/// The margin for QUIC's datagram send buffer of `buffer` bytes: 64 KiB of
/// the default 1 MiB, at most a quarter of a smaller one.
pub fn datagram_margin(buffer: usize) -> usize {
    DATAGRAM_MARGIN.min(buffer / 4)
}

/// Packets between a stack and a carrier task, with a limit in packets or
/// bytes. One kind of producer and one consumer; the consumer releases
/// what it took once it is written or processed, so the limit counts
/// packets in the consumer's hands too.
#[derive(Debug)]
pub struct PacketQueue {
    items: Mutex<VecDeque<Bytes>>,
    bytes: AtomicUsize,
    packets: AtomicUsize,
    max_bytes: AtomicUsize,
    max_packets: AtomicUsize,
    limit: Limit,
    dropped: AtomicU64,
    dropped_bytes: AtomicU64,
    /// Packets queued in all (not dropped).
    pushed: AtomicU64,
    /// Woken on every push (and close).
    consumer: Arc<Notify>,
    /// Woken on a release while the producer waits for room.
    producer: Arc<Notify>,
    producer_waiting: AtomicBool,
    closed: AtomicBool,
}

impl PacketQueue {
    pub fn new(limit: Limit, consumer: Arc<Notify>, producer: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            items: Mutex::new(VecDeque::new()),
            bytes: AtomicUsize::new(0),
            packets: AtomicUsize::new(0),
            max_bytes: AtomicUsize::new(0),
            max_packets: AtomicUsize::new(0),
            limit,
            dropped: AtomicU64::new(0),
            dropped_bytes: AtomicU64::new(0),
            pushed: AtomicU64::new(0),
            consumer,
            producer,
            producer_waiting: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        })
    }

    /// Whether `packets` more packets of `bytes` bytes stay below the limit.
    pub fn has_room(&self, packets: usize, bytes: usize) -> bool {
        match self.limit {
            Limit::Packets(n) => self.packets.load(Ordering::Acquire) + packets < n,
            Limit::Bytes(n) => self.bytes.load(Ordering::Acquire) + bytes < n,
        }
    }

    pub fn is_full(&self) -> bool {
        !self.has_room(0, 0)
    }

    /// Packets and bytes queued or in the consumer's hands now.
    pub fn occupancy(&self) -> (usize, usize) {
        (
            self.packets.load(Ordering::Acquire),
            self.bytes.load(Ordering::Acquire),
        )
    }

    /// Queues `packets`. With `drop_when_full`, a packet that finds the
    /// queue full is dropped (the newest is lost); otherwise everything is
    /// queued (the producer checks for room first). Returns the dropped
    /// count.
    pub fn push(&self, packets: impl IntoIterator<Item = Bytes>, drop_when_full: bool) -> usize {
        let (mut n, mut b, mut dropped, mut dropped_b) = (0, 0, 0, 0);
        {
            let mut q = self.items.lock().expect("poisoned");
            for p in packets {
                if drop_when_full && !self.has_room(n, b) {
                    dropped += 1;
                    dropped_b += p.len();
                    continue;
                }
                n += 1;
                b += p.len();
                q.push_back(p);
            }
            // Counted under the lock, so that `has_room` above sees the
            // packets of this call.
            let pk = self.packets.fetch_add(n, Ordering::AcqRel) + n;
            let by = self.bytes.fetch_add(b, Ordering::AcqRel) + b;
            self.max_packets.fetch_max(pk, Ordering::Relaxed);
            self.max_bytes.fetch_max(by, Ordering::Relaxed);
            self.pushed.fetch_add(n as u64, Ordering::Relaxed);
        }
        if dropped > 0 {
            self.dropped.fetch_add(dropped as u64, Ordering::Relaxed);
            self.dropped_bytes
                .fetch_add(dropped_b as u64, Ordering::Relaxed);
        }
        if n > 0 {
            self.consumer.notify_one();
        }
        dropped
    }

    /// Moves every queued packet to `into`; returns (packets, bytes).
    pub fn take_all(&self, into: &mut Vec<Bytes>) -> (usize, usize) {
        let mut q = self.items.lock().expect("poisoned");
        let b = q.iter().map(Bytes::len).sum();
        let n = q.len();
        into.extend(q.drain(..));
        (n, b)
    }

    /// Packets queued in all (not dropped).
    pub fn pushed(&self) -> u64 {
        self.pushed.load(Ordering::Relaxed)
    }

    pub fn is_empty(&self) -> bool {
        self.items.lock().expect("poisoned").is_empty()
    }

    /// Frees the room of packets taken and done with.
    pub fn release(&self, packets: usize, bytes: usize) {
        if packets == 0 && bytes == 0 {
            return;
        }
        self.packets.fetch_sub(packets, Ordering::AcqRel);
        self.bytes.fetch_sub(bytes, Ordering::AcqRel);
        if self.producer_waiting.swap(false, Ordering::AcqRel) {
            self.producer.notify_one();
        }
    }

    /// The producer is about to wait for room: the next release wakes it.
    /// Check for room again after calling this, before waiting.
    pub fn want_room(&self) {
        self.producer_waiting.store(true, Ordering::Release);
    }

    /// Waits until there is room (for a producer task with its own notify).
    pub async fn wait_room(&self) {
        while self.is_full() && !self.is_closed() {
            self.want_room();
            if !self.is_full() {
                break;
            }
            self.producer.notified().await;
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.consumer.notify_one();
        self.producer.notify_one();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> QueueStats {
        QueueStats {
            max_packets: self.max_packets.load(Ordering::Relaxed),
            max_bytes: self.max_bytes.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            dropped_bytes: self.dropped_bytes.load(Ordering::Relaxed),
        }
    }
}

/// High-water marks and drops of a queue.
#[derive(Debug, Clone, Default, Serialize)]
pub struct QueueStats {
    pub max_packets: usize,
    pub max_bytes: usize,
    pub dropped: u64,
    pub dropped_bytes: u64,
}

/// Counters of one side of a carrier.
#[derive(Debug, Default)]
pub struct CarrierCounters {
    /// Packets and bytes handed to QUIC (stream writes or datagrams).
    pub packets_out: AtomicU64,
    pub bytes_out: AtomicU64,
    /// Packets and bytes taken from QUIC.
    pub packets_in: AtomicU64,
    pub bytes_in: AtomicU64,
    /// Datagram carrier: packets larger than the connection's datagram
    /// limit (dropped).
    pub too_large: AtomicU64,
    /// `datagram-drop`: packets dropped because QUIC held the limit's
    /// number of packets unsent.
    pub send_dropped: AtomicU64,
    /// Datagram carrier: datagrams read from QUIC but discarded (empty, or
    /// larger than the MTU).
    pub rx_discarded: AtomicU64,
    /// Datagram carriers with `Oversized::Stream`: packets too large for a
    /// datagram sent on the stream, and packets read from the peer's.
    pub streamed: AtomicU64,
    pub streamed_in: AtomicU64,
    /// Datagram carrier: sends refused as too large because QUIC lowered
    /// the path MTU while the packet waited for room.
    pub mtu_falls: AtomicU64,
    /// Packets dropped because the connection or stream failed.
    pub lost_on_error: AtomicU64,
    /// Streams this side opened and accepted, and how often its writer
    /// moved to another stream (simultaneous opens).
    pub streams_opened: AtomicU64,
    pub streams_accepted: AtomicU64,
    pub switches: AtomicU64,
}

/// A snapshot of [`CarrierCounters`] and the queues.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CarrierStats {
    pub packets_out: u64,
    pub bytes_out: u64,
    pub packets_in: u64,
    pub bytes_in: u64,
    pub too_large: u64,
    pub send_dropped: u64,
    pub rx_discarded: u64,
    pub streamed: u64,
    pub streamed_in: u64,
    pub mtu_falls: u64,
    pub lost_on_error: u64,
    pub streams_opened: u64,
    pub streams_accepted: u64,
    pub switches: u64,
    pub out_queue: QueueStats,
    pub in_queue: QueueStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub datagram_wait: Option<DatagramWait>,
    /// The pacer of the link's connection, if on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace: Option<PaceStats>,
    pub error: Option<String>,
}

/// Datagram carriers: how long the packets to the peer waited, from the
/// counters sampled every millisecond. A packet leaves a queue in the order
/// it came, so the packet that came by one sample left at the first sample
/// whose departures reach its number; each packet that came between two
/// samples counts with the wait of the last of them (to the millisecond).
#[derive(Debug, Clone, Default, Serialize)]
pub struct DatagramWait {
    pub samples: usize,
    /// From the stack until handed to QUIC: in the carrier's queue and in
    /// the writer while it waits for room in QUIC's send buffer.
    pub carrier: WaitSummary,
    /// From handed to QUIC until QUIC sent it in a DATAGRAM frame.
    pub quic: WaitSummary,
    /// Most packets handed to QUIC and not yet sent at a sample, their
    /// mean over the samples, and the least room QUIC reported in its
    /// datagram send buffer.
    pub quic_max_packets: u64,
    pub quic_mean_packets: f64,
    pub quic_space_min: usize,
}

/// Waits of the packets through one queue, ms (weighted by packets).
#[derive(Debug, Clone, Default, Serialize)]
pub struct WaitSummary {
    /// Packets with a measured wait, and packets still waiting at the last
    /// sample.
    pub packets: u64,
    pub left: u64,
    pub mean_ms: f64,
    pub p50_ms: f64,
    pub p90_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

/// One sample of a datagram link's counters.
#[derive(Debug, Clone, Copy)]
struct WaitSample {
    /// Seconds since the first sample.
    t: f64,
    /// Packets QUIC sent in DATAGRAM frames, handed to QUIC, taken off the
    /// carrier's queue (handed or dropped), and queued by the stack.
    sent: u64,
    handed: u64,
    taken: u64,
    queued: u64,
    /// Room QUIC reported in its datagram send buffer.
    space: usize,
}

/// Sampling period of the datagram carriers' counters.
const WAIT_SAMPLE: std::time::Duration = std::time::Duration::from_millis(1);

/// Samples kept per link (200 s).
const WAIT_SAMPLES_MAX: usize = 200_000;

/// The waits through a FIFO queue whose cumulative arrivals and departures
/// were sampled (`(t, arrivals, departures)`, both non-decreasing).
fn fifo_waits(s: &[(f64, u64, u64)]) -> WaitSummary {
    let mut waits: Vec<(f64, u64)> = Vec::new();
    let mut left = 0;
    let mut prev = 0;
    let mut j = 0;
    for (i, &(t, a, _)) in s.iter().enumerate() {
        let n = a.saturating_sub(prev);
        if n == 0 {
            continue;
        }
        prev = a;
        j = j.max(i);
        while j < s.len() && s[j].2 < a {
            j += 1;
        }
        match s.get(j) {
            Some(&(td, _, _)) => waits.push(((td - t) * 1e3, n)),
            None => left += n,
        }
    }
    let packets: u64 = waits.iter().map(|w| w.1).sum();
    let mut out = WaitSummary {
        packets,
        left,
        ..Default::default()
    };
    if packets == 0 {
        return out;
    }
    let r = |x: f64| (x * 1e3).round() / 1e3;
    out.mean_ms = r(waits.iter().map(|&(w, n)| w * n as f64).sum::<f64>() / packets as f64);
    waits.sort_by(|a, b| a.0.total_cmp(&b.0));
    let q = |f: f64| {
        let k = (f * packets as f64).ceil().max(1.0) as u64;
        let mut acc = 0;
        for &(w, n) in &waits {
            acc += n;
            if acc >= k {
                return r(w);
            }
        }
        r(waits[waits.len() - 1].0)
    };
    out.p50_ms = q(0.5);
    out.p90_ms = q(0.9);
    out.p99_ms = q(0.99);
    out.max_ms = r(waits[waits.len() - 1].0);
    out
}

impl DatagramWait {
    fn of(s: &[WaitSample]) -> Option<Self> {
        if s.is_empty() {
            return None;
        }
        let carrier: Vec<_> = s.iter().map(|x| (x.t, x.queued, x.taken)).collect();
        let quic: Vec<_> = s.iter().map(|x| (x.t, x.handed, x.sent)).collect();
        let held = s.iter().map(|x| x.handed.saturating_sub(x.sent));
        Some(Self {
            samples: s.len(),
            carrier: fifo_waits(&carrier),
            quic: fifo_waits(&quic),
            quic_max_packets: held.clone().max().unwrap_or(0),
            quic_mean_packets: (held.sum::<u64>() as f64 / s.len() as f64 * 10.0).round() / 10.0,
            quic_space_min: s.iter().map(|x| x.space).min().unwrap_or(0),
        })
    }
}

/// The carrier of one node to one peer (one lane).
pub struct PairLink {
    pub peer: usize,
    pub lane: u32,
    /// Packets from this node's stack to the peer, and from the peer.
    pub out: Arc<PacketQueue>,
    pub inq: Arc<PacketQueue>,
    pub counters: CarrierCounters,
    /// The QUIC connection carrying it (the first one used).
    conn: Mutex<Option<Connection>>,
    conn_ready: watch::Sender<Option<Connection>>,
    /// Stream carriers: who opened the stream the writer uses, and the
    /// channel that hands the writer a (better) stream.
    writer: Mutex<(Option<usize>, Option<mpsc::UnboundedSender<SendStream>>)>,
    error: Mutex<Option<String>>,
    /// Datagram carriers: the sampled counters.
    waits: Mutex<Vec<WaitSample>>,
    /// The datagram writer's pacer, if on.
    pacer: Mutex<Option<Arc<ConnPacer>>>,
}

impl PairLink {
    fn set_connection(&self, c: &Connection) {
        let mut g = self.conn.lock().expect("poisoned");
        if g.is_none() {
            *g = Some(c.clone());
            // Stored even before the writer subscribes.
            self.conn_ready.send_replace(Some(c.clone()));
        }
    }

    fn fail(&self, e: String) {
        let mut g = self.error.lock().expect("poisoned");
        if g.is_none() {
            tracing::debug!(peer = self.peer, lane = self.lane, "carrier: {e}");
            *g = Some(e);
        }
    }

    /// Offers `send` (a stream opened by node `opener`) to the writer: it
    /// is used if no stream is, or if `opener` is lower than the current
    /// stream's opener; otherwise it is finished at once.
    fn offer_send(&self, mut send: SendStream, opener: usize) {
        let mut w = self.writer.lock().expect("poisoned");
        let (current, tx) = &mut *w;
        if current.is_none_or(|cur| opener < cur)
            && let Some(tx) = tx
        {
            if current.is_some() {
                self.counters.switches.fetch_add(1, Ordering::Relaxed);
            }
            *current = Some(opener);
            // A writer that ended drops the stream.
            let _ = tx.send(send);
            return;
        }
        let _ = send.finish();
    }

    fn has_stream(&self) -> bool {
        self.writer.lock().expect("poisoned").0.is_some()
    }

    /// The carrier's error, if it failed (cheap: the stack checks it every
    /// round; `stats` summarises the sampled waits too).
    pub fn error(&self) -> Option<String> {
        self.error.lock().expect("poisoned").clone()
    }

    pub fn stats(&self) -> CarrierStats {
        let c = &self.counters;
        let l = |a: &AtomicU64| a.load(Ordering::Relaxed);
        CarrierStats {
            packets_out: l(&c.packets_out),
            bytes_out: l(&c.bytes_out),
            packets_in: l(&c.packets_in),
            bytes_in: l(&c.bytes_in),
            too_large: l(&c.too_large),
            send_dropped: l(&c.send_dropped),
            rx_discarded: l(&c.rx_discarded),
            streamed: l(&c.streamed),
            streamed_in: l(&c.streamed_in),
            mtu_falls: l(&c.mtu_falls),
            lost_on_error: l(&c.lost_on_error),
            streams_opened: l(&c.streams_opened),
            streams_accepted: l(&c.streams_accepted),
            switches: l(&c.switches),
            out_queue: self.out.stats(),
            in_queue: self.inq.stats(),
            datagram_wait: DatagramWait::of(&self.waits.lock().expect("poisoned")),
            pace: self
                .pacer
                .lock()
                .expect("poisoned")
                .as_ref()
                .map(|p| p.stats()),
            error: self.error.lock().expect("poisoned").clone(),
        }
    }
}

/// What the carriers of one node share with its stack.
pub struct NodeShared {
    pub index: usize,
    pub endpoint: Endpoint,
    /// Node IDs of all nodes, by index.
    pub ids: Vec<NodeId>,
    pub kind: CarrierKind,
    pub limit: Limit,
    /// Largest IP packet the stack sends or accepts.
    pub mtu: usize,
    pub dgram: DatagramOptions,
    /// Links by (peer, lane).
    links: Mutex<HashMap<(usize, u32), Arc<PairLink>>>,
    /// Bumped when a link is added.
    pub links_version: AtomicU64,
    /// Wakes the node's stack: packets arrived, or room in a queue it
    /// waits for.
    pub wake: Arc<Notify>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    /// Connections with a datagram reader (by stable ID).
    reading: Mutex<HashSet<usize>>,
    /// Datagram links sample their counters every millisecond
    /// (`DatagramWait`); off for the memory measurements (`mem`).
    sample_waits: AtomicBool,
    /// The datagram writers' pacers, one per connection (by stable ID).
    pacers: Mutex<HashMap<usize, Arc<ConnPacer>>>,
}

impl NodeShared {
    pub fn new(
        index: usize,
        endpoint: Endpoint,
        ids: Vec<NodeId>,
        kind: CarrierKind,
        limit: Limit,
        mtu: usize,
        dgram: DatagramOptions,
    ) -> Arc<Self> {
        Arc::new(Self {
            index,
            endpoint,
            ids,
            kind,
            limit,
            mtu,
            dgram,
            links: Mutex::new(HashMap::new()),
            links_version: AtomicU64::new(0),
            wake: Arc::new(Notify::new()),
            tasks: Mutex::new(Vec::new()),
            reading: Mutex::new(HashSet::new()),
            sample_waits: AtomicBool::new(true),
            pacers: Mutex::new(HashMap::new()),
        })
    }

    /// The pacer of `conn` (`dgram.pace`), made by its first writer.
    fn pacer(&self, conn: &Connection, pace: Pace) -> Arc<ConnPacer> {
        self.pacers
            .lock()
            .expect("poisoned")
            .entry(conn.stable_id())
            .or_insert_with(|| Arc::new(ConnPacer::new(pace, self.mtu)))
            .clone()
    }

    /// The pacers' counters added up; `None` while there is none.
    pub fn pace_stats(&self) -> Option<PaceStats> {
        let p = self.pacers.lock().expect("poisoned");
        (!p.is_empty()).then(|| PaceStats::sum(p.values().map(|c| c.stats())))
    }

    /// Datagram links made from now on do not sample their counters: no
    /// timer per link and no samples held (`DatagramWait` stays empty).
    pub fn without_wait_samples(&self) {
        self.sample_waits.store(false, Ordering::Relaxed);
    }

    fn spawn(&self, f: impl Future<Output = ()> + Send + 'static) {
        let h = tokio::spawn(f);
        let mut t = self.tasks.lock().expect("poisoned");
        t.retain(|h| !h.is_finished());
        t.push(h);
    }

    /// Stops every carrier task of this node.
    pub fn shutdown(&self) {
        for h in self.tasks.lock().expect("poisoned").drain(..) {
            h.abort();
        }
        for l in self.links.lock().expect("poisoned").values() {
            l.out.close();
            l.inq.close();
        }
    }

    pub fn links(&self) -> Vec<Arc<PairLink>> {
        let mut v: Vec<_> = self
            .links
            .lock()
            .expect("poisoned")
            .values()
            .cloned()
            .collect();
        v.sort_by_key(|l| (l.peer, l.lane));
        v
    }

    /// The link to `peer` on `lane`, created if needed. `open`: this node
    /// needs it to send, so it also opens the carrier (dials and opens the
    /// stream, unless the peer's arrives first).
    pub fn ensure_link(self: &Arc<Self>, peer: usize, lane: u32, open: bool) -> Arc<PairLink> {
        let mut links = self.links.lock().expect("poisoned");
        if let Some(l) = links.get(&(peer, lane)) {
            return l.clone();
        }
        // Inbound: enough for a burst of the largest packets; the stack
        // empties it every round.
        let in_limit = Limit::Bytes((1 << 20).max(16 * self.mtu));
        let writer_wake = Arc::new(Notify::new());
        let reader_wake = Arc::new(Notify::new());
        let (tx, rx) = mpsc::unbounded_channel();
        // `datagram-drop` applies its limit to QUIC's send buffer; the
        // writer empties its queue at once.
        let out_limit = match self.kind {
            CarrierKind::DatagramDrop => in_limit,
            _ => self.limit,
        };
        let link = Arc::new(PairLink {
            peer,
            lane,
            out: PacketQueue::new(out_limit, writer_wake, self.wake.clone()),
            inq: PacketQueue::new(in_limit, self.wake.clone(), reader_wake),
            counters: CarrierCounters::default(),
            conn: Mutex::new(None),
            conn_ready: watch::channel(None).0,
            writer: Mutex::new((None, Some(tx))),
            error: Mutex::new(None),
            waits: Mutex::new(Vec::new()),
            pacer: Mutex::new(None),
        });
        links.insert((peer, lane), link.clone());
        drop(links);
        self.links_version.fetch_add(1, Ordering::AcqRel);
        match self.kind {
            CarrierKind::Stream | CarrierKind::StreamDrop => {
                self.spawn(stream_writer(link.clone(), rx));
                if open {
                    self.spawn(open_stream(self.clone(), link.clone()));
                }
            }
            CarrierKind::Datagram | CarrierKind::DatagramDrop => {
                let drop_at =
                    (self.kind == CarrierKind::DatagramDrop).then_some(match self.limit {
                        Limit::Packets(n) => n as u64,
                        Limit::Bytes(b) => (b / self.mtu).max(1) as u64,
                    });
                self.spawn(datagram_writer(self.clone(), link.clone(), drop_at));
                if open {
                    self.spawn(open_datagrams(self.clone(), link.clone()));
                }
            }
        }
        link
    }

    fn peer_of(&self, id: &NodeId) -> Option<usize> {
        self.ids.iter().position(|n| n == id)
    }

    /// Accepts the peers' carrier streams (stream carriers, and the streams
    /// of oversized packets of datagram carriers), until the endpoint
    /// closes.
    pub fn start_accepting(self: &Arc<Self>) {
        let node = self.clone();
        self.spawn(async move {
            while let Some(inc) = node.endpoint.accept().await {
                let node = node.clone();
                tokio::spawn(async move {
                    if let Err(e) = accept_stream(&node, inc).await {
                        tracing::debug!(node = node.index, "accepting a carrier: {e:#}");
                    }
                });
            }
        });
    }

    /// Reads the datagrams of every connection of this node (datagram
    /// carrier), including connections that appear later.
    pub fn start_datagram_readers(self: &Arc<Self>) {
        let node = self.clone();
        let mut events = self.endpoint.subscribe();
        self.spawn(async move {
            loop {
                for c in node.endpoint.connections() {
                    node.read_datagrams_of(&c);
                }
                tokio::select! {
                    e = events.recv() => {
                        if matches!(e, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
                }
            }
        });
    }

    fn read_datagrams_of(self: &Arc<Self>, c: &Connection) {
        if !self.reading.lock().expect("poisoned").insert(c.stable_id()) {
            return;
        }
        let Some(peer) = c.peer().identities().iter().find_map(|id| self.peer_of(id)) else {
            return;
        };
        let (node, c) = (self.clone(), c.clone());
        self.spawn(async move {
            if let Err(e) = datagram_reader(&node, peer, &c).await {
                tracing::debug!(node = node.index, peer, "datagram reader: {e:#}");
            }
        });
    }
}

async fn accept_stream(
    node: &Arc<NodeShared>,
    inc: golem_p2p::IncomingStream,
) -> anyhow::Result<()> {
    let from = inc.from();
    let conn = inc.connection().clone();
    let (send, mut recv) = inc.into_streams();
    let mut tag = [0u8; 1];
    recv.read_exact(&mut tag).await?;
    accept_tagged(node, from, &conn, tag[0], send, recv).await
}

/// A peer's carrier stream whose first byte, `tag`, was read already (the
/// `listen` command reads it to tell the streams of a run apart).
pub async fn accept_tagged(
    node: &Arc<NodeShared>,
    from: NodeId,
    conn: &Connection,
    tag: u8,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let peer = node
        .peer_of(&from)
        .ok_or_else(|| anyhow::anyhow!("stream from an unknown node"))?;
    anyhow::ensure!(
        tag == TAG_CARRIER || tag == TAG_OVERSIZED,
        "not a carrier stream"
    );
    let mut head = [0u8; 4];
    recv.read_exact(&mut head).await?;
    let lane = u32::from_be_bytes(head);
    let link = node.ensure_link(peer, lane, false);
    if tag == TAG_OVERSIZED {
        // One way: the packets that did not fit into a datagram.
        let _ = send.finish();
        let (n, l) = (node.clone(), link.clone());
        node.spawn(async move { stream_reader(&n, &l, recv, true).await });
        return Ok(());
    }
    link.counters
        .streams_accepted
        .fetch_add(1, Ordering::Relaxed);
    link.set_connection(conn);
    let (n, l) = (node.clone(), link.clone());
    node.spawn(async move { stream_reader(&n, &l, recv, false).await });
    link.offer_send(send, peer);
    Ok(())
}

/// Dials the peer (or reuses the connection) and opens the lane's stream,
/// unless the peer's stream for the lane arrived meanwhile.
async fn open_stream(node: Arc<NodeShared>, link: Arc<PairLink>) {
    let r = async {
        let to = node.ids[link.peer];
        let conn = node.endpoint.connect(to).await?;
        link.set_connection(&conn);
        if link.has_stream() {
            return Ok(());
        }
        let (mut send, recv) = conn.open_bi(node.endpoint.node_id(), to).await?;
        let mut head = vec![TAG_CARRIER];
        head.extend_from_slice(&link.lane.to_be_bytes());
        send.write_all(&head).await?;
        link.counters.streams_opened.fetch_add(1, Ordering::Relaxed);
        let (n, l) = (node.clone(), link.clone());
        node.spawn(async move { stream_reader(&n, &l, recv, false).await });
        link.offer_send(send, node.index);
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        link.fail(format!("opening the stream: {e:#}"));
    }
}

/// Writes `link.out` to the stream it is given, moving to a newer stream
/// when one is offered (finishing the old one).
async fn stream_writer(link: Arc<PairLink>, mut streams: mpsc::UnboundedReceiver<SendStream>) {
    let Some(mut stream) = streams.recv().await else {
        return;
    };
    let mut batch = Vec::new();
    loop {
        while let Ok(newer) = streams.try_recv() {
            let _ = stream.finish();
            stream = newer;
        }
        let (n, b) = link.out.take_all(&mut batch);
        if n == 0 {
            if link.out.is_closed() {
                return;
            }
            tokio::select! {
                _ = link.out.consumer.notified() => {}
                s = streams.recv() => match s {
                    Some(newer) => {
                        let _ = stream.finish();
                        stream = newer;
                    }
                    None => return,
                },
            }
            continue;
        }
        // One contiguous write per batch, not one chunk per packet: QUIC's
        // send buffer keeps every written chunk larger than 1452 bytes as a
        // segment of its own, and finds the data of each frame it sends by
        // walking its segments from the oldest unacknowledged one. With a
        // chunk per packet and a large window that walk costs more than the
        // rest of sending (`docs/tcp-over-quic-results.md`, table A).
        let mut joined = BytesMut::with_capacity(b);
        for p in batch.drain(..) {
            joined.extend_from_slice(&p);
        }
        if let Err(e) = stream.write_chunk(joined.freeze()).await {
            link.counters
                .lost_on_error
                .fetch_add(n as u64, Ordering::Relaxed);
            link.fail(format!("writing the stream: {e}"));
            batch.clear();
            link.out.release(n, b);
            return;
        }
        batch.clear();
        link.counters
            .packets_out
            .fetch_add(n as u64, Ordering::Relaxed);
        link.counters
            .bytes_out
            .fetch_add(b as u64, Ordering::Relaxed);
        link.out.release(n, b);
    }
}

/// Bytes read from a stream at once (at most).
const READ_CHUNK: usize = 256 * 1024;

/// Reads length-prefixed packets from `recv` into `link.inq` until the
/// stream ends, waiting while `inq` is full. `oversized`: the stream of a
/// datagram carrier's oversized packets (counted apart).
async fn stream_reader(node: &NodeShared, link: &PairLink, mut recv: RecvStream, oversized: bool) {
    let mut buf = BytesMut::new();
    let r: io::Result<()> = async {
        loop {
            let mut packets = Vec::new();
            while let Some(p) = next_frame(&mut buf, node.mtu)? {
                packets.push(p);
            }
            if !packets.is_empty() {
                let bytes: usize = packets.iter().map(Bytes::len).sum();
                let c = &link.counters;
                let n = packets.len() as u64;
                if oversized {
                    c.streamed_in.fetch_add(n, Ordering::Relaxed);
                } else {
                    c.packets_in.fetch_add(n, Ordering::Relaxed);
                    c.bytes_in.fetch_add(bytes as u64, Ordering::Relaxed);
                }
                link.inq.push(packets, false);
            }
            link.inq.wait_room().await;
            if link.inq.is_closed() {
                return Ok(());
            }
            if buf.capacity() - buf.len() < node.mtu.min(READ_CHUNK / 4) + 4 {
                buf.reserve(READ_CHUNK);
            }
            if recv.read_buf(&mut buf).await? == 0 {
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
    if let Err(e) = r {
        link.fail(format!("reading the stream: {e}"));
    }
}

/// Dials the peer (or reuses the connection) for datagrams.
async fn open_datagrams(node: Arc<NodeShared>, link: Arc<PairLink>) {
    match node.endpoint.connect(node.ids[link.peer]).await {
        Ok(conn) => {
            link.set_connection(&conn);
            node.read_datagrams_of(&conn);
        }
        Err(e) => link.fail(format!("connecting: {e}")),
    }
}

/// Room a datagram takes in QUIC's send buffer beyond its payload: the
/// buffer counts 32 bytes of bookkeeping per datagram, which
/// `datagram_send_buffer_space` leaves out for those already queued.
const DATAGRAM_OVERHEAD: usize = 32;

/// Part of QUIC's datagram send buffer (1 MiB) left unused by batches, for
/// the bookkeeping of datagrams already queued that the reported space
/// does not include (32 bytes each: 64 KiB is 2048 of them). The writer
/// also subtracts that bookkeeping itself (`send_room`); the margin covers
/// the datagrams QUIC sends while a batch is counted.
const DATAGRAM_MARGIN: usize = 64 * 1024;

/// Room in QUIC's datagram send buffer that a batch may fill without QUIC
/// dropping older datagrams: the reported space less the bookkeeping of
/// the datagrams still queued (handed and not yet sent) and the margin.
/// Without the bookkeeping, many small datagrams (TCP's ACKs) or a buffer
/// larger than 1 MiB overfill it and QUIC drops the oldest.
fn send_room(ic: &golem_p2p::iroh::endpoint::Connection, link: &PairLink, margin: usize) -> usize {
    let queued = link
        .counters
        .packets_out
        .load(Ordering::Relaxed)
        .saturating_sub(ic.stats().frame_tx.datagram) as usize;
    ic.datagram_send_buffer_space()
        .saturating_sub(margin)
        .saturating_sub(queued * DATAGRAM_OVERHEAD)
}

/// Samples the counters of a datagram link every millisecond until the
/// link closes.
async fn sample_waits(link: Arc<PairLink>, conn: Connection) {
    let ic = conn.iroh_connection();
    let t0 = std::time::Instant::now();
    let mut tick = tokio::time::interval(WAIT_SAMPLE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let l = |a: &AtomicU64| a.load(Ordering::Relaxed);
    while !link.out.is_closed() {
        tick.tick().await;
        // Each count is read before the one it is at most: QUIC sends what
        // was handed to it, which was taken off the queue.
        let sent = ic.stats().frame_tx.datagram;
        let c = &link.counters;
        let handed = l(&c.packets_out);
        let taken =
            handed + l(&c.too_large) + l(&c.send_dropped) + l(&c.lost_on_error) + l(&c.streamed);
        let s = WaitSample {
            t: t0.elapsed().as_secs_f64(),
            sent,
            handed,
            taken,
            queued: link.out.pushed(),
            space: ic.datagram_send_buffer_space(),
        };
        let mut w = link.waits.lock().expect("poisoned");
        if w.len() >= WAIT_SAMPLES_MAX {
            return;
        }
        w.push(s);
    }
}

/// Sends the packets that do not fit into a datagram on a stream of the
/// link's connection (opened when first needed), length-prefixed.
struct OversizedStream {
    stream: Option<SendStream>,
    failed: bool,
}

impl OversizedStream {
    async fn send(
        &mut self,
        node: &NodeShared,
        link: &PairLink,
        conn: &Connection,
        big: &mut Vec<Bytes>,
    ) {
        if big.is_empty() {
            return;
        }
        let n = big.len() as u64;
        if self.stream.is_none() && !self.failed {
            let to = node.ids[link.peer];
            match conn.open_bi(node.endpoint.node_id(), to).await {
                Ok((mut send, recv)) => {
                    drop(recv);
                    let mut head = vec![TAG_OVERSIZED];
                    head.extend_from_slice(&link.lane.to_be_bytes());
                    if send.write_all(&head).await.is_ok() {
                        self.stream = Some(send);
                    } else {
                        self.failed = true;
                    }
                }
                Err(e) => {
                    link.fail(format!("opening the stream of oversized packets: {e:#}"));
                    self.failed = true;
                }
            }
        }
        let mut joined = BytesMut::new();
        for p in big.drain(..) {
            joined.extend_from_slice(&(p.len() as u32).to_be_bytes());
            joined.extend_from_slice(&p);
        }
        let ok = match &mut self.stream {
            Some(s) => s.write_chunk(joined.freeze()).await.is_ok(),
            None => false,
        };
        if ok {
            link.counters.streamed.fetch_add(n, Ordering::Relaxed);
        } else {
            self.stream = None;
            self.failed = true;
            link.counters.too_large.fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// Sends `link.out` as datagrams once the link has a connection: waiting
/// for room in QUIC's datagram send buffer, or (with `drop_at`) dropping
/// the packets that find that many handed to QUIC and not yet sent.
async fn datagram_writer(node: Arc<NodeShared>, link: Arc<PairLink>, drop_at: Option<u64>) {
    let mut ready = link.conn_ready.subscribe();
    let conn = loop {
        if let Some(c) = ready.borrow_and_update().clone() {
            break c;
        }
        if ready.changed().await.is_err() {
            return;
        }
    };
    if node.sample_waits.load(Ordering::Relaxed) {
        tokio::spawn(sample_waits(link.clone(), conn.clone()));
    }
    let ic = conn.iroh_connection().clone();
    let margin = node.dgram.margin;
    let to_stream = node.dgram.oversized == Oversized::Stream;
    // The pacer paces what waits for room, not what `drop_at` drops.
    let pacer = match (node.dgram.pace, drop_at) {
        (Some(pace), None) => {
            let p = node.pacer(&conn, pace);
            *link.pacer.lock().expect("poisoned") = Some(p.clone());
            Some(p)
        }
        _ => None,
    };
    let mut oversized = OversizedStream {
        stream: None,
        failed: false,
    };
    let mut big = Vec::new();
    let mut batch = Vec::new();
    let mut kept = Vec::new();
    loop {
        let (n, b) = link.out.take_all(&mut batch);
        if n == 0 {
            if link.out.is_closed() {
                return;
            }
            link.out.consumer.notified().await;
            continue;
        }
        let mut max = ic.max_datagram_size().unwrap_or(0);
        if let Some(limit) = drop_at {
            // Room for `limit` packets unsent; QUIC's buffer must hold them
            // too (without dropping older ones).
            let sent = ic.stats().frame_tx.datagram;
            let unsent = link
                .counters
                .packets_out
                .load(Ordering::Relaxed)
                .saturating_sub(sent);
            let mut room = limit.saturating_sub(unsent);
            let mut space = send_room(&ic, &link, margin);
            let mut dropped = 0;
            kept.clear();
            for p in batch.drain(..) {
                if p.len() > max && to_stream {
                    big.push(p);
                } else if p.len() > max {
                    link.counters.too_large.fetch_add(1, Ordering::Relaxed);
                } else if room == 0 || p.len() + DATAGRAM_OVERHEAD > space {
                    dropped += 1;
                } else {
                    room -= 1;
                    space -= p.len() + DATAGRAM_OVERHEAD;
                    kept.push(p);
                }
            }
            link.counters
                .send_dropped
                .fetch_add(dropped, Ordering::Relaxed);
            std::mem::swap(&mut batch, &mut kept);
        }
        let mut sent_bytes = 0u64;
        let mut rest: &[Bytes] = &batch;
        let mut failed = None;
        while !rest.is_empty() {
            if rest[0].len() > max {
                if to_stream {
                    big.push(rest[0].clone());
                } else {
                    link.counters.too_large.fetch_add(1, Ordering::Relaxed);
                }
                rest = &rest[1..];
                continue;
            }
            // With the pacer: as many as its credit covers (at least this
            // one, once it does).
            let (paced, charged) = match &pacer {
                Some(p) => p.admit(&ic, rest, max).await,
                None => (rest.len(), false),
            };
            // As many as fit into the send buffer without displacing
            // queued datagrams, in one call (`send_many_datagrams` drops the
            // oldest to make room); else wait for room for one.
            let space = send_room(&ic, &link, margin);
            let mut k = 0;
            let mut used = 0;
            while k < paced
                && rest[k].len() <= max
                && used + rest[k].len() + DATAGRAM_OVERHEAD <= space
            {
                used += rest[k].len() + DATAGRAM_OVERHEAD;
                k += 1;
            }
            // Counted as handed before QUIC can send them (the sampled waits
            // need handed >= sent); taken back if the call fails.
            let r = if k > 0 {
                link.counters
                    .packets_out
                    .fetch_add(k as u64, Ordering::Relaxed);
                ic.send_many_datagrams(&rest[..k])
                    .map(|_| k)
                    .inspect_err(|_| {
                        link.counters
                            .packets_out
                            .fetch_sub(k as u64, Ordering::Relaxed);
                    })
            } else {
                let r = ic.send_datagram_wait(rest[0].clone()).await.map(|_| 1);
                if r.is_ok() {
                    link.counters.packets_out.fetch_add(1, Ordering::Relaxed);
                }
                r
            };
            // The credit of what was admitted and not handed goes back.
            if charged && let Some(p) = &pacer {
                let handed = *r.as_ref().unwrap_or(&0);
                p.give_back(&rest[handed..paced]);
            }
            match r {
                Ok(k) => {
                    sent_bytes += rest[..k].iter().map(|p| p.len() as u64).sum::<u64>();
                    rest = &rest[k..];
                }
                // QUIC lowered the path MTU (black-hole detection) since
                // `max` was read: the rest is measured against the new one.
                Err(SendDatagramError::TooLarge)
                    if ic.max_datagram_size().is_some_and(|m| m < max) =>
                {
                    max = ic.max_datagram_size().unwrap_or(0);
                    link.counters.mtu_falls.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    failed = Some((rest.len(), e.to_string()));
                    break;
                }
            }
        }
        link.counters
            .bytes_out
            .fetch_add(sent_bytes, Ordering::Relaxed);
        batch.clear();
        oversized.send(&node, &link, &conn, &mut big).await;
        link.out.release(n, b);
        if let Some((lost, e)) = failed {
            link.counters
                .lost_on_error
                .fetch_add(lost as u64, Ordering::Relaxed);
            link.fail(format!("sending datagrams: {e}"));
            return;
        }
    }
}

/// Moves the datagrams of `conn` (from node `peer`) into the link's
/// inbound queue, waiting while it is full.
async fn datagram_reader(
    node: &Arc<NodeShared>,
    peer: usize,
    conn: &Connection,
) -> anyhow::Result<()> {
    let ic = conn.iroh_connection().clone();
    let mut buf = vec![Bytes::new(); 64];
    let mut link: Option<Arc<PairLink>> = None;
    // A slow reader: when it may read next.
    let mut next_read = tokio::time::Instant::now();
    loop {
        if node.dgram.read_rate.is_some() {
            tokio::time::sleep_until(next_read).await;
        }
        let n = ic.read_many_datagrams(&mut buf).await?;
        let l = link.get_or_insert_with(|| {
            let l = node.ensure_link(peer, 0, false);
            l.set_connection(conn);
            l
        });
        let packets: Vec<Bytes> = buf[..n]
            .iter_mut()
            .map(std::mem::take)
            .filter(|p| !p.is_empty() && p.len() <= node.mtu)
            .collect();
        l.counters
            .rx_discarded
            .fetch_add((n - packets.len()) as u64, Ordering::Relaxed);
        let bytes: usize = packets.iter().map(Bytes::len).sum();
        l.counters
            .packets_in
            .fetch_add(packets.len() as u64, Ordering::Relaxed);
        l.counters
            .bytes_in
            .fetch_add(bytes as u64, Ordering::Relaxed);
        if let Some(rate) = node.dgram.read_rate {
            // Credit for oversleeping is kept, up to 10 ms (the timer's
            // granularity is 1 ms); an idle reader does not save up more.
            let floor = tokio::time::Instant::now() - std::time::Duration::from_millis(10);
            next_read = next_read.max(floor)
                + std::time::Duration::from_secs_f64(bytes as f64 / rate as f64);
        }
        l.inq.push(packets, false);
        l.inq.wait_room().await;
        if l.inq.is_closed() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_waits_match_packets() {
        // 10 packets at 0 ms, sent 4 at 2 ms and 6 at 5 ms; 5 more at 6 ms,
        // 3 sent by 7 ms, 2 never.
        let s = [
            (0.000, 10, 0),
            (0.001, 10, 0),
            (0.002, 10, 4),
            (0.005, 10, 10),
            (0.006, 15, 10),
            (0.007, 15, 13),
        ];
        let w = fifo_waits(&s);
        assert_eq!((w.packets, w.left), (10, 5));
        assert_eq!(w.max_ms, 5.0);
        assert_eq!(w.p50_ms, 5.0);
        let s = [(0.0, 0, 0), (0.001, 1, 0), (0.002, 2, 1), (0.003, 3, 3)];
        let w = fifo_waits(&s);
        assert_eq!((w.packets, w.left), (3, 0));
        assert_eq!((w.p50_ms, w.max_ms), (1.0, 1.0));
        assert_eq!(fifo_waits(&[]).packets, 0);
    }

    #[test]
    fn pace_rate_and_cap() {
        let ms = std::time::Duration::from_millis;
        // QUIC's initial window over 5 ms, or over a floor of 20 ms.
        assert_eq!(pace_rate(12_000, ms(5), ms(0)), Some(2_400_000.0));
        assert_eq!(pace_rate(12_000, ms(5), ms(20)), Some(600_000.0));
        assert_eq!(pace_rate(12_000, ms(36), ms(20)), Some(12_000.0 / 0.036));
        // No window, or no round trip and no floor: no rate.
        assert_eq!(pace_rate(0, ms(5), ms(20)), None);
        assert_eq!(pace_rate(12_000, ms(0), ms(0)), None);
        assert_eq!(pace_rate(12_000, ms(0), ms(20)), Some(600_000.0));
        // Two datagrams of the carrier's MTU (1161) and their framing, and
        // a millisecond of the rate.
        let full = 1161 + DATAGRAM_FRAMING;
        assert_eq!(pace_cap(2, full, 600_000.0), (2 * 1186 + 600) as f64);
    }

    #[test]
    fn credit_is_taken_in_order_and_capped() {
        let t0 = std::time::Instant::now();
        let at = |us: u64| t0 + std::time::Duration::from_micros(us);
        let (rate, cap) = (1_000_000.0, 3000.0);
        let mut c = Credit::default();
        // It starts full.
        c.refill(at(0), rate, cap);
        assert_eq!(c.bytes, 3000.0);
        // In order: the third does not fit, so neither does the fourth.
        assert_eq!(c.take([1000, 1000, 1500, 100]), 2);
        assert_eq!(c.bytes, 1000.0);
        // 1 ms brings 1000 bytes; 500 µs more are needed for 2500.
        c.refill(at(1000), rate, cap);
        assert_eq!(c.bytes, 2000.0);
        assert_eq!(c.take([2500]), 0);
        assert_eq!(
            c.wait_for(2500, rate),
            std::time::Duration::from_micros(500)
        );
        assert_eq!(c.wait_for(1500, rate), std::time::Duration::ZERO);
        // What was taken and not used goes back.
        assert_eq!(c.take([1500]), 1);
        c.give_back(1500);
        assert_eq!(c.bytes, 2000.0);
        // Idle for a second, or a wake 50 ms late: never more than the cap.
        c.refill(at(1_001_000), rate, cap);
        assert_eq!(c.bytes, 3000.0);
        assert_eq!(c.take([3000]), 1);
        c.refill(at(1_051_000), rate, cap);
        assert_eq!(c.bytes, 3000.0);
        // A clock that went back brings nothing.
        c.refill(at(1_000_000), rate, cap);
        assert_eq!(c.bytes, 3000.0);
    }

    /// A writer that always has packets, waking on whole milliseconds (the
    /// timer's granularity): the share of the rate it reaches with a credit
    /// of `burst` datagrams, with or without a millisecond of the rate.
    fn paced_share(rate: f64, burst: u32, tick: bool) -> f64 {
        let full = 1161 + DATAGRAM_FRAMING;
        let cap = if tick {
            pace_cap(burst, full, rate)
        } else {
            f64::from(burst) * full as f64
        };
        let t0 = std::time::Instant::now();
        let mut c = Credit::default();
        let mut sent = 0usize;
        // One second: each wake takes what the credit covers, then the
        // timer fires at the next whole millisecond.
        for ms in 0..1000u64 {
            c.refill(t0 + std::time::Duration::from_millis(ms), rate, cap);
            sent += c.take(std::iter::repeat_n(full, 1000)) * full;
        }
        sent as f64 / rate
    }

    #[test]
    fn credit_keeps_up_with_a_millisecond_timer() {
        // 100 Mbit/s and 4.8 Mbit/s (12 kB over 20 ms).
        for rate in [12_500_000.0, 600_000.0] {
            let share = paced_share(rate, 2, true);
            assert!(share > 0.95 && share < 1.05, "{rate}: {share}");
        }
        // Two datagrams a millisecond at most without the tick's worth:
        // 19 Mbit/s of 100.
        let share = paced_share(12_500_000.0, 2, false);
        assert!(share < 0.2, "{share}");
    }

    #[test]
    fn queue_limits_and_drops() {
        let (c, p) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let q = PacketQueue::new(Limit::Packets(3), c, p);
        let pk = |n: usize| Bytes::from(vec![0u8; n]);
        assert_eq!(q.push([pk(10), pk(10)], true), 0);
        assert!(q.has_room(0, 0));
        assert!(!q.has_room(1, 0));
        assert_eq!(q.push([pk(10), pk(10), pk(10)], true), 2);
        assert!(q.is_full());
        let mut v = Vec::new();
        assert_eq!(q.take_all(&mut v), (3, 30));
        // Taken but not released: still counted.
        assert!(q.is_full());
        q.release(3, 30);
        assert!(!q.is_full());
        let s = q.stats();
        assert_eq!((s.max_packets, s.dropped, s.dropped_bytes), (3, 2, 20));

        let q = PacketQueue::new(
            Limit::Bytes(1024),
            Arc::new(Notify::new()),
            Arc::new(Notify::new()),
        );
        q.push([pk(1000)], false);
        assert!(q.has_room(0, 23));
        assert!(!q.has_room(0, 24));
    }
}
