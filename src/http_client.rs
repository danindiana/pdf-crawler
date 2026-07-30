use anyhow::{anyhow, Result};
use log::{debug, warn};
use reqwest::Client;
use std::time::Duration;

pub struct HttpClient {
    client: Client,
    #[allow(dead_code)]
    timeout: Duration,
}

impl HttpClient {
    pub fn new(user_agent: &str, timeout_secs: u64) -> Result<Self> {
        let timeout = Duration::from_secs(timeout_secs);
        let client = Client::builder()
            .timeout(timeout)
            .user_agent(user_agent)
            .build()?;

        Ok(Self { client, timeout: timeout })
    }

    pub async fn fetch_html(&self, url: &str) -> Result<String> {
        debug!("Fetching URL: {}", url);

        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| anyhow!("Failed to fetch {}: {}", url, e))?;

        if !response.status().is_success() {
            return Err(anyhow!(
                "HTTP error {} for {}",
                response.status(),
                url
            ));
        }

        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|ct| ct.to_str().ok())
            .unwrap_or("");

        if !content_type.contains("text/html") {
            warn!("Non-HTML content type for {}: {}", url, content_type);
        }

        let text = response
            .text()
            .await
            .map_err(|e| anyhow!("Failed to read response body from {}: {}", url, e))?;

        Ok(text)
    }

    pub async fn head_pdf(&self, url: &str) -> Result<(bool, Option<u64>)> {
        debug!("Verifying PDF: {}", url);

        let response = self
            .client
            .head(url)
            .send()
            .await
            .map_err(|e| anyhow!("Failed to verify {}: {}", url, e))?;

        let is_valid = response.status().is_success()
            && response
                .headers()
                .get("content-type")
                .and_then(|ct| ct.to_str().ok())
                .map(|ct| ct.contains("application/pdf"))
                .unwrap_or(false);

        let size = response
            .headers()
            .get("content-length")
            .and_then(|cl| cl.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());

        Ok((is_valid, size))
    }
}
