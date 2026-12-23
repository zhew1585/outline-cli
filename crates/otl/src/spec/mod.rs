//! Spec lifecycle: where a spec comes from, and how a compiled one is
//! cached.
//!
//! The vendored spec is compiled into the binary by `build.rs`. Only
//! `otl spec sync` fetches and parses a spec at run time, writing the IR to
//! a cache that later commands deserialize; startup never touches an OpenAPI
//! document (see `tests/startup_guard.rs`). Outline-specific spec knowledge
//! lives here, not in `engine` or `spec-compile`.

mod bounded;
pub mod cache;
pub(crate) mod openfile;

use std::collections::HashSet;

use engine::ir::{BodyMode, FieldSpec, OpSpec, ParamSpec, ParamType};
use spec_compile::{
    is_display_safe, BodyKind, CompiledField, CompiledOp, CompiledParam, CompiledSpec, ScalarKind,
};

/// Upstream source of the vendored OpenAPI document, community-maintained.
/// Fetched only by `otl spec sync`.
pub const UPSTREAM_SPEC_URL: &str =
    "https://raw.githubusercontent.com/outline/openapi/main/spec3.json";

/// Outline envelope convention: a success payload lives under `data`.
/// `build.rs` has its own copy; `tests/spec_parity.rs` asserts they agree.
pub const ENVELOPE_DATA_PROPERTY: &str = "data";

/// Outline URL convention: every RPC path lives under this prefix.
/// `build.rs` has its own copy; `tests/spec_parity.rs` asserts they agree.
pub const API_PATH_PREFIX: &str = "/api";

/// Compile options for an Outline spec.
pub fn compile_options() -> spec_compile::CompileOptions {
    spec_compile::CompileOptions::with_prefix(API_PATH_PREFIX).with_envelope(ENVELOPE_DATA_PROPERTY)
}

/// Convert a compiled spec into engine IR. The matches are exhaustive, so
/// a new variant on either side fails to compile.
pub fn to_ir(compiled: &CompiledSpec) -> Vec<OpSpec> {
    compiled.ops.iter().map(op_to_ir).collect()
}

fn op_to_ir(op: &CompiledOp) -> OpSpec {
    OpSpec {
        name: op.name.clone().into(),
        path: op.path.clone().into(),
        summary: op.summary.clone().into(),
        content_type: op.content_type.clone().into(),
        body_mode: match op.body_mode {
            BodyKind::KeyValue => BodyMode::KeyValue,
            BodyKind::RawJsonOnly => BodyMode::RawJsonOnly,
            BodyKind::Unsupported => BodyMode::Unsupported,
        },
        params: op.params.iter().map(param_to_ir).collect::<Vec<_>>().into(),
        response_fields: op
            .response_fields
            .iter()
            .map(field_to_ir)
            .collect::<Vec<_>>()
            .into(),
    }
}

fn field_to_ir(field: &CompiledField) -> FieldSpec {
    FieldSpec {
        name: field.name.clone().into(),
        ty: scalar_to_ir(field.ty),
        format: field.format.clone().into(),
        nullable: field.nullable,
        read_only: field.read_only,
        depth: field.depth,
        children_omitted: field.children_omitted,
        container: match field.container {
            spec_compile::FieldContainer::None => engine::ir::FieldContainer::None,
            spec_compile::FieldContainer::Object => engine::ir::FieldContainer::Object,
            spec_compile::FieldContainer::Array => engine::ir::FieldContainer::Array,
            spec_compile::FieldContainer::Union => engine::ir::FieldContainer::Union,
        },
    }
}

fn scalar_to_ir(kind: ScalarKind) -> ParamType {
    match kind {
        ScalarKind::String => ParamType::String,
        ScalarKind::Integer => ParamType::Integer,
        ScalarKind::Boolean => ParamType::Boolean,
        ScalarKind::Number => ParamType::Number,
        ScalarKind::Json => ParamType::Json,
    }
}

fn param_to_ir(param: &CompiledParam) -> ParamSpec {
    ParamSpec {
        name: param.name.clone().into(),
        ty: scalar_to_ir(param.ty),
        required: param.required,
        nullable: param.nullable,
        enum_values: param
            .enum_values
            .iter()
            .map(|value| value.clone().into())
            .collect::<Vec<_>>()
            .into(),
        format: param.format.clone().into(),
        minimum: param.minimum,
        maximum: param.maximum,
        description: param.description.clone().into(),
    }
}

/// Re-check operations that arrive from outside the compiler, such as a
/// cache file that may be damaged or written by something else.
///
/// Checks that names and paths are safe, that each path is
/// `/api/` + its own name (a cache must not map `documents.search` to
/// `/api/documents.delete`), and that printed text has no control characters.
pub fn validate_ops(ops: &[OpSpec]) -> Result<(), String> {
    if ops.is_empty() {
        return Err("it contains no operations".to_string());
    }
    // Resource ceilings live in `bounded::check_table`.
    let mut seen: HashSet<&str> = HashSet::with_capacity(ops.len());
    for op in ops {
        check_identity(op)?;
        check_text(op)?;
        if !seen.insert(op.name.as_ref()) {
            return Err(format!("operation {:?} appears twice", op.name));
        }
    }
    Ok(())
}

/// The name is usable, the path is a plain absolute path, and the two agree.
fn check_identity(op: &OpSpec) -> Result<(), String> {
    if !spec_compile::is_safe_op_name(&op.name) {
        return Err("it contains an operation with an unusable name".to_string());
    }
    if !spec_compile::is_safe_path(&op.path) {
        return Err(format!(
            "operation {:?} has a request path that is not a plain absolute path",
            op.name
        ));
    }
    let expected = format!("{API_PATH_PREFIX}/{}", op.name);
    if op.path != expected {
        return Err(format!(
            "operation {:?} does not dispatch to its own endpoint (it points \
             somewhere else, which would send credentials to an operation the \
             user did not ask for)",
            op.name
        ));
    }
    Ok(())
}

/// Nothing that reaches a terminal may carry control characters, and no
/// field may be implausibly long.
fn check_text(op: &OpSpec) -> Result<(), String> {
    let unsafe_text = |field: &str| {
        Err(format!(
            "operation {:?} has a {field} that is too long or contains control \
             characters (the value is not shown: printing it is the attack)",
            op.name
        ))
    };
    if !is_display_safe(&op.summary, spec_compile::MAX_SUMMARY_BYTES) {
        return unsafe_text("summary");
    }
    if !is_display_safe(&op.content_type, spec_compile::MAX_CONTENT_TYPE_BYTES) {
        return unsafe_text("content type");
    }
    check_param_text(op)?;
    check_field_text(op)
}

/// The text of the request parameters.
fn check_param_text(op: &OpSpec) -> Result<(), String> {
    let unsafe_text = |field: &str| {
        Err(format!(
            "operation {:?} has a {field} that is too long or contains control \
             characters (the value is not shown: printing it is the attack)",
            op.name
        ))
    };
    for param in op.params.iter() {
        if param.name.is_empty()
            || !is_display_safe(&param.name, spec_compile::MAX_PARAM_NAME_BYTES)
        {
            return unsafe_text("parameter name");
        }
        if !is_display_safe(&param.format, spec_compile::MAX_FORMAT_BYTES) {
            return unsafe_text("parameter format");
        }
        // Same cap as a summary: the same `sanitize_display` produced it.
        if !is_display_safe(&param.description, spec_compile::MAX_SUMMARY_BYTES) {
            return unsafe_text("parameter description");
        }
        if param.enum_values.len() > spec_compile::MAX_ENUM_VALUES {
            return unsafe_text("parameter enum");
        }
        if !param
            .enum_values
            .iter()
            .all(|value| is_display_safe(value, spec_compile::MAX_ENUM_VALUE_BYTES))
        {
            return unsafe_text("parameter enum value");
        }
    }
    Ok(())
}

/// The text of the response fields, which become table column headers.
fn check_field_text(op: &OpSpec) -> Result<(), String> {
    let unsafe_text = |field: &str| {
        Err(format!(
            "operation {:?} has a {field} that is too long or contains control \
             characters (the value is not shown: printing it is the attack)",
            op.name
        ))
    };
    if op.response_fields.len() > spec_compile::MAX_RESPONSE_FIELDS {
        return unsafe_text("response field list");
    }
    for field in op.response_fields.iter() {
        if field.name.is_empty()
            || !is_display_safe(&field.name, spec_compile::MAX_PARAM_NAME_BYTES)
        {
            return unsafe_text("response field name");
        }
        if !is_display_safe(&field.format, spec_compile::MAX_FORMAT_BYTES) {
            return unsafe_text("response field format");
        }
    }
    check_field_nesting(op)
}

/// The pre-order encoding of the response fields, which
/// [`crate::commands::api::describe`] rebuilds a tree from: the first entry
/// is top-level, a child is exactly one level below the entry it follows,
/// its parent is an object or an array, and nothing exceeds the compiler's
/// depth limit. A field may list children and still have `children_omitted`.
fn check_field_nesting(op: &OpSpec) -> Result<(), String> {
    let invalid = || {
        Err(format!(
            "operation {:?} declares response field nesting that is not a \
             bounded pre-order tree, so its nested output paths cannot be \
             trusted",
            op.name
        ))
    };
    let mut containers: Vec<engine::ir::FieldContainer> = Vec::new();
    for (index, field) in op.response_fields.iter().enumerate() {
        let depth = usize::from(field.depth);
        if depth > spec_compile::MAX_SCHEMA_DEPTH
            || (index == 0 && depth != 0)
            || depth > containers.len()
        {
            return invalid();
        }
        containers.truncate(depth);
        if depth > 0
            && !matches!(
                containers.get(depth - 1),
                Some(engine::ir::FieldContainer::Object | engine::ir::FieldContainer::Array)
            )
        {
            return invalid();
        }
        if field.children_omitted
            && !matches!(
                field.container,
                engine::ir::FieldContainer::Object | engine::ir::FieldContainer::Array
            )
        {
            return invalid();
        }
        containers.push(field.container);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn ops(name: &str, path: &str) -> Vec<OpSpec> {
        vec![OpSpec {
            name: name.to_string().into(),
            path: path.to_string().into(),
            summary: String::new().into(),
            content_type: String::new().into(),
            body_mode: BodyMode::KeyValue,
            params: Vec::new().into(),
            response_fields: Vec::new().into(),
        }]
    }

    #[test]
    fn converts_a_compiled_spec_to_ir() {
        let raw = r#"{"paths":{"/things.info":{"post":{"summary":"S",
            "requestBody":{"content":{"application/json":{"schema":{
                "type":"object","required":["id"],
                "properties":{"id":{"type":"string","format":"uuid"}}}}}}}}}}"#;
        let compiled = spec_compile::compile_json(raw, &compile_options()).expect("compiles");
        let ir = to_ir(&compiled);
        assert_eq!(ir.len(), 1);
        assert_eq!(ir[0].name, "things.info");
        assert_eq!(ir[0].path, "/api/things.info");
        assert_eq!(ir[0].body_mode, BodyMode::KeyValue);
        let param = ir[0].param("id").expect("id param");
        assert_eq!(param.ty, ParamType::String);
        assert!(param.required);
        assert_eq!(param.format, "uuid");
        assert!(validate_ops(&ir).is_ok());
    }

    #[test]
    fn rejects_an_empty_table() {
        assert!(validate_ops(&[]).is_err());
    }

    #[test]
    fn rejects_a_path_that_escapes_the_base_url() {
        // `https://host` + `@evil.example/x` is a request to evil.example.
        for path in ["@evil.example/x", "//evil.example/x", "/a/../../b", "x"] {
            assert!(
                validate_ops(&ops("things.info", path)).is_err(),
                "{path:?} must be rejected"
            );
        }
    }

    #[test]
    fn rejects_an_unusable_operation_name() {
        assert!(validate_ops(&ops("things info", "/api/things.info")).is_err());
    }

    /// Both fields are well formed, but the path belongs to a different
    /// (destructive) operation.
    #[test]
    fn rejects_a_path_that_names_another_operation() {
        let table = ops("documents.search", "/api/documents.delete");
        let error = validate_ops(&table).expect_err("must be rejected");
        assert!(
            error.contains("does not dispatch to its own endpoint"),
            "{error}"
        );

        for path in [
            "/documents.search",
            "/api/v2/documents.search",
            "/api/documents.search/extra",
            "/api/documents.search.",
        ] {
            assert!(
                validate_ops(&ops("documents.search", path)).is_err(),
                "{path:?} must be rejected"
            );
        }
        assert!(validate_ops(&ops("documents.search", "/api/documents.search")).is_ok());
    }

    #[test]
    fn rejects_a_duplicated_operation() {
        let mut table = ops("things.info", "/api/things.info");
        table.push(table[0].clone());
        assert!(validate_ops(&table).is_err());
    }

    /// A cached summary or identifier carrying terminal escapes must not be
    /// printed: `api list` writes summaries verbatim.
    #[test]
    fn rejects_text_that_a_terminal_would_execute() {
        let with_summary = |summary: &str| {
            vec![OpSpec {
                summary: summary.to_string().into(),
                ..ops("things.info", "/api/things.info")[0].clone()
            }]
        };
        for hostile in [
            "\u{1b}]52;c;cGF3bmVk\u{7}",
            "two\nlines",
            "a\tb",
            "bidi\u{202e}flip",
        ] {
            assert!(
                validate_ops(&with_summary(hostile)).is_err(),
                "{hostile:?} must be rejected"
            );
        }
        assert!(validate_ops(&with_summary("Retrieve a document")).is_ok());
        assert!(validate_ops(&with_summary(&"x".repeat(5000))).is_err());

        let with_param = |name: &str, format: &str, enums: Vec<&str>| {
            vec![OpSpec {
                params: vec![ParamSpec {
                    name: name.to_string().into(),
                    ty: ParamType::String,
                    required: false,
                    nullable: false,
                    enum_values: enums
                        .into_iter()
                        .map(|value| value.to_string().into())
                        .collect::<Vec<_>>()
                        .into(),
                    format: format.to_string().into(),
                    minimum: None,
                    maximum: None,
                    description: String::new().into(),
                }]
                .into(),
                ..ops("things.info", "/api/things.info")[0].clone()
            }]
        };
        assert!(validate_ops(&with_param("id", "uuid", vec!["a", "b"])).is_ok());
        assert!(validate_ops(&with_param("id\u{1b}[31m", "", vec![])).is_err());
        assert!(validate_ops(&with_param("", "", vec![])).is_err());
        assert!(validate_ops(&with_param("id", "uu\nid", vec![])).is_err());
        assert!(validate_ops(&with_param("id", "", vec!["ok", "bad\u{7}"])).is_err());
    }

    #[test]
    fn accepts_a_hostile_content_type_only_when_printable() {
        let with_type = |content_type: &str| {
            vec![OpSpec {
                content_type: content_type.to_string().into(),
                ..ops("things.info", "/api/things.info")[0].clone()
            }]
        };
        assert!(validate_ops(&with_type("multipart/form-data")).is_ok());
        assert!(validate_ops(&with_type("text/x\u{1b}[31m")).is_err());
    }

    /// The built-in table satisfies the rules a cache is held to.
    #[test]
    fn the_built_in_table_satisfies_every_rule() {
        validate_ops(crate::ops::OPS).expect("built-in table is valid");
    }
}
