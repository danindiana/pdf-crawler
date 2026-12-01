use std::time::Duration;

/// Configuration for the PDF crawler
#[derive(Debug, Clone)]
pub struct CrawlerConfig {
    pub download_directory: String,
    pub concurrent_crawls: usize,
    pub concurrent_downloads: usize,
    pub concurrent_checks: usize,
    pub host_rate_limit: u32,
    pub page_request_timeout: Duration,
    pub download_timeout: Duration,
    pub max_pdf_size_bytes: u64,
    pub header_probe_bytes: usize,
    pub max_retries: u32,
}

impl Default for CrawlerConfig {
    fn default() -> Self {
        Self {
            download_directory: "downloaded_pdfs".to_string(),
            concurrent_crawls: 50,
            concurrent_downloads: 20,
            concurrent_checks: 100,
            host_rate_limit: 10,
            page_request_timeout: Duration::from_secs(8),
            download_timeout: Duration::from_secs(120),
            max_pdf_size_bytes: 500 * 1024 * 1024, // 500MB
            header_probe_bytes: 2048,
            max_retries: 3,
        }
    }
}