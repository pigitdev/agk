//! The schema form Anthropic's JSON outputs (`output_config.format`) accept,
//! built from the JSON Schema a caller asked for.
//!
//! JSON outputs constrain the answer to the schema, so the model can't return
//! malformed or misshapen JSON. They accept a subset of JSON Schema: every
//! object must set `additionalProperties: false`, numeric, string and array
//! bounds are refused, and recursive types are not supported. Schemas derived
//! with schemars carry several of these (`minimum: 0` and `format: "uint32"`
//! on unsigned integers, `definitions`, `oneOf` for enums with data), so they
//! are rewritten here. A schema that needs something the subset can't express
//! yields `None`, and the request keeps the older structured-output path.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

/// String formats JSON outputs accept. Any other `format` (`uint32`, `double`
/// and the rest schemars writes for Rust numbers) is dropped.
const FORMATS: [&str; 10] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
];

/// Keywords JSON outputs refuse, or annotations that constrain nothing.
/// Dropping a bound only loosens what the model is held to: the caller still
/// deserializes, and so checks, the answer.
const DROPPED: [&str; 17] = [
    "$schema",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minProperties",
    "maxProperties",
    "default",
    "examples",
    "deprecated",
];

/// Keywords with no equivalent in the subset. Their presence keeps the
/// request on the older path rather than sending a schema that would be
/// refused, or silently mean something else.
const UNSUPPORTED: [&str; 9] = [
    "patternProperties",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "dependencies",
    "dependentSchemas",
    "prefixItems",
];

/// The `output_config.format.schema` for `schema`, or `None` when the schema
/// needs something JSON outputs can't express: an object with free-form keys
/// (a map), a value that accepts any JSON, a tuple, or a recursive type.
pub(crate) fn json_output_schema(schema: &Value) -> Option<Value> {
    let mut schema = schema.clone();
    let root = schema.as_object_mut()?;
    // schemars 0.8 (draft 7) files shared types under `definitions`; JSON
    // outputs read `$defs`. References are rewritten to match in `tighten`.
    if let Some(definitions) = root.remove("definitions") {
        if root.contains_key("$defs") {
            return None;
        }
        root.insert("$defs".to_owned(), definitions);
    }
    if !tighten(&mut schema) || recursive(&schema) {
        return None;
    }
    Some(schema)
}

/// Rewrite one schema, and the schemas inside it, in place. `false` when it
/// needs something the subset can't express.
fn tighten(schema: &mut Value) -> bool {
    // `true` accepts any JSON and `false` accepts none; neither has a form here.
    let Value::Object(map) = schema else {
        return false;
    };
    for key in DROPPED {
        map.remove(key);
    }
    if map
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|format| !FORMATS.contains(&format))
    {
        map.remove("format");
    }
    if UNSUPPORTED.iter().any(|key| map.contains_key(*key)) {
        return false;
    }
    if !retarget_ref(map) {
        return false;
    }
    // A `oneOf` of disjoint variants (how schemars writes an enum with data)
    // reads the same as an `anyOf`, which the subset has.
    if let Some(variants) = map.remove("oneOf") {
        if map.contains_key("anyOf") {
            return false;
        }
        map.insert("anyOf".to_owned(), variants);
    }
    if is_object(map) {
        match map.get("additionalProperties") {
            None | Some(Value::Bool(false)) => {}
            // Extra keys beside named properties: serde ignores them anyway.
            Some(Value::Bool(true)) if map.contains_key("properties") => {}
            // A map: its keys are data, which the subset can't describe.
            Some(_) => return false,
        }
        map.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    for key in ["properties", "$defs"] {
        if let Some(children) = map.get_mut(key) {
            let Some(children) = children.as_object_mut() else {
                return false;
            };
            if !children.values_mut().all(tighten) {
                return false;
            }
        }
    }
    if let Some(items) = map.get_mut("items") {
        // An array of schemas here is a draft 7 tuple.
        if !items.is_object() || !tighten(items) {
            return false;
        }
    }
    for key in ["anyOf", "allOf"] {
        if let Some(list) = map.get_mut(key) {
            let Some(list) = list.as_array_mut() else {
                return false;
            };
            if !list.iter_mut().all(tighten) {
                return false;
            }
        }
    }
    true
}

/// Point a `$ref` at `$defs`. `false` for a reference that leaves the
/// document, or that points at its root (a recursive type).
fn retarget_ref(map: &mut Map<String, Value>) -> bool {
    let Some(target) = map.get_mut("$ref") else {
        return true;
    };
    let Some(target) = target.as_str() else {
        return false;
    };
    let name = match target.strip_prefix("#/definitions/") {
        Some(name) => name.to_owned(),
        None => match target.strip_prefix("#/$defs/") {
            Some(name) => name.to_owned(),
            None => return false,
        },
    };
    map.insert("$ref".to_owned(), Value::String(format!("#/$defs/{name}")));
    true
}

fn is_object(map: &Map<String, Value>) -> bool {
    map.contains_key("properties")
        || match map.get("type") {
            Some(Value::String(kind)) => kind == "object",
            Some(Value::Array(kinds)) => kinds.iter().any(|kind| kind == "object"),
            _ => false,
        }
}

/// Whether any definition reaches itself through its references.
fn recursive(schema: &Value) -> bool {
    let Some(defs) = schema.get("$defs").and_then(Value::as_object) else {
        return false;
    };
    let edges: BTreeMap<&str, BTreeSet<&str>> = defs
        .iter()
        .map(|(name, def)| {
            let mut targets = BTreeSet::new();
            references(def, &mut targets);
            (name.as_str(), targets)
        })
        .collect();
    edges.keys().any(|start| {
        let mut seen = BTreeSet::new();
        let mut next: Vec<&str> = edges[start].iter().copied().collect();
        while let Some(name) = next.pop() {
            if name == *start {
                return true;
            }
            if seen.insert(name) {
                next.extend(edges.get(name).into_iter().flatten().copied());
            }
        }
        false
    })
}

/// The `$defs` names `value` refers to, anywhere inside it.
fn references<'a>(value: &'a Value, targets: &mut BTreeSet<&'a str>) {
    match value {
        Value::Object(map) => {
            if let Some(name) = map
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|target| target.strip_prefix("#/$defs/"))
            {
                targets.insert(name);
            }
            map.values().for_each(|child| references(child, targets));
        }
        Value::Array(items) => items.iter().for_each(|child| references(child, targets)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closes_every_object_and_drops_refused_bounds() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "required": ["buyers"],
            "properties": {
                "buyers": {
                    "type": "array",
                    "maxItems": 15,
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "minLength": 1},
                            "rank": {"type": "integer", "format": "uint32", "minimum": 0.0},
                            "website": {"type": ["string", "null"], "format": "uri"}
                        }
                    }
                }
            }
        });
        let out = json_output_schema(&schema).unwrap();
        assert!(out.get("$schema").is_none());
        assert_eq!(out["additionalProperties"], false);
        assert!(out["properties"]["buyers"].get("maxItems").is_none());
        let buyer = &out["properties"]["buyers"]["items"];
        assert_eq!(buyer["additionalProperties"], false);
        assert!(buyer["properties"]["name"].get("minLength").is_none());
        let rank = &buyer["properties"]["rank"];
        assert!(rank.get("minimum").is_none() && rank.get("format").is_none());
        // A format the subset knows is kept.
        assert_eq!(buyer["properties"]["website"]["format"], "uri");
        // Words that only describe stay.
        assert_eq!(out["required"], json!(["buyers"]));
    }

    #[test]
    fn a_property_named_like_a_keyword_is_kept() {
        // Only schema keywords are dropped, never a property that shares a name.
        let schema = json!({
            "type": "object",
            "properties": {"pattern": {"type": "string"}, "minimum": {"type": "number"}}
        });
        let out = json_output_schema(&schema).unwrap();
        assert_eq!(out["properties"]["pattern"]["type"], "string");
        assert_eq!(out["properties"]["minimum"]["type"], "number");
    }

    #[test]
    fn definitions_move_to_defs_and_one_of_reads_as_any_of() {
        let schema = json!({
            "type": "object",
            "properties": {"answer": {"$ref": "#/definitions/Answer"}},
            "definitions": {
                "Answer": {"oneOf": [
                    {"type": "object", "properties": {"Yes": {"type": "string"}}, "required": ["Yes"]},
                    {"type": "string", "enum": ["No"]}
                ]}
            }
        });
        let out = json_output_schema(&schema).unwrap();
        assert!(out.get("definitions").is_none());
        assert_eq!(out["properties"]["answer"]["$ref"], "#/$defs/Answer");
        let answer = &out["$defs"]["Answer"];
        assert!(answer.get("oneOf").is_none());
        assert_eq!(answer["anyOf"][0]["additionalProperties"], false);
    }

    #[test]
    fn what_the_subset_cannot_express_keeps_the_older_path() {
        let map = json!({
            "type": "object",
            "properties": {"tags": {"type": "object", "additionalProperties": {"type": "string"}}}
        });
        let any = json!({"type": "object", "properties": {"raw": true}});
        let tuple = json!({"type": "array", "items": [{"type": "string"}, {"type": "number"}]});
        let recursive = json!({
            "type": "object",
            "properties": {"root": {"$ref": "#/definitions/Node"}},
            "definitions": {"Node": {
                "type": "object",
                "properties": {"children": {"type": "array", "items": {"$ref": "#/definitions/Node"}}}
            }}
        });
        let self_ref = json!({"type": "object", "properties": {"next": {"$ref": "#"}}});
        let external = json!({"$ref": "https://example.com/schema.json"});
        for schema in [map, any, tuple, recursive, self_ref, external] {
            assert!(json_output_schema(&schema).is_none(), "{schema}");
        }
    }
}
