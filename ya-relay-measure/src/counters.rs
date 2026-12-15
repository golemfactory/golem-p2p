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
use serde_json::{Value, json};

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

/// The receive and send buffer sizes of this process's UDP socket bound to
/// `addr`, as the kernel reports them (twice what was asked for), after
/// setting both to `set` if given. The socket is the client's own: found by
/// its inode (`/proc/net/udp`) among this process's descriptors.
pub fn udp_buffers(addr: SocketAddr, set: Option<usize>) -> anyhow::Result<(usize, usize)> {
    use std::os::fd::BorrowedFd;
    let SocketAddr::V4(a) = addr else {
        anyhow::bail!("IPv4 only");
    };
    let table = std::fs::read_to_string("/proc/net/udp")?;
    let want = format!(
        "{:08X}:{:04X}",
        u32::from_le_bytes(a.ip().octets()),
        a.port()
    );
    let inode = table
        .lines()
        .skip(1)
        .find_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.get(1) == Some(&want.as_str())).then(|| f.get(9).map(|s| s.to_string()))?
        })
        .ok_or_else(|| anyhow::anyhow!("no UDP socket bound to {addr}"))?;
    let link = format!("socket:[{inode}]");
    for e in std::fs::read_dir("/proc/self/fd")?.flatten() {
        if std::fs::read_link(e.path())
            .ok()
            .and_then(|p| p.to_str().map(String::from))
            != Some(link.clone())
        {
            continue;
        }
        let Some(fd) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        // SAFETY: the descriptor is the client's UDP socket, open for as long
        // as the client runs (all of this process's life); it is only
        // borrowed for the calls below.
        let fd = unsafe { BorrowedFd::borrow_raw(fd) };
        let s = socket2::SockRef::from(&fd);
        if let Some(size) = set {
            s.set_recv_buffer_size(size)?;
            s.set_send_buffer_size(size)?;
        }
        return Ok((s.recv_buffer_size()?, s.send_buffer_size()?));
    }
    anyhow::bail!("the socket bound to {addr} is not this process's")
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

    #[test]
    fn buffers_of_a_bound_socket_are_set() {
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = s.local_addr().unwrap();
        let (r0, _) = udp_buffers(addr, None).unwrap();
        assert!(r0 > 0);
        // Within any `rmem_max` (the kernel doubles what it is asked for).
        let (r, w) = udp_buffers(addr, Some(64 << 10)).unwrap();
        assert_eq!((r, w), (128 << 10, 128 << 10));
    }
}
