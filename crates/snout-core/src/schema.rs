//! Schema descriptors shared by tools, flows, and agents (RFC-093 Phase 1.3).
//!
//! A [`SchemaRef`] names a typed payload and optionally carries its JSON
//! schema. It is metadata only — it never carries values or credentials, so
//! it is safe to ship to generated clients.

/// A reference to a typed input/output schema.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SchemaRef {
    /// Stable schema name (typically the Rust type name).
    pub name: String,
    /// Optional JSON-schema description of the shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_schema: Option<serde_json::Value>,
}

impl SchemaRef {
    /// A named schema with no JSON-schema body.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            json_schema: None,
        }
    }

    /// Attach a JSON-schema body.
    pub fn with_json_schema(mut self, json_schema: serde_json::Value) -> Self {
        self.json_schema = Some(json_schema);
        self
    }
}

/// Serializes a tool schema with an optional top-level property order. This
/// leaves tool arguments and stored messages in their canonical JSON order.
pub struct ToolInputSchema {
    pub schema: serde_json::Value,
    pub property_order: Vec<String>,
}

impl serde::Serialize for ToolInputSchema {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let Some(schema) = self
            .schema
            .as_object()
            .filter(|_| !self.property_order.is_empty())
        else {
            return self.schema.serialize(serializer);
        };
        let mut map = serializer.serialize_map(Some(schema.len()))?;
        for (key, value) in schema {
            if key == "properties"
                && let Some(properties) = value.as_object()
            {
                map.serialize_entry(key, &OrderedProperties(properties, &self.property_order))?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

struct OrderedProperties<'a>(&'a serde_json::Map<String, serde_json::Value>, &'a [String]);

impl serde::Serialize for OrderedProperties<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (index, key) in self.1.iter().enumerate() {
            if !self.1[..index].contains(key)
                && let Some(value) = self.0.get(key)
            {
                map.serialize_entry(key, value)?;
            }
        }
        for (key, value) in self.0 {
            if !self.1.contains(key) {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_schema_round_trips_without_body() {
        let schema = SchemaRef::named("Summary");
        let json = serde_json::to_string(&schema).unwrap();
        assert_eq!(json, r#"{"name":"Summary"}"#);
        assert_eq!(serde_json::from_str::<SchemaRef>(&json).unwrap(), schema);
    }
}
