//! `otl docs export --collection <id> --out <dir>`.
//!
//! The collection is enumerated with auto-pagination, the tree is rebuilt
//! from `parentDocumentId`, and each document becomes one markdown file
//! named through [`crate::export`]. Each file opens with the
//! [`super::frontmatter`] block, since a file name cannot be turned back
//! into a document id. A failing document does not end the export:
//! failures are summarized and become exit code 9 (partial failure).

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use anyhow::anyhow;
use clap::Args;

use crate::config::Overrides;
use crate::exit::CliError;
use crate::export::Names;
use crate::fields;
use crate::render::{self, OutputMode};
use crate::session::Session;
use crate::stdio;
use crate::text;

use super::dir::{self, Dir, Durability};
use super::frontmatter;
use super::outdir::{self, Prepared};
use super::target::{self, TempNames};
use super::tree::{self, Plan};

/// Operation that enumerates a collection's documents (auto-paginated).
const LIST_OPERATION: &str = "documents.list";
/// Operation that fetches one document's markdown.
const INFO_OPERATION: &str = "documents.info";
/// Extension of every written file.
const EXTENSION: &str = "md";
/// Maximum number of failures listed individually in the final summary.
const MAX_LISTED_FAILURES: usize = 20;

/// Arguments for `otl docs export`.
#[derive(Debug, Args)]
#[command(after_long_help = "API contracts:
  This command enumerates documents with documents.list and fetches each
  document with documents.info.

  Inspect them with:
    otl api describe documents.list --json
    otl api describe documents.info --json

File shape:
  Each file opens with a YAML frontmatter block naming the document, so a
  local copy can be written back:

    ---
    outline_id: \"55baa74a-bad1-4b16-a0d0-ec103c656b8e\"
    outline_url_id: \"engKBTOaWe\"
    title: \"Billing dunning\"
    revision: 15
    updated_at: \"2026-08-27T16:17:58.967Z\"
    ---

  `otl docs create --file` and `otl docs update --file` remove that block
  before sending, so it never becomes document text; `otl docs update`
  additionally takes the document id from it (making the ID argument
  optional) and pins the write to the recorded revision, so a copy the
  document has moved past is refused (exit 2, nothing sent) rather than
  written. Fields the server did not send are omitted, not null. Pass
  --no-front-matter for plain markdown with no block at all.

JSON shape:
  The markdown files are the output; --json prints a summary of the run,
  an object this CLI authors rather than anything the server sent:

    {
      \"out\": \"./backup\",            // directory written into
      \"complete\": true,              // every enumerated document written
      \"enumeration_truncated\": false,// the CLI's page cap cut the listing
      \"limit_reached\": false,        // --limit cut it, because you asked
      \"durable\": true,               // writes were flushed to disk;
                                      // null = this platform cannot confirm
      \"stray\": [],                   // temporary files left behind, if any
      \"exported\": [\"Alpha.md\", \"Alpha/Beta.md\"],  // paths written,
                                      // relative to \"out\"
      \"failed\": [ { \"id\", \"label\", \"reason\" } ]
    }

  The test for \"this backup is usable\" is `complete == true && durable !=
  false`. A `durable` of null is not a failure. In `failed[]`, `id` is null
  for a listing row that never had one, so a retry script can act on the
  entries where `id != null` and report the rest.")]
pub struct ExportArgs {
    /// Collection to export (its id).
    #[arg(long, value_name = "ID")]
    pub collection: String,

    /// Directory to write the markdown files into (created if missing).
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,

    /// Stop after N documents (a warning says so on stderr).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub limit: Option<u64>,

    /// Write into a directory that already has contents, replacing files.
    #[arg(long)]
    pub overwrite: bool,

    /// Write plain markdown, without the YAML block naming each document
    /// (a file exported this way cannot be written back by id).
    #[arg(long)]
    pub no_front_matter: bool,
}

/// One document that could not be exported.
struct Failure {
    /// The document's id, raw, so a script can feed it back to the API.
    /// `None` for a listing row that carried no usable id.
    id: Option<String>,
    /// How this failure is named to a human: the id, or the row's position
    /// in the listing. Server-controlled, so the summary quotes it through
    /// [`text::quote`].
    label: String,
    /// Why it failed (already sanitized: it comes from a `CliError` or an
    /// `io::ErrorKind`, never from raw server text).
    reason: String,
}

/// Run `otl docs export`.
pub fn run(cmd: &ExportArgs, mode: OutputMode, overrides: &Overrides) -> Result<(), CliError> {
    // Local checks first: a bad output directory must not cost a request.
    let prepared: Prepared = outdir::prepare_out_dir(&cmd.out, cmd.overwrite)?;
    let root = prepared.root;
    let root_dir = Dir::open(root.clone())
        .map_err(|reason| CliError::usage(anyhow!("{}: {reason}", root.display())))?;
    let session = Session::open(overrides)?;
    let args = vec![("collectionId".to_string(), cmd.collection.clone())];
    let documents = session.call_rows(LIST_OPERATION, &args, cmd.limit)?;
    let plan = tree::plan(&documents.items);
    if plan.is_empty() && plan.unusable().is_empty() {
        stdio::write_diagnostic_line("notice: this collection has no documents to export");
    } else if !plan.is_empty() {
        stdio::write_diagnostic_line(&format!("exporting {} document(s)...", plan.len()));
    }
    let mut export = Export::new(&session, cmd, &root, &documents);
    // A row the listing could not identify still counts as a missing
    // document.
    for unusable in plan.unusable() {
        export.fail_unusable(unusable.label(), unusable.reason.to_string());
    }
    export.write_level(&root_dir, &plan, &plan.roots, 0, &mut Names::new());
    export.flush(&root_dir);
    // Directories this run created have their names in their parents.
    for parent in &prepared.new_entries {
        let outcome = dir::flush_directory(parent);
        export.record_durability(parent, outcome);
    }
    export.finish(mode)
}

/// State carried through the recursive write.
struct Export<'a> {
    session: &'a Session,
    overwrite: bool,
    /// Whether each file opens with the block naming its document.
    front_matter: bool,
    root: &'a Path,
    written: Vec<String>,
    failures: Vec<Failure>,
    /// Whether the depth-cap warning has already been printed.
    flattened: bool,
    /// Unpredictable names for the temporary files documents are written
    /// through.
    temp_names: TempNames,
    /// Filesystem identity of every file this run has written. A backstop
    /// for names the filesystem treats as equal even though [`Names`] does
    /// not, checked before each write.
    written_ids: HashSet<dir::FileId>,
    /// Why the enumeration stopped short in a way the caller did not ask
    /// for, if it did.
    truncated: Option<engine::Truncation>,
    /// Whether `--limit` is what stopped the enumeration.
    limited: bool,
    /// Temporary files that survived a successful publish, each a hidden
    /// copy of a document.
    stray: Vec<String>,
    /// True when a directory could not be flushed because this platform
    /// offers no way to do it, as opposed to because the flush failed.
    durability_unconfirmed: bool,
    /// Directories whose entries could not be flushed to disk. Reaches the
    /// exit code and the JSON summary, not only stderr.
    undurable: Vec<String>,
}

impl<'a> Export<'a> {
    /// Start an export run.
    fn new(
        session: &'a Session,
        cmd: &ExportArgs,
        root: &'a Path,
        documents: &crate::session::Rows,
    ) -> Self {
        Self {
            session,
            overwrite: cmd.overwrite,
            front_matter: !cmd.no_front_matter,
            root,
            written: Vec::new(),
            failures: Vec::new(),
            flattened: false,
            temp_names: TempNames::new(),
            written_ids: HashSet::new(),
            undurable: Vec::new(),
            stray: Vec::new(),
            durability_unconfirmed: false,
            // Only truncation the caller did not ask for makes the export
            // incomplete; `--limit N` stays exit 0.
            truncated: documents.incomplete().copied(),
            limited: documents.truncation.is_some() && documents.incomplete().is_none(),
        }
    }

    /// Write every node of one directory level, recursing into children.
    ///
    /// `names` is the claimed-name set of `dir`; uniqueness is per
    /// directory. Past [`tree::MAX_DEPTH`] children are flattened through a
    /// queue rather than recursion, so a deep chain cannot overflow the
    /// stack.
    fn write_level(
        &mut self,
        dir: &Dir,
        plan: &Plan<'_>,
        nodes: &[usize],
        depth: usize,
        names: &mut Names,
    ) {
        let mut pending: VecDeque<usize> = nodes.iter().copied().collect();
        while let Some(node) = pending.pop_front() {
            let children = plan.children(node);
            let stem = names.claim(plan.title(node));
            if children.is_empty() {
                self.write_document(dir, plan, node, &stem);
                continue;
            }
            if depth >= tree::MAX_DEPTH {
                // Children are flattened into this directory rather than
                // dropped; `names` keeps them unique.
                self.write_document(dir, plan, node, &stem);
                self.warn_flattened();
                pending.extend(children.iter().copied());
                continue;
            }
            self.write_branch(dir, plan, node, &stem, children, depth);
        }
    }

    /// Write a document that has children: its own file plus a directory of
    /// the same name holding it and its descendants.
    fn write_branch(
        &mut self,
        dir: &Dir,
        plan: &Plan<'_>,
        node: usize,
        stem: &str,
        children: &[usize],
        depth: usize,
    ) {
        let child_dir = match dir.child(self.root, stem) {
            Ok(child_dir) => child_dir,
            Err(reason) => {
                // The whole subtree lives in that directory, so every
                // descendant failed too.
                self.fail(plan.id(node), reason.clone());
                for descendant in plan.descendants(node) {
                    self.fail(plan.id(descendant), reason.clone());
                }
                return;
            }
        };
        let mut child_names = Names::new();
        // The parent's own file lives inside its directory and shares its
        // name, claimed there before any child can take it.
        let own = child_names.claim_exact(stem);
        self.write_document(&child_dir, plan, node, &own);
        self.write_level(&child_dir, plan, children, depth + 1, &mut child_names);
        self.flush(&child_dir);
    }

    /// Flush one directory, recording a failure to do so.
    ///
    /// Also the last verification of this directory.
    fn flush(&mut self, dir: &Dir) {
        self.record_durability(dir.path(), dir.sync());
    }

    /// Fold one flush outcome into the run's durability verdict.
    ///
    /// Flushed, failed, or unconfirmed on this platform (not a failure, not
    /// a confirmation).
    fn record_durability(&mut self, path: &Path, outcome: Result<Durability, String>) {
        match outcome {
            Ok(Durability::Flushed) => {}
            Ok(Durability::Unconfirmed) => self.durability_unconfirmed = true,
            Err(reason) => {
                stdio::write_diagnostic_line(&format!(
                    "warning: could not flush {} to disk: {reason}",
                    path.display()
                ));
                self.undurable.push(format!("{}: {reason}", path.display()));
            }
        }
    }

    /// Refuse a destination that is a file this run already wrote.
    ///
    /// Checked before writing, because `rename` installs a new inode. Only
    /// `--overwrite` needs it; the no-replace link refuses such a collision
    /// itself.
    fn check_not_already_taken(&self, dest: &Path) -> Result<(), String> {
        let Some(existing) = target::existing_identity(dest) else {
            return Ok(());
        };
        if !self.written_ids.contains(&existing) {
            return Ok(());
        }
        Err(
            "another document in this export already occupies this file: \
             the filesystem treats their two names as one directory entry, \
             so writing this one would lose the other"
                .to_string(),
        )
    }

    /// Fetch and write one document.
    fn write_document(&mut self, dir: &Dir, plan: &Plan<'_>, node: usize, stem: &str) {
        let id = plan.id(node);
        let file_name = format!("{stem}.{EXTENSION}");
        let markdown = match self.fetch_markdown(id) {
            Ok(markdown) => markdown,
            Err(error) => {
                self.fail(id, error.to_string());
                return;
            }
        };
        if let Err(reason) = self.check_not_already_taken(&dir.path().join(&file_name)) {
            return self.fail(id, reason);
        }
        let written = target::write_atomically(
            dir,
            &file_name,
            EXTENSION,
            &mut self.temp_names,
            &markdown,
            self.overwrite,
        );
        let written = match written {
            Ok(written) => written,
            Err(reason) => return self.fail(id, reason),
        };
        // Compared by identity, not by path: a directory swapped and restored
        // during the write would pass a path check.
        if let Err(reason) = target::confirm_landing(self.root, &written.path, written.id) {
            return self.fail(id, reason);
        }
        self.record_stray(written.stray.as_deref());
        if let Some(identity) = written
            .id
            .or_else(|| target::existing_identity(&written.path))
        {
            self.written_ids.insert(identity);
        }
        self.record(&written.path);
    }

    /// Report a temporary file that outlived a successful publish.
    ///
    /// Not a failure, but the leftover is a hidden full copy of the
    /// document, so it is warned about and listed in the JSON.
    fn record_stray(&mut self, stray: Option<&Path>) {
        let Some(stray) = stray else {
            return;
        };
        stdio::write_diagnostic_line(&format!(
            "warning: could not remove the temporary file {}; it is a \
             complete copy of this document and should be deleted",
            stray.display()
        ));
        self.stray.push(stray.display().to_string());
    }

    /// The file contents for one document: the frontmatter block, then the
    /// markdown with a title heading.
    ///
    /// Outline keeps the title out of `text`, so a heading is added unless
    /// the body already opens with one. A missing or null `text` is an
    /// error, since the file would look like an empty document; an empty
    /// string is written as is.
    fn fetch_markdown(&self, id: &str) -> Result<String, CliError> {
        let args = [("id".to_string(), id.to_string())];
        let document = self.session.call_data(INFO_OPERATION, &args)?;
        let title = fields::string_at(&document, "/title").unwrap_or_default();
        let text = fields::string_at(&document, "/text").ok_or_else(|| {
            CliError::failure(anyhow!(
                "the server returned no markdown body for this document; \
                 refusing to write a file that would look like an empty one"
            ))
        })?;
        let body = if text.trim_start().starts_with("# ") || title.is_empty() {
            with_trailing_newline(text)
        } else {
            with_trailing_newline(&format!("# {title}\n\n{text}"))
        };
        let Some(block) = self
            .front_matter
            .then(|| frontmatter::block(&document))
            .flatten()
        else {
            return Ok(body);
        };
        Ok(format!("{block}\n{body}"))
    }

    /// Record a written file, by its path relative to the output directory.
    fn record(&mut self, path: &Path) {
        let shown = path
            .strip_prefix(self.root)
            .unwrap_or(path)
            .display()
            .to_string();
        self.written.push(shown);
    }

    /// Record one failed document.
    fn fail(&mut self, id: &str, reason: String) {
        self.record_failure(Some(id.to_string()), id.to_string(), reason);
    }

    /// Record a listing row that never became a document.
    ///
    /// No id; the label carries the row's position instead.
    fn fail_unusable(&mut self, label: String, reason: String) {
        self.record_failure(None, label, reason);
    }

    /// Record one failure.
    fn record_failure(&mut self, id: Option<String>, label: String, reason: String) {
        self.failures.push(Failure { id, label, reason });
    }

    /// Warn once that the hierarchy was deeper than the export mirrors.
    fn warn_flattened(&mut self) {
        if std::mem::replace(&mut self.flattened, true) {
            return;
        }
        stdio::write_diagnostic_line(&format!(
            "warning: the document tree is deeper than {} levels; documents \
             below that were written next to their parent instead of under it",
            tree::MAX_DEPTH
        ));
    }

    /// Print the result and pick the exit status.
    ///
    /// Exit 9 (partial failure) covers failed documents, a truncated
    /// enumeration, and directories that could not be flushed to disk.
    fn finish(self, mode: OutputMode) -> Result<(), CliError> {
        match mode {
            OutputMode::Json => self.print_json()?,
            OutputMode::Table => self.print_paths()?,
        }
        stdio::write_diagnostic_line(&format!(
            "exported {} document(s) to {}",
            self.written.len(),
            self.root.display()
        ));
        if self.durability_unconfirmed {
            stdio::write_diagnostic_line(
                "notice: this platform cannot flush a directory through the \
                 standard library, so whether the exported file names survive \
                 a crash could not be confirmed (the JSON summary reports \
                 \"durable\": null)",
            );
        }
        let reasons = self.shortfalls();
        if reasons.is_empty() {
            return Ok(());
        }
        Err(CliError::partial(anyhow!("{}", reasons.join("\n"))))
    }

    /// The durability verdict, as a JSON tri-state. `None` (`null`) means
    /// this platform cannot flush a directory.
    fn durable(&self) -> Option<bool> {
        if !self.undurable.is_empty() {
            return Some(false);
        }
        if self.durability_unconfirmed {
            return None;
        }
        Some(true)
    }

    /// Whether the export delivered everything it was asked for, durably.
    fn is_complete(&self) -> bool {
        self.failures.is_empty() && self.truncated.is_none() && self.undurable.is_empty()
    }

    /// Every way this run fell short of what it promised, in words.
    fn shortfalls(&self) -> Vec<String> {
        let mut reasons: Vec<String> = Vec::new();
        if !self.undurable.is_empty() {
            reasons.push(format!(
                "{} director{} could not be flushed to disk, so the files \
                 written there are readable now but are not known to survive \
                 a crash:\n  {}",
                self.undurable.len(),
                if self.undurable.len() == 1 {
                    "y"
                } else {
                    "ies"
                },
                self.undurable.join("\n  ")
            ));
        }
        if let Some(truncation) = &self.truncated {
            reasons.push(format!(
                "the collection listing stopped after {} document(s) before \
                 the collection was exhausted, so documents beyond that were \
                 never fetched; this export is NOT a complete copy of the \
                 collection",
                truncation.fetched
            ));
        }
        if !self.failures.is_empty() {
            reasons.push(self.failure_summary());
        }
        reasons
    }

    /// The written paths, one per line (the scriptable form of the result).
    fn print_paths(&self) -> Result<(), CliError> {
        if self.written.is_empty() {
            return Ok(());
        }
        stdio::write_data(&format!("{}\n", self.written.join("\n")))
    }

    /// A machine-readable summary of the whole export.
    ///
    /// The fields are documented in the command's `after_long_help`.
    fn print_json(&self) -> Result<(), CliError> {
        let payload = serde_json::json!({
            "out": self.root.display().to_string(),
            "complete": self.is_complete(),
            "enumeration_truncated": self.truncated.is_some(),
            "limit_reached": self.limited,
            "durable": self.durable(),
            "stray": self.stray,
            "exported": self.written,
            "failed": self
                .failures
                .iter()
                .map(|failure| serde_json::json!({
                    "id": failure.id,
                    "label": failure.label,
                    "reason": failure.reason,
                }))
                .collect::<Vec<_>>(),
        });
        let rendered = render::render_json(&payload)
            .map_err(|error| CliError::failure(anyhow!("failed to render summary: {error}")))?;
        stdio::write_data_line(&rendered)
    }

    /// The end-of-run failure report.
    fn failure_summary(&self) -> String {
        let mut lines = vec![format!(
            "{} of {} document(s) could not be exported:",
            self.failures.len(),
            self.failures.len() + self.written.len()
        )];
        lines.extend(
            self.failures
                .iter()
                .take(MAX_LISTED_FAILURES)
                .map(|failure| format!("  {}: {}", text::quote(&failure.label), failure.reason)),
        );
        if self.failures.len() > MAX_LISTED_FAILURES {
            lines.push(format!(
                "  ... and {} more",
                self.failures.len() - MAX_LISTED_FAILURES
            ));
        }
        lines.join("\n")
    }
}

/// `text` with exactly one trailing newline.
fn with_trailing_newline(text: &str) -> String {
    if text.ends_with('\n') {
        return text.to_string();
    }
    format!("{text}\n")
}
