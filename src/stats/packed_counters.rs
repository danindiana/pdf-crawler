// Re-export the canonical PackedCounters from the `state` module to avoid
// duplicate definitions while preserving the `stats::PackedCounters` path.
pub use crate::state::PackedCounters;
