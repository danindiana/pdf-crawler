use rustc_hash::FxHashSet;
use scraper::Html;
use std::borrow::Cow;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use url::Url;

use crate::pdf::{has_pdf_anchor_hint, LINK_SELECTOR};
use crate::state::hash_url_normalized;
use crate::utils::{MAX_ANCHOR_ENTRIES, MAX_ANCHOR_TEXT_LEN};

const MAX_HTML_SIZE: usize = 10_000_000; // 10MB limit

/// Extracted link along with whether its anchor text hints at a PDF document.
#[derive(Debug, Clone)]
pub struct ExtractedLink {
    pub url: Url,
    pub has_pdf_hint: bool,
}

/// HTML link extraction utilities
pub struct LinkExtractor;

impl LinkExtractor {
    /// Pre-sanitize HTML to avoid parser panics with a zero-copy fast path.
    ///
    /// - Safely truncates at a valid UTF-8 char boundary <= `MAX_HTML_SIZE`.
    /// - Scans bytes first; if no control characters exist (true for >99.9% of
    ///   HTML pages), borrows the input directly with ZERO heap allocations.
    pub fn sanitize_html(html: &str) -> Cow<'_, str> {
        let truncated = if html.len() > MAX_HTML_SIZE {
            let mut end = MAX_HTML_SIZE;
            while end > 0 && !html.is_char_boundary(end) {
                end -= 1;
            }
            let candidate = &html[..end];
            if let Some(last_close) = candidate.rfind('>') {
                &html[..=last_close]
            } else {
                candidate
            }
        } else {
            html
        };

        let has_control = truncated
            .as_bytes()
            .iter()
            .any(|&b| (b < 0x20 && b != b'\n' && b != b'\r' && b != b'\t') || b == 0x7f);

        if !has_control {
            return Cow::Borrowed(truncated);
        }

        let mut cleaned = String::with_capacity(truncated.len());
        for c in truncated.chars() {
            if !c.is_control() || c == '\n' || c == '\r' || c == '\t' {
                cleaned.push(c);
            }
        }
        Cow::Owned(cleaned)
    }

    #[inline]
    fn should_skip_href(href: &str) -> bool {
        let trimmed = href.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return true;
        }
        let b = trimmed.as_bytes();
        (b.len() >= 11 && b[..11].eq_ignore_ascii_case(b"javascript:"))
            || (b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"mailto:"))
            || (b.len() >= 4 && b[..4].eq_ignore_ascii_case(b"tel:"))
            || (b.len() >= 5 && b[..5].eq_ignore_ascii_case(b"data:"))
            || (b.len() >= 5 && b[..5].eq_ignore_ascii_case(b"blob:"))
    }

    /// High-throughput link extraction that evaluates PDF anchor-text hints on the fly
    /// with ZERO per-anchor `String` allocations, local `href` deduplication, and
    /// URL fragment stripping.
    pub fn extract_links_with_hints(html: &str, base_url: &Url) -> Vec<ExtractedLink> {
        let sanitized = Self::sanitize_html(html);

        match catch_unwind(AssertUnwindSafe(|| {
            let document = Html::parse_document(&sanitized);
            let mut seen_hrefs: FxHashSet<&str> = FxHashSet::default();
            let mut seen_hashes: FxHashSet<u64> = FxHashSet::default();
            let mut links = Vec::with_capacity(64);

            for element in document.select(&LINK_SELECTOR) {
                let Some(raw_href) = element.value().attr("href") else {
                    continue;
                };
                let href = raw_href.trim();
                if Self::should_skip_href(href) || !seen_hrefs.insert(href) {
                    continue;
                }

                let Ok(mut link_url) = base_url.join(href) else {
                    continue;
                };
                if !matches!(link_url.scheme(), "http" | "https") {
                    continue;
                }

                // Strip `#fragment` so `/page#top` and `/page#footer` deduplicate cleanly
                if link_url.fragment().is_some() {
                    link_url.set_fragment(None);
                }

                let hash = hash_url_normalized(&link_url);
                if !seen_hashes.insert(hash) {
                    continue;
                }

                // Zero-allocation anchor text hint scan across text nodes
                let has_pdf_hint = element.text().any(has_pdf_anchor_hint);
                links.push(ExtractedLink {
                    url: link_url,
                    has_pdf_hint,
                });
            }

            links
        })) {
            Ok(links) => links,
            Err(_) => {
                eprintln!(
                    "Warning: HTML parsing panicked for {}, skipping link extraction",
                    base_url
                );
                Vec::new()
            }
        }
    }

    /// Backwards-compatible link extraction populating an optional shared `anchor_map`.
    ///
    /// Optimizations vs. legacy implementation:
    /// - Zero-copy `Cow` HTML sanitization (avoids copying multi-MB HTML).
    /// - Single `catch_unwind` around parse+select (instead of per-element).
    /// - Eliminates Rayon thread-pool dispatch overhead and `anchor_map.len()` shard-lock
    ///   storm (checks capacity budget once per page instead of on every link).
    /// - Local `FxHashSet<&str>` deduplication of `href` strings before `base_url.join()`.
    pub fn extract_from_html(
        html: &str,
        base_url: &Url,
        anchor_map: Arc<dashmap::DashMap<Url, String>>,
    ) -> Vec<Url> {
        let sanitized = Self::sanitize_html(html);

        // Check DashMap capacity once per page instead of locking all shards per link!
        let mut remaining_anchor_budget = MAX_ANCHOR_ENTRIES.saturating_sub(anchor_map.len());

        match catch_unwind(AssertUnwindSafe(|| {
            let document = Html::parse_document(&sanitized);
            let mut seen_hrefs: FxHashSet<&str> = FxHashSet::default();
            let mut seen_hashes: FxHashSet<u64> = FxHashSet::default();
            let mut links = Vec::with_capacity(64);
            let mut text_buf = String::with_capacity(MAX_ANCHOR_TEXT_LEN);

            for element in document.select(&LINK_SELECTOR) {
                let Some(raw_href) = element.value().attr("href") else {
                    continue;
                };
                let href = raw_href.trim();
                if Self::should_skip_href(href) || !seen_hrefs.insert(href) {
                    continue;
                }

                let Ok(mut link_url) = base_url.join(href) else {
                    continue;
                };
                if !matches!(link_url.scheme(), "http" | "https") {
                    continue;
                }

                if link_url.fragment().is_some() {
                    link_url.set_fragment(None);
                }

                let hash = hash_url_normalized(&link_url);
                if !seen_hashes.insert(hash) {
                    continue;
                }

                if remaining_anchor_budget > 0 {
                    text_buf.clear();
                    let mut char_count = 0usize;
                    for piece in element.text() {
                        for c in piece.chars() {
                            if char_count >= MAX_ANCHOR_TEXT_LEN {
                                break;
                            }
                            text_buf.push(c);
                            char_count += 1;
                        }
                        if char_count >= MAX_ANCHOR_TEXT_LEN {
                            break;
                        }
                    }
                    let trimmed = text_buf.trim();
                    if !trimmed.is_empty() {
                        anchor_map.insert(link_url.clone(), trimmed.to_string());
                        remaining_anchor_budget -= 1;
                    }
                }

                links.push(link_url);
            }

            links
        })) {
            Ok(links) => links,
            Err(_) => {
                eprintln!(
                    "Warning: HTML parsing panicked for {}, skipping link extraction",
                    base_url
                );
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_normal_html_parsing() {
        let html = r#"<html><body><a href="test.pdf">Download PDF</a></body></html>"#;
        let base = Url::parse("https://example.com/").unwrap();
        let anchor_map = Arc::new(dashmap::DashMap::new());

        let links = LinkExtractor::extract_from_html(html, &base, anchor_map);
        assert_eq!(links.len(), 1);
        assert!(links[0].as_str().contains("test.pdf"));
    }

    #[test]
    fn test_malformed_html_no_panic() {
        let malformed = "<div>".repeat(5000) + &"</div>".repeat(5000);
        let base = Url::parse("https://example.com/").unwrap();
        let anchor_map = Arc::new(dashmap::DashMap::new());

        let _ = LinkExtractor::extract_from_html(&malformed, &base, anchor_map);
    }

    #[test]
    fn test_html_with_null_bytes() {
        let html = "<html><body>\0<a href=\"test.pdf\">Link</a>\0</body></html>";
        let base = Url::parse("https://example.com/").unwrap();
        let anchor_map = Arc::new(dashmap::DashMap::new());

        let links = LinkExtractor::extract_from_html(html, &base, anchor_map);
        assert_eq!(links.len(), 1);
    }

    #[test]
    fn test_sanitize_html() {
        let html = "hello\0world\x01test";
        let sanitized = LinkExtractor::sanitize_html(html);
        assert!(!sanitized.contains('\0'));
        assert!(!sanitized.contains('\x01'));
        assert!(matches!(sanitized, Cow::Owned(_)));

        let clean = "<html><body>Hello\n\tWorld</body></html>";
        let clean_sanitized = LinkExtractor::sanitize_html(clean);
        assert!(matches!(clean_sanitized, Cow::Borrowed(_)));
    }

    #[test]
    fn test_fragment_dedup_and_hints() {
        let html = r#"
            <a href="/page/1#top">Top</a>
            <a href="/page/1#footer">Footer</a>
            <a href="/download?id=42">Download Annual Report</a>
            <a href="javascript:void(0)">Ignore</a>
        "#;
        let base = Url::parse("https://example.com/").unwrap();
        let links = LinkExtractor::extract_links_with_hints(html, &base);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].url.as_str(), "https://example.com/page/1");
        assert!(!links[0].has_pdf_hint);
        assert_eq!(links[1].url.as_str(), "https://example.com/download?id=42");
        assert!(links[1].has_pdf_hint);
    }
}
