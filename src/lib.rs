//! PDF operations for file paths and in-memory buffers.
//!
//! [`page_count_from_bytes`], [`split_from_bytes`] and [`split_pages_from_bytes`]
//! borrow the input for one call. [`PdfBytesDocument`] keeps a borrow and a
//! page index for repeated extraction. [`merge_from_bytes`] borrows a slice
//! of [`MergeBytesInput`] values, each owning its PDF. These APIs require no
//! filesystem and work with default features disabled.
//!
//! Split and merge preserve page order and repetitions. They return owned,
//! unencrypted PDFs. Password and repair diagnostics identify inputs by
//! zero-based labels such as `<memory:0>`. Damaged cross-references can be
//! reconstructed for unencrypted inputs, with one retry per input when a
//! bad offset is discovered during a read.
//!
//! Each resulting PDF must be smaller than 4 GiB (32-bit object offsets).
//! The size check runs after serialization. Memory use has no fixed cap.
//! Allow space for the inputs, working data and all requested outputs at once.
//! For large batches, extract and release one range at a time.

pub mod copy;
pub mod count;
pub mod dimensions;
mod filter;
pub mod fingerprint;
#[cfg(any(feature = "render", feature = "text"))]
mod hayro_stack;
mod json;
pub mod lazy;
pub mod load;
pub mod merge;
pub mod optimize;
pub mod outline;
pub mod range;
#[cfg(feature = "render")]
pub mod render;
mod repair;
mod scan;
pub mod split;
mod split_template;
#[cfg(feature = "text")]
pub mod text;
mod write;
mod xrefboot;

pub use copy::{CopyContext, CopyOptions};
pub use count::{
    page_count, page_count_fast, page_count_fast_from_bytes,
    page_count_fast_from_bytes_with_password, page_count_fast_with_password, page_count_from_bytes,
    page_count_from_bytes_with_password, page_count_with_password,
};
pub use dimensions::{
    page_dimensions, page_dimensions_from_bytes, page_dimensions_from_bytes_with_password,
    page_dimensions_with_password, PageDimensions,
};
pub use fingerprint::{
    fingerprint_pages, fingerprint_pages_from_bytes, fingerprints_to_json, FingerprintOptions,
    PageFingerprint, FINGERPRINT_VERSION,
};
pub use merge::{
    merge, merge_from_bytes, merge_from_bytes_with_options, merge_with_options, MergeBytesInput,
    MergeBytesOptions, MergeInput, MergeOptions,
};
pub use optimize::{
    optimize, optimize_from_bytes, optimize_report_to_json, OptimizeBytesOutput, OptimizeOptions,
    OptimizeReport, DEFAULT_DPI, DEFAULT_QUALITY, MAX_DPI, MIN_DPI,
};
pub use outline::{
    outline_to_json, read_outline, read_outline_from_bytes, read_outline_from_bytes_with_password,
    read_outline_with_password, Outline, OutlineEntry,
};
pub use range::{PageRangeError, PageRangeGroup};
#[cfg(feature = "render")]
pub use render::{render_pages, render_pages_from_bytes, RenderOptions, RenderedPage};
pub use split::{
    split, split_from_bytes, split_from_bytes_with_password, split_pages, split_pages_from_bytes,
    split_pages_with_options, split_pages_with_password, split_with_password, PdfBytesDocument,
    PdfBytesOutput, SplitBytesOutput, SplitOutput, SplitPagesOptions,
};
#[cfg(feature = "text")]
pub use text::{extract_text, extract_text_from_bytes, ExtractTextOptions, PageText, TextRun};

pub type Result<T> = std::result::Result<T, PdfOpsError>;

// A single byte input uses the same source label as the first merge input.
const MEMORY_INPUT_LABEL: &str = "<memory:0>";

#[derive(Debug, thiserror::Error)]
pub enum PdfOpsError {
    #[error("{0}")]
    Range(#[from] PageRangeError),

    #[error("pdf error: {0}")]
    Pdf(#[from] lopdf::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("unsupported PDF feature: {0}")]
    Unsupported(String),

    /// An encrypted input could not be decrypted: either it requires a
    /// password that was not supplied, or the supplied password is wrong.
    #[error("{0}")]
    Password(String),

    #[error("invalid PDF structure: {0}")]
    InvalidStructure(String),
}
