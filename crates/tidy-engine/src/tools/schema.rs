//! Tool schemas in the subset of JSON Schema that the strict mode of `OpenAI` takes, which MCP
//! takes as it is.
//!
//! [`strict`] turns a schema `schemars` made into that subset:
//!
//! - `oneOf` becomes `anyOf` (strict mode has no `oneOf`; every `oneOf` here is a tagged union,
//!   so at most one branch matches either way);
//! - every object lists all its properties in `required` and refuses others; a property that
//!   was optional takes `null` (serde reads `null` and a missing field alike for an `Option`);
//! - `default`, `$schema` and the `format`s strict mode does not know (`uint8`, `uint16`, …) go:
//!   the `minimum` and `maximum` beside them keep the range.
//!
//! The tests check every tool schema against the rules of that subset that can be written down.

use serde_json::{Map, Value, json};

/// The `format`s strict mode knows.
const FORMATS: [&str; 9] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "ipv4",
    "ipv6",
    "uuid",
];

/// `schema` in the strict subset. See the module docs.
pub(crate) fn strict(mut schema: Value) -> Value {
    if let Some(o) = schema.as_object_mut() {
        o.remove("$schema");
    }
    walk(&mut schema);
    schema
}

fn walk(v: &mut Value) {
    let Some(o) = v.as_object_mut() else {
        return;
    };
    if let Some(one) = o.remove("oneOf") {
        o.insert("anyOf".to_owned(), one);
    }
    o.remove("default");
    if o.get("format")
        .and_then(Value::as_str)
        .is_some_and(|f| !FORMATS.contains(&f))
    {
        o.remove("format");
    }
    if o.get("type").and_then(Value::as_str) == Some("object") {
        close_object(o);
    }
    for key in ["properties", "$defs"] {
        if let Some(Value::Object(m)) = o.get_mut(key) {
            m.values_mut().for_each(walk);
        }
    }
    if let Some(items) = o.get_mut("items") {
        walk(items);
    }
    if let Some(Value::Array(branches)) = o.get_mut("anyOf") {
        branches.iter_mut().for_each(walk);
    }
}

/// Every property required, no other property allowed, the optional ones nullable.
fn close_object(o: &mut Map<String, Value>) {
    let required: Vec<Value> = match o.remove("required") {
        Some(Value::Array(r)) => r,
        _ => Vec::new(),
    };
    let props = o
        .entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    let mut all = Vec::new();
    if let Value::Object(props) = props {
        for (name, p) in props.iter_mut() {
            let name = Value::String(name.clone());
            if !required.contains(&name) {
                nullable(p);
            }
            all.push(name);
        }
    }
    o.insert("required".to_owned(), Value::Array(all));
    o.insert("additionalProperties".to_owned(), Value::Bool(false));
}

/// `p`, or `null`.
fn nullable(p: &mut Value) {
    let Some(o) = p.as_object_mut() else {
        return;
    };
    match o.get_mut("type") {
        Some(Value::String(t)) if t != "null" => {
            let t = std::mem::take(t);
            o.insert("type".to_owned(), json!([t, "null"]));
        }
        Some(Value::Array(ts)) => {
            if !ts.iter().any(|t| t == "null") {
                ts.push(json!("null"));
            }
        }
        Some(_) => {}
        None => {
            let description = o.remove("description");
            let inner = std::mem::take(p);
            let mut wrapped = Map::new();
            if let Some(d) = description {
                wrapped.insert("description".to_owned(), d);
            }
            wrapped.insert("anyOf".to_owned(), json!([inner, {"type": "null"}]));
            *p = Value::Object(wrapped);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::{FORMATS, strict};
    use crate::tools::ModelTools;

    /// The keywords strict mode takes.
    const KEYWORDS: &[&str] = &[
        "type",
        "properties",
        "required",
        "additionalProperties",
        "items",
        "enum",
        "const",
        "anyOf",
        "$ref",
        "$defs",
        "description",
        "title",
        "minimum",
        "maximum",
        "exclusiveMinimum",
        "exclusiveMaximum",
        "multipleOf",
        "pattern",
        "format",
        "minItems",
        "maxItems",
    ];

    const TYPES: [&str; 7] = [
        "string", "number", "integer", "boolean", "object", "array", "null",
    ];

    /// Most object nesting and most properties strict mode takes.
    const MAX_DEPTH: usize = 10;
    const MAX_PROPERTIES: usize = 5000;

    struct Check<'a> {
        defs: Option<&'a serde_json::Map<String, Value>>,
        properties: usize,
        at: String,
    }

    /// Why `schema` is not in the strict subset, if it is not.
    fn check(schema: &Value) -> Result<(), String> {
        let root = schema.as_object().ok_or("the root is not an object")?;
        if root.get("type") != Some(&json!("object")) {
            return Err("the root is not of type object".to_owned());
        }
        if root.contains_key("anyOf") {
            return Err("the root is an anyOf".to_owned());
        }
        let mut c = Check {
            defs: root.get("$defs").and_then(Value::as_object),
            properties: 0,
            at: "#".to_owned(),
        };
        c.node(schema, 0)?;
        if c.properties > MAX_PROPERTIES {
            return Err(format!("{} properties", c.properties));
        }
        Ok(())
    }

    impl Check<'_> {
        /// Check `v`, a part of the schema at `self.at`, named `part`.
        fn within(&mut self, part: &str, v: &Value, depth: usize) -> Result<(), String> {
            let len = self.at.len();
            self.at.push('/');
            self.at.push_str(part);
            let r = self.node(v, depth);
            self.at.truncate(len);
            r
        }

        fn fail(&self, why: &str) -> Result<(), String> {
            Err(format!("{}: {why}", self.at))
        }

        fn node(&mut self, v: &Value, depth: usize) -> Result<(), String> {
            let Some(o) = v.as_object() else {
                return self.fail("a schema that is not an object");
            };
            for k in o.keys() {
                if !KEYWORDS.contains(&k.as_str()) {
                    return self.fail(&format!("keyword {k}"));
                }
            }
            if let Some(r) = o.get("$ref") {
                if o.len() != 1 {
                    return self.fail("$ref with siblings");
                }
                let name = r
                    .as_str()
                    .and_then(|r| r.strip_prefix("#/$defs/"))
                    .ok_or_else(|| format!("{}: $ref outside $defs", self.at))?;
                if !self.defs.is_some_and(|d| d.contains_key(name)) {
                    return self.fail("$ref to no def");
                }
                return Ok(());
            }
            if let Some(f) = o.get("format").and_then(Value::as_str)
                && !FORMATS.contains(&f)
            {
                return self.fail(&format!("format {f}"));
            }
            let types: Vec<&str> = match o.get("type") {
                Some(Value::String(t)) => vec![t.as_str()],
                Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
                Some(_) => return self.fail("type is not a name"),
                None => Vec::new(),
            };
            if let Some(t) = types.iter().find(|t| !TYPES.contains(t)) {
                return self.fail(&format!("type {t}"));
            }
            if types.is_empty() && !o.contains_key("anyOf") && !o.contains_key("const") {
                return self.fail("no type");
            }
            if types.contains(&"object") {
                if depth >= MAX_DEPTH {
                    return self.fail("nested too deep");
                }
                self.object(o, depth)?;
            } else if o.contains_key("properties") {
                return self.fail("properties on a non-object");
            }
            if types.contains(&"array") {
                let Some(items) = o.get("items") else {
                    return self.fail("an array without items");
                };
                self.within("items", items, depth)?;
            }
            if let Some(any) = o.get("anyOf") {
                let Some(branches) = any.as_array() else {
                    return self.fail("anyOf is not a list");
                };
                for (n, b) in branches.iter().enumerate() {
                    self.within(&format!("anyOf/{n}"), b, depth)?;
                }
            }
            if let Some(defs) = o.get("$defs").and_then(Value::as_object) {
                for (name, d) in defs {
                    self.within(&format!("$defs/{name}"), d, 0)?;
                }
            }
            Ok(())
        }

        fn object(
            &mut self,
            o: &serde_json::Map<String, Value>,
            depth: usize,
        ) -> Result<(), String> {
            if o.get("additionalProperties") != Some(&json!(false)) {
                return self.fail("additionalProperties is not false");
            }
            let Some(props) = o.get("properties").and_then(Value::as_object) else {
                return self.fail("an object without properties");
            };
            let required: BTreeSet<&str> = o
                .get("required")
                .and_then(Value::as_array)
                .map(|r| r.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let names: BTreeSet<&str> = props.keys().map(String::as_str).collect();
            if required != names {
                return self.fail("required is not every property");
            }
            self.properties += props.len();
            for (name, p) in props {
                self.within(name, p, depth + 1)?;
            }
            Ok(())
        }
    }

    #[test]
    fn every_tool_schema_is_strict() {
        for s in ModelTools::<()>::specs() {
            check(&s.input_schema)
                .map_err(|e| format!("{} input: {e}", s.name))
                .unwrap();
            check(&s.output_schema)
                .map_err(|e| format!("{} output: {e}", s.name))
                .unwrap();
        }
    }

    /// The check refuses what schemars makes before [`strict`], so it checks something.
    #[test]
    fn the_check_refuses_the_raw_shapes() {
        let raw = [
            json!({"type": "object", "additionalProperties": false}),
            json!({"type": "object", "properties": {"a": {"type": "string"}},
                   "required": [], "additionalProperties": false}),
            json!({"type": "object", "properties": {"a": {"type": "integer", "format": "uint8"}},
                   "required": ["a"], "additionalProperties": false}),
            json!({"type": "object", "properties": {"a": {"oneOf": [{"type": "string"}]}},
                   "required": ["a"], "additionalProperties": false}),
            json!({"type": "object", "properties": {"a": {"type": "string"}},
                   "required": ["a"]}),
            json!({"type": "array", "items": {"type": "string"}}),
            json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/B"}},
                   "required": ["a"], "additionalProperties": false}),
        ];
        for r in raw {
            assert!(check(&r).is_err(), "{r}");
        }
        let fixed = strict(json!({
            "type": "object",
            "properties": {
                "a": {"type": "integer", "format": "uint8", "minimum": 0, "maximum": 255},
                "b": {"oneOf": [{"const": "x", "type": "string"}], "default": null}
            },
            "required": ["a"]
        }));
        check(&fixed).unwrap();
        assert_eq!(
            fixed,
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "integer", "minimum": 0, "maximum": 255},
                    "b": {"anyOf": [{"anyOf": [{"const": "x", "type": "string"}]}, {"type": "null"}]}
                },
                "required": ["a", "b"],
                "additionalProperties": false
            })
        );
    }
}
