use log::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();

    info!("PDF Crawler initialized with Rust 1.85+");
    println!("🕷️  PDF Crawler - Ready to crawl PDFs");
    println!("📊 Async runtime: Tokio (1.x)");
    println!("🔗 HTTP client: Reqwest (0.13)");
    println!("📝 Serialization: Serde (1.0)");
    println!("\n⏳ TODO: Implement crawler logic\n");

    Ok(())
}
