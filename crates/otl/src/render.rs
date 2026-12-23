//! Dual-state output rendering.
//!
//! stdout carries data in one of two states (per the CLI contract):
//!
//! - `Json`: pretty JSON, jq-consumable, no color or decoration. Chosen by
//!   `--json` or whenever stdout is not a TTY.
//! - `Table`: a table for list-shaped payloads, chosen only on a TTY.
//!   Columns are ranked from the operation's compiled response schema by
//!   one generic policy, and the payload decides which are shown. Other
//!   payloads fall back to JSON.
//!
//! Nothing here emits ANSI escapes, and cell text is scrubbed of control
//! characters. Any future decoration must be gated on [`OutputMode::Table`].

use engine::{FieldSpec, ParamType};
use serde_json::{Map, Value};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Maximum number of columns shown in a table.
const MAX_TABLE_COLUMNS: usize = 4;
/// Maximum terminal width (in columns, not characters) of one table cell,
/// including the truncation marker.
const MAX_CELL_WIDTH: usize = 40;
/// Maximum number of grapheme clusters kept in one table cell, since
/// zero-width codepoints make display width no resource bound.
const MAX_CELL_CLUSTERS: usize = 200;
/// Maximum number of codepoints kept in one table cell, since one grapheme
/// cluster can absorb unlimited combining marks.
const MAX_CELL_CHARS: usize = 400;
/// Marker appended to truncated cells.
const TRUNCATION_MARK: &str = "\u{2026}"; // …
/// Shown in place of a character that must not reach the terminal but whose
/// presence the reader should see.
const REPLACEMENT: char = '\u{fffd}';
/// Gap between table columns.
const COLUMN_GAP: &str = "  ";
/// Placeholder printed for an empty list in table mode.
const EMPTY_LIST_PLACEHOLDER: &str = "(no items)";
/// Schema `format` marking a field as an opaque identifier.
const UUID_FORMAT: &str = "uuid";
/// Schema `format` marking a field as a timestamp.
const DATE_TIME_FORMAT: &str = "date-time";
/// The conventional identifier field name, used only when no field carries
/// a `uuid` format (some schemas type their ids as plain strings).
const ID_FIELD: &str = "id";

/// How data is rendered on stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Raw pretty JSON, no decoration.
    Json,
    /// Human-readable table for list-shaped data (TTY only).
    Table,
}

/// Resolve the output mode: `--json` always wins, then TTY detection.
///
/// Non-TTY stdout always gets JSON, which also guarantees ANSI-free output
/// for pipes and redirects.
pub fn resolve_mode(json_flag: bool, stdout_is_tty: bool) -> OutputMode {
    if json_flag || !stdout_is_tty {
        OutputMode::Json
    } else {
        OutputMode::Table
    }
}

/// Render a response payload for the given mode (without trailing newline).
///
/// `schema` describes one item of the operation's response payload, as
/// compiled into the IR; pass an empty slice when the shape is unknown.
/// In table mode, payloads that are not a list of objects fall back to
/// pretty JSON so every payload shape stays renderable.
pub fn render(
    payload: &Value,
    mode: OutputMode,
    schema: &[FieldSpec],
) -> Result<String, serde_json::Error> {
    match mode {
        OutputMode::Json => serde_json::to_string_pretty(payload),
        OutputMode::Table => match try_render_table(payload, schema) {
            Some(table) => Ok(table),
            None => serde_json::to_string_pretty(payload),
        },
    }
}

/// Render a payload as JSON, with no schema involved. For callers that only
/// ever emit JSON.
pub fn render_json(payload: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(payload)
}

/// Render JSON that `otl` authored, scrubbing every string and key in it
/// with [`crate::stdio::scrub_terminal_controls`].
///
/// A server response rendered by [`render`] is exempt so it round-trips
/// (see [`crate::text`]). An object this CLI writes, such as `otl doctor`'s
/// report, round-trips nothing and carries foreign text, so it is scrubbed.
pub fn render_json_scrubbed(payload: &Value) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(&scrub_value(payload))
}

/// Deep-copy a JSON value with every string scrubbed.
fn scrub_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::stdio::scrub_terminal_controls(text)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_value).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, item)| {
                    (
                        crate::stdio::scrub_terminal_controls(key),
                        scrub_value(item),
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Render a table with caller-chosen columns.
///
/// For the curated commands, which pick their own columns instead of
/// letting [`select_columns`] guess. Shorter rows are padded with empty
/// cells and extra cells are dropped.
pub fn render_columns(headers: &[&str], rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return EMPTY_LIST_PLACEHOLDER.to_string();
    }
    let header: Vec<String> = headers.iter().map(|name| sanitize_cell(name)).collect();
    let body: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            (0..header.len())
                .map(|index| {
                    row.get(index)
                        .map(|cell| sanitize_cell(cell))
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    layout_table(&header, &body)
}

/// Render label/value pairs as an aligned two-column block.
///
/// For curated commands that report one object (`otl docs create`).
/// Values are scrubbed of control characters but not truncated, so a
/// document URL stays whole.
pub fn render_pairs(pairs: &[(&str, String)]) -> String {
    let labels: Vec<String> = pairs
        .iter()
        .map(|(label, _)| scrub_control_chars(label))
        .collect();
    let Some(width) = labels.iter().map(|label| display_width(label)).max() else {
        return String::new();
    };
    pairs
        .iter()
        .zip(labels.iter())
        .map(|((_, value), label)| {
            format!(
                "{}{COLUMN_GAP}{}",
                pad_to_width(label, width),
                scrub_control_chars(value)
            )
            .trim_end()
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replace control characters (ANSI escapes, newlines, tabs) with spaces.
///
/// Unlike [`sanitize_cell`], this does not truncate.
fn scrub_control_chars(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The terminal column width of `text`, summed over grapheme clusters.
///
/// Public for [`crate::pager`], which measures how many rows a line wraps
/// onto.
pub fn display_columns(text: &str) -> usize {
    display_width(text)
}

/// Render a list of objects as a table, or `None` when the payload does
/// not have that shape.
fn try_render_table(payload: &Value, schema: &[FieldSpec]) -> Option<String> {
    let rows = payload.as_array()?;
    if rows.is_empty() {
        return Some(EMPTY_LIST_PLACEHOLDER.to_string());
    }
    let objects: Vec<_> = rows.iter().map(Value::as_object).collect::<Option<_>>()?;
    let columns = select_columns(&objects, schema);
    if columns.is_empty() {
        return None;
    }

    let header: Vec<String> = columns.iter().map(|key| sanitize_cell(key)).collect();
    let body: Vec<Vec<String>> = objects
        .iter()
        .map(|row| columns.iter().map(|key| cell_text(row.get(*key))).collect())
        .collect();
    Some(layout_table(&header, &body))
}

/// Pick up to [`MAX_TABLE_COLUMNS`] columns, from the response schema when
/// it describes this payload and from the data itself otherwise.
///
/// The schema supplies the ranking. A schema field is a candidate only if
/// some row has content for it, since the vendored spec declares no
/// `required` list for any response. The top candidates win, in ranked
/// order, independent of row order and map iteration order. When the schema
/// contributes no candidate, columns are picked from the data.
fn select_columns<'a>(rows: &[&'a Map<String, Value>], schema: &'a [FieldSpec]) -> Vec<&'a str> {
    let from_schema: Vec<&'a str> = rank_schema_columns(schema)
        .into_iter()
        .filter(|key| rows.iter().any(|row| has_content(row.get(*key))))
        .take(MAX_TABLE_COLUMNS)
        .collect();
    if from_schema.is_empty() {
        return select_data_columns(rows);
    }
    from_schema
}

/// Whether a value would render as anything the reader can see.
///
/// Strings are judged after [`clean_char`], so `"\u{1b}"` or `"\u{200b}"`
/// alone is not content. Absent and `null` are empty; `false` and `0` are
/// content.
fn has_content(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => renders_visibly(text),
        Some(_) => true,
    }
}

/// Whether the cell this text renders to would occupy any terminal column.
///
/// Runs the same [`clean_char`] as [`sanitize_cell`], then asks whether any
/// grapheme cluster is both printable and non-zero-width.
fn renders_visibly(raw: &str) -> bool {
    let cleaned: String = raw.chars().filter_map(clean_char).collect();
    cleaned.graphemes(true).any(|cluster| {
        let printable = cluster.chars().any(|c| !c.is_whitespace());
        printable && display_width_of(cluster) > 0
    })
}

/// Rank every displayable schema field, best column first:
///
/// 1. anything not displayable as a single value (objects, arrays, unions)
///    is dropped;
/// 2. the identity column is the first `uuid`-formatted field that cannot be
///    null, or else a field named `id`;
/// 3. the label column is the first plain string that cannot be null,
///    preferring one not marked `readOnly` (the name the user gave);
/// 4. then the timestamps that cannot be null, in declaration order;
/// 5. then the remaining fields that cannot be null, then the nullable ones.
///
/// Ties are broken by declaration order. The full ranking is returned; the
/// caller drops fields the payload does not carry.
fn rank_schema_columns(schema: &[FieldSpec]) -> Vec<&str> {
    let scalars: Vec<&FieldSpec> = schema
        .iter()
        .filter(|field| field.depth == 0 && field.ty != ParamType::Json)
        .collect();
    let identity = scalars
        .iter()
        .position(|f| f.format == UUID_FORMAT && !f.nullable)
        .or_else(|| scalars.iter().position(|f| f.name == ID_FIELD));
    let label = scalars
        .iter()
        .enumerate()
        .filter(|(index, f)| Some(*index) != identity && is_plain_label(f))
        .min_by_key(|(index, f)| (f.read_only, *index))
        .map(|(index, _)| index);

    let chosen = |index: usize| Some(index) == identity || Some(index) == label;
    let rest = scalars
        .iter()
        .enumerate()
        .filter(|(index, _)| !chosen(*index));
    let timestamps = rest
        .clone()
        .filter(|(_, f)| f.format == DATE_TIME_FORMAT && !f.nullable);
    let non_null = rest
        .clone()
        .filter(|(_, f)| f.format != DATE_TIME_FORMAT && !f.nullable);
    let nullable = rest.filter(|(_, f)| f.nullable);

    identity
        .into_iter()
        .chain(label)
        .chain(timestamps.chain(non_null).chain(nullable).map(|(i, _)| i))
        .map(|index| scalars[index].name.as_ref())
        .collect()
}

/// Whether a field reads as the object's human label: a string the schema
/// constrains no further (an id, timestamp, URL or e-mail all carry a
/// `format`) and that cannot be null.
fn is_plain_label(field: &FieldSpec) -> bool {
    field.ty == ParamType::String && field.format.is_empty() && !field.nullable
}

/// Pick columns from the response itself, for payloads no schema describes.
///
/// The same payload always yields the same header:
///
/// - candidates are the union of the keys of every row;
/// - ordering is by fixed priority, then key name;
/// - a key whose value is a container in any row is dropped;
/// - a key with no [`has_content`] value in any row is dropped.
fn select_data_columns<'a>(rows: &[&'a Map<String, Value>]) -> Vec<&'a str> {
    let mut candidates: Vec<&str> = Vec::new();
    for row in rows {
        for key in row.keys() {
            if !candidates.contains(&key.as_str()) {
                candidates.push(key);
            }
        }
    }
    let mut columns: Vec<&str> = candidates
        .into_iter()
        .filter(|key| {
            rows.iter()
                .filter_map(|row| row.get(*key))
                .all(|value| !value.is_object() && !value.is_array())
        })
        .filter(|key| rows.iter().any(|row| has_content(row.get(*key))))
        .collect();
    columns.sort_by(|left, right| {
        key_priority(left)
            .cmp(&key_priority(right))
            .then_with(|| left.cmp(right))
    });
    columns.truncate(MAX_TABLE_COLUMNS);
    columns
}

/// Ranking used to auto-pick key columns without a schema; lower is better.
/// Ties are broken by key name in [`select_data_columns`], never by input
/// order.
fn key_priority(key: &str) -> u8 {
    match key {
        "id" => 0,
        "title" => 1,
        "name" => 2,
        "updatedAt" => 3,
        _ if key.ends_with("At") => 4,
        // Foreign-key-ish columns are usually noise next to `id`.
        _ if key.ends_with("Id") => 6,
        _ => 5,
    }
}

/// The display text of one cell.
fn cell_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => sanitize_cell(text),
        Some(other) => sanitize_cell(&other.to_string()),
    }
}

/// How one character is rendered in a cell, or `None` when it is dropped.
///
/// The match over [`crate::text::Hazard`] is exhaustive so a new category
/// must be decided here:
///
/// - a control character becomes a space, since most stand where one
///   belongs (a newline or tab in a title);
/// - a bidi format character becomes U+FFFD: an unterminated override would
///   reorder the rest of the row, and dropping it would hide the attempt;
/// - an invisible character is dropped, since it occupies no column;
/// - a joiner is kept: it is part of emoji ligatures and correctly spelled
///   Persian and Hindi, and affects only the characters it joins.
fn clean_char(c: char) -> Option<char> {
    match crate::text::hazard(c) {
        None | Some(crate::text::Hazard::Joiner) => Some(c),
        Some(crate::text::Hazard::Control) => Some(' '),
        Some(crate::text::Hazard::BidiFormat) => Some(REPLACEMENT),
        Some(crate::text::Hazard::Invisible) => None,
    }
}

/// Replace control characters (ANSI escapes, newlines, tabs) with spaces,
/// mark bidi format characters, drop invisible ones, and truncate the cell to
/// fit every cell limit.
///
/// Truncation works on grapheme clusters, so an emoji ligature is never
/// split. Whichever limit trips first truncates: display width
/// ([`MAX_CELL_WIDTH`]), cluster count ([`MAX_CELL_CLUSTERS`]) or codepoint
/// count ([`MAX_CELL_CHARS`]).
fn sanitize_cell(raw: &str) -> String {
    let cleaned: String = raw.chars().filter_map(clean_char).collect();
    if fits_cell(&cleaned) {
        return cleaned;
    }

    let width_budget = MAX_CELL_WIDTH.saturating_sub(display_width_of(TRUNCATION_MARK));
    let mut truncated = String::new();
    let mut width = 0;
    let mut chars = 0;
    for (index, cluster) in cleaned.graphemes(true).enumerate() {
        let next_width = width + display_width_of(cluster);
        let next_chars = chars + cluster.chars().count();
        if next_width > width_budget
            || index + 1 >= MAX_CELL_CLUSTERS
            || next_chars > MAX_CELL_CHARS
        {
            break;
        }
        truncated.push_str(cluster);
        width = next_width;
        chars = next_chars;
    }
    truncated.push_str(TRUNCATION_MARK);
    truncated
}

/// Whether a cell needs no truncation.
fn fits_cell(text: &str) -> bool {
    display_width(text) <= MAX_CELL_WIDTH
        && text.graphemes(true).count() <= MAX_CELL_CLUSTERS
        && text.chars().count() <= MAX_CELL_CHARS
}

/// Terminal column width of a string, summed over grapheme clusters.
///
/// Per-codepoint sums are wrong for emoji ligatures: `UnicodeWidthStr`'s
/// rules only hold when applied to a whole cluster.
fn display_width(text: &str) -> usize {
    text.graphemes(true).map(display_width_of).sum()
}

/// Terminal column width of one grapheme cluster.
fn display_width_of(cluster: &str) -> usize {
    UnicodeWidthStr::width(cluster)
}

/// Lay out header and body cells with padded, gap-separated columns.
///
/// Padding is computed from terminal display width, not character count,
/// so CJK and emoji cells stay aligned.
fn layout_table(header: &[String], body: &[Vec<String>]) -> String {
    let widths: Vec<usize> = header
        .iter()
        .enumerate()
        .map(|(index, name)| {
            body.iter()
                .map(|row| display_width(&row[index]))
                .chain([display_width(name)])
                .max()
                .unwrap_or(0)
        })
        .collect();

    let render_row = |cells: &[String]| -> String {
        let padded: Vec<String> = cells
            .iter()
            .zip(widths.iter().copied())
            .map(|(cell, width)| pad_to_width(cell, width))
            .collect();
        padded.join(COLUMN_GAP).trim_end().to_string()
    };

    let mut lines = vec![render_row(header)];
    lines.extend(body.iter().map(|row| render_row(row)));
    lines.join("\n")
}

/// Right-pad `text` with spaces until it occupies `width` terminal columns.
fn pad_to_width(text: &str, width: usize) -> String {
    let padding = width.saturating_sub(display_width(text));
    format!("{text}{}", " ".repeat(padding))
}
