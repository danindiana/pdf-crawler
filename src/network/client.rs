use anyhow::{Context, Result};
use reqwest::{redirect::Policy, Client};
use std::time::Duration;

use crate::config::CrawlerConfig;

/// Build a preconfigured, high-throughput `reqwest::Client` tuned for concurrent
/// crawling and streaming PDF downloads.
///
/// Notable tuning choices:
/// - Does NOT force `http2_prior_knowledge()`, allowing ALPN negotiation so both
///   HTTP/2 and HTTP/1.1 servers work seamlessly.
/// - Uses `connect_timeout` + `read_timeout` instead of a short global `timeout`
///   so large PDF streams are not killed prematurely (callers apply explicit
///   per-request `tokio::time::timeout` for pages and full downloads).
pub fn create_optimized_client(config: &CrawlerConfig, default_user_agent: &str) -> Result<Client> {
    let pool_size = config
        .concurrent_crawls
        .max(config.concurrent_downloads)
        .max(config.concurrent_checks)
        .clamp(32, 256);

    Client::builder()
        .pool_max_idle_per_host(pool_size)
        .pool_idle_timeout(Duration::from_secs(90))
        .redirect(Policy::limited(5))
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(60)))
        .http2_keep_alive_interval(Some(Duration::from_secs(30)))
        .http2_adaptive_window(true)
        .use_rustls_tls()
        .tls_built_in_root_certs(true)
        .gzip(true)
        .brotli(true)
        .deflate(true)
        .http1_title_case_headers()
        .user_agent(default_user_agent)
        .build()
        .context("Failed to build optimized HTTP client")
}

/// Backwards-compatible builder returning `Client` directly.
pub fn create_client(config: &CrawlerConfig) -> Client {
    create_optimized_client(config, "Mozilla/5.0 (compatible; PDFCrawlerBot/1.0)")
        .expect("Failed to build HTTP client")
}
