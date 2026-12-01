mod crawler_impl;
mod html_parser;
mod pdf_detector;

// Re-export the main crawler type so external modules can access it as
// `crate::crawler::ParallelPDFCrawler` and surface a couple helpers used by
// other modules/tests.
pub use crawler_impl::ParallelPDFCrawler;
pub use html_parser::LinkExtractor;
pub use pdf_detector::PDFDetector;