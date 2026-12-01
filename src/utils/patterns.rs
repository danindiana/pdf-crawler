// Re-export canonical pattern definitions from `crate::pdf` to avoid duplicate statics.
pub use crate::pdf::{
    ANCHOR_TEXT_REGEX, DANGEROUS_CHARS, EXTRA_PDF_MIME, FILENAME_REGEX, LINK_SELECTOR, MAGIC_PDF,
    MAX_ANCHOR_ENTRIES, MAX_ANCHOR_TEXT_LEN, PDF_CLUE_REGEX, PDF_MIME_TYPES, PDF_URL_PATTERNS,
};
