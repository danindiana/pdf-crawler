use anyhow::Result;
use mimalloc::MiMalloc;
use std::time::Instant;

// Use mimalloc as the global allocator
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

use pdf_downloader_rs::{CrawlerConfig, ParallelPDFCrawler};
use pdf_downloader_rs::utils::read_user_input;

#[tokio::main]
async fn main() -> Result<()> {
    println!("=== MODULARIZED PDF CRAWLER V5.0 ===");

    let target_url = read_user_input("Enter target URL: ").await?;
    let recursive_input = read_user_input("Recursive search? (y/n): ").await?;
    let recursive = recursive_input.eq_ignore_ascii_case("y");

    let max_depth = if recursive {
        read_user_input("Max depth (or Enter for default): ")
            .await?
            .parse()
            .ok()
    } else {
        None
    };

    let mut config = CrawlerConfig::default();

    // Increase file descriptor limits when using the fast feature
    #[cfg(feature = "fast")]
    {
        // Try to increase file descriptor limits for better performance
        match rlimit::Resource::NOFILE.set(100000, 100000) {
            Ok(_) => println!("Increased file descriptor limit for better performance"),
            Err(e) => eprintln!("Could not increase file descriptor limit: {}", e),
        }
    }
    
    // Set a larger header probe for better PDF detection
    config.header_probe_bytes = 4096;

    let crawler = ParallelPDFCrawler::new(config).await?;
    let start_time = Instant::now();

    match crawler
        .crawl_and_download(&target_url, recursive, max_depth)
        .await
    {
        Ok(count) => {
            let elapsed = start_time.elapsed();
            if elapsed.as_secs_f64() > 0.0 {
                let rate = count as f64 / elapsed.as_secs_f64();
                println!(
                    "\nSuccess! Downloaded {} PDFs in {:.2?} ({:.2} PDFs/sec)",
                    count, elapsed, rate
                );
            } else {
                println!("\nSuccess! Downloaded {} PDFs in {:.2?}", count, elapsed);
            }
        }
        Err(e) => {
            eprintln!("\nAn error occurred: {}", e);
            for cause in e.chain().skip(1) {
                eprintln!("  Caused by: {}", cause);
            }
        }
    }

    Ok(())
}