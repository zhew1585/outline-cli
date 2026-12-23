//! Addressing one markdown section of a document, and turning an edit to it
//! into the smallest `documents.update` request that expresses it.
//!
//! Outline has no section-level endpoint and no offset parameter: `patch`
//! with a `findText` is the only positional primitive. A string anchor also
//! fails loudly when it has drifted, where an offset would write to the
//! wrong place. `findText` is a plain match, so [`edit`] widens the anchor
//! line by line until the body contains it exactly once.
//!
//! - [`parse`] finds the headings and the span each one owns.
//! - [`address`] resolves a caller's string to one heading, or explains why not.
//! - [`edit`] turns "this span becomes this text" into the request.

mod address;
mod edit;
mod parse;

// `Unresolved` stays private: callers render it only through
// `unresolved_message`.
pub use address::{locate, resolve, unresolved_message, Location};
pub use edit::{delete, replace, Edit};
pub use parse::{headings, Heading};

/// Separator between the segments of a section address.
///
/// `>` rather than `/`, because a slash appears in heading text often
/// enough to matter ("read/write", a date) and an angle bracket does not.
pub const PATH_SEPARATOR: char = '>';

/// A document exercising the shapes all three submodules care about: a
/// preamble, nesting, and a section that runs to the end.
#[cfg(test)]
pub(super) const SAMPLE: &str = "\
intro line

## Deploy

deploy steps

### Rollback

rollback steps

## FAQ

answers
";
