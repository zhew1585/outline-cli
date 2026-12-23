//! Build-time and run-time compilation must produce the same IR.
//!
//! `build.rs` renders the vendored spec into `static OPS`; `otl spec sync`
//! compiles a fetched spec through `spec::to_ir`. They share the parser but
//! not the last mile, so this compiles the document the binary was built
//! from and asserts the two tables are identical.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use otl::{ops, spec};

fn vendored_spec() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("spec")
        .join("spec3.json");
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn runtime_compilation_reproduces_the_built_in_table() {
    let compiled = spec_compile::compile_json(&vendored_spec(), &spec::compile_options())
        .expect("the vendored spec compiles at run time");
    let runtime = spec::to_ir(&compiled);

    assert_eq!(
        runtime.len(),
        ops::OPS.len(),
        "operation count differs between build-time and run-time compilation"
    );
    for (index, (fresh, built_in)) in runtime.iter().zip(ops::OPS).enumerate() {
        assert_eq!(
            fresh, built_in,
            "operation #{index} differs between build-time and run-time compilation"
        );
    }
}

/// A synced spec yields the same response columns as the built-in one, in
/// the same order.
#[test]
fn a_synced_spec_yields_the_same_response_columns() {
    let compiled = spec_compile::compile_json(&vendored_spec(), &spec::compile_options())
        .expect("the vendored spec compiles at run time");
    let runtime = spec::to_ir(&compiled);

    let mut compared = 0;
    for (fresh, built_in) in runtime.iter().zip(ops::OPS) {
        let fresh_fields: Vec<(&str, bool)> = fresh
            .response_fields
            .iter()
            .map(|field| (field.name.as_ref(), field.read_only))
            .collect();
        let built_in_fields: Vec<(&str, bool)> = built_in
            .response_fields
            .iter()
            .map(|field| (field.name.as_ref(), field.read_only))
            .collect();
        assert_eq!(
            fresh_fields, built_in_fields,
            "{}: synced columns differ from built-in ones",
            fresh.name
        );
        if !fresh_fields.is_empty() {
            compared += 1;
        }
    }
    // Not vacuous: the vendored spec really does describe response shapes.
    assert!(
        compared > 10,
        "only {compared} operations had response fields; the comparison is \
         not proving much"
    );
}

#[test]
fn every_built_in_operation_passes_the_safety_rules() {
    // The rules a cache file is re-checked against, applied to the built-in table.
    spec::validate_ops(ops::OPS).expect("the built-in table is safe to use");
    for op in ops::OPS {
        assert!(
            op.path.starts_with("/api/"),
            "{}: unexpected path {}",
            op.name,
            op.path
        );
    }
}

#[test]
fn the_upstream_url_points_at_the_vendored_source() {
    // The vendor record and the sync source must not drift apart.
    let vendor_note = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("spec")
            .join("VENDOR.md"),
    )
    .unwrap();
    assert!(
        vendor_note.contains(spec::UPSTREAM_SPEC_URL),
        "spec/VENDOR.md does not mention {}",
        spec::UPSTREAM_SPEC_URL
    );
}
