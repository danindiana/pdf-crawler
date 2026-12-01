// Library root: re-export main components for modularization
pub mod utils;
pub mod config;
pub mod pdf;
pub mod stats;
pub mod network;
pub mod state;
pub mod download;
pub mod crawler;

// Re-export commonly used items
pub use config::CrawlerConfig;
pub use pdf::validator::PDFValidator;
// Prefer the `state` module as the canonical owner of counters used across the
// crawler; re-export it from the crate root so callers can use `crate::PackedCounters`.
pub use state::PackedCounters;
// Also expose CrawlTask and SharedState at the crate root for convenience.
pub use state::{CrawlTask, SharedState};
// Re-export the crawler type via crawler module
pub use crate::crawler::ParallelPDFCrawler;
pub use utils::patterns::*;