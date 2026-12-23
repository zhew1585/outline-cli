//! `otl collections`: list, create, update and delete.
//!
//! The list follows the one-page rule of [`PageArgs`]. Outline's collection
//! object has no document count, so with `--counts` the table derives one
//! with an extra `collections.documents` request per collection; `--json`
//! prints the server's rows untouched.

use std::collections::{HashMap, HashSet};

use anyhow::anyhow;
use clap::{Args, Subcommand};
use serde_json::Value;

use crate::commands::output;
use crate::config::Overrides;
use crate::exit::CliError;
use crate::fields::{self, Column, COMPUTED};
use crate::paging::PageArgs;
use crate::render::{self, OutputMode};
use crate::session::{self, Session};
use crate::stdio;

/// Operation that lists collections (auto-paginated).
const LIST_OPERATION: &str = "collections.list";
/// Operation that returns one collection's document structure.
const DOCUMENTS_OPERATION: &str = "collections.documents";

/// Placeholder for a count that could not be determined.
const UNKNOWN_COUNT: &str = "?";
/// Suffix marking a count that stopped at [`MAX_COUNTED_NODES`].
const CAPPED_MARKER: &str = "+";

/// Upper bound on the nodes counted for one collection, so a pathological
/// response cannot make the walk endless.
const MAX_COUNTED_NODES: usize = 100_000;

/// The curated columns, in display order. The count column is shown only
/// with `--counts`, and filled in separately (the API has no such field).
const COLUMNS: &[Column] = &[
    Column::plain("NAME", "/name"),
    Column::plain("ID", "/id"),
    Column::plain("DOCUMENTS", COMPUTED),
];

/// Index of the document-count column in [`COLUMNS`].
const COUNT_COLUMN: usize = 2;

/// Arguments for `otl collections`.
#[derive(Debug, Args)]
pub struct CollectionsArgs {
    #[command(subcommand)]
    command: CollectionsCommand,
}

/// The curated collection subcommands.
#[derive(Debug, Subcommand)]
enum CollectionsCommand {
    /// List collections with their id, and document counts on request.
    List(ListArgs),
    /// Create a collection.
    Create(CreateArgs),
    /// Update collection metadata.
    Update(UpdateArgs),
    /// Delete a collection, or archive it and its documents.
    Delete(DeleteArgs),
}

/// Arguments for `otl collections list`.
#[derive(Debug, Args)]
#[command(after_long_help = "API contracts:
  Results come from collections.list. With --counts, document counts also
  use collections.documents once per collection.

  Inspect them with:
    otl api describe collections.list --json
    otl api describe collections.documents --json

JSON shape:
  A JSON array of collections.list rows, verbatim: `.[0].id`, `.[0].name`.

  THE DOCUMENT COUNTS ARE NOT IN THE JSON. They are counted by this CLI
  from collections.documents, and the API cannot confirm them, so they
  appear only in the human table - a script never receives a number the
  server did not say. --counts therefore changes nothing in --json mode:
  the extra request per collection is never made there.

  To count in a script, walk the tree yourself:
    otl fetch collection <ID> --json | jq '[.documents | .. | .id? // empty] | length'

Paging:
  25 rows by default. --offset N continues, --limit N changes the count,
  --all fetches every row. When more rows exist, stderr names the next
  --offset; the JSON shape does not change.")]
pub struct ListArgs {
    /// Filter collections by name.
    #[arg(long)]
    pub query: Option<String>,

    #[command(flatten)]
    pub page: PageArgs,

    /// Add a DOCUMENTS column to the table, at one extra request per
    /// collection.
    #[arg(long)]
    pub counts: bool,

    /// Accepted for older scripts; counts are already off by default.
    #[arg(long, hide = true, conflicts_with = "counts")]
    pub no_counts: bool,
}

/// Arguments for `otl collections create`.
#[derive(Debug, Args)]
#[command(after_long_help = "API contract:
  This command uses collections.create.

  Inspect it with:
    otl api describe collections.create --json

JSON shape:
  The collections.create collection, verbatim: `.id` is the new
  collection's id, and it is what `--collection` takes everywhere else.")]
pub struct CreateArgs {
    /// Collection name.
    #[arg(long)]
    name: String,
    /// Markdown description.
    #[arg(long)]
    description: Option<String>,
    /// Emoji or named Outline icon.
    #[arg(long)]
    icon: Option<String>,
    /// Hex icon color.
    #[arg(long)]
    color: Option<String>,
}

/// Arguments for `otl collections update`.
#[derive(Debug, Args)]
#[command(after_long_help = "API contract:
  This command uses collections.update.

  Inspect it with:
    otl api describe collections.update --json

JSON shape:
  The collections.update collection, verbatim - the same shape
  `otl collections create --json` returns. At least one of --name,
  --description, --icon or --color must be given; with none of them this
  exits 2 without sending anything.")]
pub struct UpdateArgs {
    /// Collection ID.
    id: String,
    /// New collection name.
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// New markdown description.
    #[arg(long, value_name = "DESCRIPTION")]
    description: Option<String>,
    /// New emoji or named Outline icon.
    #[arg(long, value_name = "ICON")]
    icon: Option<String>,
    /// New hex icon color, for example '#3366FF'.
    #[arg(long, value_name = "COLOR")]
    color: Option<String>,
}

/// Arguments for `otl collections delete`.
#[derive(Debug, Args)]
#[command(after_long_help = "API contracts:
  Without --archive this command uses collections.delete; with it,
  collections.archive.

  Inspect them with:
    otl api describe collections.delete --json
    otl api describe collections.archive --json

  collections.archive is absent from the published API description (see
  spec/VENDOR.md), so --archive always dispatches from the definition built
  into this binary. `otl api describe` reads the effective table instead, so
  after an `otl spec sync` it can report collections.archive as an unknown
  operation while --archive keeps working.

JSON shape:
  Two shapes, because the two operations answer differently:

    otl collections delete ID --json           -> { \"success\": true }
    otl collections delete ID --archive --json -> the archived collection,
                                                  verbatim (.id,
                                                  .archivedAt, ...)")]
pub struct DeleteArgs {
    /// Collection ID.
    id: String,
    /// Archive the collection and its documents instead of deleting them.
    #[arg(long)]
    archive: bool,
}

/// Run the requested `otl collections` subcommand.
pub fn run(
    args: &CollectionsArgs,
    mode: OutputMode,
    overrides: &Overrides,
) -> Result<(), CliError> {
    match &args.command {
        CollectionsCommand::List(args) => list(args, mode, overrides),
        CollectionsCommand::Create(args) => create(args, mode, overrides),
        CollectionsCommand::Update(args) => update(args, mode, overrides),
        CollectionsCommand::Delete(args) => delete(args, mode, overrides),
    }
}

/// Run `otl collections list`.
fn list(cmd: &ListArgs, mode: OutputMode, overrides: &Overrides) -> Result<(), CliError> {
    let session = Session::open(overrides)?;
    let request = cmd
        .query
        .as_ref()
        .map(|query| vec![("query".to_string(), query.clone())])
        .unwrap_or_default();
    let collections = session.call_page(LIST_OPERATION, &request, &cmd.page)?;
    let incomplete = collections.incomplete().copied();
    if mode == OutputMode::Json {
        // Raw server rows, with no synthetic count field.
        let payload = Value::Array(collections.items);
        let rendered = render::render_json(&payload)
            .map_err(|error| CliError::failure(anyhow!("failed to render response: {error}")))?;
        stdio::write_data_line(&rendered)?;
    } else {
        let counts = cmd
            .counts
            .then(|| document_counts(&session, &collections.items));
        stdio::write_data_line(&table(&collections.items, counts.as_ref()))?;
    }
    // When the page cap cut the listing, the rows are still printed but the
    // exit code must not claim every collection was listed.
    match incomplete {
        Some(truncation) => Err(session::incomplete_error(
            "the collection listing",
            &truncation,
        )),
        None => Ok(()),
    }
}

fn create(cmd: &CreateArgs, mode: OutputMode, overrides: &Overrides) -> Result<(), CliError> {
    let mut request = vec![("name".to_string(), cmd.name.clone())];
    push_optional(&mut request, "description", cmd.description.as_ref());
    push_optional(&mut request, "icon", cmd.icon.as_ref());
    push_optional(&mut request, "color", cmd.color.as_ref());
    let result = Session::open(overrides)?.call_data("collections.create", &request)?;
    output::emit_server(&result, mode)
}

fn update(cmd: &UpdateArgs, mode: OutputMode, overrides: &Overrides) -> Result<(), CliError> {
    if cmd.name.is_none() && cmd.description.is_none() && cmd.icon.is_none() && cmd.color.is_none()
    {
        return Err(CliError::usage(anyhow!(
            "nothing to update: pass --name, --description, --icon, or --color"
        )));
    }
    let mut request = vec![("id".to_string(), cmd.id.clone())];
    push_optional(&mut request, "name", cmd.name.as_ref());
    push_optional(&mut request, "description", cmd.description.as_ref());
    push_optional(&mut request, "icon", cmd.icon.as_ref());
    push_optional(&mut request, "color", cmd.color.as_ref());
    let result = Session::open(overrides)?.call_data("collections.update", &request)?;
    output::emit_server(&result, mode)
}

fn delete(cmd: &DeleteArgs, mode: OutputMode, overrides: &Overrides) -> Result<(), CliError> {
    let operation = if cmd.archive {
        "collections.archive"
    } else {
        "collections.delete"
    };
    let result =
        Session::open(overrides)?.call_data(operation, &[("id".to_string(), cmd.id.clone())])?;
    output::emit_server(&result, mode)
}

fn push_optional(request: &mut Vec<(String, String)>, name: &str, value: Option<&String>) {
    if let Some(value) = value {
        request.push((name.to_string(), value.clone()));
    }
}

/// Document counts per collection id, plus which ones hit the node cap.
#[derive(Debug, Default)]
struct Counts {
    /// Counted nodes per collection id.
    counted: HashMap<String, usize>,
    /// Collection ids whose walk stopped at [`MAX_COUNTED_NODES`], so the
    /// number is a floor and not the count.
    capped: HashSet<String>,
}

impl Counts {
    /// Record one collection's count, and whether it hit the walk cap.
    fn record(&mut self, id: &str, count: &NodeCount) {
        self.counted.insert(id.to_string(), count.nodes);
        if count.capped {
            self.capped.insert(id.to_string());
        }
    }
}

/// Build the human-readable table, with the count column when `counts` is
/// given.
fn table(collections: &[Value], counts: Option<&Counts>) -> String {
    let columns = if counts.is_some() {
        COLUMNS
    } else {
        &COLUMNS[..COUNT_COLUMN]
    };
    let mut rows = fields::rows(collections, columns);
    if let Some(counts) = counts {
        for (row, collection) in rows.iter_mut().zip(collections.iter()) {
            if let Some(cell) = row.get_mut(COUNT_COLUMN) {
                *cell = count_label(collection, counts);
            }
        }
    }
    render::render_columns(&fields::headers(columns), &rows)
}

/// The document-count cell for one collection: a number, `<n>+` when the
/// walk stopped at the node cap, or `?` when the structure could not be read.
fn count_label(collection: &Value, counts: &Counts) -> String {
    let Some(id) = fields::string_at(collection, "/id") else {
        return UNKNOWN_COUNT.to_string();
    };
    match counts.counted.get(id) {
        Some(count) if counts.capped.contains(id) => format!("{count}{CAPPED_MARKER}"),
        Some(count) => count.to_string(),
        None => UNKNOWN_COUNT.to_string(),
    }
}

/// Count the documents in each collection.
///
/// A collection whose structure cannot be read is left out of the map, so
/// its cell shows `?`, and failures are summarized in one warning.
fn document_counts(session: &Session, collections: &[Value]) -> Counts {
    let mut counts = Counts::default();
    let mut failed = 0_usize;
    let mut unrecognized = 0_usize;
    for id in collections
        .iter()
        .filter_map(|collection| fields::string_at(collection, "/id"))
    {
        let args = [("id".to_string(), id.to_string())];
        // An unrecognized shape counts as unreadable, not as zero. The two
        // failure kinds are tallied separately for the warning below.
        let counted = match session.call_data(DOCUMENTS_OPERATION, &args) {
            Ok(structure) => count_nodes(&structure).ok_or(&mut unrecognized),
            Err(_) => Err(&mut failed),
        };
        match counted {
            Ok(count) => counts.record(id, &count),
            Err(tally) => *tally += 1,
        }
    }
    if failed + unrecognized > 0 {
        stdio::write_diagnostic_line(&format!(
            "warning: could not determine the document count of {} \
             collection(s) ({failed} could not be read, {unrecognized} \
             answered with a structure this version does not recognize); \
             their counts show as {UNKNOWN_COUNT}",
            failed + unrecognized
        ));
    }
    if !counts.capped.is_empty() {
        stdio::write_diagnostic_line(&format!(
            "warning: {} collection(s) have more than {MAX_COUNTED_NODES} \
             documents in their structure; their counts are shown as \
             `{MAX_COUNTED_NODES}{CAPPED_MARKER}` rather than counted to the end",
            counts.capped.len()
        ));
    }
    counts
}

/// The outcome of counting one navigation tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodeCount {
    /// Nodes counted.
    nodes: usize,
    /// True when the walk stopped at [`MAX_COUNTED_NODES`], so `nodes` is a
    /// lower bound rather than the answer.
    capped: bool,
}

/// Count the nodes of a navigation tree, or `None` when the payload is not
/// an array of nodes (unrecognized is not the same as empty).
///
/// Walked with an explicit stack because the tree depth is server-controlled.
fn count_nodes(structure: &Value) -> Option<NodeCount> {
    let roots = structure.as_array()?;
    let mut stack: Vec<&Value> = roots.iter().collect();
    let mut nodes = 0;
    while let Some(node) = stack.pop() {
        if nodes >= MAX_COUNTED_NODES {
            return Some(NodeCount {
                nodes,
                capped: true,
            });
        }
        if !node.is_object() {
            return None;
        }
        nodes += 1;
        if let Some(children) = node.get("children") {
            // Malformed `children` is unrecognized, not a leaf.
            stack.extend(children.as_array()?.iter());
        }
    }
    Some(NodeCount {
        nodes,
        capped: false,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn counts_a_flat_structure() {
        let structure = json!([{ "id": "a" }, { "id": "b" }]);
        let count = count_nodes(&structure).expect("a plain array is countable");
        assert_eq!(count.nodes, 2);
        assert!(!count.capped);
    }

    #[test]
    fn counts_nested_children() {
        let structure = json!([
            { "id": "a", "children": [{ "id": "b", "children": [{ "id": "c" }] }] },
            { "id": "d" }
        ]);
        assert_eq!(count_nodes(&structure).map(|count| count.nodes), Some(4));
    }

    #[test]
    fn a_node_without_a_children_field_is_a_leaf() {
        // Absent is different from malformed.
        let structure = json!([{ "id": "a" }, { "id": "b", "children": [] }]);
        assert_eq!(count_nodes(&structure).map(|count| count.nodes), Some(2));
    }

    #[test]
    fn an_empty_array_is_a_genuine_zero() {
        let count = count_nodes(&json!([])).expect("an empty array is countable");
        assert_eq!(count.nodes, 0);
        assert!(!count.capped);
    }

    #[test]
    fn an_unrecognized_structure_is_not_a_count_of_zero() {
        for payload in [
            json!(null),
            json!({}),
            json!({ "documents": [] }),
            json!("nope"),
            json!(7),
            json!([null]),
            json!(["not a node"]),
            json!([{ "id": "a", "children": [null] }]),
            json!([{ "id": "a", "children": { "id": "b" } }]),
            json!([{ "id": "a", "children": "b" }]),
            json!([{ "id": "a", "children": 3 }]),
            json!([{ "id": "a", "children": [{ "id": "b", "children": {} }] }]),
        ] {
            assert_eq!(
                count_nodes(&payload),
                None,
                "{payload} was reported as a count"
            );
        }
    }

    #[test]
    fn a_deep_structure_does_not_overflow_the_stack() {
        // The big stack is for serde_json's recursive `Drop` of the fixture,
        // not for `count_nodes`.
        const DEPTH: usize = 100_000;
        const STACK: usize = 128 * 1024 * 1024;

        let counted = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(|| {
                // Moved into the parent: `json!` would deep-copy each level.
                let mut node = json!({ "id": "leaf" });
                for _ in 0..DEPTH {
                    let mut level = serde_json::Map::new();
                    level.insert("id".to_string(), Value::String("n".to_string()));
                    level.insert("children".to_string(), Value::Array(vec![node]));
                    node = Value::Object(level);
                }
                count_nodes(&Value::Array(vec![node]))
            })
            .expect("spawn")
            .join()
            .expect("join");
        let counted = counted.expect("a deep array is countable");
        assert_eq!(counted.nodes, MAX_COUNTED_NODES);
        assert!(counted.capped, "the node cap was not reported");
    }

    #[test]
    fn missing_counts_render_as_unknown() {
        let collection = json!({ "id": "c1", "name": "Eng" });
        let counts = Counts::default();
        assert_eq!(count_label(&collection, &counts), UNKNOWN_COUNT);
    }

    #[test]
    fn known_counts_render_as_numbers() {
        let collection = json!({ "id": "c1", "name": "Eng" });
        let counts = Counts {
            counted: HashMap::from([("c1".to_string(), 7)]),
            capped: HashSet::new(),
        };
        assert_eq!(count_label(&collection, &counts), "7");
    }

    #[test]
    fn a_capped_count_is_marked_as_a_floor() {
        let collection = json!({ "id": "c1", "name": "Eng" });
        let counts = Counts {
            counted: HashMap::from([("c1".to_string(), MAX_COUNTED_NODES)]),
            capped: HashSet::from(["c1".to_string()]),
        };
        assert_eq!(
            count_label(&collection, &counts),
            format!("{MAX_COUNTED_NODES}+"),
            "a capped walk must not be shown as an exact count"
        );
    }

    #[test]
    fn the_table_shows_name_id_and_count() {
        let collections = vec![
            json!({ "id": "6f1c-eng", "name": "Engineering" }),
            json!({ "id": "8a2d-hr", "name": "Human Resources" }),
            json!({ "id": "9b3e-x", "name": "\u{4e2d}\u{6587}\u{96c6}\u{5408}" }),
        ];
        let counts = Counts {
            counted: HashMap::from([("6f1c-eng".to_string(), 12), ("8a2d-hr".to_string(), 0)]),
            capped: HashSet::new(),
        };
        // Golden file, including alignment past a double-width CJK name.
        assert_eq!(
            format!("{}\n", table(&collections, Some(&counts))),
            include_str!("../../tests/golden/collections_list_table.txt")
        );
    }

    #[test]
    fn an_empty_list_renders_a_placeholder_not_a_bare_header() {
        assert_eq!(table(&[], Some(&Counts::default())), "(no items)");
        assert_eq!(table(&[], None), "(no items)");
    }

    #[test]
    fn without_counts_the_table_has_no_documents_column() {
        let collections = vec![
            json!({ "id": "6f1c-eng", "name": "Engineering" }),
            json!({ "id": "8a2d-hr", "name": "Human Resources" }),
        ];
        assert_eq!(
            table(&collections, None),
            "NAME             ID\n\
             Engineering      6f1c-eng\n\
             Human Resources  8a2d-hr"
        );
    }
}
