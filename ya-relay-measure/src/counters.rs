//! The library's own counters, and the kernel's counter of datagrams the
//! node's UDP socket dropped.
//!
//! ya-relay counts packets and bytes per channel with the `metrics` crate
//! (0.21). yagna installs no recorder for that version of the crate (its
//! metrics service uses `metrics` 0.16), so there the counters cost
//! nothing and are not read. `--counters` installs a small recorder here;
//! it adds a hash lookup per packet, so runs for rate and CPU go without.
//! The library has no counter of retransmissions or of dropped packets:
//! its queues do not drop, and smoltcp 0.10 does not count
//! retransmissions.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use metrics::{Counter, Gauge, Histogram, Key, KeyName, Recorder, SharedString, Unit};
use serde_json::{json, Value};

/// Counters by name, summed over their labels.
#[derive(Default)]
struct Sums {
    counters: Mutex<BTreeMap<String, Arc<AtomicU64>>>,
}

static SUMS: OnceLock<&'static Sums> = OnceLock::new();

impl Recorder for &'static Sums {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}

    fn register_counter(&self, key: &Key) -> Counter {
        let mut m = self.counters.lock().expect("poisoned");
        let c = m.entry(key.name().to_string()).or_default().clone();
        Counter::from_arc(c)
    }

    fn register_gauge(&self, _: &Key) -> Gauge {
        Gauge::noop()
    }

    fn register_histogram(&self, _: &Key) -> Histogram {
        Histogram::noop()
    }
}

/// Installs the recorder (once per process).
pub fn install() -> anyhow::Result<()> {
    let sums: &'static Sums = Box::leak(Box::default());
    metrics::set_boxed_recorder(Box::new(sums))
        .map_err(|e| anyhow::anyhow!("installing the metrics recorder: {e}"))?;
    let _ = SUMS.set(sums);
    Ok(())
}

/// The counters so far, or `None` without `--counters`.
pub fn snapshot() -> Option<BTreeMap<String, u64>> {
    let sums = SUMS.get()?;
    let m = sums.counters.lock().expect("poisoned");
    Some(
        m.iter()
            .map(|(k, v)| (k.clone(), v.load(Ordering::Relaxed)))
            .collect(),
    )
}

/// Differences between two snapshots.
pub fn delta(
    before: &Option<BTreeMap<String, u64>>,
    after: &Option<BTreeMap<String, u64>>,
) -> Value {
    let (Some(b), Some(a)) = (before, after) else {
        return Value::Null;
    };
    let mut v = serde_json::Map::new();
    for (k, x) in a {
        v.insert(k.clone(), json!(x - b.get(k).copied().unwrap_or(0)));
    }
    Value::Object(v)
}

/// Datagrams the kernel dropped on the UDP socket bound to `addr` (IPv4;
/// the last column of `/proc/net/udp`), e.g. because its receive buffer
/// was full.
pub fn socket_drops(addr: SocketAddr) -> Option<u64> {
    let SocketAddr::V4(a) = addr else {
        return None;
    };
    let table = std::fs::read_to_string("/proc/net/udp").ok()?;
    // The local address is the IP as a little-endian hex word, then the
    // port in hex.
    let want = format!(
        "{:08X}:{:04X}",
        u32::from_le_bytes(a.ip().octets()),
        a.port()
    );
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.get(1) == Some(&want.as_str()))
            .then(|| f.last()?.parse().ok())
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_of_a_bound_socket_are_found() {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        assert_eq!(socket_drops(s.local_addr().unwrap()), Some(0));
    }
}
