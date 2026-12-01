use anyhow::Result;
use reqwest::header::{HeaderValue, CONTENT_DISPOSITION, CONTENT_TYPE, RANGE, USER_AGENT};
use reqwest::StatusCode;
use std::hash::BuildHasher;
use std::time::Duration;
use tokio::time::timeout;
use url::Url;

use crate::pdf::{
    has_pdf_anchor_hint, has_pdf_url_clue, is_definitely_non_pdf_asset,
    is_definitely_non_pdf_content_type, is_pdf_content_disposition, is_pdf_content_type,
    is_pdf_url_fast, PDFValidator, PdfKind,
};

/// PDF detection utilities
pub struct PDFDetector;

impl PDFDetector {
    /// Bounded Range-probe check that reads at most `header_probe_bytes` bytes from the
    /// response stream, short-circuiting immediately on definitive `Content-Type` or
    /// `Content-Disposition` headers.
    ///
    /// Unlike `resp.bytes().await`, this NEVER buffers a full `200 OK` body into memory
    /// when a server ignores the `Range` header.
    pub async fn probe_url_bounded(
        url: &Url,
        client: &reqwest::Client,
        user_agent: HeaderValue,
        header_probe_bytes: usize,
        probe_timeout: Duration,
    ) -> PdfKind {
        // 1. Zero-network fast URL checks
        if is_pdf_url_fast(url) {
            return PdfKind::Yes;
        }
        if is_definitely_non_pdf_asset(url) {
            return PdfKind::No;
        }

        // 2. Single bounded Range GET request (eliminates separate HEAD RTT)
        let probe_len = header_probe_bytes.clamp(64, 8192);
        let range = format!("bytes=0-{}", probe_len - 1);

        let mut resp = match timeout(
            probe_timeout,
            client
                .get(url.as_str())
                .header(RANGE, range)
                .header(USER_AGENT, user_agent)
                .send(),
        )
        .await
        {
            Ok(Ok(r)) if r.status().is_success() || r.status() == StatusCode::PARTIAL_CONTENT => r,
            _ => return PdfKind::No,
        };

        // 3. Inspect headers BEFORE touching the response body
        if let Some(ct) = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            if is_pdf_content_type(ct) {
                return PdfKind::Yes;
            }
            if is_definitely_non_pdf_content_type(ct) {
                return PdfKind::No;
            }
        }

        if let Some(cd) = resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
        {
            if is_pdf_content_disposition(cd) {
                return PdfKind::Yes;
            }
        }

        // 4. Stream ONLY up to `probe_len` bytes to verify `%PDF` magic bytes
        let mut buf = Vec::with_capacity(probe_len.min(1024));
        let read_result = timeout(probe_timeout, async {
            while buf.len() < probe_len {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        let take = (probe_len - buf.len()).min(chunk.len());
                        buf.extend_from_slice(&chunk[..take]);
                        if buf.len() >= 16 {
                            // Fast early exit as soon as we have enough header bytes
                            if PDFValidator::validate_header(&buf) {
                                return PdfKind::Yes;
                            }
                            if PDFValidator::is_likely_html_or_xml(&buf) {
                                return PdfKind::No;
                            }
                        }
                    }
                    _ => break,
                }
            }
            if PDFValidator::validate_header(&buf) {
                PdfKind::Yes
            } else {
                PdfKind::No
            }
        })
        .await;

        read_result.unwrap_or(PdfKind::No)
    }

    /// Check if URL is likely a PDF based on patterns, anchor text, and bounded probing.
    pub async fn is_pdf_optimized<S1, S2, S3>(
        url: &Url,
        client: &reqwest::Client,
        anchor_map: &dashmap::DashMap<Url, String, S1>,
        domain_blocklist: &dashmap::DashMap<String, (), S2>,
        domain_failures: &dashmap::DashMap<String, u32, S3>,
        header_probe_bytes: usize,
    ) -> Result<PdfKind>
    where
        S1: BuildHasher + Clone,
        S2: BuildHasher + Clone,
        S3: BuildHasher + Clone,
    {
        if let Some(domain) = url.domain() {
            if domain_blocklist.contains_key(domain) {
                return Ok(PdfKind::No);
            }
        }

        // 1. Zero-network fast URL pattern matching
        if is_pdf_url_fast(url) {
            return Ok(PdfKind::Yes);
        }

        // 2. Skip static non-PDF assets without any network traffic
        if is_definitely_non_pdf_asset(url) {
            return Ok(PdfKind::No);
        }

        // 3. URL clues & anchor text hints (no network request)
        if has_pdf_url_clue(url) {
            return Ok(PdfKind::Yes);
        }
        if let Some(text_ref) = anchor_map.get(url) {
            if has_pdf_anchor_hint(text_ref.value()) {
                return Ok(PdfKind::Yes);
            }
        }

        // 4. Skip probing for domains with repeated failures
        if let Some(domain) = url.domain() {
            if domain_failures.get(domain).is_some_and(|c| *c > 3) {
                return Ok(PdfKind::No);
            }
        }

        // 5. Single bounded Range probe (replaces HEAD + unbounded Range double-RTT)
        let ua = HeaderValue::from_static("Mozilla/5.0 (compatible; PDFCrawlerBot/1.0)");
        let kind = Self::probe_url_bounded(
            url,
            client,
            ua,
            header_probe_bytes,
            Duration::from_secs(3),
        )
        .await;

        Ok(kind)
    }
}
