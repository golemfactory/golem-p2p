//! What this process holds at one moment: the live heap and its peak (the
//! counting allocator, feature `alloc-count`), the resident set and its
//! high-water mark, threads, tokio tasks, file descriptors and sockets,
//! and the CPU time so far (Linux `/proc/self`).

use serde::Serialize;

/// One reading of the process.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Snapshot {
    /// Seconds since the probe's origin (the command's start).
    pub t: f64,
    /// Bytes allocated and not freed (`None`: a build without the counting
    /// allocator).
    pub heap: Option<u64>,
    /// The most bytes live at once since the last [`reset_peaks`].
    pub heap_peak: Option<u64>,
    pub allocations: Option<u64>,
    /// VmRSS, RssAnon (heap, stacks, anonymous mappings), RssFile (the
    /// binary and libraries) and VmHWM (the most resident since the last
    /// [`reset_peaks`], or the start), KiB.
    pub rss_kib: Option<u64>,
    pub rss_anon_kib: Option<u64>,
    pub rss_file_kib: Option<u64>,
    pub hwm_kib: Option<u64>,
    /// Threads of the process, and tasks alive in the tokio runtime.
    pub threads: Option<u64>,
    pub tasks: Option<usize>,
    /// Open file descriptors, and how many of them are sockets.
    pub fds: Option<usize>,
    pub sockets: Option<usize>,
    /// User plus system CPU seconds since the process started.
    pub cpu_s: Option<f64>,
}

/// Live heap and its peak, if the counting allocator is installed.
pub fn heap() -> Option<(u64, u64, u64)> {
    #[cfg(feature = "alloc-count")]
    {
        Some((
            alloc_count::live() as u64,
            alloc_count::peak() as u64,
            alloc_count::allocations(),
        ))
    }
    #[cfg(not(feature = "alloc-count"))]
    {
        None
    }
}

/// Whether this build counts the heap.
pub fn counting() -> bool {
    heap().is_some()
}

/// The counting allocator's self-check against allocations of known size
/// (`alloc_count::check`), as JSON; `None` without the allocator.
pub fn allocator_check() -> Option<serde_json::Value> {
    #[cfg(feature = "alloc-count")]
    {
        Some(match alloc_count::check() {
            Ok(c) => serde_json::json!({
                "ok": c.ok(),
                "cases": c.cases.iter().map(|(what, want, got)| {
                    serde_json::json!({"what": what, "expected": want, "counted": got})
                }).collect::<Vec<_>>(),
            }),
            Err(e) => serde_json::json!({"ok": false, "error": e}),
        })
    }
    #[cfg(not(feature = "alloc-count"))]
    {
        None
    }
}

/// Starts new peaks: the heap's at what is live now, and the resident
/// set's high-water mark at the resident set now (`/proc/self/clear_refs`,
/// Linux 4.0 and later; ignored where it fails).
pub fn reset_peaks() {
    #[cfg(feature = "alloc-count")]
    {
        alloc_count::reset_peak();
    }
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

fn status() -> Option<String> {
    std::fs::read_to_string("/proc/self/status").ok()
}

fn field(status: &str, name: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|l| l.strip_prefix(name))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
}

/// Open descriptors and sockets among them.
fn descriptors() -> Option<(usize, usize)> {
    let dir = std::fs::read_dir("/proc/self/fd").ok()?;
    let (mut fds, mut sockets) = (0usize, 0usize);
    for e in dir.flatten() {
        fds += 1;
        if std::fs::read_link(e.path())
            .ok()
            .is_some_and(|p| p.to_string_lossy().starts_with("socket:"))
        {
            sockets += 1;
        }
    }
    // The directory listing's own descriptor.
    Some((fds.saturating_sub(1), sockets))
}

/// Reads the process now; `t` from `origin`.
pub fn snapshot(origin: std::time::Instant) -> Snapshot {
    let heap = heap();
    let st = status();
    let st = st.as_deref().unwrap_or("");
    let (fds, sockets) = descriptors().unzip();
    Snapshot {
        t: crate::report::round(origin.elapsed().as_secs_f64(), 3),
        heap: heap.map(|h| h.0),
        heap_peak: heap.map(|h| h.1),
        allocations: heap.map(|h| h.2),
        rss_kib: field(st, "VmRSS:"),
        rss_anon_kib: field(st, "RssAnon:"),
        rss_file_kib: field(st, "RssFile:"),
        hwm_kib: field(st, "VmHWM:"),
        threads: field(st, "Threads:"),
        tasks: tokio::runtime::Handle::try_current()
            .ok()
            .map(|h| h.metrics().num_alive_tasks()),
        fds,
        sockets,
        cpu_s: crate::report::cpu_times().map(|(u, s)| crate::report::round(u + s, 2)),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn reads_the_process() {
        let s = snapshot(std::time::Instant::now());
        assert!(s.rss_kib.is_some_and(|r| r > 0));
        assert!(s.threads.is_some_and(|t| t >= 1));
        assert!(s.fds.is_some_and(|f| f >= 3));
        assert_eq!(s.heap.is_some(), counting());
    }
}
