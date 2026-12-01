use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dashmap::DashMap;
use pdf_downloader_rs::crawler::LinkExtractor;
use pdf_downloader_rs::utils::sanitize_filename;
use pdf_downloader_rs::{CrawlerConfig, PDFValidator, PackedCounters, ParallelPDFCrawler};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

fn generate_sample_html(num_links: usize) -> String {
    let mut html = String::with_capacity(num_links * 180 + 4096);
    html.push_str("<!DOCTYPE html><html><head><title>Bench Page</title></head><body>\n");
    // Repeat common nav links (very realistic for real websites)
    for _ in 0..5 {
        html.push_str(
            r#"<nav>
                <a href="/">Home</a>
                <a href="/about">About</a>
                <a href="/contact#form">Contact</a>
                <a href="javascript:void(0)">Menu</a>
                <a href="mailto:info@example.com">Email</a>
                <a href="\#top">Top</a>
            </nav>"#,
        );
    }
    for i in 0..num_links {
        match i % 5 {
            0 => html.push_str(&format!(
                "<p>Lorem ipsum dolor sit amet <a href=\"/docs/report_{}.pdf\">Download Annual Report {} (PDF)</a></p>\n",
                i / 5, i
            )),
            1 => html.push_str(&format!(
                "<div class=\"item\"><a href=\"/articles/page_{}#section-{}\">Read Article {}</a></div>\n",
                i % 40, i, i
            )),
            2 => html.push_str(&format!(
                "<a href=\"/assets/img_{}.png\"><img src=\"/assets/img_{}.png\"/></a>\n",
                i, i
            )),
            3 => html.push_str(&format!(
                "<a href=\"/docs/report_{}.pdf\">Duplicate Report Link</a>\n",
                (i / 5) % 10
            )),
            _ => html.push_str(&format!(
                "<a href=\"https://example.com/section/item_{}?ref=nav\">External/Absolute Item {}</a>\n",
                i, i
            )),
        }
    }
    html.push_str("</body></html>");
    html
}

fn generate_mock_pdf(size_bytes: usize) -> Vec<u8> {
    let header = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n";
    let footer = b"\nxref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 /Root 1 0 R >>\nstartxref\n50\n%%EOF\n";
    let mut data = Vec::with_capacity(size_bytes.max(header.len() + footer.len()));
    data.extend_from_slice(header);
    let body_len = size_bytes.saturating_sub(header.len() + footer.len());
    data.resize(header.len() + body_len, b'A');
    data.extend_from_slice(footer);
    data
}

struct MockServerStats {
    total_requests: AtomicUsize,
    range_requests: AtomicUsize,
    head_requests: AtomicUsize,
    pdf_downloads: AtomicUsize,
    bytes_sent: AtomicUsize,
}

async fn start_mock_site(
    num_pages: usize,
    pdfs_per_page: usize,
    assets_per_page: usize,
    pdf_size_bytes: usize,
) -> (String, Arc<MockServerStats>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = Arc::new(MockServerStats {
        total_requests: AtomicUsize::new(0),
        range_requests: AtomicUsize::new(0),
        head_requests: AtomicUsize::new(0),
        pdf_downloads: AtomicUsize::new(0),
        bytes_sent: AtomicUsize::new(0),
    });
    let pdf_payload = Arc::new(generate_mock_pdf(pdf_size_bytes));
    let dummy_asset = Arc::new(vec![0x89u8; 32 * 1024]); // 32KB fake PNG
    let padding_html = "<!-- padding content for realistic HTML page size -->".repeat(120);

    // Pre-build pages
    let mut pages = Vec::with_capacity(num_pages);
    for p in 0..num_pages {
        let mut body = String::from("<!DOCTYPE html><html><body><h1>Page ");
        body.push_str(&p.to_string());
        body.push_str("</h1>");
        // Links to next pages (with duplicate fragments!)
        if p + 1 < num_pages {
            body.push_str(&format!("<a href=\"/page/{}\">Next</a>", p + 1));
            body.push_str(&format!("<a href=\"/page/{}#top\">Next Top</a>", p + 1));
            body.push_str(&format!("<a href=\"/page/{}#footer\">Next Footer</a>", p + 1));
        }
        if p + 2 < num_pages {
            body.push_str(&format!("<a href=\"/page/{}\">Skip</a>", p + 2));
        }
        // Links to PDFs
        for k in 0..pdfs_per_page {
            let pdf_id = p * pdfs_per_page + k;
            body.push_str(&format!(
                "<a href=\"/files/doc_{}.pdf\">Download PDF {}</a>",
                pdf_id, pdf_id
            ));
        }
        // Links to non-PDF static assets
        for a in 0..assets_per_page {
            body.push_str(&format!(
                "<a href=\"/static/image_{}_{}.png\">Image</a>",
                p, a
            ));
            body.push_str(&format!(
                "<a href=\"/static/style_{}_{}.css\">Style</a>",
                p, a
            ));
        }
        body.push_str(&padding_html);
        body.push_str("</body></html>");
        pages.push(body);
    }
    let pages = Arc::new(pages);

    let stats_clone = Arc::clone(&stats);
    let handle = tokio::spawn(async move {
        loop {
            let (mut socket, _) = match listener.accept().await {
                Ok(pair) => pair,
                Err(_) => break,
            };
            let stats = Arc::clone(&stats_clone);
            let pages = Arc::clone(&pages);
            let pdf_payload = Arc::clone(&pdf_payload);
            let dummy_asset = Arc::clone(&dummy_asset);

            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    let has_range = req.lines().any(|l| {
                        l.len() >= 6 && l[..6].eq_ignore_ascii_case("range:")
                    });

                    stats.total_requests.fetch_add(1, Ordering::Relaxed);
                    if has_range {
                        stats.range_requests.fetch_add(1, Ordering::Relaxed);
                    }
                    if method == "HEAD" {
                        stats.head_requests.fetch_add(1, Ordering::Relaxed);
                    }

                    let (status, content_type, body): (&str, &str, &[u8]) =
                        if path == "/" || path == "/page/0" {
                            ("200 OK", "text/html; charset=utf-8", pages[0].as_bytes())
                        } else if let Some(rest) = path.strip_prefix("/page/") {
                            let idx: usize = rest
                                .split(['?', '#'])
                                .next()
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            if idx < pages.len() {
                                ("200 OK", "text/html; charset=utf-8", pages[idx].as_bytes())
                            } else {
                                ("404 Not Found", "text/plain", b"not found")
                            }
                        } else if path.starts_with("/files/") && path.ends_with(".pdf") {
                            if !has_range && method == "GET" {
                                stats.pdf_downloads.fetch_add(1, Ordering::Relaxed);
                            }
                            ("200 OK", "application/pdf", pdf_payload.as_slice())
                        } else if path.ends_with(".png") {
                            ("200 OK", "image/png", dummy_asset.as_slice())
                        } else if path.ends_with(".css") {
                            ("200 OK", "text/css", b"body { color: #000; }")
                        } else {
                            ("404 Not Found", "text/plain", b"not found")
                        };

                    // Simulate realistic server behavior: ignore Range header on dynamic HTML/assets (returns 200 OK!)
                    let resp_body = if method == "HEAD" { &[][..] } else { body };
                    let header = format!(
                        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                        status,
                        content_type,
                        body.len()
                    );
                    stats
                        .bytes_sent
                        .fetch_add(header.len() + resp_body.len(), Ordering::Relaxed);
                    if socket.write_all(header.as_bytes()).await.is_err() {
                        break;
                    }
                    if !resp_body.is_empty() && socket.write_all(resp_body).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    (format!("http://{}", addr), stats, handle)
}

#[test]
#[ignore]
fn bench_microbenchmarks() {
    println!("\n================ MICROBENCHMARKS ================");

    // 1. HTML link extraction
    let html_500 = generate_sample_html(500);
    let base = Url::parse("https://example.com/root/index.html").unwrap();
    let iters = 100;
    let start = Instant::now();
    let mut total_links = 0usize;
    for _ in 0..iters {
        let anchor_map = Arc::new(DashMap::new());
        let links = LinkExtractor::extract_from_html(black_box(&html_500), &base, anchor_map);
        total_links += links.len();
    }
    let elapsed = start.elapsed();
    println!(
        "1. LinkExtractor::extract_from_html (500 links, {}KB x {} iters): {:.2?} ({:.2} ms/page, {} links)",
        html_500.len() / 1024,
        iters,
        elapsed,
        elapsed.as_secs_f64() * 1000.0 / iters as f64,
        total_links / iters
    );

    // 2. PDFValidator::is_likely_html_or_xml & is_likely_pdf_start on 32KB chunks
    let pdf_chunk = generate_mock_pdf(32 * 1024);
    let html_chunk = html_500.as_bytes()[..32 * 1024].to_vec();
    let non_pdf_binary = vec![0x42u8; 32 * 1024];
    let v_iters = 10_000;
    let start = Instant::now();
    let mut acc = 0usize;
    for _ in 0..v_iters {
        if PDFValidator::is_likely_html_or_xml(black_box(&pdf_chunk)) {
            acc += 1;
        }
        if PDFValidator::is_likely_html_or_xml(black_box(&html_chunk)) {
            acc += 1;
        }
        if PDFValidator::is_likely_pdf_start(black_box(&non_pdf_binary)) {
            acc += 1;
        }
        if PDFValidator::is_likely_pdf_start(black_box(&pdf_chunk)) {
            acc += 1;
        }
    }
    let elapsed = start.elapsed();
    println!(
        "2. PDFValidator (4 checks x 32KB x {} iters, acc={}): {:.2?} ({:.2} us/iter)",
        v_iters,
        acc,
        elapsed,
        elapsed.as_secs_f64() * 1_000_000.0 / v_iters as f64
    );

    // 3. sanitize_filename
    let names = [
        "20261001.131133~UGC_Public_Self_Disclosure_Sep_26.pdf",
        "Report%20Final%20(2026)%3A%20Summary%2FPart1.PDF",
        "   ...weird:file*name?with<bad>chars|here...  ",
        "normal_document_without_extension",
    ];
    let s_iters = 50_000;
    let start = Instant::now();
    let mut len_sum = 0usize;
    for _ in 0..s_iters {
        for n in &names {
            len_sum += sanitize_filename(black_box(n)).len();
        }
    }
    let elapsed = start.elapsed();
    println!(
        "3. sanitize_filename ({} calls, sum={}): {:.2?} ({:.2} ns/call)",
        s_iters * names.len(),
        len_sum,
        elapsed,
        elapsed.as_secs_f64() * 1e9 / (s_iters * names.len()) as f64
    );

    // 4. PackedCounters multi-threaded contention
    let counters = Arc::new(PackedCounters::new());
    let threads = 4;
    let ops_per_thread = 10_000; // keep < 65535/4 so old 16-bit counter doesn't overflow in baseline!
    let start = Instant::now();
    let handles: Vec<_> = (0..threads)
        .map(|_| {
            let c = Arc::clone(&counters);
            std::thread::spawn(move || {
                for _ in 0..ops_per_thread {
                    c.inc_downloaded();
                    c.inc_queued();
                    c.dec_queued();
                    c.inc_cache_hits();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let elapsed = start.elapsed();
    let counts = counters.get_counts();
    println!(
        "4. PackedCounters ({} threads x {}x4 ops, counts={:?}): {:.2?}",
        threads, ops_per_thread, counts, elapsed
    );
}

#[tokio::test]
#[ignore]
async fn bench_e2e_single_page_crawl() {
    println!("\n================ E2E SINGLE-PAGE BENCHMARK ================");
    let (base_url, stats, server_handle) = start_mock_site(1, 20, 40, 128 * 1024).await;
    let tmp_dir = std::env::temp_dir().join(format!(
        "pdf_bench_single_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));

    let mut config = CrawlerConfig::default();
    config.download_directory = tmp_dir.to_string_lossy().to_string();
    config.host_rate_limit = 500;
    config.concurrent_downloads = 16;
    config.concurrent_checks = 64;

    let crawler = ParallelPDFCrawler::new(config).await.unwrap();
    let start = Instant::now();
    let count = crawler.crawl_and_download(&base_url, false, None).await.unwrap();
    let elapsed = start.elapsed();

    println!(
        "Single-page crawl: downloaded={} PDFs in {:.2?} ({:.2} PDFs/sec)",
        count,
        elapsed,
        count as f64 / elapsed.as_secs_f64().max(1e-6)
    );
    println!(
        "Server stats: total_reqs={}, range_reqs={}, head_reqs={}, pdf_downloads={}, bytes_sent={:.2} MB",
        stats.total_requests.load(Ordering::Relaxed),
        stats.range_requests.load(Ordering::Relaxed),
        stats.head_requests.load(Ordering::Relaxed),
        stats.pdf_downloads.load(Ordering::Relaxed),
        stats.bytes_sent.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0)
    );

    server_handle.abort();
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
}

#[tokio::test]
#[ignore]
async fn bench_e2e_recursive_crawl() {
    println!("\n================ E2E RECURSIVE BENCHMARK ================");
    // 10 pages, 2 PDFs per page (20 PDFs total), 5 asset pairs (10 assets) per page, 64KB PDFs
    let (base_url, stats, server_handle) = start_mock_site(10, 2, 5, 64 * 1024).await;
    let tmp_dir = std::env::temp_dir().join(format!(
        "pdf_bench_rec_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));

    let mut config = CrawlerConfig::default();
    config.download_directory = tmp_dir.to_string_lossy().to_string();
    config.host_rate_limit = 500;
    config.concurrent_crawls = 20;
    config.concurrent_downloads = 16;
    config.concurrent_checks = 64;

    let crawler = ParallelPDFCrawler::new(config).await.unwrap();
    let start = Instant::now();
    // Cap at 105s so baseline (which stalls ~90s) completes and gives exact timing
    let res = tokio::time::timeout(
        Duration::from_secs(105),
        crawler.crawl_and_download(&base_url, true, Some(12)),
    )
    .await;
    let elapsed = start.elapsed();

    match res {
        Ok(Ok(count)) => {
            println!(
                "Recursive crawl: downloaded={} PDFs in {:.2?} ({:.2} PDFs/sec)",
                count,
                elapsed,
                count as f64 / elapsed.as_secs_f64().max(1e-6)
            );
        }
        Ok(Err(e)) => println!("Recursive crawl failed in {:.2?}: {}", elapsed, e),
        Err(_) => println!("Recursive crawl TIMED OUT after {:.2?}", elapsed),
    }
    println!(
        "Server stats: total_reqs={}, range_reqs={}, head_reqs={}, pdf_downloads={}, bytes_sent={:.2} MB",
        stats.total_requests.load(Ordering::Relaxed),
        stats.range_requests.load(Ordering::Relaxed),
        stats.head_requests.load(Ordering::Relaxed),
        stats.pdf_downloads.load(Ordering::Relaxed),
        stats.bytes_sent.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0)
    );

    server_handle.abort();
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
}
