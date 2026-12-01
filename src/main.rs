// Minimal modular main to drive the library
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
    println!("=== MODULARIZED PDF CRAWLER V5.0 WITH ENHANCED TELEMETRY ===");
    println!("📊 System: {}", std::env::consts::OS);
    if let Ok(hostname) = std::env::var("HOSTNAME") {
        println!("🖥️ Host: {}", hostname);
    }
    println!("⏰ Started at: {}", chrono::Local::now());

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

    #[cfg(feature = "fast")]
    {
        let _ = rlimit::Resource::NOFILE.set(100000, 100000);
    }

    config.header_probe_bytes = 4096;

    // Pass the config to the crawler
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
                    "\n✅ Success! Downloaded {} PDFs in {:.2?} ({:.2} PDFs/sec)",
                    count, elapsed, rate
                );
                
                // Print detailed statistics
                println!("\n📊 PERFORMANCE METRICS:");
                println!("   ⏱️  Total runtime: {:.2} seconds", elapsed.as_secs_f64());
                println!("   📄 PDFs found: {}", count);
                println!("   🚀 Average download rate: {:.2} PDFs/sec", rate);
                println!("   ⏰ Average time per PDF: {:.2} seconds/PDF", 
                    if count > 0 { elapsed.as_secs_f64() / count as f64 } else { 0.0 });
                println!("   📆 Finished at: {}", chrono::Local::now());
            } else {
                println!("\n✅ Success! Downloaded {} PDFs in {:.2?}", count, elapsed);
            }
        }
        Err(e) => {
            eprintln!("\n❌ ERROR: Crawl failed: {}", e);
            println!("\n🔍 DIAGNOSTIC INFORMATION:");
            
            let mut cause_chain = vec![e.to_string()];
            for cause in e.chain().skip(1) {
                cause_chain.push(cause.to_string());
            }
            
            for (i, cause) in cause_chain.iter().enumerate() {
                if i == 0 {
                    println!("   📌 Root cause: {}", cause);
                } else {
                    println!("   ⤷ Caused by: {}", cause);
                }
            }
            
            // Show runtime information
            let elapsed = start_time.elapsed();
            println!("\n⏱️  Runtime before failure: {:.2?}", elapsed);
            
            // Network-related suggestions
            if cause_chain.iter().any(|c| c.contains("timeout") || c.contains("timed out")) {
                println!("\n💡 SUGGESTIONS:");
                println!("   • The connection timed out. Check your network connection.");
                println!("   • Try increasing the timeout settings in your crawler configuration.");
                println!("   • The target server might be rate limiting your requests.");
            } else if cause_chain.iter().any(|c| c.contains("connection") || c.contains("refused") || c.contains("unreachable")) {
                println!("\n💡 SUGGESTIONS:");
                println!("   • Connection issues detected. Check that the target URL is accessible.");
                println!("   • Verify your network connection and proxy settings if applicable.");
                println!("   • The target server might be blocking web crawler access.");
            }
            
            println!("\n📆 Failed at: {}", chrono::Local::now());
        }
    }

    Ok(())
}
