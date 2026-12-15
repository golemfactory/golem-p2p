//! How much of a buffer is in memory: Linux's `/proc/self/pagemap` has a
//! word per page of the process, bit 63 set if the page is present. A
//! large buffer from `vec![0; n]` is mapped fresh (calloc) and only the
//! pages written or read become resident, so this shows how much of the
//! TCP socket buffers a run really uses.

use std::sync::{Arc, Mutex};

/// Address and length of buffers.
pub type Regions = Arc<Mutex<Vec<(usize, usize)>>>;

/// The page size assumed (x86-64 and the usual arm64 kernels).
const PAGE: usize = 4096;

/// The region of `v`'s heap memory.
pub fn region(v: &[u8]) -> (usize, usize) {
    (v.as_ptr() as usize, v.len())
}

/// Bytes of the pages of `regions` that are present in memory (whole
/// pages, a page shared by two regions counted for each); `None` without
/// a readable `/proc/self/pagemap`.
pub fn resident(regions: &[(usize, usize)]) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::File::open("/proc/self/pagemap").ok()?;
        let mut total = 0u64;
        let mut buf = vec![0u8; 8 * 4096];
        for &(addr, len) in regions {
            if len == 0 {
                continue;
            }
            let first = addr / PAGE;
            let last = (addr + len - 1) / PAGE;
            let mut page = first;
            while page <= last {
                let n = (last - page + 1).min(buf.len() / 8);
                let bytes = &mut buf[..n * 8];
                f.read_exact_at(bytes, (page * 8) as u64).ok()?;
                total +=
                    bytes.chunks_exact(8).filter(|w| w[7] & 0x80 != 0).count() as u64 * PAGE as u64;
                page += n;
            }
        }
        Some(total)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = regions;
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn untouched_buffers_are_not_resident() {
        // Above glibc's largest mmap threshold (32 MiB): a fresh mapping.
        let mut v = vec![0u8; 64 << 20];
        let r = [region(&v)];
        let before = resident(&r).expect("pagemap");
        assert!(before < 1 << 20, "{before}");
        for i in (0..v.len() / 2).step_by(PAGE) {
            v[i] = 1;
        }
        let half = resident(&r).expect("pagemap");
        assert!(
            (32 << 20..=(33 << 20)).contains(&half),
            "{half} bytes resident after touching half"
        );
        std::hint::black_box(&v);
    }

    #[test]
    fn empty_regions() {
        assert_eq!(resident(&[]), Some(0));
        assert_eq!(resident(&[(4096, 0)]), Some(0));
    }
}
