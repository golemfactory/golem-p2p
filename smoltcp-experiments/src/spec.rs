//! What a run measures: the carrier, the workload and the TCP settings. The
//! dialer sends the run's [`RunSpec`] to the listener first, so both ends of
//! the virtual link use the same settings.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// What carries the bytes between the two ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Carrier {
    /// smoltcp's IP packets, each with a length prefix, on one golem-p2p
    /// stream.
    Stream,
    /// No smoltcp: the bytes are written straight to golem-p2p streams, one
    /// stream per connection (the baseline).
    Raw,
    /// smoltcp's IP packets, each with a length prefix, on an in-memory pipe
    /// in one process (the `local` command).
    Pipe,
    /// The stacks and carriers of `sim` (`router.rs`, `carrier.rs`) on the
    /// golem-p2p connection, set with `sim`'s scenario keys (`--set`): the
    /// stream, stream-drop and datagram carriers, smoltcp 0.14 or 0.8.1 per
    /// end, buffer budgets, a poll tick (`routed.rs`).
    Router,
}

/// Which way the data goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// The dialer sends, the listener sinks.
    Upload,
    /// The listener sends, the dialer sinks.
    Download,
}

/// TCP congestion control of the smoltcp sockets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Cc {
    None,
    Reno,
    Cubic,
}

/// The smoltcp settings of a run (both ends use the same).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tcp {
    /// IP MTU of the virtual interfaces; the MSS is 40 bytes less.
    pub mtu: usize,
    /// Receive buffer of every TCP socket: the largest window it offers.
    pub rx_buffer: usize,
    /// Transmit buffer of every TCP socket.
    pub tx_buffer: usize,
    pub cc: Cc,
    pub nagle: bool,
    /// Delayed ACK timeout in milliseconds; `None` acknowledges at once.
    pub ack_delay_ms: Option<u64>,
    /// Compute and check IP and TCP checksums (off: the carrier is
    /// authenticated and reliable anyway).
    pub checksums: bool,
    /// Bytes queued between the stack and the carrier, per direction, before
    /// the stack gets no more transmit tokens (or the carrier stops reading).
    pub queue: usize,
}

impl Tcp {
    /// The window scale smoltcp advertises for this receive buffer (the same
    /// formula as in smoltcp's `tcp::Socket::new`).
    pub fn window_shift(&self) -> u32 {
        (usize::BITS - self.rx_buffer.leading_zeros()).saturating_sub(16)
    }

    /// The largest window the receiver can advertise.
    pub fn max_window(&self) -> usize {
        self.rx_buffer
            .min((u16::MAX as usize) << self.window_shift())
    }

    /// TCP payload bytes per full segment (no TCP options are used).
    pub fn mss(&self) -> usize {
        self.mtu - 40
    }
}

/// Request latency, measured by the dialer of `listen` and `dial` beside the
/// workload (or alone, with no connections): one new stream per request, as
/// yagna's golem-p2p branch opens one per GSB call; the dialer writes the
/// request and finishes the stream, the listener answers and finishes. One
/// request at a time.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Requests {
    /// Bytes of a request (after the stream's 13-byte header).
    pub size: usize,
    /// Bytes of the answer.
    pub response_size: usize,
    /// Least time between the starts of two requests, milliseconds.
    pub interval_ms: f64,
}

/// One run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSpec {
    /// Random ID of the run; data streams name it.
    pub run: u64,
    pub carrier: Carrier,
    pub direction: Direction,
    /// TCP connections (or raw streams), at once.
    pub connections: usize,
    /// Every connection stops sending after this long.
    pub duration_s: f64,
    /// All connections together send at most this many bytes (split
    /// evenly).
    pub amount: Option<u64>,
    /// Send a known pattern and check every byte that arrives.
    pub verify: bool,
    pub tcp: Tcp,
    /// Request latency beside the workload (`listen` and `dial` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<Requests>,
    /// The `router` carrier's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<RouterSpec>,
}

/// The `router` carrier's settings (`listen` and `dial`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouterSpec {
    /// Scenario settings as `sim` takes them (`--set KEY=VALUE`); node 0 is
    /// the dialer, node 1 the listener.
    pub sets: Vec<String>,
    /// The carrier's MTU, the dialer's choice: the largest IP packet of
    /// either end (with datagrams: at most the largest datagram, as `sim`
    /// takes it). Each end's interface is its own `tcp.mtu` within it.
    pub mtu: Option<usize>,
}

/// Limits a listener accepts, so that a peer cannot ask for unbounded work.
pub const MAX_CONNECTIONS: usize = 64;
const MAX_DURATION_S: f64 = 600.0;
const MAX_AMOUNT: u64 = 64 << 30;
const MAX_BUFFER: usize = 64 << 20;
pub const MAX_REQUEST: usize = 1 << 20;

impl RunSpec {
    /// Checks the settings against the limits of both ends.
    pub fn check(&self) -> Result<(), String> {
        let t = &self.tcp;
        // No connections: requests only.
        let least = usize::from(self.requests.is_none());
        if !(least..=MAX_CONNECTIONS).contains(&self.connections) {
            return Err(format!("connections must be {least} to {MAX_CONNECTIONS}"));
        }
        if let Some(r) = &self.requests {
            if !(1..=MAX_REQUEST).contains(&r.size) || !(1..=MAX_REQUEST).contains(&r.response_size)
            {
                return Err("request and answer sizes must be 1 B to 1 MiB".into());
            }
            if !(r.interval_ms >= 0.0 && r.interval_ms <= 60_000.0) {
                return Err("the request interval must be 0 to 60 s".into());
            }
        }
        if !(self.duration_s > 0.0 && self.duration_s <= MAX_DURATION_S) {
            return Err(format!(
                "duration must be above 0 and at most {MAX_DURATION_S} s"
            ));
        }
        if (self.carrier == Carrier::Router) != self.router.is_some() {
            return Err("the router carrier, and it only, needs its settings".into());
        }
        if self.router.is_some() && self.requests.is_some() {
            return Err("no requests beside the router carrier".into());
        }
        if self.amount.is_some_and(|a| a == 0 || a > MAX_AMOUNT) {
            return Err(format!("amount must be 1 to {MAX_AMOUNT} bytes"));
        }
        if !(576..=65535).contains(&t.mtu) {
            return Err("MTU must be 576 to 65535".into());
        }
        for (name, v) in [
            ("receive buffer", t.rx_buffer),
            ("transmit buffer", t.tx_buffer),
            ("queue", t.queue),
        ] {
            if !(1024..=MAX_BUFFER).contains(&v) {
                return Err(format!("{name} must be 1 KiB to 64 MiB"));
            }
        }
        Ok(())
    }

    /// Bytes connection `index` sends at most.
    pub fn amount_of(&self, index: usize) -> u64 {
        match self.amount {
            None => u64::MAX,
            Some(a) => {
                let n = self.connections as u64;
                a / n + u64::from(index == 0) * (a % n)
            }
        }
    }

    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.duration_s)
    }
}

/// Byte `offset` of every test stream (`--verify`). A function of the
/// offset only, without a period that is a power of two, so that data put
/// at the wrong place by a buffer or a window is caught.
pub fn pattern(offset: u64) -> u8 {
    (offset.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as u8
}

/// Fills `buf` with the pattern from stream offset `offset`.
pub fn fill(buf: &mut [u8], offset: u64) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = pattern(offset + i as u64);
    }
}

/// The stream offset of the first byte of `buf` that differs from the
/// pattern, if any.
pub fn mismatch(buf: &[u8], offset: u64) -> Option<u64> {
    buf.iter()
        .enumerate()
        .find(|(i, b)| **b != pattern(offset + *i as u64))
        .map(|(i, _)| offset + i as u64)
}

/// Parses a byte count: a number with an optional unit, decimal (`k`, `M`,
/// `G`) or binary (`Ki`, `Mi`, `Gi`, also with a trailing `B`).
pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let i = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(i);
    let factor: u64 = match unit.trim_end_matches('B') {
        "" => 1,
        "k" | "K" => 1_000,
        "M" => 1_000_000,
        "G" => 1_000_000_000,
        "Ki" => 1 << 10,
        "Mi" => 1 << 20,
        "Gi" => 1 << 30,
        _ => return Err(format!("invalid size {s:?} (units: k, M, G, Ki, Mi, Gi)")),
    };
    num.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(|| format!("invalid size {s:?}"))
}

/// Parses a duration: seconds (`10`, `1.5`) or a number with `ms`, `s` or
/// `m`.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let i = s
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(i);
    let factor = match unit {
        "" | "s" => 1.0,
        "ms" => 0.001,
        "m" => 60.0,
        _ => return Err(format!("invalid duration {s:?} (units: ms, s, m)")),
    };
    let v: f64 = num.parse().map_err(|_| format!("invalid duration {s:?}"))?;
    Duration::try_from_secs_f64(v * factor).map_err(|_| format!("invalid duration {s:?}"))
}

/// Parses `on` or `off`.
pub fn parse_on_off(s: &str) -> Result<bool, String> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(format!("expected on or off, got {s:?}")),
    }
}

/// Parses a delayed ACK timeout: a duration, or `off`.
pub fn parse_ack_delay(s: &str) -> Result<Option<u64>, String> {
    if s == "off" {
        return Ok(None);
    }
    Ok(Some(parse_duration(s)?.as_millis() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers() {
        assert_eq!(parse_bytes("64KiB"), Ok(64 << 10));
        assert_eq!(parse_bytes("4Mi"), Ok(4 << 20));
        assert_eq!(parse_bytes("256M"), Ok(256_000_000));
        assert_eq!(parse_bytes("1500"), Ok(1500));
        assert!(parse_bytes("1.5M").is_err());
        assert_eq!(parse_duration("18ms"), Ok(Duration::from_millis(18)));
        assert_eq!(parse_duration("1.5"), Ok(Duration::from_millis(1500)));
        assert_eq!(parse_ack_delay("off"), Ok(None));
        assert_eq!(parse_ack_delay("10ms"), Ok(Some(10)));
    }

    #[test]
    fn window_and_amounts() {
        let mut t = Tcp {
            mtu: 1500,
            rx_buffer: 64 << 10,
            tx_buffer: 64 << 10,
            cc: Cc::None,
            nagle: true,
            ack_delay_ms: Some(10),
            checksums: true,
            queue: 256 << 10,
        };
        assert_eq!(
            (t.window_shift(), t.max_window(), t.mss()),
            (1, 65536, 1460)
        );
        t.rx_buffer = 4 << 20;
        assert_eq!(t.window_shift(), 7);
        let spec = RunSpec {
            run: 1,
            carrier: Carrier::Pipe,
            direction: Direction::Upload,
            connections: 3,
            duration_s: 1.0,
            amount: Some(10),
            verify: true,
            tcp: t,
            requests: None,
            router: None,
        };
        assert_eq!((0..3).map(|i| spec.amount_of(i)).sum::<u64>(), 10);
        assert!(spec.check().is_ok());
    }

    #[test]
    fn pattern_catches_shifts() {
        let mut buf = vec![0u8; 1 << 16];
        fill(&mut buf, 1000);
        assert_eq!(mismatch(&buf, 1000), None);
        for shift in [1u64, 251, 256, 1460, 4096, 65536] {
            assert!(mismatch(&buf, 1000 + shift).is_some(), "shift {shift}");
        }
    }
}
