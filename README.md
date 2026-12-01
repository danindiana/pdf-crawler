<p align="center">
  <img src="assets/logo.png" alt="PDF Crawler Logo" width="220" />
</p>

<h1 align="center">PDF Crawler RS</h1>

<p align="center">
  <strong>High-Performance, Zero-Allocation Asynchronous PDF Web Crawler &amp; Downloader in Rust</strong>
</p>

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-2021-CE422B?logo=rust&logoColor=white" alt="Rust Edition" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-green.svg" alt="License: MIT" /></a>
  <a href="1796082686_performance_refactor_20261130/1796082686_benchmark_results_20261130.md"><img src="https://img.shields.io/badge/benchmarks-passing-00ff66" alt="Benchmarks" /></a>
  <a href="https://github.com/danindiana/pdf-crawler"><img src="https://img.shields.io/github/last-commit/danindiana/pdf-crawler?logo=github" alt="Last Commit" /></a>
</p>

---

## Overview

**PDF Crawler RS** is a modular, high-throughput asynchronous web crawler written in Rust and powered by Tokio, Reqwest (`rustls` + ALPN HTTP/2 & HTTP/1.1), MiMalloc, and zero-allocation URL/header heuristics. It discovers, validates, and downloads PDF documents recursively or from single pages with bounded concurrency, per-host rate limiting, and deterministic zero-delay completion.

## Performance Highlights

Measured on the local release benchmark harness ([`tests/perf_bench.rs`](tests/perf_bench.rs)) — full report in [`1796082686_performance_refactor_20261130/1796082686_benchmark_results_20261130.md`](1796082686_performance_refactor_20261130/1796082686_benchmark_results_20261130.md):

| Benchmark | Before Refactor | After Refactor | Improvement |
| :--- | ---: | ---: | ---: |
| **Recursive E2E Crawl** *(10 pages, 20 PDFs, 100 assets)* | > 105,000 ms *(275 reqs, 4.77 MB)* | **85.86 ms** *(30 reqs, 1.32 MB)* | **> 1,222× faster**, **-89.1% reqs** |
| **Single-Page E2E Crawl** *(1 page, 20×128KB PDFs)* | 108.49 ms *(184 PDFs/s)* | **7.57 ms** *(2,642 PDFs/s)* | **14.3× faster**, **-79.2% reqs** |
| **`PDFValidator`** *(4 × 32KB checks × 10k iters)* | 401.11 ms (40.11 µs/iter) | **6.91 ms (0.69 µs/iter)** | **58.0× faster** |
| **`sanitize_filename`** *(200k calls)* | 58.34 ms (291.7 ns/call) | **18.60 ms (93.0 ns/call)** | **3.14× faster** |
| **`LinkExtractor::extract_from_html`** *(500 links × 100)* | 158.37 ms (1.58 ms/page) | **77.98 ms (0.78 ms/page)** | **2.03× faster** + local dedup |

<p align="center">
  <img src="diagrams/performance_refactor_comparison.svg" alt="Performance Refactoring Comparison" width="100%" />
</p>

## Architecture & Diagrams

See [`diagrams/README.md`](diagrams/README.md) for all 9 Graphviz `.dot`, `.png`, and `.svg` architecture visualizations:

<p align="center">
  <img src="diagrams/modular_architecture.svg" alt="Modular Workspace Architecture" width="100%" />
</p>

<details>
<summary><strong>View Concurrency &amp; PDF Detection Pipeline Diagrams</strong></summary>

<p align="center">
  <img src="diagrams/concurrency_lifecycle.svg" alt="Bounded Concurrency & Zero-Delay Shutdown Model" width="100%" />
</p>

<p align="center">
  <img src="diagrams/pdf_detection_pipeline.svg" alt="Zero-Allocation PDF Detection Pipeline" width="100%" />
</p>

</details>

## Core Features

- **Single-GET Discovery**: Crawled same-host URLs are fetched once—if the response is a PDF, it streams straight to disk without a second HTTP round-trip; if HTML, links are parsed directly from the same response.
- **Zero-Allocation Hot Paths**:
  - ASCII case-insensitive PDF URL matching & static non-PDF asset filtering (`.png`, `.jpg`, `.css`, `.js`, `.svg`, `.woff2`, etc.) with zero network probes.
  - Zero-copy `Cow<'_, str>` HTML sanitization, local `FxHashSet` `href` deduplication, `#fragment` stripping, and zero-alloc anchor-text PDF hinting.
  - Stack-buffered `FxHasher` URL normalization and sharded `FxDashSet` / `FxDashMap` structures.
  - Zero-allocation 1KB binary PDF header & HTML/XML validation (`PDFValidator`).
- **Bounded Concurrency & Deterministic Shutdown**:
  - Dedicated `crawl_semaphore`, `check_semaphore`, and `buffer_unordered` download pipeline.
  - `AtomicUsize` in-flight tracking + `InFlightGuard` + `Notify` exits immediately on crawl completion (zero idle stall) with graceful `Ctrl+C` `CancellationToken` handling.
- **Fast Atomic File I/O**:
  - 256KB `BufWriter`, collision-free `.part` temp files, atomic `rename()`, non-blocking `tokio::fs::try_exists()`, and in-memory 1KB `RollingTail` `%%EOF` validation (no disk re-open or per-file `fsync` stalls).
- **HTTP Client Tuning**:
  - Rustls with ALPN (HTTP/2 & HTTP/1.1), `gzip`/`brotli`/`deflate`, `tcp_nodelay`, `connect_timeout` + `read_timeout`, and pre-parsed `HeaderValue` User-Agent rotation.

## Easy Linux Install (Single `curl` Command)

Install `pdf_crawler` directly to `~/.local/bin` (or `/usr/local/bin` when run as root) with a single command on Linux (Ubuntu, Debian, Fedora, Arch, Alpine, etc.):

```bash
curl -fsSL https://raw.githubusercontent.com/danindiana/pdf-crawler/master/install.sh | bash
```

**What the installer does:**
- Checks for a prebuilt release binary for your CPU architecture (`x86_64`, `aarch64`, etc.), or builds automatically from source in release mode with `--features fast` (automatic Linux `NOFILE` limit tuning).
- Automatically installs the minimal Rust toolchain via `rustup` if `cargo` is not already present (no `git` required).
- Installs the compiled `pdf_crawler` binary into `~/.local/bin` (or `INSTALL_DIR`) and checks your `$PATH`.

<details>
<summary><strong>Custom Install Options &amp; Uninstall</strong></summary>

```bash
# Install system-wide to /usr/local/bin
curl -fsSL https://raw.githubusercontent.com/danindiana/pdf-crawler/master/install.sh | sudo INSTALL_DIR=/usr/local/bin bash

# Install a specific branch or tag without extra features
curl -fsSL https://raw.githubusercontent.com/danindiana/pdf-crawler/master/install.sh | PDF_CRAWLER_REF=master PDF_CRAWLER_FEATURES="" bash

# Uninstall
curl -fsSL https://raw.githubusercontent.com/danindiana/pdf-crawler/master/install.sh | bash -s -- --uninstall
```

</details>

## Quick Start (Build Manually)

```bash
# Build the workspace in release mode
cargo build --release --workspace

# Run the modular PDF crawler
cargo run --release --bin pdf_crawler

# Optional: enable file descriptor limit tuning on Linux
cargo run --release --features fast --bin pdf_crawler

# Run the v2 workspace crawler
cargo run --release -p pdf_downloader
```

## Testing & Benchmarks

```bash
# Run all unit & integration tests across the workspace
cargo test --workspace

# Run release-mode microbenchmarks and local HTTP E2E benchmarks
cargo test --release --test perf_bench -- --ignored --nocapture --test-threads=1
```

## Workspace Structure

```text
.
├── assets/
│   └── logo.png                      # Repository logo
├── diagrams/                         # 9 Graphviz (.dot, .png, .svg) architecture diagrams
├── src/
│   ├── lib.rs                        # Library crate root & public re-exports
│   ├── main_modular.rs               # Primary CLI binary (pdf_crawler)
│   ├── main.rs                       # Enhanced telemetry CLI binary (pdf_crawler_old)
│   ├── config/mod.rs                 # CrawlerConfig
│   ├── crawler/
│   │   ├── crawler_impl.rs           # ParallelPDFCrawler orchestrator
│   │   ├── html_parser.rs            # Zero-copy LinkExtractor
│   │   └── pdf_detector.rs           # Bounded streaming PDFDetector
│   ├── download/mod.rs               # Buffered atomic download & RollingTail validation
│   ├── network/client.rs             # Optimized Rustls HTTP client builder
│   ├── pdf/                          # Canonical patterns, ASCII helpers & PDFValidator
│   ├── state/mod.rs                  # FxDashMap/FxDashSet, URL hasher & cache-padded counters
│   ├── stats/                        # Counter re-exports
│   └── utils/                        # Single-pass filename sanitizer & UA rotator
├── pdf_downloaderv2/                 # Companion workspace crawler crate
├── tests/
│   ├── integration_tests.rs          # End-to-end crawler & validator tests
│   └── perf_bench.rs                 # Release microbenchmarks & E2E HTTP benchmarks
└── 1796082686_performance_refactor_20261130/  # Refactoring session analysis & benchmarks
```

## License

MIT License — see [LICENSE](LICENSE).
