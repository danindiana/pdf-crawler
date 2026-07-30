use crate::{
    http_client::HttpClient, html_parser::HtmlParser, models::*, pdf_validator::PDFValidator,
};
use anyhow::Result;
use chrono::Utc;
use log::{info, debug, warn};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub struct Crawler {
    config: CrawlerConfig,
    http_client: HttpClient,
    state: Arc<Mutex<CrawlState>>,
}

impl Crawler {
    pub async fn new(config: CrawlerConfig) -> Result<Self> {
        let http_client = HttpClient::new(&config.user_agent, config.timeout_secs)?;
        let state = Arc::new(Mutex::new(CrawlState::default()));

        Ok(Self {
            config,
            http_client,
            state,
        })
    }

    pub async fn crawl(&self) -> Result<CrawlResult> {
        info!("Starting crawl from: {}", self.config.start_url);

        let mut queue = VecDeque::new();
        queue.push_back(CrawlTask {
            url: self.config.start_url.clone(),
            depth: 0,
            source_page: "root".to_string(),
        });

        while let Some(task) = queue.pop_front() {
            if task.depth > self.config.max_depth {
                debug!("Max depth reached, skipping: {}", task.url);
                continue;
            }

            {
                let mut state = self.state.lock().unwrap();
                if state.visited_urls.contains(&task.url) {
                    continue;
                }
                state.visited_urls.insert(task.url.clone());
            }

            match self.crawl_page(&task).await {
                Ok(pdf_links) => {
                    for pdf_url in pdf_links {
                        self.process_pdf(&pdf_url, &task.url).await?;
                    }

                    // Extract new links for next iteration
                    if task.depth < self.config.max_depth {
                        match self.http_client.fetch_html(&task.url).await {
                            Ok(html) => {
                                match HtmlParser::extract_links(&html, &task.url) {
                                    Ok(links) => {
                                        for link in links {
                                            let state = self.state.lock().unwrap();
                                            if !state.visited_urls.contains(&link) {
                                                drop(state);
                                                queue.push_back(CrawlTask {
                                                    url: link,
                                                    depth: task.depth + 1,
                                                    source_page: task.url.clone(),
                                                });
                                            }
                                        }
                                    }
                                    Err(e) => warn!("Failed to extract links: {}", e),
                                }
                            }
                            Err(e) => warn!("Failed to fetch page: {}", e),
                        }
                    }
                }
                Err(e) => warn!("Failed to crawl {}: {}", task.url, e),
            }

            {
                let mut state = self.state.lock().unwrap();
                state.pages_crawled += 1;
            }
        }

        self.build_result()
    }

    async fn crawl_page(&self, task: &CrawlTask) -> Result<Vec<String>> {
        debug!("Crawling page: {} (depth: {})", task.url, task.depth);

        let html = self.http_client.fetch_html(&task.url).await?;
        let links = HtmlParser::extract_links(&html, &task.url)?;
        let pdf_links = HtmlParser::extract_pdf_links(&links);

        debug!("Found {} PDF links on {}", pdf_links.len(), task.url);
        Ok(pdf_links)
    }

    async fn process_pdf(&self, pdf_url: &str, source_page: &str) -> Result<()> {
        if !PDFValidator::is_valid_pdf_url(pdf_url) {
            return Ok(());
        }

        debug!("Processing PDF: {}", pdf_url);

        let mut pdf_info = match PDFValidator::extract_pdf_info(pdf_url, None) {
            Ok(info) => info,
            Err(e) => {
                warn!("Failed to extract PDF info: {}", e);
                return Ok(());
            }
        };

        if self.config.verify_pdfs {
            match self.http_client.head_pdf(pdf_url).await {
                Ok((is_valid, size)) => {
                    pdf_info.size_bytes = size;
                    pdf_info.is_valid = is_valid;

                    let mut state = self.state.lock().unwrap();
                    if is_valid {
                        state.found_pdfs.push(PDFInfo {
                            url: pdf_url.to_string(),
                            title: pdf_info.title.clone(),
                            size_bytes: pdf_info.size_bytes,
                            discovered_on_page: source_page.to_string(),
                            discovered_at: Utc::now().to_rfc3339(),
                            verified: true,
                            error: None,
                        });
                    } else {
                        state.found_pdfs.push(PDFInfo {
                            url: pdf_url.to_string(),
                            title: pdf_info.title,
                            size_bytes: pdf_info.size_bytes,
                            discovered_on_page: source_page.to_string(),
                            discovered_at: Utc::now().to_rfc3339(),
                            verified: false,
                            error: Some("Invalid PDF or not accessible".to_string()),
                        });
                    }
                }
                Err(e) => {
                    let mut state = self.state.lock().unwrap();
                    state.found_pdfs.push(PDFInfo {
                        url: pdf_url.to_string(),
                        title: pdf_info.title,
                        size_bytes: None,
                        discovered_on_page: source_page.to_string(),
                        discovered_at: Utc::now().to_rfc3339(),
                        verified: false,
                        error: Some(e.to_string()),
                    });
                }
            }
        } else {
            let mut state = self.state.lock().unwrap();
            state.found_pdfs.push(PDFInfo {
                url: pdf_url.to_string(),
                title: pdf_info.title,
                size_bytes: None,
                discovered_on_page: source_page.to_string(),
                discovered_at: Utc::now().to_rfc3339(),
                verified: false,
                error: None,
            });
        }

        Ok(())
    }

    fn build_result(&self) -> Result<CrawlResult> {
        let state = self.state.lock().unwrap();

        let verified_pdfs = state.found_pdfs.iter().filter(|p| p.verified).count();
        let failed_verifications = state.found_pdfs.iter().filter(|p| !p.verified).count();

        Ok(CrawlResult {
            metadata: CrawlMetadata {
                start_url: self.config.start_url.clone(),
                max_depth: self.config.max_depth,
                total_pages_crawled: state.pages_crawled,
                total_pdfs_found: state.found_pdfs.len(),
                verified_pdfs,
                failed_verifications,
                crawl_timestamp: Utc::now().to_rfc3339(),
                status: "completed".to_string(),
                verification_enabled: self.config.verify_pdfs,
            },
            pdfs: state.found_pdfs.clone(),
        })
    }
}
