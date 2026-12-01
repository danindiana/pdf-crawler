# Performance Analysis — `pdf_downloader_rs` Workspace

- **Session ID**: `1796082686_performance_refactor_20261130`
- **Unix Timestamp**: `1796082686`
- **Date**: `2026-11-30`
- **Workspace**: `/home/jeb/programs/pdf_downloader_rs`

---

## Executive Summary

A full audit of `pdf_downloader_rs` (`src/`) and its workspace member `pdf_downloaderv2` revealed severe algorithmic, concurrency, network, memory-allocation, and file-I/O bottlenecks alongside heavy code duplication. Several bugs directly degrade throughput by orders of magnitude—including a **90-second shutdown stall on every recursive crawl**, **unbounded HTTP probe task explosions**, **full-body downloads during Range probing**, **per-file `fsync` stalls**, and **single-threaded worker starvation** in `pdf_downloaderv2`.

---

## Bottlenecks Identified in `pdf_downloader_rs` (`src/`)

### 1. 90-Second Crawl Shutdown Stall & Dropped Tasks (`src/crawler/crawler_impl.rs`)
- **Location**: `crawl_and_download` (L461-484) and `run_recursive_crawl_optimized` (L517-597).
- **Root Cause**: `crawl_tx` is cloned into `run_recursive_crawl_optimized` while the original `crawl_tx` remains alive in `crawl_and_download` until *after* `run_recursive_crawl_optimized` returns. Therefore `crawl_rx.recv()` can **never** observe channel closure (`Ok(None)`). Every recursive crawl must wait `idle_shutdown_seconds * max_idle_cycles` (`30s × 3 = 90s`) after work finishes.
- **Additional Bug**: Line 698 uses `let _ = crawl_tx.try_send(new_task);` which silently drops URLs already recorded in `visited_urls` when the queue fills, and lines 679-688 skip `counters.inc_queued()` on fallback sends, causing `dec_queued()` to underflow the 16-bit packed counter and corrupt `cache_hits`.

### 2. Unbounded Concurrency & Full-Body Range Downloads (`src/crawler/crawler_impl.rs`)
- **Location**: `batch_check_pdf_links_optimized` (L786-806) and `is_pdf_link_optimized` (L808-861).
- **Root Cause**:
  1. Spawns one Tokio task per discovered link in a `JoinSet` with **no concurrency cap** (`config.concurrent_checks` is unused) and **no per-host rate limiting**.
  2. Clones `self` (including `CrawlerConfig` with `Vec<String>` of 7 User-Agents and `PathBuf`) for **every single URL check and crawl task**.
  3. Fires `Range: bytes=0-4095` GET requests even for obvious non-PDF static assets (`.png`, `.jpg`, `.css`, `.js`, `.svg`, `.woff2`, etc.).
  4. When a server ignores `Range` and replies `200 OK`, `resp.bytes().await` reads the **entire response body into memory** just to check `starts_with(b"%PDF")`.
  5. Even when `Content-Type` is clearly non-PDF (e.g. `text/html`), it still downloads the entire body to check magic bytes.
  6. `PDF_URL_PATTERNS` checks `\.pdf\?` and `\.pdf#` against `url.path()` where query/fragment never exist, and runs 4 separate regexes sequentially per URL.

### 3. HTML Sanitization & Parsing Overhead (`src/crawler/crawler_impl.rs`, `src/crawler/html_parser.rs`)
- **Location**: `extract_links_optimized` (L714-784) and `LinkExtractor::extract_from_html` (L18-153).
- **Root Cause**:
  1. Unconditionally allocates a brand-new `String` by iterating every `char` of the entire HTML body, even when >99.9% of HTML documents contain no control characters.
  2. Calls `response.text().await?` without enforcing a byte size limit beforehand, risking large allocations on oversized responses.
  3. `html_parser.rs` slices `&html[..MAX_HTML_SIZE]` without checking UTF-8 char boundaries (potential panic), runs `catch_unwind` per DOM element, invokes Rayon parallel iteration for small link lists, and calls `anchor_map.len()` (which locks all `DashMap` shards!) inside the parallel loop on every link.
  4. Duplicate `href` strings on a single page (e.g., nav/footer links) are parsed repeatedly via `base_url.join()`.
  5. URL fragments (`#section`) are not stripped, causing identical pages with different anchors to be fetched and parsed multiple times.

### 4. URL Hashing & Map Contention (`src/crawler/crawler_impl.rs`, `src/state/mod.rs`)
- **Location**: `hash_url` (L371-379), `SharedState::visited_urls`, `RateIndex` (L83, L391-400).
- **Root Cause**:
  1. `hash_url` allocates a new `String` via `.to_lowercase()` on every lookup and hashes with `DefaultHasher` (SipHash), then `DashSet<u64>` hashes that `u64` a second time with SipHash.
  2. `RateIndex` uses a single global `std::sync::Mutex<FxHashMap<String, Limiter>>` and allocates `host.to_string()` on **every call**, even on cache hit.

### 5. File I/O & Redundant Network Requests in Downloads (`src/crawler/crawler_impl.rs`, `src/download/mod.rs`)
- **Location**: `download_pdf` (L914-936) and `download_pdf_with_validation` (`src/download/mod.rs`).
- **Root Cause**:
  1. Blocking `Path::exists()` syscalls executed directly on Tokio async worker threads.
  2. Unbuffered `tokio::io::copy` to `tokio::fs::File` (8KB chunks → high `spawn_blocking` write frequency).
  3. `file.sync_all().await` (`fsync`) called on every downloaded PDF, serializing disk journal flushes across concurrent downloads.
  4. Direct write to final filename in `crawler_impl.rs` leaves corrupted partial `.pdf` files on interruption.
  5. `src/download/mod.rs` sends an extra `HEAD` request before `GET`, adding a full network RTT to every PDF download.
  6. Hardcoded `.timeout(Duration::from_secs(30))` on the `reqwest::Client` overrides `config.download_timeout` (120s), prematurely killing large downloads.

### 6. Allocation-Heavy Validation, Filename Sanitization & Counter Overflow
- **Location**: `src/pdf/validator.rs`, `src/utils/mod.rs`, `src/state/mod.rs`.
- **Root Cause**:
  1. `PDFValidator::is_likely_html_or_xml` and `is_likely_pdf_start` call `String::from_utf8_lossy(data).to_lowercase()` across the entire chunk (up to 64KB of binary data!).
  2. `sanitize_filename` runs regex replacement and allocates a lowercased copy just to test `.ends_with(".pdf")`.
  3. `PackedCounters` packs four 16-bit counters into a single `AtomicU64`: exceeding 65,535 overflows into adjacent counters, underflow corrupts neighbors, and all threads contend on a single atomic word.
  4. `inc_discovery_event()` calls `SystemTime::now()` on every discovery event.

### 7. Architectural Duplication & Unused Code
- `crawler_impl.rs` duplicates `CrawlerConfig`, `PackedCounters`, `SharedState`, `PdfKind`, static regexes, `download_pdf`, `get_safe_filename`, `sanitize_filename`, and an unused `main()`.
- `src/utils/patterns.rs` and `src/pdf/mod.rs` duplicate the same static `Lazy` definitions.
- `Cargo.toml` carries unused dependency `md5`.
- `src/crawler/crawler_impl.rs` ignores `concurrent_crawlers`, `concurrent_checks`, `max_pdf_size`, and `retry_delay`.

---

## Bottlenecks Identified in `pdf_downloaderv2` (`pdf_downloaderv2/src/main.rs`)

1. **Single-Threaded Starvation Bug (L781-829)**: 10 worker tasks spawn simultaneously when `url_queue` has only 1 entry (`start_url`). Workers 1..9 immediately see an empty queue and exit, leaving 1 worker to crawl the entire site sequentially!
2. **Repeated CSS Selector Compilation (L947)**: `Selector::parse("a[href]")` is re-compiled on every fetched HTML page.
3. **Blocking HTML Parsing on Async Runtime (L946)**: `Html::parse_document` runs synchronously on Tokio worker threads.
4. **Per-Link Mutex Locking (L875-881)**: Acquires `state.lock().await` once per extracted link instead of once per page.
5. **Head-of-Line Blocking Downloads (L865)**: Crawl workers synchronously await full PDF downloads instead of decoupling downloads.
6. **Redundant HEAD Request & Unnecessary `sync_all()`** during downloads.
