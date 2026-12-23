//! Schema derivation for the descriptor layer (RFC-093 §D5).
//!
//! One place that turns a Rust type into a JSON Schema (and a [`SchemaRef`])
//! via [`schemars`]. Structured output, tool input/output, flow input/output,
//! and agent output all route through here, so the model and generated clients
//! see real, consistent schemas — while `snout-core` stays
//! `schemars`-free and wasm-friendly (DC-1).

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;
use snout_core::SchemaRef;

/// The JSON Schema for `T`, derived via `schemars`. Providers that support
/// schema-constrained output use it directly; others fall back to JSON mode,
/// and it doubles as the `parameters` schema for function-calling tools.
pub(crate) fn json_schema_for<T: JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
}

/// A [`SchemaRef`] for `T`: the schemars `title` (falling back to the short
/// Rust type name) plus the derived JSON Schema body. Used to fill descriptor
/// input/output schemas at registration without burdening authors.
pub(crate) fn schema_ref_for<T: JsonSchema>() -> SchemaRef {
    let json = json_schema_for::<T>();
    let name = json
        .get("title")
        .and_then(|title| title.as_str())
        .map(str::to_string)
        .unwrap_or_else(short_type_name::<T>);
    SchemaRef {
        name,
        json_schema: Some(json),
    }
}

/// A display name from `std::any::type_name` with module paths stripped but the
/// generic structure kept — a stable-enough name when a type carries no schemars
/// `title` (a container like `Vec<_>`). Keeping the generic args distinguishes
/// `Vec<A>` from `Vec<B>`, which a bare last-segment ("Vec") would collide.
fn short_type_name<T>() -> String {
    let full = std::any::type_name::<T>();
    let mut out = String::with_capacity(full.len());
    let mut segment = String::new();
    for ch in full.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == ':' {
            segment.push(ch);
        } else {
            // End of a `a::b::C` path run — keep only its last segment, then the
            // structural char (`<`, `>`, `,`, space, ...) verbatim.
            out.push_str(segment.rsplit("::").next().unwrap_or(&segment));
            segment.clear();
            out.push(ch);
        }
    }
    out.push_str(segment.rsplit("::").next().unwrap_or(&segment));
    out
}

/// Decode a tool's arguments. Some models send a number or a boolean as a
/// string, such as `"max_lines": "200"`; when the arguments do not decode,
/// they are tried once more with such strings read as the type `schema` asks
/// for. Input that is wrong in any other way still fails.
pub(crate) fn decode_tool_input<I: DeserializeOwned>(
    args: Value,
    schema: impl FnOnce() -> Option<Value>,
) -> Result<I, serde_json::Error> {
    let error = match I::deserialize(&args) {
        Ok(input) => return Ok(input),
        Err(error) => error,
    };
    let mut args = args;
    match schema() {
        Some(schema) if Scalars { root: &schema }.read(&mut args, &schema, &mut Vec::new()) => {
            I::deserialize(&args)
        }
        _ => Err(error),
    }
}

/// Reads strings as the integers, numbers and booleans a schema asks for.
struct Scalars<'s> {
    root: &'s Value,
}

impl<'s> Scalars<'s> {
    /// Returns whether anything changed. `seen` holds the schemas already
    /// applied to this value, so a schema that refers to itself ends.
    fn read(&self, value: &mut Value, schema: &'s Value, seen: &mut Vec<*const Value>) -> bool {
        let Some(schema) = self.resolve(schema) else {
            return false;
        };
        if seen.iter().any(|applied| std::ptr::eq(*applied, schema)) {
            return false;
        }
        seen.push(schema);
        let mut changed = false;
        for branch in list(schema, "allOf") {
            changed |= self.read(value, branch, seen);
        }
        if let Some(branch) = self.branch(value, schema) {
            changed |= self.read(value, branch, seen);
        }
        changed |= match value {
            Value::String(text) => match scalar(text, schema) {
                Some(read) => {
                    *value = read;
                    true
                }
                None => false,
            },
            Value::Object(fields) => {
                let mut changed = false;
                for (name, field) in fields.iter_mut() {
                    let field_schema = schema
                        .get("properties")
                        .and_then(|properties| properties.get(name))
                        .or_else(|| schema.get("additionalProperties").filter(|s| s.is_object()));
                    if let Some(field_schema) = field_schema {
                        changed |= self.read(field, field_schema, &mut Vec::new());
                    }
                }
                changed
            }
            Value::Array(items) => {
                let mut changed = false;
                for (index, item) in items.iter_mut().enumerate() {
                    let item_schema = match schema.get("items") {
                        Some(Value::Array(positions)) => positions.get(index),
                        Some(each) if each.is_object() => Some(each),
                        _ => None,
                    };
                    if let Some(item_schema) = item_schema {
                        changed |= self.read(item, item_schema, &mut Vec::new());
                    }
                }
                changed
            }
            _ => false,
        };
        seen.pop();
        changed
    }

    fn resolve(&self, mut schema: &'s Value) -> Option<&'s Value> {
        let mut followed = Vec::new();
        while let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            if followed.contains(&reference) {
                return None;
            }
            followed.push(reference);
            schema = self.root.pointer(reference.strip_prefix('#')?)?;
        }
        Some(schema)
    }

    /// The `anyOf` or `oneOf` branch that describes `value`, if any. A string
    /// a branch accepts as a string is left alone.
    fn branch(&self, value: &Value, schema: &'s Value) -> Option<&'s Value> {
        let branches: Vec<_> = list(schema, "anyOf")
            .chain(list(schema, "oneOf"))
            .filter_map(|branch| self.resolve(branch))
            .collect();
        match value {
            Value::String(text) => {
                if branches
                    .iter()
                    .any(|branch| types(branch).any(|t| t == "string"))
                {
                    return None;
                }
                branches
                    .into_iter()
                    .find(|branch| scalar(text, branch).is_some())
            }
            Value::Object(fields) => branches.into_iter().find(|branch| {
                branch.get("properties").is_some()
                    && list(branch, "required")
                        .filter_map(Value::as_str)
                        .all(|name| fields.contains_key(name))
            }),
            Value::Array(_) => branches
                .into_iter()
                .find(|branch| branch.get("items").is_some()),
            _ => None,
        }
    }
}

fn list<'s>(schema: &'s Value, key: &str) -> impl Iterator<Item = &'s Value> {
    schema
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn types(schema: &Value) -> impl Iterator<Item = &str> {
    let one = schema.get("type").and_then(Value::as_str);
    let many = schema
        .get("type")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    one.into_iter().chain(many.filter_map(Value::as_str))
}

/// `text` as the first non-string type `schema` names that reads it exactly.
fn scalar(text: &str, schema: &Value) -> Option<Value> {
    if types(schema).any(|t| t == "string") {
        return None;
    }
    let text = text.trim();
    types(schema).find_map(|kind| match kind {
        "integer" => text
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| text.parse::<u64>().map(Value::from))
            .ok(),
        "number" => text.parse::<i64>().map(Value::from).ok().or_else(|| {
            text.parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Value::Number)
        }),
        "boolean" => match text {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize, JsonSchema)]
    struct SearchInput {
        query: String,
    }

    #[derive(Debug, PartialEq, Deserialize, JsonSchema)]
    struct Inner {
        count: u32,
        label: String,
    }

    #[derive(Debug, PartialEq, Deserialize, JsonSchema)]
    #[serde(rename_all = "snake_case")]
    enum Mode {
        Fast,
        Slow,
    }

    #[derive(Debug, PartialEq, Deserialize, JsonSchema)]
    struct Call {
        path: String,
        #[serde(default)]
        max_lines: Option<usize>,
        offset: i64,
        ratio: f64,
        follow: bool,
        lines: Vec<u32>,
        /// A documented nested struct, which schemars wraps in `allOf`.
        inner: Inner,
        #[serde(default)]
        maybe: Option<Inner>,
        mode: Mode,
    }

    fn decode(args: Value) -> Result<Call, serde_json::Error> {
        decode_tool_input(args, || Some(json_schema_for::<Call>()))
    }

    #[test]
    fn strings_are_read_as_the_scalars_the_schema_asks_for() {
        let call = decode(serde_json::json!({
            "path": "12",
            "max_lines": "200",
            "offset": " -3 ",
            "ratio": "0.5",
            "follow": "true",
            "lines": ["1", 2],
            "inner": {"count": "7", "label": "8"},
            "maybe": {"count": "9", "label": "x"},
            "mode": "fast"
        }))
        .unwrap();
        assert_eq!(
            call,
            Call {
                path: "12".into(),
                max_lines: Some(200),
                offset: -3,
                ratio: 0.5,
                follow: true,
                lines: vec![1, 2],
                inner: Inner {
                    count: 7,
                    label: "8".into()
                },
                maybe: Some(Inner {
                    count: 9,
                    label: "x".into()
                }),
                mode: Mode::Fast,
            }
        );
    }

    #[test]
    fn input_that_is_wrong_another_way_still_fails() {
        let valid = serde_json::json!({
            "path": "a", "offset": 0, "ratio": 1.0, "follow": false, "lines": [],
            "inner": {"count": 1, "label": "b"}, "mode": "slow"
        });
        // Valid input never builds the schema.
        let call: Call = decode_tool_input(valid.clone(), || panic!("schema built")).unwrap();
        assert_eq!(call.mode, Mode::Slow);

        for (field, bad) in [
            ("max_lines", serde_json::json!("lots")),
            ("max_lines", serde_json::json!("-1")),
            ("max_lines", serde_json::json!("2.5")),
            ("follow", serde_json::json!("yes")),
            ("ratio", serde_json::json!("NaN")),
            ("mode", serde_json::json!("medium")),
        ] {
            let mut args = valid.clone();
            args[field] = bad.clone();
            assert!(decode(args).is_err(), "{field} = {bad} decoded");
        }
    }

    #[test]
    fn schemas_that_refer_to_themselves_end() {
        let schema = serde_json::json!({
            "$ref": "#/definitions/A",
            "definitions": {
                "A": {"allOf": [{"$ref": "#/definitions/A"}], "anyOf": [{"$ref": "#/definitions/B"}]},
                "B": {"$ref": "#/definitions/C"},
                "C": {"$ref": "#/definitions/B"}
            }
        });
        let mut value = serde_json::json!({"n": "1"});
        assert!(!Scalars { root: &schema }.read(&mut value, &schema, &mut Vec::new()));
        assert_eq!(value, serde_json::json!({"n": "1"}));
    }

    #[test]
    fn schema_ref_carries_title_and_body() {
        let schema = schema_ref_for::<SearchInput>();
        assert_eq!(schema.name, "SearchInput");
        let body = schema.json_schema.unwrap();
        assert_eq!(body["properties"]["query"]["type"], "string");
    }

    #[test]
    fn untitled_types_fall_back_to_the_short_type_name() {
        // schemars titles named structs (and even primitives — `u32` -> "uint32"),
        // so the fallback only fires for anonymous shapes like containers. The
        // generic args are kept so distinct containers get distinct names.
        assert_eq!(short_type_name::<Vec<String>>(), "Vec<String>");
        assert_ne!(
            short_type_name::<Vec<String>>(),
            short_type_name::<Vec<u32>>(),
            "distinct container types must not collide to one name"
        );

        // A primitive still yields a real name + body (its schemars title).
        let schema = schema_ref_for::<u32>();
        assert!(!schema.name.is_empty());
        assert!(schema.json_schema.is_some());
    }
}
