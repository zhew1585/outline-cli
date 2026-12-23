//! The one-page rule of the curated list commands.
//!
//! Every case runs against each command form under the rule. The mock
//! server pages like Outline: it honours `offset` and `limit`, clamps the
//! page to its own maximum and echoes what it applied.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::Output;
use std::time::Duration;

use common::{blocking, otl_at};
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// One command form under the rule, and the operation it lists from.
struct Form {
    args: &'static [&'static str],
    operation: &'static str,
}

/// A document id `comments list` accepts.
const DOCUMENT: &str = "11111111-1111-4111-8111-111111111111";

/// Every form the rule covers.
const FORMS: &[Form] = &[
    Form {
        args: &["docs", "list"],
        operation: "documents.list",
    },
    Form {
        args: &["docs", "list", "deploy"],
        operation: "documents.search",
    },
    Form {
        args: &["docs", "search", "deploy"],
        operation: "documents.search",
    },
    Form {
        args: &["collections", "list"],
        operation: "collections.list",
    },
    Form {
        args: &["users", "list"],
        operation: "users.list",
    },
    Form {
        args: &["comments", "list", "--document", DOCUMENT],
        operation: "comments.list",
    },
];

/// Outline's own page maximum.
const SERVER_MAX_PAGE: u64 = 100;

/// A server holding `total` rows, paged like Outline.
struct Table {
    total: u64,
    max_page: u64,
    delay: Duration,
}

impl Table {
    fn of(total: u64) -> Self {
        Self {
            total,
            max_page: SERVER_MAX_PAGE,
            delay: Duration::ZERO,
        }
    }
}

/// Row `index`: every even row is a resolved comment, so the same rows
/// serve `comments list --status`.
fn row(index: u64) -> Value {
    let resolved = (index % 2 == 0).then_some("2026-01-01T00:00:00.000Z");
    json!({ "id": format!("r{index}"), "resolvedAt": resolved })
}

/// A paging parameter of a request body, `default` when absent.
fn param(request: &Request, name: &str, default: u64) -> u64 {
    let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
    body.get(name).and_then(Value::as_u64).unwrap_or(default)
}

impl Respond for Table {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let offset = param(request, "offset", 0);
        let limit = param(request, "limit", 25).min(self.max_page);
        let end = offset.saturating_add(limit).min(self.total);
        let rows: Vec<Value> = (offset.min(end)..end).map(row).collect();
        ResponseTemplate::new(200)
            .set_delay(self.delay)
            .set_body_json(json!({
                "data": rows,
                "pagination": { "offset": offset, "limit": limit },
                "ok": true,
            }))
    }
}

/// What one run showed: its output and the paging of every list request.
struct Run {
    output: Output,
    /// `(offset, limit)` of each request to the form's operation, in order.
    requests: Vec<(u64, u64)>,
}

impl Run {
    fn code(&self) -> Option<i32> {
        self.output.status.code()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }

    /// The ids printed on stdout.
    fn ids(&self) -> Vec<String> {
        let parsed: Value = serde_json::from_slice(&self.output.stdout)
            .unwrap_or_else(|_| panic!("stdout is not JSON; stderr: {}", self.stderr()));
        parsed
            .as_array()
            .expect("a JSON array")
            .iter()
            .map(|row| row["id"].as_str().expect("an id").to_string())
            .collect()
    }
}

/// Run `form` with `extra` flags against `table`.
async fn run_with(server: &MockServer, form: &Form, extra: &[&str]) -> Run {
    let mut args: Vec<String> = form.args.iter().map(|arg| arg.to_string()).collect();
    args.extend(extra.iter().map(|arg| arg.to_string()));
    args.push("--json".to_string());
    let uri = server.uri();
    let output = blocking(move || otl_at(&uri).args(&args).output().unwrap()).await;
    let wanted = format!("/api/{}", form.operation);
    let requests = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == wanted)
        .map(|request| (param(request, "offset", 0), param(request, "limit", 0)))
        .collect();
    Run { output, requests }
}

/// Run `form` with `extra` flags against a fresh server serving `table`.
async fn run(form: &Form, table: Table, extra: &[&str]) -> Run {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/api/{}", form.operation)))
        .respond_with(table)
        .mount(&server)
        .await;
    run_with(&server, form, extra).await
}

/// The ids of rows `from..to`.
fn ids(from: u64, to: u64) -> Vec<String> {
    (from..to).map(|index| format!("r{index}")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_is_one_page_of_25_rows_with_a_notice() {
    for form in FORMS {
        let run = run(form, Table::of(60), &[]).await;
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(0), "{name}: {}", run.stderr());
        assert_eq!(run.requests, vec![(0, 26)], "{name}");
        assert_eq!(run.ids(), ids(0, 25), "{name}");
        assert_eq!(
            run.stderr(),
            "notice: stopped after 25 rows and more exist; pass --offset 25 for \
             the next page, or --all for every row\n",
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_that_fits_one_page_is_printed_whole_and_silently() {
    for form in FORMS {
        for total in [3, 25] {
            let run = run(form, Table::of(total), &[]).await;
            let name = format!("{} ({total} rows)", form.args.join(" "));
            assert_eq!(run.code(), Some(0), "{name}: {}", run.stderr());
            assert_eq!(run.requests.len(), 1, "{name}");
            assert_eq!(run.ids(), ids(0, total), "{name}");
            assert_eq!(run.stderr(), "", "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn offset_continues_and_the_notice_names_the_page_after() {
    for form in FORMS {
        let run = run(form, Table::of(60), &["--offset", "25"]).await;
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(0), "{name}: {}", run.stderr());
        assert_eq!(run.requests, vec![(25, 26)], "{name}");
        assert_eq!(run.ids(), ids(25, 50), "{name}");
        assert!(
            run.stderr().contains("pass --offset 50 for"),
            "{name}: {}",
            run.stderr()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn limit_and_offset_together_ask_for_exactly_that_page() {
    for form in FORMS {
        let run = run(form, Table::of(60), &["--limit", "3", "--offset", "10"]).await;
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(0), "{name}: {}", run.stderr());
        assert_eq!(run.requests, vec![(10, 4)], "{name}");
        assert_eq!(run.ids(), ids(10, 13), "{name}");
        assert_eq!(
            run.stderr(),
            "notice: stopped after 3 rows and more exist; pass --offset 13 for \
             the next page, or --all for every row\n",
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn all_fetches_every_page() {
    for form in FORMS {
        let run = run(form, Table::of(240), &["--all"]).await;
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(0), "{name}: {}", run.stderr());
        assert_eq!(
            run.requests,
            vec![(0, 100), (100, 100), (200, 100)],
            "{name}"
        );
        assert_eq!(run.ids(), ids(0, 240), "{name}");
        assert_eq!(run.stderr(), "", "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn all_past_the_page_cap_prints_the_rows_and_exits_9() {
    // A server that pages one row at a time reaches the CLI's 100-page cap
    // after 100 rows. The forms run side by side: at the request pace the
    // CLI keeps, each one takes about ten seconds.
    let mut runs = tokio::task::JoinSet::new();
    for form in FORMS {
        let table = Table {
            max_page: 1,
            ..Table::of(200)
        };
        runs.spawn(async move { (form, run(form, table, &["--all"]).await) });
    }
    while let Some(finished) = runs.join_next().await {
        let (form, run) = finished.unwrap();
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(9), "{name}: {}", run.stderr());
        assert_eq!(run.ids(), ids(0, 100), "{name}");
        let stderr = run.stderr();
        assert!(
            stderr.contains(
                "warning: results may be truncated after 100 items; continue \
                 with --offset 100, or narrow the query"
            ),
            "{name}: {stderr}"
        );
        assert!(stderr.contains("incomplete"), "{name}: {stderr}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn all_with_limit_is_a_usage_error_before_any_request() {
    for form in FORMS {
        let run = run(form, Table::of(60), &["--all", "--limit", "5"]).await;
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(2), "{name}: {}", run.stderr());
        assert!(run.requests.is_empty(), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offset_past_the_end_prints_an_empty_list() {
    for form in FORMS {
        let run = run(form, Table::of(60), &["--offset", "500"]).await;
        let name = form.args.join(" ");
        assert_eq!(run.code(), Some(0), "{name}: {}", run.stderr());
        assert!(run.ids().is_empty(), "{name}");
        assert_eq!(run.stderr(), "", "{name}");
    }
}

/// `docs list`, the form the rule was made for.
fn docs_list() -> &'static Form {
    &FORMS[0]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_slow_workspace_costs_one_request_by_default() {
    let slow = || Table {
        delay: Duration::from_millis(20),
        ..Table::of(3394)
    };
    let default = run(docs_list(), slow(), &[]).await;
    assert_eq!(default.code(), Some(0), "{}", default.stderr());
    assert_eq!(default.requests.len(), 1);
    assert_eq!(default.ids().len(), 25);

    let all = run(docs_list(), slow(), &["--all"]).await;
    assert_eq!(all.code(), Some(0), "{}", all.stderr());
    assert_eq!(all.requests.len(), 34);
    assert_eq!(all.ids().len(), 3394);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rate_limited_first_answer_is_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/documents.list"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/documents.list"))
        .respond_with(Table::of(60))
        .mount(&server)
        .await;

    let run = run_with(&server, docs_list(), &[]).await;
    assert_eq!(run.code(), Some(0), "{}", run.stderr());
    assert_eq!(run.ids(), ids(0, 25));
}

#[tokio::test(flavor = "multi_thread")]
async fn collections_in_json_send_no_count_requests() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/collections.list"))
        .respond_with(Table::of(30))
        .mount(&server)
        .await;

    let run = run_with(&server, &FORMS[3], &[]).await;
    assert_eq!(run.code(), Some(0), "{}", run.stderr());
    let counted = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/api/collections.documents")
        .count();
    assert_eq!(counted, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_status_filter_continues_from_the_server_rows_not_the_shown_ones() {
    // Half of every page is resolved, so the page shows fewer rows than it
    // fetched; the next page still starts after every fetched row.
    let comments = &FORMS[5];
    let run = run(comments, Table::of(60), &["--status", "resolved"]).await;
    assert_eq!(run.code(), Some(0), "{}", run.stderr());
    assert_eq!(run.ids().len(), 13);
    let stderr = run.stderr();
    assert!(stderr.contains("13 of 25 fetched"), "{stderr}");
    assert!(stderr.contains("pass --offset 25 for"), "{stderr}");
}
