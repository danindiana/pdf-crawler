use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::io::Read;

use anyhow::{anyhow, Context, Result};
use futures::stream::StreamExt;
use reqwest::{Client, Response, StatusCode};
use reqwest::header::{CONTENT_TYPE, RANGE, CONTENT_DISPOSITION, USER_AGENT};
use tokio::fs::{self, File};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{info, warn, instrument};
use md5;
use url::Url;
use scraper::{Html, Selector};

static LINK_SELECTOR: OnceLock<Selector> = OnceLock::new();

#[inline]
fn link_selector() -> &'static Selector {
    LINK_SELECTOR.get_or_init(|| Selector::parse("a[href]").unwrap())
}

// --- Constants and Configuration ---
const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (compatible; PDFCrawlerBot/1.0)";
const HEAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const PROGRESS_UPDATE_INTERVAL: Duration = Duration::from_secs(3);
const BUFFER_SIZE: usize = 256 * 1024; // 256KB
const MAX_RETRIES: u32 = 3;
const INITIAL_BACKOFF_MS: u64 = 1000;
const MAX_CONCURRENT_DOWNLOADS: usize = 5;
const MAX_CONCURRENT_CRAWL_REQUESTS: usize = 10;
const CRAWL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PAGE_SIZE: usize = 10 * 1024 * 1024; // 10MB max page size

// --- Custom Error Types ---
#[derive(Debug, thiserror::Error)]
pub enum CrawlerError {
    #[error("Invalid PDF header")]
    InvalidHeader,
    #[error("Content is HTML, not PDF")]
    HtmlContent,
    #[error("File too large: {size} MB > {limit} MB")]
    FileTooLarge { size: u64, limit: u64 },
    #[error("Network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Timeout error")]
    Timeout,
    #[error("Validation failed: {0}")]
    Validation(String),
    #[error("Max crawl depth reached")]
    MaxDepthReached,
    #[error("Failed to parse URL: {0}")]
    UrlParse(#[from] url::ParseError),
}

// --- PDF Validation Module ---
pub struct PDFValidator;

impl PDFValidator {
    const PDF_HEADER: &'static [u8] = b"%PDF-";
    const PDF_HEADER_VARIANTS: &'static [&'static [u8]] = &[
        b"%PDF-", b"%PDF1.", b"%PDF2.", b"%PDF/",
    ];
    
    #[inline]
    pub fn validate_header(buffer: &[u8]) -> bool {
        if buffer.len() < 8 {
            return false;
        }
        
        // Check for standard PDF header
        if buffer.starts_with(Self::PDF_HEADER) {
            return true;
        }
        
        // Check for variations with offset (some PDFs have whitespace)
        for offset in 0..=4 {
            if buffer.len() > offset + 5 {
                let slice = &buffer[offset..offset + 5];
                if Self::PDF_HEADER_VARIANTS.iter().any(|&h| slice.starts_with(h)) {
                    return true;
                }
            }
        }
        
        false
    }
    
    #[inline]
    pub fn is_likely_html_or_xml(buffer: &[u8]) -> bool {
        if buffer.len() < 5 {
            return false;
        }
        let probe = &buffer[..buffer.len().min(256)];
        let start = probe
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(probe.len());
        let trimmed = &probe[start..];
        (trimmed.len() >= 9 && trimmed[..9].eq_ignore_ascii_case(b"<!doctype"))
            || (trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case(b"<html"))
            || (trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case(b"<?xml"))
            || (trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case(b"<head"))
    }
}

// --- Download Progress Tracking ---
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    filename: String,
    total_bytes: u64,
    downloaded_bytes: u64,
    start_time: Instant,
    last_update: Instant,
}

impl DownloadProgress {
    fn new(_url: String, filename: String, total_bytes: u64) -> Self {
        Self {
            filename,
            total_bytes,
            downloaded_bytes: 0,
            start_time: Instant::now(),
            last_update: Instant::now(),
        }
    }
    
    fn update(&mut self, bytes: u64) {
        self.downloaded_bytes += bytes;
    }
    
    fn should_display(&mut self) -> bool {
        let now = Instant::now();
        if now.duration_since(self.last_update) >= PROGRESS_UPDATE_INTERVAL {
            self.last_update = now;
            true
        } else {
            false
        }
    }
    
    fn percentage(&self) -> f64 {
        if self.total_bytes > 0 {
            (self.downloaded_bytes as f64 / self.total_bytes as f64) * 100.0
        } else {
            0.0
        }
    }
    
    fn rate(&self) -> f64 {
        let elapsed = self.start_time.elapsed().as_secs_f64();
        if elapsed > 0.0 {
            self.downloaded_bytes as f64 / elapsed / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

impl fmt::Display for DownloadProgress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.total_bytes > 0 {
            write!(
                f,
                "{}: {:.1}% ({:.1}/{:.1} MB) @ {:.1} MB/s",
                self.filename,
                self.percentage(),
                self.downloaded_bytes as f64 / (1024.0 * 1024.0),
                self.total_bytes as f64 / (1024.0 * 1024.0),
                self.rate()
            )
        } else {
            write!(
                f,
                "{}: {:.1} MB downloaded @ {:.1} MB/s",
                self.filename,
                self.downloaded_bytes as f64 / (1024.0 * 1024.0),
                self.rate()
            )
        }
    }
}

// --- Filename Handling ---
pub struct FilenameExtractor;

impl FilenameExtractor {
    pub fn from_headers(url: &Url, headers: &reqwest::header::HeaderMap) -> Option<String> {
        // Try Content-Disposition first
        if let Some(disposition) = headers.get(CONTENT_DISPOSITION) {
            if let Ok(disposition_str) = disposition.to_str() {
                if let Some(filename) = Self::parse_content_disposition(disposition_str) {
                    return Some(sanitize_filename::sanitize(&filename));
                }
            }
        }
        
        // Try URL path
        Path::new(url.path())
            .file_name()
            .and_then(|n| n.to_str())
            .map(|name| sanitize_filename::sanitize(name))
    }
    
    fn parse_content_disposition(disposition: &str) -> Option<String> {
        // Simple parser - in production use a proper parser
        for part in disposition.split(';') {
            let part = part.trim();
            if let Some(filename) = part.strip_prefix("filename=") {
                return Some(filename.trim_matches('"').to_string());
            } else if let Some(filename) = part.strip_prefix("filename*=UTF-8''") {
                // Handle RFC 5987 encoding
                return urlencoding::decode(filename.trim_matches('"'))
                    .ok()
                    .map(|s| s.into_owned());
            }
        }
        None
    }
    
    pub fn generate_fallback(url: &Url, url_hash: &str) -> String {
        let path_name = Path::new(url.path())
            .file_name()
            .and_then(|n| n.to_str());
        
        match path_name {
            Some(name) if name.ends_with(".pdf") => sanitize_filename::sanitize(name),
            Some(name) => format!("{}.pdf", sanitize_filename::sanitize(name)),
            None => format!("{}.pdf", url_hash),
        }
    }
}

// --- Crawler State ---
pub struct CrawlerState {
    visited_urls: HashSet<String>,
    url_queue: VecDeque<(Url, usize)>,
    pdf_urls: HashSet<String>,
    active_workers: usize,
    stats: CrawlStats,
}

impl CrawlerState {
    fn new() -> Self {
        Self {
            visited_urls: HashSet::new(),
            url_queue: VecDeque::new(),
            pdf_urls: HashSet::new(),
            active_workers: 0,
            stats: CrawlStats::new(),
        }
    }
    
    fn add_to_queue(&mut self, mut url: Url, depth: usize) -> bool {
        if url.fragment().is_some() {
            url.set_fragment(None);
        }
        let url_str = url.as_str().to_string();
        if self.visited_urls.insert(url_str) {
            self.url_queue.push_back((url, depth));
            self.stats.urls_queued += 1;
            true
        } else {
            false
        }
    }
    
    fn add_pdf(&mut self, url: String) -> bool {
        if self.pdf_urls.insert(url) {
            self.stats.pdfs_found += 1;
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
pub struct CrawlStats {
    urls_queued: usize,
    urls_processed: usize,
    pdfs_found: usize,
    pdfs_downloaded: usize,
    start_time: Instant,
}

impl CrawlStats {
    fn new() -> Self {
        Self {
            urls_queued: 0,
            urls_processed: 0,
            pdfs_found: 0,
            pdfs_downloaded: 0,
            start_time: Instant::now(),
        }
    }
    
    fn display(&self) {
        let elapsed = self.start_time.elapsed();
        println!("\n{}", "=".repeat(50));
        println!("CRAWL STATISTICS");
        println!("{}", "=".repeat(50));
        println!("URLs queued:      {}", self.urls_queued);
        println!("URLs processed:   {}", self.urls_processed);
        println!("PDFs found:       {}", self.pdfs_found);
        println!("PDFs downloaded:  {}", self.pdfs_downloaded);
        println!("Time elapsed:     {:.2}s", elapsed.as_secs_f64());
        println!("{}", "=".repeat(50));
    }
}

// --- Download Manager ---
pub struct DownloadManager {
    client: Arc<Client>,
    download_dir: PathBuf,
    max_pdf_size_bytes: u64,
    resume: bool,
    semaphore: Arc<Semaphore>,
    active_downloads: Arc<tokio::sync::RwLock<HashSet<String>>>,
    stats: Arc<tokio::sync::RwLock<CrawlStats>>,
}

impl DownloadManager {
    pub fn new(
        client: Arc<Client>,
        download_dir: PathBuf,
        max_pdf_size_mb: u64,
        resume: bool,
        _header_probe_bytes: usize,
    ) -> Self {
        Self {
            client,
            download_dir,
            max_pdf_size_bytes: max_pdf_size_mb * 1024 * 1024,
            resume,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS)),
            active_downloads: Arc::new(tokio::sync::RwLock::new(HashSet::new())),
            stats: Arc::new(tokio::sync::RwLock::new(CrawlStats::new())),
        }
    }
    
    #[instrument(skip(self, url), fields(url = %url))]
    pub async fn download_pdf(&self, url: Url) -> Result<()> {
        // Check if URL is already being downloaded
        {
            let active = self.active_downloads.read().await;
            if active.contains(url.as_str()) {
                return Err(anyhow!("Download already in progress for this URL"));
            }
        }
        
        // Acquire semaphore permit
        let _permit = self.semaphore.acquire().await?;
        
        // Add to active downloads
        {
            let mut active = self.active_downloads.write().await;
            active.insert(url.to_string());
        }
        
        // Perform download with retry logic
        let result = self.download_with_retry(url.clone()).await;
        
        // Update stats on success
        if result.is_ok() {
            let mut stats = self.stats.write().await;
            stats.pdfs_downloaded += 1;
        }
        
        // Remove from active downloads
        {
            let mut active = self.active_downloads.write().await;
            active.remove(url.as_str());
        }
        
        result
    }
    
    async fn download_with_retry(&self, url: Url) -> Result<()> {
        let mut last_error = None;
        
        for attempt in 1..=MAX_RETRIES {
            match self.download_single(url.clone(), attempt).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_error = Some(e);
                    
                    // Don't retry on certain errors
                    if let Some(download_err) = last_error.as_ref().unwrap().downcast_ref::<CrawlerError>() {
                        match download_err {
                            CrawlerError::InvalidHeader | 
                            CrawlerError::HtmlContent | 
                            CrawlerError::FileTooLarge { .. } => {
                                return Err(last_error.unwrap());
                            }
                            _ => {}
                        }
                    }
                    
                    if attempt < MAX_RETRIES {
                        let backoff = Duration::from_millis(INITIAL_BACKOFF_MS * (1 << (attempt - 1)));
                        warn!("Download attempt {} failed, retrying in {:?}: {}", attempt, backoff, last_error.as_ref().unwrap());
                        tokio::time::sleep(backoff).await;
                    }
                }
            }
        }
        
        Err(anyhow!("All download attempts failed: {:?}", last_error))
    }
    
    async fn download_single(&self, url: Url, attempt: u32) -> Result<()> {
        let url_hash = format!("{:x}", md5::compute(url.as_str().as_bytes()));

        // Determine initial filename from URL path (avoiding a redundant pre-GET HEAD RTT)
        let tentative_filename = FilenameExtractor::generate_fallback(&url, &url_hash);
        let tentative_final_path = self.download_dir.join(&tentative_filename);
        let temp_path = self.download_dir.join(format!("{}.part", url_hash));

        // Check if file already exists and is valid
        if self.check_existing_file(&tentative_final_path, &tentative_filename).await? {
            return Ok(());
        }

        // Prepare download
        let (start_byte, file_handle) = self
            .prepare_download_file(&tentative_final_path, &temp_path)
            .await?;
        let mut out_file = BufWriter::with_capacity(BUFFER_SIZE, file_handle);

        // Build request with appropriate headers
        let mut req = self.client.get(url.clone())
            .timeout(DOWNLOAD_TIMEOUT)
            .header(USER_AGENT, DEFAULT_USER_AGENT);

        if start_byte > 0 {
            req = req.header(RANGE, format!("bytes={}-", start_byte));
        }

        // Send request with timeout
        let response = timeout(DOWNLOAD_TIMEOUT, req.send())
            .await
            .map_err(|_| CrawlerError::Timeout)?
            .map_err(CrawlerError::Network)?;

        // Handle range not supported before error_for_status()
        if start_byte > 0 && response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            drop(out_file);
            return self.handle_range_not_satisfiable(url, &temp_path).await;
        }

        let response = response.error_for_status().map_err(CrawlerError::Network)?;

        // Verify content type from response headers
        self.verify_response_content_type(&response, start_byte).await?;

        // Extract final filename and content length from GET response headers directly
        let filename = if start_byte == 0 {
            FilenameExtractor::from_headers(&url, response.headers())
                .unwrap_or(tentative_filename)
        } else {
            tentative_filename
        };
        let final_path = self.download_dir.join(&filename);
        let content_length = response.content_length();

        // Stream and validate download
        self.stream_download(
            response,
            &mut out_file,
            DownloadProgress::new(url.to_string(), filename.clone(), start_byte + content_length.unwrap_or(0)),
            start_byte,
            self.max_pdf_size_bytes,
            attempt == 1, // Only validate header on first attempt
        ).await?;

        // Finalize and validate
        self.finalize_download(out_file, &final_path, &temp_path, start_byte > 0).await?;

        info!("Successfully downloaded: {}", filename);
        println!("  ✓ Downloaded: {}", filename);
        Ok(())
    }

    async fn check_existing_file(&self, final_path: &Path, filename: &str) -> Result<bool> {
        if !fs::try_exists(final_path).await.unwrap_or(false) {
            return Ok(false);
        }
        
        if !self.resume {
            // Validate existing file
            let validation_path = final_path.to_path_buf();
            let is_valid = tokio::task::spawn_blocking(move || {
                let mut file = match std::fs::File::open(&validation_path) {
                    Ok(f) => f,
                    Err(_) => return false,
                };
                let mut buffer = [0u8; 1024];
                match file.read(&mut buffer) {
                    Ok(bytes_read) if bytes_read >= 8 => PDFValidator::validate_header(&buffer),
                    _ => false,
                }
            }).await.unwrap_or(false);
            
            if is_valid {
                info!("File already exists and is valid: {}", filename);
                println!("  ✓ File already exists and is valid: {}", filename);
                return Ok(true);
            } else {
                warn!("Existing file is invalid, removing: {}", filename);
                fs::remove_file(final_path).await?;
            }
        }
        
        Ok(false)
    }
    
    async fn prepare_download_file(&self, final_path: &Path, temp_path: &Path) -> Result<(u64, File)> {
        if self.resume && fs::try_exists(final_path).await.unwrap_or(false) {
            match File::options().read(true).write(true).open(final_path).await {
                Ok(file) => {
                    if let Ok(metadata) = file.metadata().await {
                        let start_byte = metadata.len();
                        info!("Resuming download from byte {}", start_byte);
                        return Ok((start_byte, file));
                    }
                    drop(file);
                }
                Err(e) => {
                    warn!("Could not open file for resume: {}", e);
                }
            }
        }
        
        // Clean up any existing temp file
        if fs::try_exists(temp_path).await.unwrap_or(false) {
            fs::remove_file(temp_path).await?;
        }
        
        let file = File::create(temp_path)
            .await
            .context("Failed to create temporary file")?;
        
        Ok((0, file))
    }
    
    async fn verify_response_content_type(&self, response: &Response, start_byte: u64) -> Result<()> {
        if start_byte > 0 {
            return Ok(()); // Skip for resumed downloads
        }
        
        if let Some(content_type) = response.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
            if content_type.contains("text/html") && 
               !content_type.contains("pdf") && 
               !content_type.contains("octet-stream") {
                return Err(CrawlerError::HtmlContent.into());
            }
        }
        
        Ok(())
    }
    
    async fn stream_download(
        &self,
        response: Response,
        out_file: &mut BufWriter<File>,
        mut progress: DownloadProgress,
        start_byte: u64,
        max_size: u64,
        validate_header: bool,
    ) -> Result<()> {
        let mut stream = response.bytes_stream();
        let mut total_bytes = start_byte;
        let mut header_validated = !validate_header;
        
        while let Some(chunk_result) = stream.next().await {
            let chunk = chunk_result.map_err(CrawlerError::Network)?;
            
            // Validate header on first chunk
            if !header_validated {
                if !PDFValidator::validate_header(&chunk) {
                    if PDFValidator::is_likely_html_or_xml(&chunk) {
                        return Err(CrawlerError::HtmlContent.into());
                    }
                    return Err(CrawlerError::InvalidHeader.into());
                }
                header_validated = true;
            }
            
            // Write chunk
            out_file.write_all(&chunk).await?;
            total_bytes += chunk.len() as u64;
            
            // Size check
            if total_bytes > max_size {
                return Err(CrawlerError::FileTooLarge {
                    size: total_bytes / (1024 * 1024),
                    limit: max_size / (1024 * 1024),
                }.into());
            }
            
            // Update progress
            progress.update(chunk.len() as u64);
            if progress.should_display() {
                info!("{}", progress);
            }
        }
        
        Ok(())
    }
    
    async fn finalize_download(
        &self,
        mut out_file: BufWriter<File>,
        final_path: &Path,
        temp_path: &Path,
        is_resumed: bool,
    ) -> Result<()> {
        // Flush buffered writes (skip per-file sync_all() fsync stall; atomic rename ensures consistency)
        out_file.flush().await?;
        drop(out_file);
        
        // Validate final file
        let validation_path = if is_resumed { final_path } else { temp_path };
        let is_valid = self.validate_pdf_file(validation_path).await?;
        
        if !is_valid {
            if !is_resumed {
                let _ = fs::remove_file(temp_path).await;
            }
            return Err(CrawlerError::Validation("PDF validation failed".into()).into());
        }
        
        // Move to final location if needed
        if !is_resumed {
            if fs::try_exists(final_path).await.unwrap_or(false) {
                fs::remove_file(final_path).await?;
            }
            
            if let Err(e) = fs::rename(temp_path, final_path).await {
                if e.kind() == std::io::ErrorKind::CrossesDevices {
                    // Fallback to copy + remove
                    fs::copy(temp_path, final_path).await?;
                    fs::remove_file(temp_path).await?;
                } else {
                    return Err(e.into());
                }
            }
        }
        
        Ok(())
    }
    
    async fn validate_pdf_file(&self, path: &Path) -> Result<bool> {
        let path_clone = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let mut file = match std::fs::File::open(path_clone) {
                Ok(f) => f,
                Err(_) => return Ok(false),
            };
            let mut buffer = [0u8; 1024];
            match file.read(&mut buffer) {
                Ok(bytes_read) if bytes_read >= 8 => Ok(PDFValidator::validate_header(&buffer)),
                _ => Ok(false),
            }
        }).await?
    }
    
    async fn handle_range_not_satisfiable(&self, url: Url, temp_path: &Path) -> Result<()> {
        warn!("Range request not supported, restarting download");
        
        if fs::try_exists(temp_path).await.unwrap_or(false) {
            fs::remove_file(temp_path).await?;
        }
        
        // Clone the URL for later use
        let url_for_hash = url.clone();
        
        // Create new request without range header
        let response = self.client.get(url)
            .timeout(DOWNLOAD_TIMEOUT)
            .header(USER_AGENT, DEFAULT_USER_AGENT)
            .send()
            .await?
            .error_for_status()?;
        
        // Use the cloned URL for hash calculation
        let url_hash = format!("{:x}", md5::compute(url_for_hash.as_str().as_bytes()));
        let filename = FilenameExtractor::generate_fallback(&url_for_hash, &url_hash);
        let final_path = self.download_dir.join(&filename);
        let temp_path = self.download_dir.join(format!("{}.part", url_hash));
        
        let file = File::create(&temp_path).await?;
        let mut out_file = BufWriter::with_capacity(BUFFER_SIZE, file);
        
        // Stream the download
        let content_length = response.content_length().unwrap_or(0);
        self.stream_download(
            response,
            &mut out_file,
            DownloadProgress::new(url_for_hash.to_string(), filename.clone(), content_length),
            0,
            self.max_pdf_size_bytes,
            true,
        ).await?;
        
        // Finalize
        self.finalize_download(out_file, &final_path, &temp_path, false).await?;
        
        Ok(())
    }
}

// --- Crawler ---
pub struct WebCrawler {
    client: Arc<Client>,
    download_manager: Arc<DownloadManager>,
    max_depth: usize,
    same_domain_only: bool,
    crawl_semaphore: Arc<Semaphore>,
}

impl WebCrawler {
    pub fn new(
        client: Arc<Client>,
        download_manager: Arc<DownloadManager>,
        max_depth: usize,
        same_domain_only: bool,
    ) -> Self {
        Self {
            client,
            download_manager,
            max_depth,
            same_domain_only,
            crawl_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_CRAWL_REQUESTS)),
        }
    }
    
    pub async fn crawl(&self, start_url: Url) -> Result<CrawlStats> {
        let mut state = CrawlerState::new();
        let base_domain = self.get_domain(&start_url)?;
        
        println!("\n🚀 Starting crawl of: {}", start_url);
        println!("📁 Base domain: {}", base_domain);
        println!("📏 Max depth: {}", if self.max_depth == usize::MAX { "unlimited".to_string() } else { self.max_depth.to_string() });
        println!("🔍 Same domain only: {}", self.same_domain_only);
        println!("{}", "-".repeat(50));
        
        // Add start URL to queue
        state.add_to_queue(start_url, 0);
        
        let mut handles = Vec::with_capacity(MAX_CONCURRENT_CRAWL_REQUESTS);
        let state = Arc::new(tokio::sync::Mutex::new(state));
        let work_notify = Arc::new(Notify::new());
        let download_tasks = Arc::new(tokio::sync::Mutex::new(JoinSet::new()));
        let crawler = Arc::new(self.clone_without_arc());
        
        // Spawn worker tasks with proper active-worker synchronization so all workers
        // remain active until both the queue and all in-flight tasks are drained.
        for _ in 0..MAX_CONCURRENT_CRAWL_REQUESTS {
            let crawler = Arc::clone(&crawler);
            let state = Arc::clone(&state);
            let work_notify = Arc::clone(&work_notify);
            let download_tasks = Arc::clone(&download_tasks);
            let base_domain = base_domain.clone();
            
            let handle = tokio::spawn(async move {
                loop {
                    let notified = work_notify.notified();
                    tokio::pin!(notified);

                    let next_item = {
                        let mut guard = state.lock().await;
                        if let Some(item) = guard.url_queue.pop_front() {
                            guard.active_workers += 1;
                            Some(item)
                        } else if guard.active_workers == 0 {
                            // Queue empty and no other workers active: crawl complete
                            work_notify.notify_waiters();
                            break;
                        } else {
                            // Register waiter BEFORE dropping the state mutex to prevent lost wakeups
                            notified.as_mut().enable();
                            None
                        }
                    };

                    let Some((url, depth)) = next_item else {
                        notified.await;
                        continue;
                    };

                    if depth <= crawler.max_depth {
                        match crawler
                            .process_url(&url, depth, &base_domain, &state, &work_notify, &download_tasks)
                            .await
                        {
                            Ok(()) => {
                                let mut guard = state.lock().await;
                                guard.stats.urls_processed += 1;
                                if guard.stats.urls_processed % 10 == 0 {
                                    println!(
                                        "📊 Processed {} URLs, found {} PDFs...",
                                        guard.stats.urls_processed, guard.stats.pdfs_found
                                    );
                                }
                            }
                            Err(e) => {
                                warn!("Error processing {}: {}", url, e);
                            }
                        }
                    }

                    // Mark worker idle and wake waiters if all work is now complete
                    let mut guard = state.lock().await;
                    guard.active_workers -= 1;
                    if guard.url_queue.is_empty() && guard.active_workers == 0 {
                        work_notify.notify_waiters();
                    }
                }
            });
            
            handles.push(handle);
        }
        
        // Wait for all crawl workers to complete
        for handle in handles {
            let _ = handle.await;
        }

        // Wait for all decoupled background PDF downloads to finish
        let mut dl_set = download_tasks.lock().await;
        let mut downloaded_ok = 0usize;
        while let Some(res) = dl_set.join_next().await {
            if matches!(res, Ok(true)) {
                downloaded_ok += 1;
            }
        }
        drop(dl_set);
        
        // Get final stats
        let mut final_state = Arc::try_unwrap(state)
            .unwrap_or_else(|_| panic!("Failed to unwrap Arc"))
            .into_inner();
        final_state.stats.pdfs_downloaded = downloaded_ok;
        
        Ok(final_state.stats)
    }
    
    async fn process_url(
        &self,
        url: &Url,
        depth: usize,
        base_domain: &str,
        state: &Arc<tokio::sync::Mutex<CrawlerState>>,
        work_notify: &Arc<Notify>,
        download_tasks: &Arc<tokio::sync::Mutex<JoinSet<bool>>>,
    ) -> Result<()> {
        // Acquire semaphore permit
        let _permit = self.crawl_semaphore.acquire().await?;
        
        // Check if it's a PDF
        if self.is_pdf_url(url).await? {
            println!("📄 Found PDF at depth {}: {}", depth, url);
            
            let is_new = {
                let mut guard = state.lock().await;
                guard.add_pdf(url.to_string())
            };
            
            // Decouple PDF download onto background JoinSet so crawl workers keep crawling!
            if is_new {
                let dm = Arc::clone(&self.download_manager);
                let pdf_url = url.clone();
                let mut dl_set = download_tasks.lock().await;
                dl_set.spawn(async move {
                    match dm.download_pdf(pdf_url.clone()).await {
                        Ok(()) => true,
                        Err(e) => {
                            warn!("Failed to download PDF {}: {}", pdf_url, e);
                            false
                        }
                    }
                });
            }
            
            return Ok(());
        }
        
        // If not a PDF and within depth limit, fetch and parse HTML
        if depth < self.max_depth {
            if let Some(links) = self.fetch_and_extract_links(url).await? {
                // Batch-enqueue all filtered links under a SINGLE lock acquisition!
                let mut added_any = false;
                {
                    let mut guard = state.lock().await;
                    for link in links {
                        if self.should_follow_link(&link, base_domain) {
                            if guard.add_to_queue(link, depth + 1) {
                                added_any = true;
                            }
                        }
                    }
                }
                if added_any {
                    work_notify.notify_waiters();
                }
            }
        }
        
        Ok(())
    }
    
    async fn is_pdf_url(&self, url: &Url) -> Result<bool> {
        // Fast zero-allocation check based on URL path
        let path_bytes = url.path().as_bytes();
        if path_bytes.len() >= 4 && path_bytes[path_bytes.len() - 4..].eq_ignore_ascii_case(b".pdf") {
            return Ok(true);
        }
        
        // HEAD request check
        match timeout(
            HEAD_REQUEST_TIMEOUT,
            self.client.head(url.as_str())
                .header(USER_AGENT, DEFAULT_USER_AGENT)
                .send()
        ).await {
            Ok(Ok(resp)) => {
                if let Some(content_type) = resp.headers().get(CONTENT_TYPE) {
                    if let Ok(ct) = content_type.to_str() {
                        if ct.contains("application/pdf") {
                            return Ok(true);
                        }
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }
    
    async fn fetch_and_extract_links(&self, url: &Url) -> Result<Option<Vec<Url>>> {
        let response = timeout(
            CRAWL_TIMEOUT,
            self.client.get(url.as_str())
                .header(USER_AGENT, DEFAULT_USER_AGENT)
                .send()
        ).await
        .map_err(|_| CrawlerError::Timeout)?
        .map_err(CrawlerError::Network)?;
        
        // Check content type
        if let Some(content_type) = response.headers().get(CONTENT_TYPE) {
            if let Ok(ct) = content_type.to_str() {
                if !ct.contains("text/html") {
                    return Ok(None);
                }
            }
        }
        
        // Check content length
        if let Some(content_length) = response.content_length() {
            if content_length > MAX_PAGE_SIZE as u64 {
                warn!("Page too large ({} bytes), skipping: {}", content_length, url);
                return Ok(None);
            }
        }
        
        // Get response text
        let text = response.text().await?;
        let base_url = url.clone();

        // Offload CPU-bound HTML parsing to blocking thread pool and reuse compiled Selector
        let links = tokio::task::spawn_blocking(move || {
            let document = Html::parse_document(&text);
            let selector = link_selector();
            let mut seen_hrefs = HashSet::new();
            let mut links = Vec::with_capacity(32);

            for element in document.select(selector) {
                if let Some(href) = element.value().attr("href") {
                    let href = href.trim();
                    if href.is_empty() || href.starts_with('#') || !seen_hrefs.insert(href) {
                        continue;
                    }
                    if let Ok(mut absolute_url) = base_url.join(href) {
                        if absolute_url.scheme() == "http" || absolute_url.scheme() == "https" {
                            if absolute_url.fragment().is_some() {
                                absolute_url.set_fragment(None);
                            }
                            links.push(absolute_url);
                        }
                    }
                }
            }
            links
        })
        .await?;
        
        Ok(Some(links))
    }
    
    fn should_follow_link(&self, url: &Url, base_domain: &str) -> bool {
        if !self.same_domain_only {
            return true;
        }
        
        match self.get_domain(url) {
            Ok(domain) => domain == base_domain,
            Err(_) => false,
        }
    }
    
    fn get_domain(&self, url: &Url) -> Result<String> {
        url.host_str()
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("No host in URL"))
    }
    
    // Helper to clone without Arc for spawning tasks
    fn clone_without_arc(&self) -> Self {
        Self {
            client: Arc::clone(&self.client),
            download_manager: Arc::clone(&self.download_manager),
            max_depth: self.max_depth,
            same_domain_only: self.same_domain_only,
            crawl_semaphore: Arc::clone(&self.crawl_semaphore),
        }
    }
}

// --- Main function ---
#[tokio::main]
async fn main() -> Result<()> {
    // Initialize logging
    tracing_subscriber::fmt::init();
    
    println!("{}", "=".repeat(50));
    println!("📚 PDF CRAWLER & DOWNLOADER");
    println!("{}", "=".repeat(50));
    println!();
    
    // Get URL from user
    println!("Enter URL to crawl:");
    let mut url_input = String::new();
    std::io::stdin().read_line(&mut url_input)?;
    let url_input = url_input.trim();
    
    if url_input.is_empty() {
        eprintln!("❌ No URL provided");
        std::process::exit(1);
    }
    
    // Add https:// if no scheme provided
    let url_input = if url_input.starts_with("http://") || url_input.starts_with("https://") {
        url_input.to_string()
    } else {
        format!("https://{}", url_input)
    };
    
    let start_url = Url::parse(&url_input)
        .map_err(|e| anyhow!("Invalid URL '{}': {}", url_input, e))?;
    
    // Get crawl depth
    println!("\n📏 Maximum crawl depth (default: 2, 0 for unlimited):");
    let mut depth_input = String::new();
    std::io::stdin().read_line(&mut depth_input)?;
    let depth_input = depth_input.trim();
    
    let max_depth = if depth_input.is_empty() {
        2
    } else {
        match depth_input.parse::<usize>() {
            Ok(0) => usize::MAX, // Unlimited
            Ok(d) => d,
            Err(_) => {
                println!("⚠️  Invalid depth, using default: 2");
                2
            }
        }
    };
    
    // Get same domain preference
    println!("\n🔒 Stay on same domain only? (y/n, default: y):");
    let mut domain_input = String::new();
    std::io::stdin().read_line(&mut domain_input)?;
    let domain_input = domain_input.trim().to_lowercase();
    
    let same_domain_only = domain_input != "n";
    
    // Get max file size
    println!("\n📦 Maximum PDF size in MB (default: 100):");
    let mut size_input = String::new();
    std::io::stdin().read_line(&mut size_input)?;
    let size_input = size_input.trim();
    
    let max_size_mb = if size_input.is_empty() {
        100
    } else {
        size_input.parse::<u64>().unwrap_or(100)
    };
    
    // Get resume preference
    println!("\n🔄 Resume partial downloads? (y/n, default: y):");
    let mut resume_input = String::new();
    std::io::stdin().read_line(&mut resume_input)?;
    let resume_input = resume_input.trim().to_lowercase();
    
    let resume = resume_input != "n";
    
    // Create downloads directory
    let download_dir = PathBuf::from("./downloads");
    tokio::fs::create_dir_all(&download_dir).await?;
    println!("\n📁 Downloads directory: {}", download_dir.display());
    
    // Create HTTP client with connection pooling
    let client = Arc::new(
        Client::builder()
            .pool_max_idle_per_host(20)
            .tcp_keepalive(Duration::from_secs(30))
            .user_agent(DEFAULT_USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()?
    );
    
    // Create download manager
    let download_manager = Arc::new(DownloadManager::new(
        Arc::clone(&client),
        download_dir,
        max_size_mb,
        resume,
        1024,
    ));
    
    // Create crawler
    let crawler = WebCrawler::new(
        Arc::clone(&client),
        Arc::clone(&download_manager),
        max_depth,
        same_domain_only,
    );
    
    println!("\n{}", "=".repeat(50));
    println!("🚀 Starting crawl...");
    println!("URL: {}", start_url);
    println!("Max depth: {}", if max_depth == usize::MAX { "unlimited".to_string() } else { max_depth.to_string() });
    println!("Same domain only: {}", same_domain_only);
    println!("Max PDF size: {} MB", max_size_mb);
    println!("Resume downloads: {}", resume);
    println!("{}", "=".repeat(50));
    println!();
    
    // Run the crawl
    match crawler.crawl(start_url).await {
        Ok(stats) => {
            stats.display();
            println!("\n✅ Crawl completed successfully!");
            Ok(())
        }
        Err(e) => {
            eprintln!("\n❌ Crawl failed: {}", e);
            std::process::exit(1);
        }
    }
}
