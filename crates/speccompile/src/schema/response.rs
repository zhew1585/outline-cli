//! Response-field walking: the bounded pre-order list `api describe`
//! rebuilds a tree from.
//!
//! The tree is stored as a flat pre-order list with a depth per entry, so
//! decoding an untrusted cache stays non-recursive. `rules::check_text`
//! re-checks the list's invariants before it is used.

use std::collections::HashSet;

use serde_json::Value;

use super::{check_depth, resolve_ref, Walk, MAX_SCHEMA_DEPTH};
use crate::{CompileError, CompiledField, FieldContainer};

/// JSON pointer to the success response schema of an operation. `~1` is
/// the pointer escape for the `/` in `application/json`.
const SUCCESS_SCHEMA_POINTER: &str = "/responses/200/content/application~1json/schema";

/// Fields of one item of an operation's success payload, unwrapping the
/// caller-named envelope and a list. Empty when the document describes no
/// success schema.
pub(crate) fn extract_response_fields(
    post: &Value,
    components: &Value,
    envelope_property: &str,
) -> Result<Vec<CompiledField>, CompileError> {
    let Some(schema) = post.pointer(SUCCESS_SCHEMA_POINTER) else {
        return Ok(Vec::new());
    };
    let walk = Walk {
        components,
        params: Vec::new(),
        seen: HashSet::new(),
        required: HashSet::new(),
        root_union: false,
    };
    let Some(item) = walk.response_item_schema(schema, envelope_property, 0)? else {
        return Ok(Vec::new());
    };
    let mut fields = Vec::new();
    let mut seen = HashSet::new();
    let mut active_refs = HashSet::new();
    walk.collect_fields(item, 0, 0, &mut fields, &mut seen, &mut active_refs)?;
    Ok(fields)
}

/// Whether a response subtree reached the list in full. Only a recursive
/// model (a `$ref` already open on the branch) cuts one short; the owning
/// field records it as [`CompiledField::children_omitted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Emitted {
    /// Everything the schema declares for this subtree is in the list.
    Whole,
    /// Nothing was emitted here: the schema repeats a model already open.
    Cut,
}

impl Walk<'_> {
    /// Walk from a response schema to the schema of one payload item.
    fn response_item_schema<'a>(
        &'a self,
        schema: &'a Value,
        envelope_property: &str,
        depth: usize,
    ) -> Result<Option<&'a Value>, CompileError> {
        check_depth(depth)?;
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let resolved = resolve_ref(reference, self.components)?;
            return self.response_item_schema(resolved, envelope_property, depth + 1);
        }
        let payload = if envelope_property.is_empty() {
            Some(schema)
        } else {
            schema.pointer(&format!("/properties/{envelope_property}"))
        };
        match payload {
            Some(payload) => self.unwrap_array(payload, depth).map(Some),
            None => Ok(None),
        }
    }

    /// The item schema of an array, or the schema itself when it is not one.
    fn unwrap_array<'a>(
        &'a self,
        schema: &'a Value,
        depth: usize,
    ) -> Result<&'a Value, CompileError> {
        check_depth(depth)?;
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            let resolved = resolve_ref(reference, self.components)?;
            return self.unwrap_array(resolved, depth + 1);
        }
        Ok(match schema.get("items") {
            Some(items) if schema.get("type").and_then(Value::as_str) == Some("array") => items,
            _ => schema,
        })
    }

    /// Collect response fields in declaration order, expanding `$ref` and
    /// `allOf`. The first definition of a name wins.
    fn collect_fields(
        &self,
        schema: &Value,
        schema_depth: usize,
        field_depth: u8,
        out: &mut Vec<CompiledField>,
        seen: &mut HashSet<String>,
        active_refs: &mut HashSet<String>,
    ) -> Result<Emitted, CompileError> {
        check_depth(schema_depth)?;
        if schema.get("oneOf").is_some() || schema.get("anyOf").is_some() {
            // Alternatives are not one response shape, so no children are
            // listed; the parent records `Union`. Nothing is omitted.
            return Ok(Emitted::Whole);
        }
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            return self.collect_ref_fields(
                reference,
                schema_depth,
                field_depth,
                out,
                seen,
                active_refs,
            );
        }
        if schema.get("type").and_then(Value::as_str) == Some("array") {
            return self.collect_item_fields(
                schema,
                schema_depth,
                field_depth,
                out,
                seen,
                active_refs,
            );
        }
        let emitted =
            self.collect_all_of(schema, schema_depth, field_depth, out, seen, active_refs)?;
        self.collect_properties(schema, field_depth, out, seen, active_refs)?;
        Ok(emitted)
    }

    /// Collect every `allOf` branch of one schema. One cut branch cuts the
    /// composition (`allOf: [$ref Self]` is how a recursive field is written).
    fn collect_all_of(
        &self,
        schema: &Value,
        schema_depth: usize,
        field_depth: u8,
        out: &mut Vec<CompiledField>,
        seen: &mut HashSet<String>,
        active_refs: &mut HashSet<String>,
    ) -> Result<Emitted, CompileError> {
        let Some(branches) = schema.get("allOf").and_then(Value::as_array) else {
            return Ok(Emitted::Whole);
        };
        let mut emitted = Emitted::Whole;
        for branch in branches {
            if self.collect_fields(
                branch,
                schema_depth + 1,
                field_depth,
                out,
                seen,
                active_refs,
            )? == Emitted::Cut
            {
                emitted = Emitted::Cut;
            }
        }
        Ok(emitted)
    }

    /// Collect the fields of one array item. An array without a declared
    /// `items` schema describes no reachable path, so it contributes nothing.
    fn collect_item_fields(
        &self,
        schema: &Value,
        schema_depth: usize,
        field_depth: u8,
        out: &mut Vec<CompiledField>,
        seen: &mut HashSet<String>,
        active_refs: &mut HashSet<String>,
    ) -> Result<Emitted, CompileError> {
        match schema.get("items") {
            Some(items) => {
                self.collect_fields(items, schema_depth + 1, field_depth, out, seen, active_refs)
            }
            None => Ok(Emitted::Whole),
        }
    }

    /// Follow one response `$ref`, stopping a recursive model at the finite
    /// prefix already emitted on this branch.
    fn collect_ref_fields(
        &self,
        reference: &str,
        schema_depth: usize,
        field_depth: u8,
        out: &mut Vec<CompiledField>,
        seen: &mut HashSet<String>,
        active_refs: &mut HashSet<String>,
    ) -> Result<Emitted, CompileError> {
        if !active_refs.insert(reference.to_string()) {
            // Recursive model: keep the prefix already emitted.
            return Ok(Emitted::Cut);
        }
        let result = match resolve_ref(reference, self.components) {
            Ok(resolved) => self.collect_fields(
                resolved,
                schema_depth + 1,
                field_depth,
                out,
                seen,
                active_refs,
            ),
            Err(error) => Err(error),
        };
        active_refs.remove(reference);
        result
    }

    /// Emit one object's properties and then their bounded descendants.
    fn collect_properties(
        &self,
        schema: &Value,
        field_depth: u8,
        out: &mut Vec<CompiledField>,
        seen: &mut HashSet<String>,
        active_refs: &mut HashSet<String>,
    ) -> Result<(), CompileError> {
        let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
            return Ok(());
        };
        for (name, prop) in properties {
            if !seen.insert(name.clone()) {
                continue;
            }
            let facets = self.facets(prop)?;
            let container = self.field_container(prop, 0)?;
            let position = out.len();
            out.push(CompiledField {
                name: name.clone(),
                ty: self.param_type(prop, 0)?,
                format: facets.format,
                nullable: facets.nullable,
                read_only: facets.read_only,
                depth: field_depth,
                container,
                children_omitted: false,
            });
            out[position].children_omitted =
                self.collect_children(prop, field_depth, container, out, active_refs)?;
        }
        Ok(())
    }

    /// Collect one field's own properties, and report whether any were left
    /// out, by a recursive model or by the depth limit.
    fn collect_children(
        &self,
        prop: &Value,
        field_depth: u8,
        container: FieldContainer,
        out: &mut Vec<CompiledField>,
        active_refs: &mut HashSet<String>,
    ) -> Result<bool, CompileError> {
        if usize::from(field_depth) >= MAX_SCHEMA_DEPTH {
            // Only an object or array that declares properties has some to
            // leave out.
            return Ok(
                matches!(container, FieldContainer::Object | FieldContainer::Array)
                    && self.declares_properties(prop, 0, &mut HashSet::new())?,
            );
        }
        let mut child_seen = HashSet::new();
        let emitted =
            self.collect_fields(prop, 0, field_depth + 1, out, &mut child_seen, active_refs)?;
        Ok(emitted == Emitted::Cut)
    }

    /// Whether a schema declares any property at all, following `$ref`,
    /// `allOf` and `items` the way the walk does. Asked only at the depth
    /// limit.
    ///
    /// `visited` is this probe's own cycle guard, seeded empty per call. It
    /// must not be the walk's `active_refs`: a recursive model's reference
    /// is always open there, so it would wrongly answer "declares nothing".
    fn declares_properties(
        &self,
        schema: &Value,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> Result<bool, CompileError> {
        check_depth(depth)?;
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            // A cycle adds nothing new rather than being an error.
            if !visited.insert(reference.to_string()) {
                return Ok(false);
            }
            let resolved = resolve_ref(reference, self.components)?;
            return self.declares_properties(resolved, depth + 1, visited);
        }
        if let Some(items) = schema.get("items") {
            if schema.get("type").and_then(Value::as_str) == Some("array") {
                return self.declares_properties(items, depth + 1, visited);
            }
        }
        if schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|properties| !properties.is_empty())
        {
            return Ok(true);
        }
        if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
            for branch in branches {
                if self.declares_properties(branch, depth + 1, visited)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Classify a response property's container shape, separately from its
    /// scalar wire type.
    fn field_container(
        &self,
        schema: &Value,
        depth: usize,
    ) -> Result<FieldContainer, CompileError> {
        check_depth(depth)?;
        if schema.get("oneOf").is_some() || schema.get("anyOf").is_some() {
            return Ok(FieldContainer::Union);
        }
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            return self.field_container(resolve_ref(reference, self.components)?, depth + 1);
        }
        if schema.get("type").and_then(Value::as_str) == Some("array") {
            return Ok(FieldContainer::Array);
        }
        if schema.get("type").and_then(Value::as_str) == Some("object")
            || schema.get("properties").is_some()
        {
            return Ok(FieldContainer::Object);
        }
        if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
            for branch in branches {
                let container = self.field_container(branch, depth + 1)?;
                if container != FieldContainer::None {
                    return Ok(container);
                }
            }
        }
        Ok(FieldContainer::None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use crate::{compile_json, CompileOptions, FieldContainer};

    fn opts() -> CompileOptions {
        CompileOptions::with_prefix("/api")
    }

    #[test]
    fn response_fields_recurse_through_objects_refs_and_array_items() {
        let raw = serde_json::json!({
            "paths": {"/things.list": {"post": {"responses": {"200": {"content": {
                "application/json": {"schema": {"type": "object", "properties": {
                    "result": {"$ref": "#/components/schemas/Result"},
                    "choice": {"oneOf": [{"type": "string"}, {"type": "integer"}]}
                }}}
            }}}}}},
            "components": {"schemas": {"Result": {"type": "object", "properties": {
                "id": {"type": "string", "format": "uuid"},
                "items": {"type": "array", "items": {"type": "object", "properties": {
                    "code": {"type": "integer"}
                }}}
            }}}}
        })
        .to_string();
        let compiled = compile_json(&raw, &opts()).expect("compiles");
        let fields = &compiled.ops[0].response_fields;
        let shape: Vec<(&str, u8, FieldContainer)> = fields
            .iter()
            .map(|field| (field.name.as_str(), field.depth, field.container))
            .collect();
        assert_eq!(
            shape,
            [
                ("result", 0, FieldContainer::Object),
                ("id", 1, FieldContainer::None),
                ("items", 1, FieldContainer::Array),
                ("code", 2, FieldContainer::None),
                ("choice", 0, FieldContainer::Union),
            ]
        );
    }

    /// A recursive model has no finite expansion, so the walk stops and the
    /// field that owns the cut subtree is flagged.
    #[test]
    fn a_recursive_model_marks_the_field_whose_children_it_cut() {
        let raw = serde_json::json!({
            "paths": {"/things.info": {"post": {"responses": {"200": {"content": {
                "application/json": {"schema": {"type": "object", "properties": {
                    "node": {"$ref": "#/components/schemas/Node"}
                }}}
            }}}}}},
            "components": {"schemas": {"Node": {"type": "object", "properties": {
                "id": {"type": "string"},
                "manager": {"$ref": "#/components/schemas/Node"}
            }}}}
        })
        .to_string();
        let compiled = compile_json(&raw, &opts()).expect("compiles");
        let fields = &compiled.ops[0].response_fields;
        let shape: Vec<(&str, u8, FieldContainer, bool)> = fields
            .iter()
            .map(|field| {
                (
                    field.name.as_str(),
                    field.depth,
                    field.container,
                    field.children_omitted,
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("node", 0, FieldContainer::Object, false),
                ("id", 1, FieldContainer::None, false),
                ("manager", 1, FieldContainer::Object, true),
            ]
        );
    }

    /// `allOf: [$ref Self, {props}]`: one field both lists children and has
    /// some omitted.
    #[test]
    fn a_recursive_model_with_extra_properties_lists_them_and_marks_the_rest() {
        let raw = serde_json::json!({
            "paths": {"/things.info": {"post": {"responses": {"200": {"content": {
                "application/json": {"schema": {"type": "object", "properties": {
                    "node": {"$ref": "#/components/schemas/Node"}
                }}}
            }}}}}},
            "components": {"schemas": {"Node": {"type": "object", "properties": {
                "id": {"type": "string"},
                "manager": {"allOf": [
                    {"$ref": "#/components/schemas/Node"},
                    {"type": "object", "properties": {"note": {"type": "string"}}}
                ]}
            }}}}
        })
        .to_string();
        let compiled = compile_json(&raw, &opts()).expect("a legitimate document");
        let fields = &compiled.ops[0].response_fields;
        let shape: Vec<(&str, u8, bool)> = fields
            .iter()
            .map(|field| (field.name.as_str(), field.depth, field.children_omitted))
            .collect();
        assert_eq!(
            shape,
            [
                ("node", 0, false),
                ("id", 1, false),
                ("manager", 1, true),
                ("note", 2, false),
            ]
        );
    }

    /// A cut inside an array item marks the array field.
    #[test]
    fn a_recursive_model_inside_an_array_marks_the_array_field() {
        let raw = serde_json::json!({
            "paths": {"/things.info": {"post": {"responses": {"200": {"content": {
                "application/json": {"schema": {"type": "object", "properties": {
                    "node": {"$ref": "#/components/schemas/Node"}
                }}}
            }}}}}},
            "components": {"schemas": {"Node": {"type": "object", "properties": {
                "children": {"type": "array", "items": {"$ref": "#/components/schemas/Node"}}
            }}}}
        })
        .to_string();
        let compiled = compile_json(&raw, &opts()).expect("compiles");
        let fields = &compiled.ops[0].response_fields;
        let shape: Vec<(&str, u8, FieldContainer, bool)> = fields
            .iter()
            .map(|field| {
                (
                    field.name.as_str(),
                    field.depth,
                    field.container,
                    field.children_omitted,
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("node", 0, FieldContainer::Object, false),
                ("children", 1, FieldContainer::Array, true),
            ]
        );
    }

    /// An object that declares no properties never carries the flag, even
    /// at the depth limit. The fixture lands the fields exactly at the limit
    /// and asserts they are present, with a sibling that does declare one.
    #[test]
    fn an_object_with_no_properties_never_claims_omitted_children() {
        let mut schema = serde_json::json!({"type": "object", "properties": {
            "empty": {"type": "object"},
            "loose": {"type": "array"},
            "full": {"type": "object", "properties": {"unreachable": {"type": "string"}}}
        }});
        // One wrapper per level above the three fields, so they come out at
        // exactly MAX_SCHEMA_DEPTH - the last depth the walk emits.
        for _ in 0..crate::MAX_SCHEMA_DEPTH {
            schema = serde_json::json!({"type": "object", "properties": {"down": schema}});
        }
        let raw = serde_json::json!({
            "paths": {"/things.info": {"post": {"responses": {"200": {"content": {
                "application/json": {"schema": schema}
            }}}}}}
        })
        .to_string();
        let compiled = compile_json(&raw, &opts()).expect("compiles");
        let fields = &compiled.ops[0].response_fields;
        let at_limit = |name: &str| {
            fields
                .iter()
                .find(|field| field.name == name)
                .unwrap_or_else(|| {
                    panic!(
                        "{name} was not emitted, so this test asserts nothing: {:?}",
                        fields
                            .iter()
                            .map(|f| (f.name.as_str(), f.depth))
                            .collect::<Vec<_>>()
                    )
                })
        };
        for name in ["empty", "loose", "full"] {
            assert_eq!(
                usize::from(at_limit(name).depth),
                crate::MAX_SCHEMA_DEPTH,
                "{name} is not at the depth limit, so the limit branch is untested"
            );
        }
        assert!(
            !at_limit("empty").children_omitted,
            "an object with no properties claims omitted children"
        );
        assert!(
            !at_limit("loose").children_omitted,
            "an array with no declared items claims omitted children"
        );
        // And the flag is still set where properties really are missing:
        // `unreachable` sits one level past the limit and is not emitted.
        assert!(
            at_limit("full").children_omitted,
            "a container whose properties the limit cut does not say so"
        );
        assert!(
            !fields.iter().any(|field| field.name == "unreachable"),
            "the fixture does not actually stop at the limit"
        );
    }

    /// A recursive object at the depth limit still says its properties were
    /// left out. The recursive reference must be open on the branch when the
    /// limit is reached, so the depth is spent inside `Node`.
    #[test]
    fn a_recursive_object_at_the_depth_limit_still_reports_omitted_children() {
        // `back` lands at MAX_SCHEMA_DEPTH: node(0), Node's own properties
        // at 1, then one level per wrapper.
        let mut chain = serde_json::json!({"type": "object", "properties": {
            "back": {"$ref": "#/components/schemas/Node"}
        }});
        for _ in 0..(crate::MAX_SCHEMA_DEPTH - 2) {
            chain = serde_json::json!({"type": "object", "properties": {"deeper": chain}});
        }
        let raw = serde_json::json!({
            "paths": {"/things.info": {"post": {"responses": {"200": {"content": {
                "application/json": {"schema": {"type": "object", "properties": {
                    "node": {"$ref": "#/components/schemas/Node"}
                }}}
            }}}}}},
            "components": {"schemas": {"Node": {"type": "object", "properties": {
                "a": {"type": "string"},
                "chain": chain
            }}}}
        })
        .to_string();
        let compiled = compile_json(&raw, &opts()).expect("compiles");
        let fields = &compiled.ops[0].response_fields;
        let shape = || {
            fields
                .iter()
                .map(|f| (f.name.as_str(), f.depth, f.children_omitted))
                .collect::<Vec<_>>()
        };
        let back = fields
            .iter()
            .find(|field| field.name == "back")
            .unwrap_or_else(|| panic!("back was not emitted: {:?}", shape()));
        assert_eq!(
            usize::from(back.depth),
            crate::MAX_SCHEMA_DEPTH,
            "back is not at the depth limit, so the limit branch is untested: {:?}",
            shape()
        );
        assert_eq!(back.container, FieldContainer::Object);
        assert!(
            back.children_omitted,
            "a recursive model at the limit reported no properties at all: {:?}",
            shape()
        );
        assert!(
            fields
                .iter()
                .all(|field| usize::from(field.depth) <= crate::MAX_SCHEMA_DEPTH),
            "the walk went past the limit: {:?}",
            shape()
        );
    }

    /// A self-referencing array compiles whether it sits near the top or at
    /// the depth limit.
    #[test]
    fn a_self_referencing_array_compiles_at_every_depth() {
        let loop_list = serde_json::json!({
            "type": "array",
            "items": {"$ref": "#/components/schemas/LoopList"}
        });
        for wrappers in [0, crate::MAX_SCHEMA_DEPTH] {
            let mut schema = serde_json::json!({"type": "object", "properties": {
                "list": {"$ref": "#/components/schemas/LoopList"}
            }});
            for _ in 0..wrappers {
                schema = serde_json::json!({"type": "object", "properties": {"down": schema}});
            }
            let raw = serde_json::json!({
                "paths": {"/things.info": {"post": {"responses": {"200": {"content": {
                    "application/json": {"schema": schema}
                }}}}}},
                "components": {"schemas": {"LoopList": loop_list}}
            })
            .to_string();
            let compiled = compile_json(&raw, &opts())
                .unwrap_or_else(|error| panic!("refused with {wrappers} wrapper(s): {error}"));
            let fields = &compiled.ops[0].response_fields;
            assert!(
                fields.iter().any(|field| field.name == "list"),
                "the recursive field vanished with {wrappers} wrapper(s)"
            );
        }
    }
}
