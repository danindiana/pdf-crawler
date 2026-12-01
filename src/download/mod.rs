use anyhow::{Context, Result};
use futures::StreamExt;
use reqwest::{header::*, Client, Response, StatusCode};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::fs::{self, File};
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter, SeekFrom};
use url::Url;

use crate::pdf::{is_definitely_non_pdf_content_type, PDFValidator};
use crate::utils::{get_safe_filename, get_safe_filename_from_url};

const WRITE_BUF_CAPACITY: usize = 256 * 1024; // 256KB buffered writes
const HEADER_SNIFF_LEN: usize = 1024;
const TAIL_RING_LEN: usize = 1024;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Fixed-capacity rolling tail buffer that tracks the last `TAIL_RING_LEN` bytes
/// written during streaming so `%%EOF` validation requires ZERO disk re-reads.
struct RollingTail {
    buf: [u8; TAIL_RING_LEN],
    len: usize,
}

impl RollingTail {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0u8; TAIL_RING_LEN],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() >= TAIL_RING_LEN {
            self.buf
                .copy_from_slice(&data[data.len() - TAIL_RING_LEN..]);
            self.len = TAIL_RING_LEN;
        } else {
            let total = self.len + data.len();
            if total <= TAIL_RING_LEN {
                self.buf[self.len..total].copy_from_slice(data);
                self.len = total;
            } else {
                let overflow = total - TAIL_RING_LEN;
                self.buf.copy_within(overflow..self.len, 0);
                let keep = self.len - overflow;
                self.buf[keep..keep + data.len()].copy_from_slice(data);
                self.len = TAIL_RING_LEN;
            }
        }
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Atomically move `temp_path` to `final_path` with cross-device fallback.
async fn finalize_temp_file(temp_path: &Path, final_path: &Path) -> Result<()> {
    if let Err(e) = fs::rename(temp_path, final_path).await {
        if e.kind() == std::io::ErrorKind::CrossesDevices {
            fs::copy(temp_path, final_path)
                .await
                .context("Failed to copy temp to final (cross-fs)")?;
            let _ = fs::remove_file(temp_path).await;
        } else {
            let _ = fs::remove_file(temp_path).await;
            return Err(anyhow::anyhow!("Failed to move temporary file: {}", e));
        }
    }
    Ok(())
}

/// Generate a collision-free temporary file path inside `download_dir`.
#[inline]
fn unique_temp_path(download_dir: &Path) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    download_dir.join(format!(".dl_{}_{}.part", std::process::id(), seq))
}

/// Stream an already-opened HTTP `Response` to disk as a validated PDF with 256KB
/// buffered writes, in-memory header validation, size limit enforcement, and atomic rename.
/// Used both by `download_pdf_fast` and when a crawl request discovers a PDF directly
/// (avoiding a second HTTP round-trip!).
pub async fn save_pdf_response(
    download_dir: &Path,
    url: &Url,
    response: Response,
    max_pdf_size_bytes: u64,
) -> Result<u64> {
    if let Some(ct) = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    {
        if is_definitely_non_pdf_content_type(ct) {
            return Err(anyhow::anyhow!("Non-PDF Content-Type: {}", ct));
        }
    }

    if let Some(expected_len) = response.content_length() {
        if expected_len > max_pdf_size_bytes {
            return Err(anyhow::anyhow!(
                "File too large (expected {} MB > {} MB)",
                expected_len / (1024 * 1024),
                max_pdf_size_bytes / (1024 * 1024)
            ));
        }
    }

    let final_name = get_safe_filename(url, response.headers());
    let final_path = download_dir.join(&final_name);

    // Non-blocking existence check
    if fs::try_exists(&final_path).await.unwrap_or(false) {
        return Ok(0);
    }

    let temp_path = unique_temp_path(download_dir);
    let file = File::create(&temp_path)
        .await
        .context("Failed to create temporary file")?;

    let mut out_file = BufWriter::with_capacity(WRITE_BUF_CAPACITY, file);
    let mut stream = response.bytes_stream();
    let mut total_bytes: u64 = 0;

    // Accumulate initial bytes to validate PDF header even if first TCP chunk is tiny
    let mut header_buf = Vec::with_capacity(HEADER_SNIFF_LEN);
    let mut header_checked = false;

    while let Some(chunk_res) = stream.next().await {
        let chunk = match chunk_res {
            Ok(c) => c,
            Err(e) => {
                drop(out_file);
                let _ = fs::remove_file(&temp_path).await;
                return Err(e).context("Failed to read PDF response chunk");
            }
        };

        if !header_checked {
            let need = HEADER_SNIFF_LEN.saturating_sub(header_buf.len());
            if need > 0 {
                let take = need.min(chunk.len());
                header_buf.extend_from_slice(&chunk[..take]);
            }
            if header_buf.len() >= 16 {
                if PDFValidator::is_likely_html_or_xml(&header_buf) {
                    drop(out_file);
                    let _ = fs::remove_file(&temp_path).await;
                    return Err(anyhow::anyhow!("Content appears to be HTML/XML, not PDF"));
                }
                if !PDFValidator::is_likely_pdf_start(&header_buf) {
                    drop(out_file);
                    let _ = fs::remove_file(&temp_path).await;
                    return Err(anyhow::anyhow!("Invalid PDF header"));
                }
                header_checked = true;
            }
        }

        total_bytes += chunk.len() as u64;
        if total_bytes > max_pdf_size_bytes {
            drop(out_file);
            let _ = fs::remove_file(&temp_path).await;
            return Err(anyhow::anyhow!(
                "File too large (>{} MB), aborting download",
                max_pdf_size_bytes / (1024 * 1024)
            ));
        }

        if let Err(e) = out_file.write_all(&chunk).await {
            drop(out_file);
            let _ = fs::remove_file(&temp_path).await;
            return Err(e).context("Failed to write PDF chunk");
        }
    }

    if !header_checked {
        if header_buf.len() < 8
            || PDFValidator::is_likely_html_or_xml(&header_buf)
            || !PDFValidator::is_likely_pdf_start(&header_buf)
        {
            drop(out_file);
            let _ = fs::remove_file(&temp_path).await;
            return Err(anyhow::anyhow!("Downloaded file too small or invalid PDF header"));
        }
    }

    out_file.flush().await.context("Failed to flush PDF file")?;
    drop(out_file);

    finalize_temp_file(&temp_path, &final_path).await?;
    println!("Downloaded: {} ({} bytes)", final_name, total_bytes);
    Ok(total_bytes)
}

/// High-throughput PDF download without redundant pre-GET HEAD requests or per-file `fsync`.
pub async fn download_pdf_fast(
    download_dir: &Path,
    client: &Client,
    url: &Url,
    user_agent: HeaderValue,
    max_pdf_size_bytes: u64,
) -> Result<u64> {
    // Fast pre-check using URL-derived filename to avoid network transfer if already present
    let url_filename = get_safe_filename_from_url(url);
    let url_filepath = download_dir.join(&url_filename);
    if fs::try_exists(&url_filepath).await.unwrap_or(false) {
        return Ok(0);
    }

    let response = client
        .get(url.as_str())
        .header(USER_AGENT, user_agent)
        .send()
        .await?
        .error_for_status()?;

    save_pdf_response(download_dir, url, response, max_pdf_size_bytes).await
}

/// Download a PDF with full validation (`%PDF` header + in-memory `%%EOF` tail check)
/// and resume capability — without a redundant pre-GET `HEAD` round-trip or blocking
/// filesystem syscalls on the async runtime.
pub async fn download_pdf_with_validation(
    download_dir: PathBuf,
    client: Arc<Client>,
    url: Url,
    resume: bool,
    max_pdf_size_bytes: u64,
    _header_probe_bytes: usize,
) -> Result<()> {
    let tentative_name = get_safe_filename_from_url(&url);
    let tentative_final_path = download_dir.join(&tentative_name);
    let final_exists = fs::try_exists(&tentative_final_path)
        .await
        .unwrap_or(false);

    // If not resuming and a valid file already exists at the URL-derived name, skip
    if final_exists && !resume {
        if PDFValidator::validate_complete_pdf(&tentative_final_path)
            .await
            .unwrap_or(false)
        {
            println!("File already exists and is valid: {}", tentative_name);
            return Ok(());
        } else {
            let _ = fs::remove_file(&tentative_final_path).await;
        }
    }

    // Determine starting byte when resuming
    let mut start_byte: u64 = 0;
    let mut resuming_into_final = false;
    let temp_path = unique_temp_path(&download_dir);

    let file_handle: File = if resume && final_exists {
        let mut existing = File::options()
            .read(true)
            .write(true)
            .open(&tentative_final_path)
            .await
            .context("Failed to open existing file for resume")?;
        start_byte = existing.metadata().await?.len();
        existing.seek(SeekFrom::End(0)).await?;
        resuming_into_final = true;
        existing
    } else {
        File::create(&temp_path)
            .await
            .context("Failed to create temporary file")?
    };

    let mut out_file = BufWriter::with_capacity(WRITE_BUF_CAPACITY, file_handle);

    let mut req = client.get(url.as_str());
    if start_byte > 0 {
        req = req.header(RANGE, format!("bytes={}-", start_byte));
    }

    let response = match req.send().await?.error_for_status() {
        Ok(resp) => resp,
        Err(err) if err.status() == Some(StatusCode::RANGE_NOT_SATISFIABLE) => {
            drop(out_file);
            resuming_into_final = false;
            start_byte = 0;
            let new_file = File::create(&temp_path)
                .await
                .context("Failed to create temporary file after 416")?;
            out_file = BufWriter::with_capacity(WRITE_BUF_CAPACITY, new_file);
            client.get(url.as_str()).send().await?.error_for_status()?
        }
        Err(err) => {
            drop(out_file);
            if !resuming_into_final {
                let _ = fs::remove_file(&temp_path).await;
            }
            return Err(err.into());
        }
    };

    // Derive final filename from GET response headers (no separate HEAD RTT needed)
    let final_name = if !resuming_into_final {
        get_safe_filename(&url, response.headers())
    } else {
        tentative_name
    };
    let final_path = download_dir.join(&final_name);

    // Reject obvious HTML on fresh downloads
    if start_byte == 0 {
        if let Some(ct) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            if is_definitely_non_pdf_content_type(ct) {
                drop(out_file);
                if !resuming_into_final {
                    let _ = fs::remove_file(&temp_path).await;
                }
                return Err(anyhow::anyhow!("Content is non-PDF ({}), not PDF", ct));
            }
        }
    }

    if let Some(expected) = response.content_length() {
        if start_byte + expected > max_pdf_size_bytes {
            drop(out_file);
            if !resuming_into_final {
                let _ = fs::remove_file(&temp_path).await;
            }
            return Err(anyhow::anyhow!(
                "File too large (>{} MB), aborting download",
                max_pdf_size_bytes / (1024 * 1024)
            ));
        }
    }

    let mut stream = response.bytes_stream();
    let mut total_bytes = start_byte;
    let mut header_buf = Vec::with_capacity(HEADER_SNIFF_LEN);
    let mut header_checked = start_byte > 0;
    let mut tail = RollingTail::new();

    while let Some(chunk_result) = stream.next().await {
        let chunk = match chunk_result {
            Ok(c) => c,
            Err(e) => {
                drop(out_file);
                if !resuming_into_final {
                    let _ = fs::remove_file(&temp_path).await;
                }
                return Err(e).context("Failed to read chunk");
            }
        };

        if !header_checked {
            let need = HEADER_SNIFF_LEN.saturating_sub(header_buf.len());
            if need > 0 {
                let take = need.min(chunk.len());
                header_buf.extend_from_slice(&chunk[..take]);
            }
            if header_buf.len() >= 16 {
                if PDFValidator::is_likely_html_or_xml(&header_buf) {
                    drop(out_file);
                    let _ = fs::remove_file(&temp_path).await;
                    return Err(anyhow::anyhow!(
                        "File appears to be HTML/XML, not PDF (first chunk)"
                    ));
                }
                if !PDFValidator::is_likely_pdf_start(&header_buf) {
                    drop(out_file);
                    let _ = fs::remove_file(&temp_path).await;
                    return Err(anyhow::anyhow!("Invalid PDF header (first chunk)"));
                }
                header_checked = true;
            }
        }

        tail.push(&chunk);
        out_file
            .write_all(&chunk)
            .await
            .context("Failed to write chunk")?;
        total_bytes += chunk.len() as u64;

        if total_bytes > max_pdf_size_bytes {
            drop(out_file);
            if !resuming_into_final {
                let _ = fs::remove_file(&temp_path).await;
            }
            return Err(anyhow::anyhow!(
                "File too large (>{} MB), aborting download",
                max_pdf_size_bytes / (1024 * 1024)
            ));
        }
    }

    out_file.flush().await.context("Failed to flush file")?;
    drop(out_file);

    // Validate header for tiny files & EOF marker in-memory (no disk re-open!)
    if !header_checked
        && (header_buf.len() < 8
            || PDFValidator::is_likely_html_or_xml(&header_buf)
            || !PDFValidator::is_likely_pdf_start(&header_buf))
    {
        if !resuming_into_final {
            let _ = fs::remove_file(&temp_path).await;
        }
        return Err(anyhow::anyhow!("Downloaded file failed PDF header validation"));
    }

    let eof_valid = if tail.as_slice().len() >= 5 {
        PDFValidator::has_eof_marker(tail.as_slice())
    } else {
        // Only fall back to disk read when a resumed download received < 5 new bytes
        let path_to_check = if resuming_into_final {
            final_path.as_path()
        } else {
            temp_path.as_path()
        };
        PDFValidator::validate_complete_pdf(path_to_check)
            .await
            .unwrap_or(false)
    };

    if !eof_valid {
        if !resuming_into_final {
            let _ = fs::remove_file(&temp_path).await;
        }
        return Err(anyhow::anyhow!("Downloaded file failed PDF validation"));
    }

    if !resuming_into_final {
        finalize_temp_file(&temp_path, &final_path).await?;
    }

    if resuming_into_final {
        println!("Resumed & validated: {}", final_name);
    } else {
        println!(
            "Downloaded and validated: {} ({} bytes)",
            final_name, total_bytes
        );
    }
    Ok(())
}
