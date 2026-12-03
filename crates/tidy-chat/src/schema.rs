//! Tool definitions for the Responses API, and OpenAI strict mode where a schema allows it.
//!
//! In strict mode the model's arguments must match the schema exactly (Structured Outputs). The
//! mode asks for a subset of JSON Schema: every object has `additionalProperties: false` and
//! lists every property in `required`, an optional property is a nullable one, and `oneOf`,
//! `const` and the size and format keywords are not accepted. [`strictify`] turns a tool's
//! schema into that subset when it can and says `None` when it cannot (a free-form object, an
//! unknown keyword); such a tool goes out with its schema as it is, not strict. A schema that
//! is in the subset already comes back as it was, so an engine that publishes strict schemas
//! loses nothing here.
//!
//! The subset follows OpenAI's Structured Outputs guide. It is not checked against the live
//! service.

use serde_json::{Map, Value, json};
use tidy_engine::ToolSpec;

/// A tool as the request carries it.
#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: &'static str,
    /// The `tools` entry for the Responses API.
    pub json: Value,
    /// `true` when `json` has `strict: true`. Its arguments come back with `null` for an
    /// optional property that was left out: [`drop_nulls`] before the call.
    pub strict: bool,
}

/// The definition of `spec`.
pub fn tool_def(spec: &ToolSpec) -> ToolDef {
    let strict_schema = strictify(&spec.input_schema);
    let strict = strict_schema.is_some();
    let parameters = strict_schema.unwrap_or_else(|| {
        let mut p = spec.input_schema.clone();
        if let Some(o) = p.as_object_mut() {
            o.remove("$schema");
        }
        p
    });
    ToolDef {
        name: spec.name,
        json: json!({
            "type": "function",
            "name": spec.name,
            "description": spec.description,
            "parameters": parameters,
            "strict": strict,
        }),
        strict,
    }
}

/// Keywords a strict schema may carry, which [`walk`] keeps.
const KEEP: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "anyOf",
    "$ref",
    "$defs",
    "description",
];

/// Keywords that only narrow or annotate: dropped. The engine checks every argument itself, so
/// the model's call is no less checked.
const DROP: &[&str] = &[
    "$schema",
    "$id",
    "title",
    "default",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
    "format",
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
];

/// The strict form of an object schema, or `None` when it has none. See the module docs.
pub fn strictify(schema: &Value) -> Option<Value> {
    let root = schema.as_object()?;
    if root.get("type").and_then(Value::as_str) != Some("object") {
        return None;
    }
    walk(schema)
}

fn walk(schema: &Value) -> Option<Value> {
    let obj = schema.as_object()?;
    let mut out = Map::new();
    for (k, v) in obj {
        match k.as_str() {
            "properties" | "$defs" => {
                let mut m = Map::new();
                for (name, sub) in v.as_object()? {
                    m.insert(name.clone(), walk(sub)?);
                }
                out.insert(k.clone(), Value::Object(m));
            }
            "items" => {
                out.insert(k.clone(), walk(v)?);
            }
            "anyOf" | "oneOf" => {
                let arms = v.as_array()?.iter().map(walk).collect::<Option<Vec<_>>>()?;
                // The arms of a tagged enum exclude each other, so `anyOf` accepts the same
                // values as `oneOf`.
                out.insert("anyOf".to_owned(), Value::Array(arms));
            }
            "const" => {
                out.insert("enum".to_owned(), Value::Array(vec![v.clone()]));
            }
            "additionalProperties" => {
                if *v != Value::Bool(false) {
                    return None;
                }
            }
            "required" => {}
            "$ref" => {
                v.as_str()?.strip_prefix("#/$defs/")?;
                out.insert(k.clone(), v.clone());
            }
            "type" | "enum" | "description" => {
                out.insert(k.clone(), v.clone());
            }
            key if DROP.contains(&key) => {}
            _ => return None,
        }
    }
    debug_assert!(out.keys().all(|k| KEEP.contains(&k.as_str())));
    let is_object = out
        .get("type")
        .is_some_and(|t| t == "object" || is_type_list(t, "object"));
    if is_object {
        if obj.get("additionalProperties") != Some(&Value::Bool(false)) {
            return None;
        }
        let props = out
            .remove("properties")
            .unwrap_or_else(|| Value::Object(Map::new()));
        let Value::Object(mut props) = props else {
            return None;
        };
        let required: Vec<&str> = obj
            .get("required")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let names: Vec<String> = props.keys().cloned().collect();
        for name in &names {
            if !required.contains(&name.as_str()) {
                let slot = props.get_mut(name)?;
                let inner = slot.take();
                *slot = nullable(inner);
            }
        }
        out.insert("properties".to_owned(), Value::Object(props));
        out.insert("required".to_owned(), json!(names));
        out.insert("additionalProperties".to_owned(), Value::Bool(false));
    } else if obj.contains_key("properties") {
        return None;
    }
    Some(Value::Object(out))
}

fn is_type_list(t: &Value, word: &str) -> bool {
    t.as_array()
        .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(word)))
}

/// `schema` or `null`. A schema that takes `null` already stays as it is.
fn nullable(schema: Value) -> Value {
    let takes_null = schema
        .get("type")
        .is_some_and(|t| t == "null" || is_type_list(t, "null"))
        || schema
            .get("anyOf")
            .and_then(Value::as_array)
            .is_some_and(|arms| {
                arms.iter()
                    .any(|a| a.get("type").is_some_and(|t| t == "null"))
            });
    if takes_null {
        return schema;
    }
    let mut wrapper = Map::new();
    if let Some(d) = schema.get("description") {
        wrapper.insert("description".to_owned(), d.clone());
    }
    wrapper.insert("anyOf".to_owned(), json!([schema, {"type": "null"}]));
    Value::Object(wrapper)
}

/// `args` without the object properties that are `null`, at any depth. A strict tool's model
/// sends `null` for an optional property it leaves out; the engine takes the property as absent.
pub fn drop_nulls(args: Value) -> Value {
    match args {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k, drop_nulls(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(drop_nulls).collect()),
        v => v,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// An independent check of the subset: what the request may hold in strict mode.
    pub(super) fn violations(schema: &Value, at: &str, out: &mut Vec<String>) {
        let Some(o) = schema.as_object() else {
            out.push(format!("{at}: not an object"));
            return;
        };
        for k in o.keys() {
            if !KEEP.contains(&k.as_str()) {
                out.push(format!("{at}: keyword {k}"));
            }
        }
        if o.get("type").is_some_and(|t| t == "object") {
            if o.get("additionalProperties") != Some(&Value::Bool(false)) {
                out.push(format!("{at}: additionalProperties"));
            }
            let props: Vec<&String> = o
                .get("properties")
                .and_then(Value::as_object)
                .map(|p| p.keys().collect())
                .unwrap_or_default();
            let req: Vec<&str> = o
                .get("required")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            for p in &props {
                if !req.contains(&p.as_str()) {
                    out.push(format!("{at}: {p} not required"));
                }
            }
            if req.len() != props.len() {
                out.push(format!("{at}: required has a name that is no property"));
            }
        }
        for key in ["properties", "$defs"] {
            if let Some(m) = o.get(key).and_then(Value::as_object) {
                for (n, s) in m {
                    violations(s, &format!("{at}/{key}/{n}"), out);
                }
            }
        }
        if let Some(i) = o.get("items") {
            violations(i, &format!("{at}/items"), out);
        }
        if let Some(a) = o.get("anyOf").and_then(Value::as_array) {
            for (n, s) in a.iter().enumerate() {
                violations(s, &format!("{at}/anyOf/{n}"), out);
            }
        }
    }

    #[test]
    fn a_plain_object_with_an_optional_property_becomes_strict() {
        let s = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "A",
            "type": "object",
            "properties": {
                "a": {"type": "string", "description": "the a"},
                "b": {"type": "integer", "format": "uint8", "minimum": 0, "maximum": 255}
            },
            "required": ["a"],
            "additionalProperties": false
        });
        let got = strictify(&s).expect("strict");
        assert_eq!(
            got,
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "string", "description": "the a"},
                    "b": {"anyOf": [{"type": "integer"}, {"type": "null"}]}
                },
                "required": ["a", "b"],
                "additionalProperties": false
            })
        );
    }

    #[test]
    fn an_optional_that_takes_null_already_is_not_wrapped_twice() {
        let s = json!({
            "type": "object",
            "properties": {"a": {"type": ["string", "null"]}},
            "additionalProperties": false
        });
        let got = strictify(&s).expect("strict");
        assert_eq!(got["properties"]["a"], json!({"type": ["string", "null"]}));
        assert_eq!(got["required"], json!(["a"]));
    }

    #[test]
    fn one_of_and_const_become_any_of_and_enum() {
        let s = json!({
            "type": "object",
            "properties": {"op": {"oneOf": [
                {"type": "object", "properties": {"op": {"const": "x"}}, "required": ["op"], "additionalProperties": false},
                {"type": "object", "properties": {"op": {"const": "y"}}, "required": ["op"], "additionalProperties": false}
            ]}},
            "required": ["op"],
            "additionalProperties": false
        });
        let got = strictify(&s).expect("strict");
        let arm = &got["properties"]["op"]["anyOf"][0];
        assert_eq!(arm["properties"]["op"], json!({"enum": ["x"]}));
        let mut v = Vec::new();
        violations(&got, "#", &mut v);
        assert!(v.is_empty(), "{v:?}");
    }

    #[test]
    fn strict_in_strict_out() {
        let s = json!({
            "type": "object",
            "properties": {
                "a": {"anyOf": [{"$ref": "#/$defs/X"}, {"type": "null"}]}
            },
            "required": ["a"],
            "additionalProperties": false,
            "$defs": {"X": {"type": "object", "properties": {}, "required": [], "additionalProperties": false}}
        });
        assert_eq!(strictify(&s), Some(s));
    }

    #[test]
    fn what_strict_mode_cannot_say_stays_not_strict() {
        for s in [
            // A map: free-form keys.
            json!({"type": "object", "properties": {"m": {"type": "object", "additionalProperties": {"type": "string"}}}, "additionalProperties": false}),
            // An object that does not close itself.
            json!({"type": "object", "properties": {}}),
            // A keyword the subset lacks.
            json!({"type": "object", "properties": {"a": {"not": {"type": "null"}}}, "additionalProperties": false}),
            // A reference outside `$defs`.
            json!({"type": "object", "properties": {"a": {"$ref": "http://x/y"}}, "additionalProperties": false}),
            // Not an object at the root.
            json!({"type": "string"}),
        ] {
            assert_eq!(strictify(&s), None, "{s}");
        }
    }

    #[test]
    fn no_arguments_is_an_empty_strict_object() {
        let s = json!({"type": "object", "additionalProperties": false});
        let got = strictify(&s).expect("strict");
        assert_eq!(
            got,
            json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false})
        );
    }

    #[test]
    fn drop_nulls_strips_at_every_depth_and_keeps_lists() {
        let v = json!({"a": null, "b": [{"c": null, "d": 1}, null], "e": {"f": null}});
        assert_eq!(drop_nulls(v), json!({"b": [{"d": 1}, null], "e": {}}));
    }

    #[test]
    fn the_engines_tools_are_strict_where_they_can_be() {
        let mut report = Vec::new();
        for spec in tidy_engine::ModelTools::<()>::specs() {
            let d = tool_def(spec);
            assert_eq!(d.json["name"], spec.name);
            assert_eq!(d.json["strict"], d.strict);
            if d.strict {
                let mut v = Vec::new();
                violations(&d.json["parameters"], "#", &mut v);
                assert!(v.is_empty(), "{}: {v:?}", spec.name);
            }
            report.push((spec.name, d.strict));
        }
        // Every tool of the engine has a strict form today. One that falls back to a plain
        // schema is a change worth a look: its arguments would no longer be held to the schema.
        assert!(report.iter().all(|(_, strict)| *strict), "{report:?}");
    }
}
