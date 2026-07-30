use anyhow::{anyhow, Result};
use log::debug;
use scraper::{Html, Selector};
use url::Url;

pub struct HtmlParser;

impl HtmlParser {
    pub fn extract_links(html_content: &str, base_url: &str) -> Result<Vec<String>> {
        let document = Html::parse_document(html_content);
        let link_selector = Selector::parse("a[href]")
            .map_err(|_| anyhow!("Failed to parse link selector"))?;

        let base = Url::parse(base_url)?;
        let mut links = Vec::new();

        for element in document.select(&link_selector) {
            if let Some(href) = element.value().attr("href") {
                match base.join(href) {
                    Ok(url) => {
                        let url_str = url.to_string();
                        if Self::is_same_domain(&url_str, base_url) {
                            links.push(url_str);
                        }
                    }
                    Err(_) => continue,
                }
            }
        }

        debug!("Extracted {} links from {}", links.len(), base_url);
        Ok(links)
    }

    pub fn extract_pdf_links(links: &[String]) -> Vec<String> {
        links
            .iter()
            .filter(|url| url.to_lowercase().ends_with(".pdf"))
            .cloned()
            .collect()
    }

    pub fn extract_title(html_content: &str) -> Option<String> {
        let document = Html::parse_document(html_content);
        let title_selector = Selector::parse("title").ok()?;

        document
            .select(&title_selector)
            .next()
            .map(|el| el.inner_html().trim().to_string())
            .filter(|t| !t.is_empty())
    }

    fn is_same_domain(url: &str, base_url: &str) -> bool {
        match (Url::parse(url), Url::parse(base_url)) {
            (Ok(url), Ok(base)) => {
                url.host_str() == base.host_str()
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_pdf_links() {
        let links = vec![
            "https://example.com/document.pdf".to_string(),
            "https://example.com/page.html".to_string(),
            "https://example.com/file.pdf".to_string(),
        ];

        let pdfs = HtmlParser::extract_pdf_links(&links);
        assert_eq!(pdfs.len(), 2);
        assert!(pdfs[0].ends_with(".pdf"));
    }

    #[test]
    fn test_extract_title() {
        let html = "<html><title>Test Page</title></html>";
        let title = HtmlParser::extract_title(html);
        assert_eq!(title, Some("Test Page".to_string()));
    }
}
