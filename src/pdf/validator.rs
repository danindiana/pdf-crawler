use anyhow::Result;
use std::path::Path;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};

use crate::pdf::contains_ascii_ci;

pub struct PDFValidator;

impl PDFValidator {
    /// Validate PDF magic bytes (`%PDF-X.Y` or `%PDF`) with zero allocations.
    #[inline]
    pub fn validate_header(data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }

        // Skip optional UTF-8 BOM or leading ASCII whitespace (some servers prepend whitespace)
        let slice = Self::skip_bom_and_ws(data);
        if slice.len() >= 8 && slice.starts_with(b"%PDF-") {
            return slice[5].is_ascii_digit()
                && slice[6] == b'.'
                && slice[7].is_ascii_digit();
        }

        slice.starts_with(b"%PDF")
    }

    /// Zero-allocation fast check whether initial bytes look like the start of a PDF.
    /// Bounds scanning to the first 1024 bytes (per PDF spec, `%PDF-` must appear within
    /// the first 1024 bytes of a valid PDF file).
    #[inline]
    pub fn is_likely_pdf_start(data: &[u8]) -> bool {
        if data.len() < 4 {
            return false;
        }

        let probe = &data[..data.len().min(1024)];

        if probe.starts_with(b"%PDF") {
            return true;
        }

        if probe.len() >= 10 && probe.windows(4).any(|w| w == b"%PDF") {
            return true;
        }

        contains_ascii_ci(probe, b"pdf")
            && (contains_ascii_ci(probe, b"obj")
                || contains_ascii_ci(probe, b"stream")
                || contains_ascii_ci(probe, b"catalog"))
    }

    /// Zero-allocation fast check whether initial bytes look like HTML or XML.
    /// Bounds scanning to the first 1024 bytes and performs ASCII case-insensitive checks
    /// without allocating UTF-8 or lowercased Strings.
    #[inline]
    pub fn is_likely_html_or_xml(data: &[u8]) -> bool {
        if data.len() < 5 {
            return false;
        }

        let probe = &data[..data.len().min(1024)];
        let trimmed = Self::skip_bom_and_ws(probe);

        if Self::starts_with_ascii_ci(trimmed, b"<!doctype")
            || Self::starts_with_ascii_ci(trimmed, b"<html")
            || Self::starts_with_ascii_ci(trimmed, b"<?xml")
        {
            return true;
        }

        // Fast-path reject binary PDFs before deeper tag scans
        if trimmed.starts_with(b"%PDF") {
            return false;
        }

        contains_ascii_ci(trimmed, b"<head>")
            || contains_ascii_ci(trimmed, b"<body>")
            || contains_ascii_ci(trimmed, b"<title>")
    }

    /// Check in-memory tail bytes for PDF `%%EOF` marker (avoids reopening file on disk).
    #[inline]
    pub fn has_eof_marker(tail: &[u8]) -> bool {
        tail.windows(5).any(|w| w == b"%%EOF")
    }

    #[inline]
    fn skip_bom_and_ws(mut data: &[u8]) -> &[u8] {
        if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
            data = &data[3..];
        }
        let start = data
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(data.len());
        &data[start..]
    }

    #[inline]
    fn starts_with_ascii_ci(haystack: &[u8], prefix: &[u8]) -> bool {
        haystack.len() >= prefix.len() && haystack[..prefix.len()].eq_ignore_ascii_case(prefix)
    }

    #[allow(dead_code)]
    fn validate_pdf_structure(content: &str) -> bool {
        let bytes = content.as_bytes();
        let has_version = bytes.starts_with(b"%PDF");
        let has_objects = contains_ascii_ci(bytes, b"obj") && contains_ascii_ci(bytes, b"endobj");
        let has_xref = contains_ascii_ci(bytes, b"xref") || contains_ascii_ci(bytes, b"xrefstm");
        let has_trailer =
            contains_ascii_ci(bytes, b"trailer") || contains_ascii_ci(bytes, b"/root");
        let has_startxref = contains_ascii_ci(bytes, b"startxref");
        let has_pdf_keywords = contains_ascii_ci(bytes, b"/catalog")
            || contains_ascii_ci(bytes, b"/pages")
            || contains_ascii_ci(bytes, b"/type")
            || contains_ascii_ci(bytes, b"/font");

        has_version
            && ((has_objects && (has_xref || has_trailer))
                || (has_startxref && has_pdf_keywords)
                || (has_xref && has_trailer))
    }

    pub async fn validate_complete_pdf(file_path: &Path) -> Result<bool> {
        let mut f = File::open(file_path).await?;
        let metadata = f.metadata().await?;
        let file_size = metadata.len();
        if file_size < 16 {
            return Ok(false);
        }

        // Validate header
        let mut head = [0u8; 64];
        let head_read = f.read(&mut head).await?;
        if !Self::validate_header(&head[..head_read]) {
            return Ok(false);
        }

        // Validate EOF marker
        Self::check_eof_marker(&mut f, file_size).await
    }

    async fn check_eof_marker(file: &mut File, file_size: u64) -> Result<bool> {
        let read_len = 1024u64.min(file_size) as usize;
        file.seek(SeekFrom::End(-(read_len as i64))).await?;
        let mut buf = [0u8; 1024];
        file.read_exact(&mut buf[..read_len]).await?;
        Ok(Self::has_eof_marker(&buf[..read_len]))
    }
}

#[cfg(test)]
mod tests {
    use super::PDFValidator;

    #[test]
    fn validates_pdf_headers_and_rejects_html() {
        assert!(PDFValidator::validate_header(b"%PDF-1.7\n1 0 obj"));
        assert!(PDFValidator::validate_header(b"  %PDF-2.0\n"));
        assert!(!PDFValidator::validate_header(b"<html><body>hello</body></html>"));

        assert!(PDFValidator::is_likely_html_or_xml(b"  <!DOCTYPE html><html>"));
        assert!(PDFValidator::is_likely_html_or_xml(b"\xEF\xBB\xBF<?xml version=\"1.0\"?>"));
        assert!(!PDFValidator::is_likely_html_or_xml(b"%PDF-1.7\n<head>in binary"));

        assert!(PDFValidator::is_likely_pdf_start(b"%PDF-1.4\n"));
        assert!(PDFValidator::is_likely_pdf_start(b"garbage%PDF-1.5\nmore"));
        assert!(!PDFValidator::is_likely_pdf_start(b"\x89PNG\r\n\x1a\n000000000"));
        assert!(PDFValidator::has_eof_marker(b"startxref\n123\n%%EOF\n"));
    }
}
