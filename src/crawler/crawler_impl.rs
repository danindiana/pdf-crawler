use anyhow::{Context, Result};
use futures::stream::{self, StreamExt};
use governor::{
    clock::DefaultClock,
    state::{InMemoryState, NotKeyed},
    Quota, RateLimiter,
};
use moka::future::Cache;
use reqwest::{
    header::{CONTENT_DISPOSITION, CONTENT_TYPE, USER_AGENT},
    Client,
};
use std::{
    num::NonZeroU32,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, Notify, Semaphore},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    config::CrawlerConfig as ExternalConfig,
    crawler::{html_parser::ExtractedLink, LinkExtractor, PDFDetector},
    download::{download_pdf_fast, save_pdf_response},
    network::create_optimized_client,
    pdf::{
        has_pdf_url_clue, is_definitely_non_pdf_asset, is_pdf_content_disposition,
        is_pdf_content_type, is_pdf_url_fast, PdfKind,
    },
    state::{hash_url_normalized, CrawlTask, FxBuildHasher, FxDashMap, FxDashSet, PackedCounters},
    utils::user_agent::UserAgentRotator,
};

const MAX_HTML_BODY_BYTES: usize = 10 * 1024 * 1024; // 10MB hard cap on HTML response bodies

type Limiter = Arc<RateLimiter<NotKeyed, InMemoryState, DefaultClock>>;

/// Internal runtime configuration stored inside an `Arc` so cloning `ParallelPDFCrawler`
/// performs zero heap allocations.
#[derive(Debug)]
struct InternalConfig {
    download_dir: PathBuf,
    concurrent_crawlers: usize,
    concurrent_checks: usize,
    concurrent_downloads: usize,
    pdf_header_check_size: usize,
    cache_capacity: u64,
    cache_ttl: Duration,
    page_request_timeout: Duration,
    pdf_queue_buffer: usize,
    host_rate_limit: NonZeroU32,
    download_timeout: Duration,
    max_pdf_size: u64,
    max_retries: u32,
    retry_delay: Duration,
}

impl From<ExternalConfig> for InternalConfig {
    fn from(ext: ExternalConfig) -> Self {
        let host_rate_limit = NonZeroU32::new(ext.host_rate_limit.max(1)).unwrap();
        Self {
            download_dir: PathBuf::from(ext.download_directory),
            concurrent_crawlers: ext.concurrent_crawls.max(1),
            concurrent_checks: ext.concurrent_checks.max(1),
            concurrent_downloads: ext.concurrent_downloads.max(1),
            pdf_header_check_size: ext.header_probe_bytes.max(64),
            cache_capacity: 100_000,
            cache_ttl: Duration::from_secs(3600),
            page_request_timeout: ext.page_request_timeout,
            pdf_queue_buffer: (ext.concurrent_downloads * 32).max(256),
            host_rate_limit,
            download_timeout: ext.download_timeout,
            max_pdf_size: ext.max_pdf_size_bytes,
            max_retries: ext.max_retries,
            retry_delay: Duration::from_millis(500),
        }
    }
}

/// Shared crawler state using fast non-cryptographic FxHasher and u64 URL hashes.
#[derive(Clone)]
struct CrawlerSharedState {
    visited_urls: Arc<FxDashSet<u64>>,
    pdf_cache: Cache<u64, PdfKind>,
    rate_limiters: Arc<FxDashMap<String, Limiter>>,
}

/// RAII guard that guarantees `in_flight` is decremented and `done_notify` is woken
/// even if a worker returns early or panics.
struct InFlightGuard {
    in_flight: Arc<AtomicUsize>,
    done_notify: Arc<Notify>,
}

impl Drop for InFlightGuard {
    #[inline]
    fn drop(&mut self) {
        if self.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.done_notify.notify_one();
        }
    }
}

/// Result of fetching a crawl target in a single HTTP round-trip.
enum PageFetchOutcome {
    /// Target was an HTML page; returns extracted links with anchor hints.
    Html(Vec<ExtractedLink>),
    /// Target itself turned out to be a PDF and was streamed directly to disk (no 2nd GET!).
    DirectPdfSaved,
    /// Target was a non-HTML, non-PDF resource (skipped without downloading body).
    Skipped,
}

#[derive(Clone)]
pub struct ParallelPDFCrawler {
    config: Arc<InternalConfig>,
    client: Arc<Client>,
    user_agents: Arc<UserAgentRotator>,
    state: CrawlerSharedState,
    counters: Arc<PackedCounters>,
    crawl_semaphore: Arc<Semaphore>,
    check_semaphore: Arc<Semaphore>,
}

impl ParallelPDFCrawler {
    pub async fn new(external_config: ExternalConfig) -> Result<Self> {
        Self::ensure_fd_limit()?;

        let user_agents = Arc::new(UserAgentRotator::new(
            UserAgentRotator::default_agents(),
            true,
        ));
        let client = Arc::new(create_optimized_client(
            &external_config,
            user_agents.get_random(),
        )?);

        let config = Arc::new(InternalConfig::from(external_config));

        tokio::fs::create_dir_all(&config.download_dir)
            .await
            .context("Failed to create download directory")?;

        let pdf_cache = Cache::builder()
            .max_capacity(config.cache_capacity)
            .time_to_live(config.cache_ttl)
            .build();

        let state = CrawlerSharedState {
            visited_urls: Arc::new(FxDashSet::with_hasher(FxBuildHasher::default())),
            pdf_cache,
            rate_limiters: Arc::new(FxDashMap::with_hasher(FxBuildHasher::default())),
        };

        let crawl_semaphore = Arc::new(Semaphore::new(config.concurrent_crawlers));
        let check_semaphore = Arc::new(Semaphore::new(config.concurrent_checks));

        Ok(Self {
            config,
            client,
            user_agents,
            state,
            counters: Arc::new(PackedCounters::new()),
            crawl_semaphore,
            check_semaphore,
        })
    }

    fn ensure_fd_limit() -> Result<()> {
        #[cfg(feature = "fast")]
        {
            use rlimit::{setrlimit, Resource};
            if let Err(e) = setrlimit(Resource::NOFILE, 65536, 65536) {
                return Err(anyhow::anyhow!(
                    "Failed to raise file descriptor limit: {}",
                    e
                ));
            }
        }
        #[cfg(not(feature = "fast"))]
        {
            println!("Note: Run 'ulimit -n 65536' before starting for optimal performance");
        }
        Ok(())
    }

    /// Zero-allocation fast-path lookup for per-host rate limiters via sharded `FxDashMap`.
    #[inline]
    fn get_rate_limiter(&self, host: &str) -> Limiter {
        if let Some(existing) = self.state.rate_limiters.get(host) {
            return Arc::clone(existing.value());
        }
        let quota = Quota::per_second(self.config.host_rate_limit);
        let entry = self
            .state
            .rate_limiters
            .entry(host.to_string())
            .or_insert_with(|| Arc::new(RateLimiter::direct(quota)));
        Arc::clone(entry.value())
    }

    pub async fn crawl_and_download(
        &self,
        start_url_str: &str,
        recursive: bool,
        max_depth: Option<usize>,
    ) -> Result<usize> {
        let mut start_url = Url::parse(start_url_str).context("Invalid start URL")?;
        if start_url.fragment().is_some() {
            start_url.set_fragment(None);
        }
        let base_host = start_url.host_str().unwrap_or("unknown").to_string();

        println!("Starting optimized crawl of {}", start_url);
        println!(
            "Mode: {}, Max depth: {:?}",
            if recursive { "Recursive" } else { "Single page" },
            max_depth
        );

        let shutdown_token = CancellationToken::new();
        let signal_handle = {
            let token = shutdown_token.clone();
            tokio::spawn(async move {
                if tokio::signal::ctrl_c().await.is_ok() {
                    println!("\n[SIGNAL] Received Ctrl+C, initiating graceful shutdown...");
                    token.cancel();
                }
            })
        };

        let monitor_handle = self.spawn_monitoring_task();

        let (pdf_tx, pdf_rx) = mpsc::channel::<Url>(self.config.pdf_queue_buffer);

        // Concurrent download pipeline bounded by `config.concurrent_downloads`.
        // Captures only lightweight `Arc` handles (zero per-URL config cloning).
        let download_handle = {
            let client = Arc::clone(&self.client);
            let config = Arc::clone(&self.config);
            let user_agents = Arc::clone(&self.user_agents);
            let counters = Arc::clone(&self.counters);
            let concurrent_downloads = self.config.concurrent_downloads;

            tokio::spawn(async move {
                tokio_stream::wrappers::ReceiverStream::new(pdf_rx)
                    .map(|url| {
                        let client = Arc::clone(&client);
                        let config = Arc::clone(&config);
                        let user_agents = Arc::clone(&user_agents);
                        let counters = Arc::clone(&counters);
                        async move {
                            counters.dec_queued();
                            let ua = user_agents.next_header_value();
                            let result = timeout(
                                config.download_timeout,
                                download_pdf_fast(
                                    &config.download_dir,
                                    &client,
                                    &url,
                                    ua,
                                    config.max_pdf_size,
                                ),
                            )
                            .await;

                            match result {
                                Ok(Ok(_)) => {
                                    counters.inc_downloaded();
                                    1usize
                                }
                                Ok(Err(e)) => {
                                    eprintln!("Download failed for {}: {}", url, e);
                                    counters.inc_failed();
                                    0usize
                                }
                                Err(_) => {
                                    eprintln!("Download timed out for {}", url);
                                    counters.inc_failed();
                                    0usize
                                }
                            }
                        }
                    })
                    .buffer_unordered(concurrent_downloads)
                    .fold(0usize, |acc, count| async move { acc + count })
                    .await
            })
        };

        // Mark starting URL as visited for BOTH single-page and recursive modes
        self.state.visited_urls.insert(hash_url_normalized(&start_url));

        if recursive {
            self.run_recursive_crawl(start_url, pdf_tx.clone(), base_host, max_depth, &shutdown_token)
                .await;
        } else {
            self.run_single_page_crawl(start_url, pdf_tx.clone(), &shutdown_token)
                .await?;
        }

        // Close PDF channel and wait for all queued downloads to complete cleanly
        drop(pdf_tx);
        let _queued_downloaded = download_handle.await.unwrap_or(0);
        monitor_handle.abort();
        signal_handle.abort();

        let visited_count = self.state.visited_urls.len();
        let (downloaded, failed, _queued, cache_hits) = self.counters.get_counts();

        println!("\n🏁 CRAWL COMPLETE!");
        println!("URLs visited: {}", visited_count);
        println!("PDFs downloaded: {}", downloaded);
        println!("Failed downloads: {}", failed);
        println!("Cache hits: {}", cache_hits);
        println!(
            "Completion reason: {}",
            if shutdown_token.is_cancelled() {
                "🛑 Interrupted by user signal".to_string()
            } else if visited_count == 0 {
                "❌ Failed to access starting URL".to_string()
            } else if downloaded == 0 && failed > 0 {
                "⚠️ All PDF downloads failed".to_string()
            } else if downloaded == 0 {
                "🔍 No PDF files found in crawled pages".to_string()
            } else if let Some(max) = max_depth {
                format!("✅ Complete (max depth {})", max)
            } else {
                "✅ Link exhaustion - all reachable URLs crawled".to_string()
            }
        );
        println!("Download directory: {}", self.config.download_dir.display());

        Ok(downloaded as usize)
    }

    /// Deterministic recursive crawl with bounded concurrency, zero-delay completion
    /// detection (via `in_flight` counter + `Notify`), and deadlock-free task queueing.
    async fn run_recursive_crawl(
        &self,
        start_url: Url,
        pdf_tx: mpsc::Sender<Url>,
        base_host: String,
        max_depth: Option<usize>,
        shutdown_token: &CancellationToken,
    ) {
        let (crawl_tx, mut crawl_rx) = mpsc::unbounded_channel::<CrawlTask>();
        let in_flight = Arc::new(AtomicUsize::new(1));
        let done_notify = Arc::new(Notify::new());

        let initial_task = CrawlTask {
            url: start_url,
            depth: 0,
            retry_count: 0,
        };
        if crawl_tx.send(initial_task).is_err() {
            return;
        }

        let base_host = Arc::new(base_host);

        loop {
            if in_flight.load(Ordering::Acquire) == 0 && crawl_rx.is_empty() {
                break;
            }

            tokio::select! {
                biased;

                _ = shutdown_token.cancelled() => {
                    break;
                }

                maybe_task = crawl_rx.recv() => {
                    let Some(task) = maybe_task else {
                        break;
                    };

                    // Acquire bounded crawl concurrency permit (respecting cancellation)
                    let permit = tokio::select! {
                        biased;
                        _ = shutdown_token.cancelled() => {
                            // Release in-flight count for unspawned task
                            in_flight.fetch_sub(1, Ordering::AcqRel);
                            break;
                        }
                        res = self.crawl_semaphore.clone().acquire_owned() => {
                            match res {
                                Ok(p) => p,
                                Err(_) => {
                                    in_flight.fetch_sub(1, Ordering::AcqRel);
                                    break;
                                }
                            }
                        }
                    };

                    let this = self.clone();
                    let crawl_tx_clone = crawl_tx.clone();
                    let pdf_tx_clone = pdf_tx.clone();
                    let base_host_clone = Arc::clone(&base_host);
                    let in_flight_clone = Arc::clone(&in_flight);
                    let done_notify_clone = Arc::clone(&done_notify);
                    let token_clone = shutdown_token.clone();

                    tokio::spawn(async move {
                        let _permit = permit;
                        let _guard = InFlightGuard {
                            in_flight: Arc::clone(&in_flight_clone),
                            done_notify: Arc::clone(&done_notify_clone),
                        };

                        if token_clone.is_cancelled() {
                            return;
                        }

                        if let Err(e) = this
                            .process_crawl_task(
                                task,
                                crawl_tx_clone,
                                pdf_tx_clone,
                                base_host_clone,
                                max_depth,
                                in_flight_clone,
                                token_clone,
                            )
                            .await
                        {
                            eprintln!("Error processing task: {}", e);
                        }
                    });
                }

                _ = done_notify.notified() => {
                    if in_flight.load(Ordering::Acquire) == 0 && crawl_rx.is_empty() {
                        break;
                    }
                }
            }
        }
    }

    async fn run_single_page_crawl(
        &self,
        start_url: Url,
        pdf_tx: mpsc::Sender<Url>,
        shutdown_token: &CancellationToken,
    ) -> Result<()> {
        println!("Processing single page: {}", start_url);

        let links = match self.fetch_page_or_pdf(&start_url).await {
            Ok(PageFetchOutcome::Html(links)) => links,
            Ok(PageFetchOutcome::DirectPdfSaved) => {
                self.counters.inc_downloaded();
                return Ok(());
            }
            Ok(PageFetchOutcome::Skipped) => return Ok(()),
            Err(e) => {
                eprintln!("Failed to extract links from {}: {}", start_url, e);
                return Ok(());
            }
        };

        println!("Found {} unique links on the page.", links.len());

        let mut immediate_pdfs = Vec::new();
        let mut to_probe = Vec::new();

        for link in links {
            if is_pdf_url_fast(&link.url) {
                self.state
                    .pdf_cache
                    .insert(hash_url_normalized(&link.url), PdfKind::Yes)
                    .await;
                immediate_pdfs.push(link.url);
            } else if is_definitely_non_pdf_asset(&link.url) {
                // Static non-PDF assets (PNG, JPG, CSS, JS, etc.) — 0 HTTP requests!
                continue;
            } else {
                to_probe.push(link.url);
            }
        }

        if !to_probe.is_empty() && !shutdown_token.is_cancelled() {
            let probed = self.batch_check_pdf_links_bounded(to_probe).await;
            for (url, kind) in probed {
                if kind == PdfKind::Yes {
                    immediate_pdfs.push(url);
                }
            }
        }

        println!("Identified {} PDFs for download", immediate_pdfs.len());

        for url in immediate_pdfs {
            if shutdown_token.is_cancelled() {
                break;
            }
            self.enqueue_pdf(&pdf_tx, url).await;
        }
        Ok(())
    }

    #[inline]
    async fn enqueue_pdf(&self, pdf_tx: &mpsc::Sender<Url>, url: Url) {
        self.counters.inc_queued();
        if pdf_tx.send(url).await.is_err() {
            self.counters.dec_queued();
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_crawl_task(
        &self,
        task: CrawlTask,
        crawl_tx: mpsc::UnboundedSender<CrawlTask>,
        pdf_tx: mpsc::Sender<Url>,
        base_host: Arc<String>,
        max_depth: Option<usize>,
        in_flight: Arc<AtomicUsize>,
        shutdown_token: CancellationToken,
    ) -> Result<()> {
        if let Some(host) = task.url.host_str() {
            let limiter = self.get_rate_limiter(host);
            limiter.until_ready().await;
        }

        let links = match self.fetch_page_or_pdf(&task.url).await {
            Ok(PageFetchOutcome::Html(links)) => links,
            Ok(PageFetchOutcome::DirectPdfSaved) => {
                self.counters.inc_downloaded();
                self.state
                    .pdf_cache
                    .insert(hash_url_normalized(&task.url), PdfKind::Yes)
                    .await;
                return Ok(());
            }
            Ok(PageFetchOutcome::Skipped) => return Ok(()),
            Err(_) => {
                if task.retry_count < self.config.max_retries && !shutdown_token.is_cancelled() {
                    let retry_task = CrawlTask {
                        retry_count: task.retry_count + 1,
                        ..task
                    };
                    let delay = self.config.retry_delay * (retry_task.retry_count);
                    // Keep in_flight elevated across the retry delay so coordinator waits
                    in_flight.fetch_add(1, Ordering::AcqRel);
                    tokio::spawn(async move {
                        sleep(delay).await;
                        if crawl_tx.send(retry_task).is_err() {
                            in_flight.fetch_sub(1, Ordering::AcqRel);
                        }
                    });
                }
                return Ok(());
            }
        };

        let mut new_discoveries = false;
        let mut to_probe: Vec<Url> = Vec::new();
        let next_depth = task.depth + 1;
        let can_recurse_deeper = max_depth.map_or(true, |max| next_depth < max);

        for link in links {
            if shutdown_token.is_cancelled() {
                break;
            }

            // Skip static assets BEFORE inserting into visited_urls or doing any network I/O
            if is_definitely_non_pdf_asset(&link.url) {
                continue;
            }

            let url_hash = hash_url_normalized(&link.url);
            if !self.state.visited_urls.insert(url_hash) {
                continue;
            }
            new_discoveries = true;

            // Fast path 1: Obvious PDF URL -> send straight to download pipeline (0 probe RTTs)
            if is_pdf_url_fast(&link.url) {
                self.state.pdf_cache.insert(url_hash, PdfKind::Yes).await;
                self.enqueue_pdf(&pdf_tx, link.url).await;
                continue;
            }

            // Fast path 2: Same-host link within depth limit -> enqueue directly to crawl queue!
            // `fetch_page_or_pdf` inspects headers on that single GET, handling BOTH HTML pages
            // and dynamic PDF endpoints in 1 HTTP round-trip instead of 2!
            if can_recurse_deeper && link.url.host_str() == Some(base_host.as_str()) {
                in_flight.fetch_add(1, Ordering::AcqRel);
                let new_task = CrawlTask {
                    url: link.url,
                    depth: next_depth,
                    retry_count: 0,
                };
                if crawl_tx.send(new_task).is_err() {
                    in_flight.fetch_sub(1, Ordering::AcqRel);
                }
                continue;
            }

            // Fast path 3: External host or max-depth leaf -> only probe if URL/anchor hints at PDF
            if link.has_pdf_hint || has_pdf_url_clue(&link.url) {
                to_probe.push(link.url);
            }
        }

        if new_discoveries {
            self.counters.inc_discovery_event();
        }

        if !to_probe.is_empty() && !shutdown_token.is_cancelled() {
            let checked = self.batch_check_pdf_links_bounded(to_probe).await;
            for (url, kind) in checked {
                if kind == PdfKind::Yes {
                    self.enqueue_pdf(&pdf_tx, url).await;
                }
            }
        }

        Ok(())
    }

    /// Fetch a URL in a single HTTP request:
    /// - If response is a PDF (via `Content-Type` or `Content-Disposition`), streams it
    ///   straight to disk via `save_pdf_response` (eliminating a 2nd download request).
    /// - If response is `text/html`, streams up to `MAX_HTML_BODY_BYTES` and extracts links
    ///   on a blocking thread pool.
    /// - Otherwise drops the response without reading the body.
    async fn fetch_page_or_pdf(&self, url: &Url) -> Result<PageFetchOutcome> {
        let user_agent = self.user_agents.next_header_value();

        let mut response = timeout(
            self.config.page_request_timeout,
            self.client
                .get(url.as_str())
                .header(USER_AGENT, user_agent)
                .send(),
        )
        .await??;

        if !response.status().is_success() {
            return Err(anyhow::anyhow!("HTTP error: {}", response.status()));
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let content_disp = response
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        // Direct PDF discovery on single GET!
        if is_pdf_content_type(content_type) || is_pdf_content_disposition(content_disp) {
            timeout(
                self.config.download_timeout,
                save_pdf_response(
                    &self.config.download_dir,
                    url,
                    response,
                    self.config.max_pdf_size,
                ),
            )
            .await??;
            return Ok(PageFetchOutcome::DirectPdfSaved);
        }

        // Only parse HTML responses (case-insensitive check without allocation)
        let is_html = content_type.is_empty()
            || crate::pdf::contains_ascii_ci(content_type.as_bytes(), b"text/html")
            || crate::pdf::contains_ascii_ci(content_type.as_bytes(), b"application/xhtml");
        if !is_html {
            return Ok(PageFetchOutcome::Skipped);
        }

        // Stream HTML body with a hard size cap so giant pages cannot exhaust memory
        let initial_cap = response
            .content_length()
            .map(|len| (len as usize).min(MAX_HTML_BODY_BYTES))
            .unwrap_or(16 * 1024);
        let mut body_bytes = Vec::with_capacity(initial_cap);

        timeout(self.config.page_request_timeout, async {
            while let Some(chunk) = response.chunk().await? {
                let remaining = MAX_HTML_BODY_BYTES.saturating_sub(body_bytes.len());
                if remaining == 0 {
                    break;
                }
                let take = remaining.min(chunk.len());
                body_bytes.extend_from_slice(&chunk[..take]);
            }
            Ok::<(), reqwest::Error>(())
        })
        .await??;

        let base_url = url.clone();
        let links = tokio::task::spawn_blocking(move || {
            let html = String::from_utf8_lossy(&body_bytes);
            LinkExtractor::extract_links_with_hints(&html, &base_url)
        })
        .await?;

        Ok(PageFetchOutcome::Html(links))
    }

    /// Bounded concurrent PDF probing using `buffer_unordered(concurrent_checks)` and
    /// shared `check_semaphore` so link-heavy pages cannot cause task/socket explosions.
    async fn batch_check_pdf_links_bounded(&self, urls: Vec<Url>) -> Vec<(Url, PdfKind)> {
        let concurrency = self.config.concurrent_checks;
        stream::iter(urls)
            .map(|url| {
                let this = self.clone();
                async move {
                    let _permit = match this.check_semaphore.acquire().await {
                        Ok(p) => p,
                        Err(_) => return (url, PdfKind::No),
                    };
                    let kind = this.is_pdf_link_cached(&url).await;
                    (url, kind)
                }
            })
            .buffer_unordered(concurrency)
            .collect()
            .await
    }

    async fn is_pdf_link_cached(&self, url: &Url) -> PdfKind {
        let url_hash = hash_url_normalized(url);
        if let Some(cached) = self.state.pdf_cache.get(&url_hash).await {
            self.counters.inc_cache_hits();
            return cached;
        }

        if is_pdf_url_fast(url) {
            self.state.pdf_cache.insert(url_hash, PdfKind::Yes).await;
            return PdfKind::Yes;
        }
        if is_definitely_non_pdf_asset(url) {
            self.state.pdf_cache.insert(url_hash, PdfKind::No).await;
            return PdfKind::No;
        }

        // Respect per-host rate limiter during probing
        if let Some(host) = url.host_str() {
            let limiter = self.get_rate_limiter(host);
            limiter.until_ready().await;
        }

        let ua = self.user_agents.next_header_value();
        let kind = PDFDetector::probe_url_bounded(
            url,
            &self.client,
            ua,
            self.config.pdf_header_check_size,
            Duration::from_secs(3),
        )
        .await;

        self.state.pdf_cache.insert(url_hash, kind).await;
        kind
    }

    fn spawn_monitoring_task(&self) -> JoinHandle<()> {
        let counters = Arc::clone(&self.counters);
        let state = self.state.clone();

        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(2)).await;
                let visited = state.visited_urls.len();
                let (downloaded, failed, queued, cache_hits) = counters.get_counts();
                let (discovery_events, _) = counters.get_discovery_info();
                let idle_seconds = counters.idle_seconds();

                let status_symbol = if idle_seconds > 10 {
                    "⌛"
                } else if discovery_events > 0 {
                    "🔍"
                } else {
                    "🔄"
                };

                println!(
                    "{} [STATUS] Visited: {} | Downloaded: {} | Failed: {} | Queued: {} | Cache hits: {} | Idle: {}s | Discoveries: {}",
                    status_symbol,
                    visited,
                    downloaded,
                    failed,
                    queued,
                    cache_hits,
                    idle_seconds,
                    discovery_events
                );
            }
        })
    }
}
