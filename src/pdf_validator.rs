use anyhow::Result;

pub struct PDFValidator;

impl PDFValidator {
    pub fn is_valid_pdf_url(url: &str) -> bool {
        let url_lower = url.to_lowercase();
        url_lower.ends_with(".pdf") || url_lower.contains(".pdf?")
    }

    pub fn validate_pdf_header(data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }

        // PDF files start with %PDF
        data.starts_with(b"%PDF")
    }

    pub fn extract_pdf_info(url: &str, size_bytes: Option<u64>) -> Result<PDFInfo> {
        let title = Self::extract_title_from_url(url);

        Ok(PDFInfo {
            url: url.to_string(),
            title,
            size_bytes,
            is_valid: true,
        })
    }

    fn extract_title_from_url(url: &str) -> Option<String> {
        url.split('/')
            .last()
            .and_then(|filename| {
                let name = filename.strip_suffix(".pdf")?;
                if name.is_empty() {
                    None
                } else {
                    Some(
                        urlencoding::decode(name)
                            .ok()?
                            .replace('-', " ")
                            .replace('_', " "),
                    )
                }
            })
    }
}

#[derive(Debug, Clone)]
pub struct PDFInfo {
    pub url: String,
    pub title: Option<String>,
    pub size_bytes: Option<u64>,
    pub is_valid: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_valid_pdf_url() {
        assert!(PDFValidator::is_valid_pdf_url("https://example.com/doc.pdf"));
        assert!(PDFValidator::is_valid_pdf_url("https://example.com/file.pdf?v=1"));
        assert!(!PDFValidator::is_valid_pdf_url("https://example.com/page.html"));
    }

    #[test]
    fn test_validate_pdf_header() {
        let valid_pdf = b"%PDF-1.4";
        let invalid = b"Invalid";

        assert!(PDFValidator::validate_pdf_header(valid_pdf));
        assert!(!PDFValidator::validate_pdf_header(invalid));
    }

    #[test]
    fn test_extract_title() {
        let url = "https://example.com/my-document.pdf";
        let title = PDFValidator::extract_title_from_url(url);
        assert!(title.is_some());
        assert_eq!(title.unwrap(), "my document");
    }
}
