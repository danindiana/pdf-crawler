use once_cell::sync::Lazy;
use regex::Regex;
use scraper::Selector;
use std::collections::HashSet;
use url::Url;

pub mod validator;
pub use validator::PDFValidator;

/// Unified PDF detection result
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum PdfKind {
    Yes,
    No,
}

// --- Canonical Static Regular Expressions & MIME Types ---

pub static PDF_MIME_TYPES: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "application/pdf",
        "application/x-pdf",
        "application/acrobat",
        "applications/vnd.pdf",
        "text/pdf",
        "text/x-pdf",
    ]
    .into_iter()
    .collect()
});

pub static PDF_CLUE_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?i)(?:pdf|portable document|\.pdf[)"'\s])"#).unwrap());

pub static ANCHOR_TEXT_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?i)(?:download|pdf|document|paper|report|slides)"#).unwrap());

pub static EXTRA_PDF_MIME: Lazy<HashSet<&'static str>> = Lazy::new(|| {
    [
        "application/pdf",
        "application/x-pdf",
        "application/acrobat",
        "applications/vnd.pdf",
        "text/pdf",
        "text/x-pdf",
        "binary/pdf",
        "application/octet-stream",
    ]
    .into_iter()
    .collect()
});

pub static MAGIC_PDF: Lazy<Vec<&'static [u8]>> = Lazy::new(|| {
    vec![
        b"%PDF-1.0",
        b"%PDF-1.1",
        b"%PDF-1.2",
        b"%PDF-1.3",
        b"%PDF-1.4",
        b"%PDF-1.5",
        b"%PDF-1.6",
        b"%PDF-1.7",
        b"%PDF-2.0",
        b"%PDF",
    ]
});

pub static FILENAME_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"filename\*?=['"]?(?:UTF-\d['"]*)?([^"'\s;]+)"#).unwrap());

pub static DANGEROUS_CHARS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"[\\/*?:"<>|\x00-\x1f]"#).unwrap());

pub static PDF_URL_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    vec![
        Regex::new(r"(?i)\.pdf$").unwrap(),
        Regex::new(r"(?i)\.pdf\?").unwrap(),
        Regex::new(r"(?i)\.pdf#").unwrap(),
        Regex::new(r"(?i)/pdf/").unwrap(),
    ]
});

pub static LINK_SELECTOR: Lazy<Selector> = Lazy::new(|| Selector::parse("a[href]").unwrap());

pub const MAX_ANCHOR_TEXT_LEN: usize = 200;
pub const MAX_ANCHOR_ENTRIES: usize = 200_000;

/// Zero-allocation ASCII case-insensitive substring search.
#[inline]
pub fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let first_lower = needle[0].to_ascii_lowercase();
    let first_upper = needle[0].to_ascii_uppercase();
    let end = haystack.len() - needle.len();
    for i in 0..=end {
        let b = haystack[i];
        if (b == first_lower || b == first_upper)
            && haystack[i..i + needle.len()].eq_ignore_ascii_case(needle)
        {
            return true;
        }
    }
    false
}

/// Zero-allocation fast URL check for obvious PDF URLs (`.pdf` suffix, `/pdf/` segment,
/// or `.pdf` in query string). Replaces running 4 separate regexes per URL.
#[inline]
pub fn is_pdf_url_fast(url: &Url) -> bool {
    let path = url.path().as_bytes();
    if path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(b".pdf") {
        return true;
    }
    if contains_ascii_ci(path, b"/pdf/") {
        return true;
    }
    if let Some(query) = url.query() {
        let qb = query.as_bytes();
        if contains_ascii_ci(qb, b".pdf")
            || contains_ascii_ci(qb, b"format=pdf")
            || contains_ascii_ci(qb, b"type=pdf")
        {
            return true;
        }
    }
    false
}

/// Zero-allocation check for PDF hints in the full URL (query/path).
#[inline]
pub fn has_pdf_url_clue(url: &Url) -> bool {
    let s = url.as_str().as_bytes();
    contains_ascii_ci(s, b"pdf") || contains_ascii_ci(s, b"portable document")
}

/// Zero-allocation check for PDF hints in anchor text.
#[inline]
pub fn has_pdf_anchor_hint(text: &str) -> bool {
    let b = text.as_bytes();
    contains_ascii_ci(b, b"pdf")
        || contains_ascii_ci(b, b"download")
        || contains_ascii_ci(b, b"document")
        || contains_ascii_ci(b, b"paper")
        || contains_ascii_ci(b, b"report")
        || contains_ascii_ci(b, b"slides")
}

/// Fast extension filter for static assets that are never PDFs and never HTML pages to crawl.
/// Dynamic script extensions (`.php`, `.asp`, `.aspx`, `.jsp`, `.cgi`, etc.) and extensionless
/// paths return `false` so they are still handled normally.
#[inline]
pub fn is_definitely_non_pdf_asset(url: &Url) -> bool {
    // If query mentions pdf explicitly, never skip
    if let Some(q) = url.query() {
        if contains_ascii_ci(q.as_bytes(), b"pdf") {
            return false;
        }
    }

    let path = url.path();
    let last_segment = match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    };
    let ext = match last_segment.rfind('.') {
        Some(idx) if idx + 1 < last_segment.len() => &last_segment[idx + 1..],
        _ => return false,
    };

    if ext.len() > 5 {
        return false;
    }

    let mut lower = [0u8; 5];
    for (i, &b) in ext.as_bytes().iter().enumerate() {
        lower[i] = b.to_ascii_lowercase();
    }
    matches!(
        &lower[..ext.len()],
        b"png"
            | b"jpg"
            | b"jpeg"
            | b"gif"
            | b"webp"
            | b"svg"
            | b"ico"
            | b"bmp"
            | b"tiff"
            | b"tif"
            | b"avif"
            | b"css"
            | b"js"
            | b"mjs"
            | b"cjs"
            | b"map"
            | b"woff"
            | b"woff2"
            | b"ttf"
            | b"otf"
            | b"eot"
            | b"mp4"
            | b"mp3"
            | b"wav"
            | b"ogg"
            | b"webm"
            | b"avi"
            | b"mov"
            | b"mkv"
            | b"m4a"
            | b"flac"
            | b"zip"
            | b"tar"
            | b"gz"
            | b"bz2"
            | b"xz"
            | b"7z"
            | b"rar"
            | b"xml"
            | b"rss"
            | b"atom"
            | b"json"
            | b"csv"
            | b"txt"
            | b"doc"
            | b"docx"
            | b"xls"
            | b"xlsx"
            | b"ppt"
            | b"pptx"
            | b"odt"
            | b"ods"
            | b"odp"
            | b"exe"
            | b"dmg"
            | b"pkg"
            | b"deb"
            | b"rpm"
            | b"apk"
            | b"iso"
    )
}

/// Fast zero-allocation check whether a Content-Type header represents a PDF.
#[inline]
pub fn is_pdf_content_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim();
    essence.eq_ignore_ascii_case("application/pdf")
        || essence.eq_ignore_ascii_case("application/x-pdf")
        || essence.eq_ignore_ascii_case("application/acrobat")
        || essence.eq_ignore_ascii_case("applications/vnd.pdf")
        || essence.eq_ignore_ascii_case("text/pdf")
        || essence.eq_ignore_ascii_case("text/x-pdf")
        || essence.eq_ignore_ascii_case("binary/pdf")
}

/// Fast zero-allocation check whether a Content-Type header is definitively non-PDF
/// (so probing can immediately abort without reading response body bytes).
#[inline]
pub fn is_definitely_non_pdf_content_type(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim();
    if essence.is_empty() || contains_ascii_ci(essence.as_bytes(), b"pdf") {
        return false;
    }
    let eb = essence.as_bytes();
    (eb.len() >= 9 && eb[..9].eq_ignore_ascii_case(b"text/html"))
        || (eb.len() >= 8 && eb[..8].eq_ignore_ascii_case(b"text/css"))
        || (eb.len() >= 10 && eb[..10].eq_ignore_ascii_case(b"text/plain"))
        || (eb.len() >= 8 && eb[..8].eq_ignore_ascii_case(b"text/xml"))
        || (eb.len() >= 15 && eb[..15].eq_ignore_ascii_case(b"text/javascript"))
        || (eb.len() >= 6 && eb[..6].eq_ignore_ascii_case(b"image/"))
        || (eb.len() >= 5 && eb[..5].eq_ignore_ascii_case(b"font/"))
        || (eb.len() >= 6 && eb[..6].eq_ignore_ascii_case(b"audio/"))
        || (eb.len() >= 6 && eb[..6].eq_ignore_ascii_case(b"video/"))
        || essence.eq_ignore_ascii_case("application/javascript")
        || essence.eq_ignore_ascii_case("application/x-javascript")
        || essence.eq_ignore_ascii_case("application/json")
        || essence.eq_ignore_ascii_case("application/xml")
        || essence.eq_ignore_ascii_case("application/xhtml+xml")
}

/// Fast zero-allocation check whether a Content-Disposition header advertises a `.pdf` filename.
#[inline]
pub fn is_pdf_content_disposition(disposition: &str) -> bool {
    let b = disposition.as_bytes();
    contains_ascii_ci(b, b".pdf")
        || (contains_ascii_ci(b, b"filename") && contains_ascii_ci(b, b"pdf"))
}
