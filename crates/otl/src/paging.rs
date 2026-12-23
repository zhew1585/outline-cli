//! Outline's pagination convention, handed to the convention-free engine as
//! a [`PaginationSpec`].
//!
//! Requests take `offset`/`limit`, list responses carry rows in `data` and
//! echo the applied paging under `pagination`.
//!
//! The curated list commands also share one paging rule, [`PageArgs`]: one
//! page of [`DEFAULT_PAGE_ROWS`] rows unless asked for more.

use std::borrow::Cow;

use clap::Args;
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

/// Rows a list command fetches when no paging flag is given.
pub const DEFAULT_PAGE_ROWS: u64 = 25;

/// The paging flags every curated list command shares.
#[derive(Debug, Args)]
pub struct PageArgs {
    /// Return at most N rows [default: 25].
    #[arg(
        long,
        value_name = "N",
        conflicts_with = "all",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub limit: Option<u64>,
    /// Skip the first N rows, to continue after an earlier page.
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub offset: u64,
    /// Fetch every row, page after page.
    #[arg(long)]
    pub all: bool,
}

impl PageArgs {
    /// The row cap for the pagination layer; `None` fetches every page.
    pub fn cap(&self) -> Option<u64> {
        if self.all {
            return None;
        }
        Some(self.limit.unwrap_or(DEFAULT_PAGE_ROWS))
    }
}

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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use clap::Parser;

    use super::*;

    /// A command that only carries the shared paging flags.
    #[derive(Debug, Parser)]
    struct Probe {
        #[command(flatten)]
        page: PageArgs,
    }

    fn parse(args: &[&str]) -> Result<PageArgs, clap::Error> {
        Probe::try_parse_from(std::iter::once("probe").chain(args.iter().copied()))
            .map(|probe| probe.page)
    }

    #[test]
    fn no_flag_caps_the_listing_at_one_default_page() {
        assert_eq!(parse(&[]).unwrap().cap(), Some(25));
    }

    #[test]
    fn limit_sets_the_cap() {
        assert_eq!(parse(&["--limit", "7"]).unwrap().cap(), Some(7));
    }

    #[test]
    fn all_lifts_the_cap() {
        assert_eq!(parse(&["--all"]).unwrap().cap(), None);
    }

    #[test]
    fn offset_is_read_and_defaults_to_zero() {
        assert_eq!(parse(&[]).unwrap().offset, 0);
        assert_eq!(parse(&["--offset", "50"]).unwrap().offset, 50);
    }

    #[test]
    fn contradictory_or_malformed_flags_are_usage_errors() {
        for args in [
            &["--all", "--limit", "5"][..],
            &["--limit", "0"],
            &["--offset", "-1"],
            &["--offset", "x"],
        ] {
            assert!(parse(args).is_err(), "{args:?} was accepted");
        }
    }
}
