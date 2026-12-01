use std::sync::Arc;
use std::time::{Duration, Instant};

use pdf_downloader_rs::crawler::PDFDetector;
use pdf_downloader_rs::download::download_pdf_with_validation;
use pdf_downloader_rs::pdf::PdfKind;
use pdf_downloader_rs::{CrawlerConfig, ParallelPDFCrawler};
use reqwest::header::HeaderValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

fn valid_pdf_bytes(tag: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Tag (");
    out.extend_from_slice(tag.as_bytes());
    out.extend_from_slice(b") >>\nendobj\nstartxref\n0\n%%EOF\n");
    out
}

async fn spawn_test_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => break,
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");

                    let (status, ct, body): (&str, &str, Vec<u8>) = match path {
                        "/" => (
                            "200 OK",
                            "text/html",
                            br#"<html><body>
                                <a href="/doc1.pdf">Doc 1</a>
                                <a href="/dynamic?id=42">Dynamic PDF</a>
                                <a href="/fake.pdf">Fake PDF (HTML)</a>
                                <a href="/sub#frag1">Sub 1</a>
                                <a href="/sub#frag2">Sub 2</a>
                                <a href="/logo.png">Logo</a>
                            </body></html>"#
                                .to_vec(),
                        ),
                        "/sub" => (
                            "200 OK",
                            "text/html",
                            br#"<html><body><a href="/doc2.pdf">Doc 2</a></body></html>"#.to_vec(),
                        ),
                        "/doc1.pdf" => ("200 OK", "application/pdf", valid_pdf_bytes("doc1")),
                        "/doc2.pdf" => ("200 OK", "application/pdf", valid_pdf_bytes("doc2")),
                        "/dynamic?id=42" => (
                            "200 OK",
                            "application/pdf",
                            valid_pdf_bytes("dynamic"),
                        ),
                        "/fake.pdf" => (
                            "200 OK",
                            "text/html",
                            b"<!DOCTYPE html><html><body>404 soft error</body></html>".to_vec(),
                        ),
                        "/truncated.pdf" => (
                            "200 OK",
                            "application/pdf",
                            b"%PDF-1.7\n1 0 obj\n<< /Incomplete true >>\n".to_vec(),
                        ),
                        "/huge_ignored_range" => {
                            // Ignores Range header and returns a 1MB 200 OK binary stream
                            ("200 OK", "application/octet-stream", vec![b'X'; 1024 * 1024])
                        }
                        _ => ("404 Not Found", "text/plain", b"not found".to_vec()),
                    };

                    let header = format!(
                        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        status,
                        ct,
                        body.len()
                    );
                    if socket.write_all(header.as_bytes()).await.is_err() {
                        break;
                    }
                    if socket.write_all(&body).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    (format!("http://{}", addr), handle)
}

#[tokio::test]
async fn test_recursive_crawl_discovers_static_and_dynamic_pdfs_and_exits_fast() {
    let (base_url, server_handle) = spawn_test_server().await;
    let tmp_dir = std::env::temp_dir().join(format!(
        "pdf_int_rec_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));

    let mut config = CrawlerConfig::default();
    config.download_directory = tmp_dir.to_string_lossy().to_string();
    config.host_rate_limit = 500;

    let crawler = ParallelPDFCrawler::new(config).await.unwrap();
    let start = Instant::now();
    let count = tokio::time::timeout(
        Duration::from_secs(5),
        crawler.crawl_and_download(&base_url, true, Some(3)),
    )
    .await
    .expect("recursive crawl should finish immediately without 90s idle stall")
    .unwrap();
    let elapsed = start.elapsed();

    assert!(elapsed < Duration::from_secs(3), "crawl took {:?}", elapsed);
    // doc1.pdf + doc2.pdf + dynamic?id=42 (fake.pdf rejected as HTML)
    assert_eq!(count, 3, "expected 3 valid PDFs downloaded");
    assert!(tmp_dir.join("doc1.pdf").exists());
    assert!(tmp_dir.join("doc2.pdf").exists());
    assert!(tmp_dir.join("dynamic.pdf").exists());
    assert!(!tmp_dir.join("fake.pdf").exists());

    server_handle.abort();
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
}

#[tokio::test]
async fn test_download_with_validation_accepts_valid_and_rejects_truncated() {
    let (base_url, server_handle) = spawn_test_server().await;
    let tmp_dir = std::env::temp_dir().join(format!(
        "pdf_int_val_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    tokio::fs::create_dir_all(&tmp_dir).await.unwrap();

    let client = Arc::new(reqwest::Client::new());

    // Valid PDF should succeed
    let good_url = Url::parse(&format!("{}/doc1.pdf", base_url)).unwrap();
    download_pdf_with_validation(
        tmp_dir.clone(),
        Arc::clone(&client),
        good_url,
        false,
        10 * 1024 * 1024,
        1024,
    )
    .await
    .unwrap();
    assert!(tmp_dir.join("doc1.pdf").exists());

    // Truncated PDF (missing %%EOF) should fail and leave no file
    let bad_url = Url::parse(&format!("{}/truncated.pdf", base_url)).unwrap();
    let res = download_pdf_with_validation(
        tmp_dir.clone(),
        Arc::clone(&client),
        bad_url,
        false,
        10 * 1024 * 1024,
        1024,
    )
    .await;
    assert!(res.is_err());
    assert!(!tmp_dir.join("truncated.pdf").exists());

    server_handle.abort();
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
}

#[tokio::test]
async fn test_probe_url_bounded_handles_ignored_range_without_full_download() {
    let (base_url, server_handle) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let url = Url::parse(&format!("{}/huge_ignored_range", base_url)).unwrap();

    let kind = PDFDetector::probe_url_bounded(
        &url,
        &client,
        HeaderValue::from_static("test-agent"),
        1024,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(kind, PdfKind::No);

    server_handle.abort();
}
