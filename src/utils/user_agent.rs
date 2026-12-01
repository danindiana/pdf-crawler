use rand::Rng;
use reqwest::header::HeaderValue;
use std::sync::atomic::{AtomicUsize, Ordering};

const FALLBACK_UA: &str = "Mozilla/5.0 (compatible; Rust-PDF-Crawler/5.0)";

/// Lock-free, zero-allocation User-Agent rotator with pre-parsed `HeaderValue` entries.
pub struct UserAgentRotator {
    agents: Vec<String>,
    header_values: Vec<HeaderValue>,
    fallback_header: HeaderValue,
    counter: AtomicUsize,
    enabled: bool,
}

impl UserAgentRotator {
    pub fn new(agents: Vec<String>, enabled: bool) -> Self {
        let header_values: Vec<HeaderValue> = agents
            .iter()
            .filter_map(|ua| HeaderValue::from_str(ua).ok())
            .collect();
        let initial_seed = if !agents.is_empty() {
            rand::rng().random_range(0..agents.len())
        } else {
            0
        };
        Self {
            agents,
            header_values,
            fallback_header: HeaderValue::from_static(FALLBACK_UA),
            counter: AtomicUsize::new(initial_seed),
            enabled,
        }
    }

    /// Return the next User-Agent string using lock-free round-robin rotation.
    #[inline]
    pub fn get_random(&self) -> &str {
        if !self.enabled || self.agents.is_empty() {
            FALLBACK_UA
        } else {
            let idx = self.counter.fetch_add(1, Ordering::Relaxed) % self.agents.len();
            &self.agents[idx]
        }
    }

    /// Return a pre-parsed `HeaderValue` clone (cheap `Bytes` refcount bump, no validation).
    #[inline]
    pub fn next_header_value(&self) -> HeaderValue {
        if !self.enabled || self.header_values.is_empty() {
            self.fallback_header.clone()
        } else {
            let idx = self.counter.fetch_add(1, Ordering::Relaxed) % self.header_values.len();
            self.header_values[idx].clone()
        }
    }

    pub fn default_agents() -> Vec<String> {
        vec![
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36".to_string(),
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15".to_string(),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:121.0) Gecko/20100101 Firefox/121.0".to_string(),
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36".to_string(),
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36".to_string(),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Edg/120.0.0.0 Safari/537.36".to_string(),
            FALLBACK_UA.to_string(),
        ]
    }
}
