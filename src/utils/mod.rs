pub mod patterns;
pub mod user_agent;

use reqwest::header::{HeaderMap, CONTENT_DISPOSITION};
use std::borrow::Cow;
use std::path::Path;
use url::Url;

use crate::pdf::FILENAME_REGEX;

// Backwards-compatible re-exports: these anchor constants are canonical in `pdf`.
pub use crate::pdf::MAX_ANCHOR_ENTRIES;
pub use crate::pdf::MAX_ANCHOR_TEXT_LEN;

/// Get safe filename from URL and HTTP response headers.
pub fn get_safe_filename(url: &Url, headers: &HeaderMap) -> String {
    if let Some(disposition) = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(caps) = FILENAME_REGEX.captures(disposition) {
            if let Some(name) = caps.get(1) {
                return sanitize_filename(name.as_str());
            }
        }
    }

    get_safe_filename_from_url(url)
}

/// Extract a sanitized filename directly from the URL path without headers.
#[inline]
pub fn get_safe_filename_from_url(url: &Url) -> String {
    let filename = Path::new(url.path())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("document.pdf");

    sanitize_filename(filename)
}

#[inline]
fn is_dangerous_filename_char(c: char) -> bool {
    matches!(
        c,
        '\\' | '/' | '*' | '?' | ':' | '"' | '<' | '>' | '|' | '\x00'..='\x1f'
    )
}

/// Sanitize filename for safe filesystem usage in a single allocation pass
/// without regex engine overhead or extra `.to_lowercase()` allocations.
pub fn sanitize_filename(filename: &str) -> String {
    // Fast path: skip percent-decoding scan when no '%' is present.
    let decoded: Cow<'_, str> = if filename.as_bytes().contains(&b'%') {
        urlencoding::decode(filename).unwrap_or(Cow::Borrowed(filename))
    } else {
        Cow::Borrowed(filename)
    };

    // Trim leading/trailing dots and whitespace on the raw decoded slice first
    // (note: dangerous chars replaced with '_' are neither '.' nor whitespace,
    // except control whitespace like '\t'/'\n'/'\r' which trim_matches handles).
    let trimmed = decoded.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        return "document.pdf".to_string();
    }

    let mut result = String::with_capacity(trimmed.len().min(200) + 4);
    for c in trimmed.chars().take(200) {
        if is_dangerous_filename_char(c) {
            result.push('_');
        } else {
            result.push(c);
        }
    }

    // Trim any trailing dots exposed by truncation at 200 chars
    while result.ends_with('.') || result.ends_with(' ') {
        result.pop();
    }

    if result.is_empty() {
        result.push_str("document.pdf");
    } else {
        let bytes = result.as_bytes();
        let has_pdf_ext = bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".pdf");
        if !has_pdf_ext {
            result.push_str(".pdf");
        }
    }

    result
}

/// Read user input with prompt without blocking the Tokio async runtime worker thread.
pub async fn read_user_input(prompt: &str) -> anyhow::Result<String> {
    let prompt_owned = prompt.to_string();
    tokio::task::spawn_blocking(move || {
        use std::io::{self, Write};

        print!("{}", prompt_owned);
        io::stdout().flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        Ok(input.trim().to_string())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::sanitize_filename;

    #[test]
    fn sanitize_filename_cases() {
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("report.PDF"), "report.PDF");
        assert_eq!(sanitize_filename("my%20file%3A1.pdf"), "my file_1.pdf");
        assert_eq!(sanitize_filename("   ...bad:name*?.  "), "bad_name__.pdf");
        assert_eq!(sanitize_filename("...   "), "document.pdf");
        assert_eq!(sanitize_filename("no_ext"), "no_ext.pdf");
    }
}
