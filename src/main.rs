mod crawler;
mod http_client;
mod html_parser;
mod models;
mod pdf_validator;

use anyhow::{anyhow, Result};
use crawler::Crawler;
use log::info;
use models::CrawlerConfig;
use std::env;
use std::fs;

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();

    info!("PDF Crawler initialized with Rust 1.85+");
    println!("🕷️  PDF Crawler - High-performance async PDF discovery");
    println!("📊 Async runtime: Tokio (1.x)");
    println!("🔗 HTTP client: Reqwest (0.13)");
    println!("📝 Serialization: Serde (1.0)\n");

    let args: Vec<String> = env::args().collect();

    if args.len() < 2 {
        print_usage(&args[0]);
        return Err(anyhow!("URL argument required"));
    }

    let url = &args[1];
    let max_depth = args
        .get(2)
        .and_then(|d| d.parse::<usize>().ok())
        .unwrap_or(3);
    let verify = !args.contains(&"--no-verify".to_string());

    let config = CrawlerConfig {
        start_url: url.to_string(),
        max_depth,
        verify_pdfs: verify,
        concurrent_requests: 5,
        timeout_secs: 30,
        user_agent: "pdf-crawler-ws/0.1.0 (https://github.com/danindiana/pdf-crawler)"
            .to_string(),
    };

    println!("Configuration:");
    println!("  Start URL: {}", config.start_url);
    println!("  Max Depth: {}", config.max_depth);
    println!("  Verify PDFs: {}", config.verify_pdfs);
    println!("  Timeout: {}s\n", config.timeout_secs);

    let crawler = Crawler::new(config).await?;
    let result = crawler.crawl().await?;

    println!("\n═══════════════════════════════════════════════");
    println!("CRAWL RESULTS");
    println!("═══════════════════════════════════════════════\n");
    println!("Pages Crawled: {}", result.metadata.total_pages_crawled);
    println!("PDFs Found: {}", result.metadata.total_pdfs_found);
    println!("Verified PDFs: {}", result.metadata.verified_pdfs);
    println!("Failed Verifications: {}", result.metadata.failed_verifications);

    if !result.pdfs.is_empty() {
        println!("\n📄 PDF Documents Discovered:\n");
        for (idx, pdf) in result.pdfs.iter().enumerate() {
            println!("{}. {}", idx + 1, pdf.url);
            if let Some(title) = &pdf.title {
                println!("   Title: {}", title);
            }
            if let Some(size) = pdf.size_bytes {
                println!("   Size: {} bytes", size);
            }
            if !pdf.verified {
                if let Some(error) = &pdf.error {
                    println!("   Status: ❌ Error - {}", error);
                } else {
                    println!("   Status: ⚠️  Not verified");
                }
            } else {
                println!("   Status: ✅ Verified");
            }
            println!("   Found on: {}", pdf.discovered_on_page);
            println!();
        }
    } else {
        println!("\n❌ No PDFs discovered during crawl");
    }

    // Save results to JSON
    let output_file = "crawl_results.json";
    let json = serde_json::to_string_pretty(&result)?;
    fs::write(output_file, json)?;
    println!("✅ Results saved to: {}\n", output_file);

    Ok(())
}

fn print_usage(program: &str) {
    println!("Usage: {} <URL> [MAX_DEPTH] [--no-verify]", program);
    println!("\nArguments:");
    println!("  URL        Starting URL to crawl (required)");
    println!("  MAX_DEPTH  Maximum crawl depth (default: 3)");
    println!("  --no-verify  Skip PDF verification (optional)");
    println!("\nExamples:");
    println!("  {} https://example.com", program);
    println!("  {} https://example.com 5", program);
    println!("  {} https://example.com 3 --no-verify", program);
}
