//! Outline's pagination convention, handed to the convention-free engine as
//! a [`PaginationSpec`].
//!
//! Requests take `offset`/`limit`, list responses carry rows in `data` and
//! echo the applied paging under `pagination`.

use std::borrow::Cow;

use engine::{OffsetEcho, OpSpec, PaginationSpec};

/// Request parameter carrying the start offset.
pub const OFFSET_PARAM: &str = "offset";
/// Request parameter carrying the page size.
pub const LIMIT_PARAM: &str = "limit";
/// JSON pointer to the rows of one page.
const ITEMS_POINTER: &str = "/data";
/// JSON pointer to the page size the server applied.
const PAGE_SIZE_POINTER: &str = "/pagination/limit";
/// JSON pointer to the offset the server applied.
///
/// Checked with [`OffsetEcho::ValidateIfPresent`]: an echo that disagrees
/// with the requested offset fails the command, since merged pages would
/// duplicate or skip rows. A missing echo only adds a notice, because the
/// community spec can drift from a given instance.
const OFFSET_POINTER: &str = "/pagination/offset";
/// JSON pointer to the page-local paging echo, dropped after merging.
const PAGE_METADATA_POINTER: &str = "/pagination";
/// Rows requested per page. Outline clamps this to its own maximum and
/// reports the applied value, which the engine then follows.
const PAGE_SIZE: u64 = 100;
/// Safety cap on pages fetched for one command (10_000 rows at
/// [`PAGE_SIZE`]) so a runaway list cannot loop forever.
const MAX_PAGES: u32 = 100;

/// The pagination descriptor for `op`, or `None` if it does not accept
/// both paging parameters.
pub fn spec_for(op: &OpSpec) -> Option<PaginationSpec> {
    let paged = op.param(OFFSET_PARAM).is_some() && op.param(LIMIT_PARAM).is_some();
    paged.then(outline_spec)
}

/// Outline's pagination convention as an engine descriptor.
fn outline_spec() -> PaginationSpec {
    PaginationSpec {
        offset_param: Cow::Borrowed(OFFSET_PARAM),
        limit_param: Cow::Borrowed(LIMIT_PARAM),
        items_pointer: Cow::Borrowed(ITEMS_POINTER),
        page_size_pointer: Some(Cow::Borrowed(PAGE_SIZE_POINTER)),
        offset_echo: OffsetEcho::ValidateIfPresent {
            pointer: Cow::Borrowed(OFFSET_POINTER),
        },
        stale_metadata_pointer: Some(Cow::Borrowed(PAGE_METADATA_POINTER)),
        page_size: PAGE_SIZE,
        max_pages: MAX_PAGES,
    }
}
