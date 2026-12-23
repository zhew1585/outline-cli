//! Which curated command covers which operation.
//!
//! `otl api list --json` carries this reverse index as `curated_command`, so
//! a caller sees the semver-stable command before reaching for the unstable
//! `otl api` path. An entry is the primary subject of a curated command, not
//! every operation it touches; where a flag selects the operation, the flag
//! is part of the entry (`otl docs delete --archive`).
//!
//! `tests/curated_index.rs` checks that every operation and command named
//! here exists, and that every operation a curated command's `--help` names
//! appears here.

/// Operation name -> the curated command to prefer for it.
///
/// Kept in operation-name order, which is the order `api list` prints.
pub(super) const CURATED_COMMANDS: &[(&str, &str)] = &[
    ("attachments.create", "otl attachments create"),
    ("attachments.redirect", "otl fetch attachment"),
    ("auth.info", "otl auth info"),
    ("collections.archive", "otl collections delete --archive"),
    ("collections.create", "otl collections create"),
    ("collections.delete", "otl collections delete"),
    ("collections.documents", "otl fetch collection"),
    ("collections.info", "otl fetch collection"),
    ("collections.list", "otl collections list"),
    ("collections.update", "otl collections update"),
    ("comments.create", "otl comments create"),
    ("comments.delete", "otl comments delete"),
    ("comments.list", "otl comments list"),
    ("comments.resolve", "otl comments update --resolve"),
    ("comments.unresolve", "otl comments update --unresolve"),
    ("comments.update", "otl comments update"),
    ("documents.archive", "otl docs delete --archive"),
    ("documents.create", "otl docs create"),
    ("documents.delete", "otl docs delete"),
    ("documents.info", "otl docs view"),
    ("documents.list", "otl docs list"),
    ("documents.move", "otl docs move"),
    ("documents.search", "otl docs search"),
    ("documents.update", "otl docs update"),
    ("users.info", "otl fetch user"),
    ("users.list", "otl users list"),
];

/// The curated command for `operation`, if there is one.
pub(super) fn curated_command(operation: &str) -> Option<&'static str> {
    CURATED_COMMANDS
        .iter()
        .find(|(name, _)| *name == operation)
        .map(|(_, command)| *command)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn the_table_is_sorted_so_a_new_entry_lands_where_it_is_looked_for() {
        let names: Vec<&str> = CURATED_COMMANDS.iter().map(|(name, _)| *name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
    }

    #[test]
    fn no_operation_is_listed_twice() {
        let mut names: Vec<&str> = CURATED_COMMANDS.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len(), "duplicate operation in the table");
    }

    #[test]
    fn a_flag_selected_operation_names_the_flag() {
        assert_eq!(
            curated_command("documents.archive"),
            Some("otl docs delete --archive")
        );
        assert_eq!(curated_command("documents.delete"), Some("otl docs delete"));
    }

    #[test]
    fn an_operation_with_no_curated_front_door_answers_none() {
        assert_eq!(curated_command("documents.duplicate"), None);
        assert_eq!(curated_command("nope.nope"), None);
    }
}
