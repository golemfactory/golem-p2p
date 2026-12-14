//! A bulk-transfer workload over golem-p2p streams: a server that answers
//! pings, counts uploads and sends downloads, the matching clients, and a
//! sampled timeline of the bytes received.
//!
//! Each stream starts with a one-byte kind and, for transfers, a 4-byte flow
//! number. A ping is answered with one byte. An upload carries data until
//! the client finishes; the server answers with the byte count, which the
//! client checks. A download request carries the duration and the write
//! size; the server sends data for that long, then finishes.
//!
//! Received bytes are counted per flow in a shared [`Meter`], on whichever
//! side receives them.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, ensure};
use bytes::Bytes;
use golem_p2p::{Endpoint, NodeId, RecvStream, SendStream};
use serde::Serialize;

const KIND_PING: u8 = 0;
const KIND_UPLOAD: u8 = 1;
const KIND_DOWNLOAD: u8 = 2;

static ZEROS: [u8; 1 << 20] = [0; 1 << 20];

/// How a sender writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writes {
    /// Bytes per write, at most 1 MiB.
    pub chunk: usize,
    /// Each write is a newly allocated buffer, as when an application reads
    /// the data from somewhere: data written and not yet acknowledged then
    /// occupies memory. Otherwise every write shares one static buffer and
    /// only the receiving side's buffers cost memory.
    pub heap: bool,
}

impl Default for Writes {
    fn default() -> Self {
        Self {
            chunk: 256 << 10,
            heap: false,
        }
    }
}

impl Writes {
    fn buffer(&self) -> Bytes {
        let data = &ZEROS[..self.chunk.clamp(1, ZEROS.len())];
        if self.heap {
            Bytes::copy_from_slice(data)
        } else {
            Bytes::from_static(data)
        }
    }

    /// Writes until `until`; returns the bytes written.
    async fn write_until(&self, send: &mut SendStream, until: Instant) -> anyhow::Result<u64> {
        let mut sent = 0u64;
        while Instant::now() < until {
            let data = self.buffer();
            sent += data.len() as u64;
            send.write_chunk(data).await?;
        }
        Ok(sent)
    }
}

/// Bytes received so far, per flow, and when the receivers pause reading.
#[derive(Debug)]
pub struct Meter {
    flows: Box<[AtomicU64]>,
    stall: Mutex<Option<(Instant, Instant)>>,
}

impl Meter {
    /// A meter for flows `0..flows`.
    pub fn new(flows: usize) -> Arc<Self> {
        Arc::new(Self {
            flows: (0..flows).map(|_| AtomicU64::new(0)).collect(),
            stall: Mutex::new(None),
        })
    }

    /// Number of flows.
    pub fn flows(&self) -> usize {
        self.flows.len()
    }

    /// Bytes received for each flow.
    pub fn read(&self) -> Vec<u64> {
        self.flows.iter().map(|c| c.load(Relaxed)).collect()
    }

    /// Bytes received, all flows.
    pub fn total(&self) -> u64 {
        self.flows.iter().map(|c| c.load(Relaxed)).sum()
    }

    /// Makes every receiver stop reading from `at` for `pause`, as an
    /// application that stalls: the flow-control windows then fill.
    pub fn stall(&self, at: Instant, pause: Duration) {
        *self.stall.lock().expect("poisoned") = Some((at, at + pause));
    }

    fn stalled_until(&self) -> Option<Instant> {
        let now = Instant::now();
        match *self.stall.lock().expect("poisoned") {
            Some((from, to)) if from <= now && now < to => Some(to),
            _ => None,
        }
    }

    /// Reads `recv` to its end, counting into `flow`.
    async fn receive(&self, recv: &mut RecvStream, flow: usize) -> anyhow::Result<u64> {
        let mut n = 0u64;
        loop {
            if let Some(until) = self.stalled_until() {
                tokio::time::sleep_until(until.into()).await;
            }
            match recv.read_chunk(usize::MAX).await? {
                Some(c) => {
                    n += c.len() as u64;
                    if let Some(f) = self.flows.get(flow) {
                        f.fetch_add(c.len() as u64, Relaxed);
                    }
                }
                None => return Ok(n),
            }
        }
    }
}

/// Answers the pings, uploads and downloads `endpoint` accepts until it
/// closes. Spawn it on the endpoint's runtime.
pub async fn serve(endpoint: Endpoint, meter: Arc<Meter>) {
    while let Some(incoming) = endpoint.accept().await {
        let (send, recv) = incoming.into_streams();
        tokio::spawn(handle(send, recv, meter.clone()));
    }
}

async fn handle(mut send: SendStream, mut recv: RecvStream, meter: Arc<Meter>) {
    let mut kind = [0u8; 1];
    if recv.read_exact(&mut kind).await.is_err() {
        return;
    }
    if kind[0] == KIND_PING {
        // The request carries the priority to answer with.
        if let Ok(req) = recv.read_to_end(16).await
            && let Some(&p) = req.first()
        {
            let _ = send.set_priority(i32::from(p as i8));
        }
        let _ = send.write_all(&[1]).await;
        let _ = send.finish();
        let _ = send.stopped().await;
        return;
    }
    let mut flow = [0u8; 4];
    if recv.read_exact(&mut flow).await.is_err() {
        return;
    }
    let flow = u32::from_le_bytes(flow) as usize;
    match kind[0] {
        KIND_UPLOAD => {
            let Ok(n) = meter.receive(&mut recv, flow).await else {
                return;
            };
            let _ = send.write_all(&n.to_le_bytes()).await;
        }
        KIND_DOWNLOAD => {
            let mut req = [0u8; 9];
            if recv.read_exact(&mut req).await.is_err() {
                return;
            }
            let ms = u32::from_le_bytes(req[..4].try_into().expect("4 bytes"));
            let writes = Writes {
                chunk: u32::from_le_bytes(req[4..8].try_into().expect("4 bytes")) as usize,
                heap: req[8] != 0,
            };
            let until = Instant::now() + Duration::from_millis(ms.into());
            if writes.write_until(&mut send, until).await.is_err() {
                return;
            }
        }
        _ => return,
    }
    let _ = send.finish();
    let _ = send.stopped().await;
}

/// One application round trip from `from` to `to` on a new stream: the
/// time from opening the stream to the answer.
pub async fn ping(from: &Endpoint, to: NodeId) -> anyhow::Result<Duration> {
    ping_with_priority(from, to, 0).await
}

/// [`ping`] with the request and the answer sent at stream priority
/// `priority` (QUIC sends data of higher-priority streams first; the
/// default is 0). The stream header golem-p2p writes when opening the
/// stream goes out at the default priority.
pub async fn ping_with_priority(
    from: &Endpoint,
    to: NodeId,
    priority: i8,
) -> anyhow::Result<Duration> {
    let t = Instant::now();
    let (mut send, mut recv) = from.open_bi(to).await?;
    if priority != 0 {
        send.set_priority(priority.into())?;
    }
    send.write_all(&[KIND_PING, priority as u8]).await?;
    send.finish()?;
    let r = recv.read_to_end(16).await?;
    ensure!(r == [1], "bad ping answer");
    Ok(t.elapsed())
}

fn header(kind: u8, flow: u32) -> [u8; 5] {
    let mut h = [0u8; 5];
    h[0] = kind;
    h[1..].copy_from_slice(&flow.to_le_bytes());
    h
}

/// Uploads from `from` to `to` as `flow` until `until`, then finishes and
/// returns the byte count the server confirmed.
pub async fn upload(
    from: Endpoint,
    to: NodeId,
    flow: u32,
    until: Instant,
    writes: Writes,
) -> anyhow::Result<u64> {
    let (mut send, mut recv) = from.open_bi(to).await?;
    send.write_all(&header(KIND_UPLOAD, flow)).await?;
    let sent = writes.write_until(&mut send, until).await?;
    send.finish()?;
    let r = recv.read_to_end(8).await.context("reading the count")?;
    let got = u64::from_le_bytes(r.as_slice().try_into().context("count")?);
    ensure!(got == sent, "server counted {got} bytes, {sent} sent");
    Ok(got)
}

/// Asks `to` to send data to `from` as `flow` until `until`, counts it into
/// `meter` and returns the byte count.
pub async fn download(
    from: Endpoint,
    to: NodeId,
    flow: u32,
    until: Instant,
    writes: Writes,
    meter: Arc<Meter>,
) -> anyhow::Result<u64> {
    let (mut send, mut recv) = from.open_bi(to).await?;
    let ms = until.saturating_duration_since(Instant::now()).as_millis();
    let mut req = Vec::with_capacity(14);
    req.extend_from_slice(&header(KIND_DOWNLOAD, flow));
    req.extend_from_slice(&u32::try_from(ms).unwrap_or(u32::MAX).to_le_bytes());
    req.extend_from_slice(
        &u32::try_from(writes.chunk)
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    req.push(u8::from(writes.heap));
    send.write_all(&req).await?;
    send.finish()?;
    meter.receive(&mut recv, flow as usize).await
}

/// Bytes received per flow, and the resident memory of the process, sampled
/// at a fixed interval from the start of a transfer.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Timeline {
    /// Sampling interval, seconds.
    pub interval: f64,
    /// Seconds since the start, and bytes received per flow then. The first
    /// sample is at 0.
    pub samples: Vec<(f64, Vec<u64>)>,
    /// Resident set size of the process at each sample, bytes (0 where
    /// unknown).
    pub rss: Vec<u64>,
}

impl Timeline {
    /// Samples `meter` every `interval` from `start` until `until`.
    pub async fn record(
        meter: Arc<Meter>,
        start: Instant,
        until: Instant,
        interval: Duration,
    ) -> Timeline {
        let rss = || crate::stats::Memory::now().rss;
        let mut tl = Timeline {
            interval: interval.as_secs_f64(),
            samples: vec![(0.0, vec![0; meter.flows()])],
            rss: vec![rss()],
        };
        let mut tick = tokio::time::interval_at((start + interval).into(), interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let now = Instant::now().min(until);
            tl.samples
                .push((now.duration_since(start).as_secs_f64(), meter.read()));
            tl.rss.push(rss());
            if now >= until {
                return tl;
            }
        }
    }

    /// Bytes of `flow` (all flows if `None`) at sample `i`.
    fn bytes(&self, i: usize, flow: Option<usize>) -> u64 {
        let v = &self.samples[i].1;
        match flow {
            Some(f) => v.get(f).copied().unwrap_or(0),
            None => v.iter().sum(),
        }
    }

    /// Duration covered, seconds.
    pub fn span(&self) -> f64 {
        self.samples.last().map_or(0.0, |s| s.0)
    }

    /// Bytes per second between the samples nearest to `from` and `to`
    /// (seconds since the start).
    pub fn rate(&self, flow: Option<usize>, from: f64, to: f64) -> f64 {
        if self.samples.len() < 2 {
            return 0.0;
        }
        let idx = |t: f64| {
            self.samples
                .iter()
                .enumerate()
                .min_by(|a, b| {
                    (a.1.0 - t)
                        .abs()
                        .partial_cmp(&(b.1.0 - t).abs())
                        .expect("finite")
                })
                .map_or(0, |(i, _)| i)
        };
        let (a, b) = (idx(from), idx(to));
        let dt = self.samples[b].0 - self.samples[a].0;
        if dt <= 0.0 {
            return 0.0;
        }
        self.bytes(b, flow).saturating_sub(self.bytes(a, flow)) as f64 / dt
    }

    /// Average rate over the whole transfer, bytes per second.
    pub fn average(&self, flow: Option<usize>) -> f64 {
        self.rate(flow, 0.0, self.span())
    }

    /// Rate from `from` (seconds since the start) to the end.
    pub fn steady(&self, flow: Option<usize>, from: f64) -> f64 {
        self.rate(flow, from, self.span())
    }

    /// The first time (seconds since the start) at which the rate over the
    /// preceding `window` seconds reached `fraction` of `target` bytes per
    /// second, if it did.
    pub fn ramp_up(
        &self,
        flow: Option<usize>,
        target: f64,
        fraction: f64,
        window: f64,
    ) -> Option<f64> {
        if target <= 0.0 {
            return None;
        }
        self.samples
            .iter()
            .map(|s| s.0)
            .filter(|&t| t >= window)
            .find(|&t| self.rate(flow, t - window, t) >= fraction * target)
    }

    /// Rates over consecutive `step`-second windows, bytes per second.
    pub fn rates(&self, flow: Option<usize>, step: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = 0.0;
        while t + step <= self.span() + 1e-9 {
            out.push(self.rate(flow, t, t + step));
            t += step;
        }
        out
    }
}

/// Bytes per second as MiB/s.
pub fn mib_s(bytes_per_s: f64) -> f64 {
    bytes_per_s / (1024.0 * 1024.0)
}

/// Bytes per second as Gbit/s.
pub fn gbit_s(bytes_per_s: f64) -> f64 {
    bytes_per_s * 8.0 / 1e9
}

/// Jain's fairness index of `rates`: 1 when all are equal, 1/n when one
/// flow has everything.
pub fn jain(rates: &[f64]) -> f64 {
    let sum: f64 = rates.iter().sum();
    let sq: f64 = rates.iter().map(|r| r * r).sum();
    if sq == 0.0 {
        return 0.0;
    }
    sum * sum / (rates.len() as f64 * sq)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timeline() -> Timeline {
        // 1 MB/s for 2 s, then 3 MB/s for 2 s, sampled every 0.5 s.
        let mut samples = Vec::new();
        let mut b = 0;
        for i in 0..=8 {
            samples.push((i as f64 * 0.5, vec![b]));
            b += if i < 4 { 500_000 } else { 1_500_000 };
        }
        Timeline {
            interval: 0.5,
            samples,
            rss: Vec::new(),
        }
    }

    #[test]
    fn rates() {
        let tl = timeline();
        assert_eq!(tl.span(), 4.0);
        assert_eq!(tl.average(None), 2_000_000.0);
        assert_eq!(tl.steady(Some(0), 2.0), 3_000_000.0);
        assert_eq!(tl.ramp_up(None, 3e6, 0.9, 0.5), Some(2.5));
        assert_eq!(tl.rates(None, 1.0), vec![1e6, 1e6, 3e6, 3e6]);
    }

    #[test]
    fn fairness() {
        assert!((jain(&[1.0, 1.0, 1.0, 1.0]) - 1.0).abs() < 1e-12);
        assert!((jain(&[1.0, 0.0, 0.0, 0.0]) - 0.25).abs() < 1e-12);
    }
}
