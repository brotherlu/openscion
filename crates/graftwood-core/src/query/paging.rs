//! Page sizes: each listing operation's default and maximum `limit`
//! (`docs/specs/graftwood-api.md#paging-and-limits`).

use crate::{Error, Result};

/// `ListTree`'s page size when the request names none.
pub(crate) const LIST_TREE_DEFAULT: u32 = 1_000;

/// The largest page `ListTree` serves.
pub(crate) const LIST_TREE_MAX: u32 = 10_000;

/// `Diff`'s page size when the request names none.
pub(crate) const DIFF_DEFAULT: u32 = 10_000;

/// The largest page `Diff` serves.
pub(crate) const DIFF_MAX: u32 = 100_000;

/// `Log`'s page size when the request names none.
pub(crate) const LOG_DEFAULT: u32 = 1_000;

/// The largest page `Log` serves.
pub(crate) const LOG_MAX: u32 = 10_000;

/// The page size a request asks for: `default` when it names none.
///
/// # Errors
///
/// Returns [`Error::LimitExceeded`] for a limit of zero or above `max`.
pub(crate) fn page_size(limit: Option<u32>, default: u32, max: u32) -> Result<usize> {
    match limit.unwrap_or(default) {
        size @ 1.. if size <= max => Ok(size as usize),
        _ => Err(Error::LimitExceeded {
            limit: u64::from(max),
        }),
    }
}
