use dashmap::{DashMap, DashSet};
use moka::future::Cache;
use rustc_hash::FxHasher;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use url::Url;

use crate::pdf::PdfKind;

/// Fast non-cryptographic hasher builder for DashMap/DashSet collections.
pub type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub type FxDashMap<K, V> = DashMap<K, V, FxBuildHasher>;
pub type FxDashSet<K> = DashSet<K, FxBuildHasher>;

/// Hash a URL after normalizing (strip `#fragment`, trim trailing `/`,
/// ASCII-lowercase) with zero heap allocations.
#[inline]
pub fn hash_url_normalized(url: &Url) -> u64 {
    hash_url_str_normalized(url.as_str())
}

/// Hash a raw URL string after normalizing with zero heap allocations.
#[inline]
pub fn hash_url_str_normalized(raw: &str) -> u64 {
    let mut hasher = FxHasher::default();
    let without_frag = match raw.as_bytes().iter().position(|&b| b == b'#') {
        Some(idx) => &raw[..idx],
        None => raw,
    };
    let trimmed = without_frag.trim_end_matches('/');
    let bytes = trimmed.as_bytes();

    // Fast path: >95% of URLs have no uppercase ASCII bytes at all.
    if !bytes.iter().any(|b| b.is_ascii_uppercase()) {
        hasher.write(bytes);
    } else {
        let mut stack_buf = [0u8; 256];
        for chunk in bytes.chunks(stack_buf.len()) {
            let dst = &mut stack_buf[..chunk.len()];
            dst.copy_from_slice(chunk);
            dst.make_ascii_lowercase();
            hasher.write(dst);
        }
    }
    hasher.finish()
}

/// Crawl task structure
#[derive(Debug, Clone)]
pub struct CrawlTask {
    pub url: Url,
    pub depth: usize,
    pub retry_count: u32,
}

/// Cache-line padded wrapper to prevent false sharing between hot atomic counters.
#[repr(align(64))]
struct CachePadded<T>(T);

/// High-throughput, overflow-safe atomic counters with cache-line separation.
///
/// Replaces the legacy 16-bit packed bitfield (which overflowed at 65,535 and
/// suffered cross-core cache-line contention on a single atomic word) while
/// preserving the exact public API.
pub struct PackedCounters {
    downloaded: CachePadded<AtomicU64>,
    failed: CachePadded<AtomicU64>,
    queued: CachePadded<AtomicU64>,
    cache_hits: CachePadded<AtomicU64>,
    discovery_events: CachePadded<AtomicU64>,
    last_discovery_offset_secs: CachePadded<AtomicU64>,
    start_instant: Instant,
    start_unix_secs: u64,
}

impl Default for PackedCounters {
    fn default() -> Self {
        Self::new()
    }
}

impl PackedCounters {
    pub fn new() -> Self {
        let start_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        Self {
            downloaded: CachePadded(AtomicU64::new(0)),
            failed: CachePadded(AtomicU64::new(0)),
            queued: CachePadded(AtomicU64::new(0)),
            cache_hits: CachePadded(AtomicU64::new(0)),
            discovery_events: CachePadded(AtomicU64::new(0)),
            last_discovery_offset_secs: CachePadded(AtomicU64::new(0)),
            start_instant: Instant::now(),
            start_unix_secs,
        }
    }

    #[inline]
    pub fn inc_downloaded(&self) {
        self.downloaded.0.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_failed(&self) {
        self.failed.0.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_queued(&self) {
        self.queued.0.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn dec_queued(&self) {
        // Single `lock xadd` fast path; only rolls back on cold underflow from 0.
        if self.queued.0.fetch_sub(1, Ordering::Relaxed) == 0 {
            self.queued.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn inc_cache_hits(&self) {
        self.cache_hits.0.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn inc_discovery_event(&self) {
        let offset = self.start_instant.elapsed().as_secs();
        self.discovery_events.0.fetch_add(1, Ordering::Relaxed);
        self.last_discovery_offset_secs
            .0
            .store(offset, Ordering::Relaxed);
    }

    #[inline]
    pub fn get_discovery_info(&self) -> (u64, u64) {
        let events = self.discovery_events.0.load(Ordering::Relaxed);
        let offset = self.last_discovery_offset_secs.0.load(Ordering::Relaxed);
        (events, self.start_unix_secs.saturating_add(offset))
    }

    #[inline]
    pub fn idle_seconds(&self) -> u64 {
        let now_offset = self.start_instant.elapsed().as_secs();
        let last_offset = self.last_discovery_offset_secs.0.load(Ordering::Relaxed);
        now_offset.saturating_sub(last_offset)
    }

    #[inline]
    pub fn get_counts(&self) -> (u64, u64, u64, u64) {
        (
            self.downloaded.0.load(Ordering::Relaxed),
            self.failed.0.load(Ordering::Relaxed),
            self.queued.0.load(Ordering::Relaxed),
            self.cache_hits.0.load(Ordering::Relaxed),
        )
    }
}

/// Shared state between crawler components
#[derive(Clone)]
pub struct SharedState {
    pub visited_urls: Arc<FxDashMap<u64, ()>>,
    pub pdf_cache: Cache<u64, PdfKind>,
    pub anchor_text_map: Arc<FxDashMap<u64, String>>,
    pub domain_rate_limits: Arc<FxDashMap<String, u32>>,
    pub domain_failures: Arc<FxDashMap<String, u32>>,
    pub domain_blocklist: Arc<FxDashMap<String, ()>>,
    pub skip_counters: Arc<SkipCounters>,
    pub pending_tasks: Arc<AtomicUsize>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            visited_urls: Arc::new(DashMap::with_hasher(FxBuildHasher::default())),
            pdf_cache: Cache::builder()
                .max_capacity(100_000)
                .time_to_live(std::time::Duration::from_secs(3600))
                .build(),
            anchor_text_map: Arc::new(DashMap::with_hasher(FxBuildHasher::default())),
            domain_rate_limits: Arc::new(DashMap::with_hasher(FxBuildHasher::default())),
            domain_failures: Arc::new(DashMap::with_hasher(FxBuildHasher::default())),
            domain_blocklist: Arc::new(DashMap::with_hasher(FxBuildHasher::default())),
            skip_counters: Arc::new(SkipCounters::new()),
            pending_tasks: Arc::new(AtomicUsize::new(0)),
        }
    }
}

/// Counters for skipped links and reasons (kept separate from PackedCounters)
pub struct SkipCounters {
    bad_scheme: AtomicU64,
    no_host: AtomicU64,
    tmp_path: AtomicU64,
    empty_path: AtomicU64,
}

impl Default for SkipCounters {
    fn default() -> Self {
        Self::new()
    }
}

impl SkipCounters {
    pub fn new() -> Self {
        Self {
            bad_scheme: AtomicU64::new(0),
            no_host: AtomicU64::new(0),
            tmp_path: AtomicU64::new(0),
            empty_path: AtomicU64::new(0),
        }
    }

    pub fn inc_bad_scheme(&self) {
        self.bad_scheme.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_no_host(&self) {
        self.no_host.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_tmp_path(&self) {
        self.tmp_path.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_empty_path(&self) {
        self.empty_path.fetch_add(1, Ordering::Relaxed);
    }

    pub fn get_counts(&self) -> (u64, u64, u64, u64) {
        (
            self.bad_scheme.load(Ordering::Relaxed),
            self.no_host.load(Ordering::Relaxed),
            self.tmp_path.load(Ordering::Relaxed),
            self.empty_path.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_counters_inc_dec_and_get_counts() {
        let pc = PackedCounters::new();

        let (d0, f0, q0, c0) = pc.get_counts();
        assert_eq!((d0, f0, q0, c0), (0, 0, 0, 0));

        pc.inc_downloaded();
        pc.inc_failed();
        pc.inc_queued();
        pc.inc_cache_hits();

        pc.dec_queued();
        // Extra dec_queued should saturate at 0, never underflow or corrupt neighbors
        pc.dec_queued();

        let (d, f, q, c) = pc.get_counts();
        assert_eq!(d, 1, "downloaded should be 1");
        assert_eq!(f, 1, "failed should be 1");
        assert_eq!(q, 0, "queued should saturate at 0");
        assert_eq!(c, 1, "cache hits should be 1");
    }

    #[test]
    fn packed_counters_no_16bit_overflow() {
        let pc = PackedCounters::new();
        for _ in 0..70_000 {
            pc.inc_cache_hits();
        }
        let (d, f, q, c) = pc.get_counts();
        assert_eq!((d, f, q, c), (0, 0, 0, 70_000));
    }

    #[test]
    fn url_hash_normalization() {
        let u1 = Url::parse("https://Example.COM/Docs/Paper.PDF/").unwrap();
        let u2 = Url::parse("https://example.com/docs/paper.pdf#section-2").unwrap();
        let u3 = Url::parse("https://example.com/docs/paper.pdf").unwrap();
        assert_eq!(hash_url_normalized(&u1), hash_url_normalized(&u2));
        assert_eq!(hash_url_normalized(&u2), hash_url_normalized(&u3));
    }
}
