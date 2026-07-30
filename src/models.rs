use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PDFInfo {
    pub url: String,
    pub title: Option<String>,
    pub size_bytes: Option<u64>,
    pub discovered_on_page: String,
    pub discovered_at: String,
    pub verified: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlMetadata {
    pub start_url: String,
    pub max_depth: usize,
    pub total_pages_crawled: usize,
    pub total_pdfs_found: usize,
    pub verified_pdfs: usize,
    pub failed_verifications: usize,
    pub crawl_timestamp: String,
    pub status: String,
    pub verification_enabled: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CrawlResult {
    pub metadata: CrawlMetadata,
    pub pdfs: Vec<PDFInfo>,
}

#[derive(Debug, Clone)]
pub struct CrawlerConfig {
    pub start_url: String,
    pub max_depth: usize,
    pub verify_pdfs: bool,
    pub concurrent_requests: usize,
    pub timeout_secs: u64,
    pub user_agent: String,
}

impl Default for CrawlerConfig {
    fn default() -> Self {
        Self {
            start_url: "https://example.com".to_string(),
            max_depth: 3,
            verify_pdfs: true,
            concurrent_requests: 5,
            timeout_secs: 30,
            user_agent: "pdf-crawler-ws/0.1.0 (https://github.com/danindiana/pdf-crawler)"
                .to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CrawlTask {
    pub url: String,
    pub depth: usize,
    pub source_page: String,
}

#[derive(Debug)]
pub struct CrawlState {
    pub visited_urls: HashSet<String>,
    pub found_pdfs: Vec<PDFInfo>,
    pub pages_crawled: usize,
    pub visited_urls_count: usize,
}

impl Default for CrawlState {
    fn default() -> Self {
        Self {
            visited_urls: HashSet::new(),
            found_pdfs: Vec::new(),
            pages_crawled: 0,
            visited_urls_count: 0,
        }
    }
}
