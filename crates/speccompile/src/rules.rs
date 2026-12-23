//! What a compiled operation may contain: values that end up in a request
//! URL, a completion script or a terminal.

use crate::text::{
    is_display_safe, MAX_CONTENT_TYPE_BYTES, MAX_ENUM_VALUES, MAX_ENUM_VALUE_BYTES,
    MAX_FORMAT_BYTES, MAX_PARAM_NAME_BYTES, MAX_RESPONSE_FIELDS,
};
use crate::{CompileError, CompileOptions, CompiledOp};

/// Reason text for a rejected string with meaning.
const UNSAFE_TEXT_REASON: &str =
    "it contains control or direction-changing characters, or exceeds its length limit";
/// Reason text for an over-long enum.
const TOO_MANY_ENUM_VALUES: &str = "it declares more enumerated values than the limit";
/// Reason text for an over-long response field list.
const TOO_MANY_RESPONSE_FIELDS: &str = "it declares more response fields than the limit";

/// Reject an operation carrying text a terminal would execute.
///
/// The summary is sanitized elsewhere instead. Everything checked here is
/// compared against user input or sent on the wire, so it cannot be rewritten.
pub(crate) fn check_text(op: &CompiledOp) -> Result<(), CompileError> {
    let unsafe_text = |field, reason| CompileError::UnsafeText {
        operation: op.name.clone(),
        field,
        reason,
    };
    if !is_display_safe(&op.content_type, MAX_CONTENT_TYPE_BYTES) {
        return Err(unsafe_text("content type", UNSAFE_TEXT_REASON));
    }
    for param in &op.params {
        if param.name.is_empty() || !is_display_safe(&param.name, MAX_PARAM_NAME_BYTES) {
            return Err(unsafe_text("parameter name", UNSAFE_TEXT_REASON));
        }
        if !is_display_safe(&param.format, MAX_FORMAT_BYTES) {
            return Err(unsafe_text("parameter format", UNSAFE_TEXT_REASON));
        }
        if param.enum_values.len() > MAX_ENUM_VALUES {
            return Err(unsafe_text("parameter enum", TOO_MANY_ENUM_VALUES));
        }
        if !param
            .enum_values
            .iter()
            .all(|value| is_display_safe(value, MAX_ENUM_VALUE_BYTES))
        {
            return Err(unsafe_text("parameter enum value", UNSAFE_TEXT_REASON));
        }
    }
    // Response field names and formats are printed as table column headers.
    if op.response_fields.len() > MAX_RESPONSE_FIELDS {
        return Err(unsafe_text("response field list", TOO_MANY_RESPONSE_FIELDS));
    }
    for field in &op.response_fields {
        if field.name.is_empty() || !is_display_safe(&field.name, MAX_PARAM_NAME_BYTES) {
            return Err(unsafe_text("response field name", UNSAFE_TEXT_REASON));
        }
        if !is_display_safe(&field.format, MAX_FORMAT_BYTES) {
            return Err(unsafe_text("response field format", UNSAFE_TEXT_REASON));
        }
    }
    check_field_nesting(op)?;
    Ok(())
}

/// Validate the pre-order encoding before it enters generated code or a
/// runtime cache. This also guarantees recursive presentation is bounded.
fn check_field_nesting(op: &CompiledOp) -> Result<(), CompileError> {
    let invalid = || CompileError::UnsafeText {
        operation: op.name.clone(),
        field: "response field nesting",
        reason: "it is not a bounded pre-order tree",
    };
    let mut containers = Vec::new();
    for (index, field) in op.response_fields.iter().enumerate() {
        let depth = usize::from(field.depth);
        if depth > crate::schema::MAX_SCHEMA_DEPTH
            || (index == 0 && depth != 0)
            || depth > containers.len()
        {
            return Err(invalid());
        }
        containers.truncate(depth);
        // A parent must be a container. It may also have `children_omitted`
        // (`allOf: [$ref Self, {props}]`), which means some, not all.
        if depth > 0
            && !matches!(
                containers.get(depth - 1),
                Some(crate::FieldContainer::Object | crate::FieldContainer::Array)
            )
        {
            return Err(invalid());
        }
        if field.children_omitted
            && !matches!(
                field.container,
                crate::FieldContainer::Object | crate::FieldContainer::Array
            )
        {
            return Err(invalid());
        }
        containers.push(field.container);
    }
    Ok(())
}

/// Reject an operation whose name or path cannot be used safely, or whose
/// two identifiers disagree.
pub(crate) fn check_identifiers(
    op: &CompiledOp,
    options: &CompileOptions,
) -> Result<(), CompileError> {
    let unsafe_id = |field, reason| CompileError::UnsafeIdentifier {
        operation: op.name.clone(),
        field,
        reason,
    };
    if !is_safe_op_name(&op.name) {
        return Err(unsafe_id("name", SAFE_NAME_RULE));
    }
    if let Err(reason) = check_path(&op.path) {
        return Err(unsafe_id("path", reason));
    }
    // A document path without a leading slash would be swallowed by the
    // prefix and dispatch to an endpoint nobody named.
    if op.path != format!("{}/{}", options.path_prefix, op.name) {
        return Err(unsafe_id("path", PATH_BINDING_RULE));
    }
    Ok(())
}

/// Why an operation path/name binding is rejected.
const PATH_BINDING_RULE: &str =
    "the request path must be the configured prefix followed by `/` and the \
     operation name, which requires the document path to start with `/`";

/// Why an operation name is rejected, as one sentence.
const SAFE_NAME_RULE: &str =
    "an operation name must be a non-empty run of ASCII letters, digits, `.`, `_` or `-`";

/// Whether an operation name is safe to expose as a CLI argument and to
/// look up in the IR table.
pub fn is_safe_op_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_OP_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Longest accepted operation name. Real names are `resource.method`.
pub const MAX_OP_NAME_BYTES: usize = 128;
/// Longest accepted request path.
pub const MAX_PATH_BYTES: usize = 256;

/// Whether a request path is safe to join onto a base URL. Used to
/// re-check paths from outside the compiler (a cache file).
pub fn is_safe_path(path: &str) -> bool {
    check_path(path).is_ok()
}

/// Check a request path, returning why it was rejected.
///
/// The request URL is `base_url + path` as text, so a new authority
/// (`//host`, `@host`), a scheme or a `..` would send the bearer token to
/// another host. Only an absolute path of conservative characters passes;
/// percent escapes are rejected rather than decoded.
fn check_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() || !path.starts_with('/') {
        return Err("a request path must start with `/`");
    }
    if path.len() > MAX_PATH_BYTES {
        return Err("a request path must be at most 256 bytes");
    }
    let allowed =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/');
    if !path.bytes().all(allowed) {
        return Err(
            "a request path may only contain ASCII letters, digits, `.`, `_`, `-` and `/` \
             (no userinfo, scheme, query, escape or control characters)",
        );
    }
    if path.split('/').skip(1).any(|segment| segment.is_empty()) {
        return Err("a request path must not contain an empty segment (`//`)");
    }
    if path
        .split('/')
        .any(|segment| segment == ".." || segment == ".")
    {
        return Err("a request path must not contain a `.` or `..` segment");
    }
    Ok(())
}
