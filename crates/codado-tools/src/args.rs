//! Tool-argument parsing with conservative, schema-guided repair of common model mistakes:
//! stringified objects, `"20"` for 20, `"true"` for true, `null` for optional fields, a single
//! value where an array is expected, camelCase keys and well-known parameter aliases.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// Parses the raw argument string a model produced for a tool call into a JSON value.
///
/// Repairs only unambiguous problems: empty input (`{}`), a Markdown code fence around the
/// JSON, a JSON object encoded as a JSON string, and trailing garbage after one complete JSON
/// value. Truncated JSON is rejected: executing half an argument list is never safe.
pub fn parse_tool_arguments(raw: &str) -> Result<Value, String> {
    let mut text = raw.trim();
    if text.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    if let Some(inner) = strip_code_fence(text) {
        text = inner.trim();
    }
    let value = match serde_json::from_str::<Value>(text) {
        Ok(v) => v,
        Err(full_err) => {
            let mut stream = serde_json::Deserializer::from_str(text).into_iter::<Value>();
            match stream.next() {
                Some(Ok(v)) if v.is_object() => v,
                _ => {
                    return Err(format!(
                        "tool arguments are not valid JSON ({full_err}); send a single JSON object"
                    ));
                }
            }
        }
    };
    match value {
        Value::String(s) => match serde_json::from_str::<Value>(s.trim()) {
            Ok(inner @ Value::Object(_)) => Ok(inner),
            _ => Err("tool arguments must be a JSON object, got a string".to_owned()),
        },
        Value::Null => Ok(Value::Object(Map::new())),
        v @ Value::Object(_) => Ok(v),
        other => Err(format!("tool arguments must be a JSON object, got {}", type_name(&other))),
    }
}

fn strip_code_fence(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("```")?;
    let rest = match rest.find('\n') {
        Some(i) => &rest[i + 1..],
        None => rest,
    };
    Some(rest.trim_end().strip_suffix("```").unwrap_or(rest))
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Converts `camelCase` / `PascalCase` / `kebab-case` keys to `snake_case`.
fn snake_case(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    let mut prev_lower = false;
    for c in key.chars() {
        if c == '-' || c == ' ' {
            out.push('_');
            prev_lower = false;
        } else if c.is_uppercase() {
            if prev_lower {
                out.push('_');
            }
            out.extend(c.to_lowercase());
            prev_lower = false;
        } else {
            out.push(c);
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        }
    }
    out
}

/// Normalizes a tool's input object and deserializes it.
///
/// `aliases` maps alternative names (after snake_casing) to the canonical property name.
/// Coercions follow the `properties` of `schema` (`type` of each property, recursively for
/// arrays of objects).
pub(crate) fn parse_args<T: DeserializeOwned>(
    tool: &str,
    input: Value,
    schema: &Value,
    aliases: &[(&str, &str)],
) -> Result<T, String> {
    let map = into_object(tool, input)?;
    let repaired = repair_object(map, schema, aliases);
    serde_json::from_value::<T>(Value::Object(repaired))
        .map_err(|e| format!("Error: invalid arguments for {tool}: {e}. {}", schema_hint(schema)))
}

/// The arguments exactly as [`parse_args`] will read them (canonical names, coerced values),
/// after checking that they are valid for `T`. Unlike `parse_args` it refuses a call that gives
/// two spellings of one parameter different values: nobody can tell which one the model meant,
/// and the permission prompt must describe the call that runs.
pub(crate) fn normalize_args<T: DeserializeOwned>(
    tool: &str,
    input: Value,
    schema: &Value,
    aliases: &[(&str, &str)],
) -> Result<Value, String> {
    let map = into_object(tool, input)?;
    let props = schema.get("properties").and_then(Value::as_object);
    let mut seen: Vec<(String, String, &Value)> = Vec::new();
    for (key, value) in &map {
        let name = canonical_name(key, props, aliases);
        if let Some((_, other, first)) = seen.iter().find(|(n, ..)| *n == name)
            && *first != value
        {
            return Err(format!(
                "Error: arguments for {tool} give different values for `{name}` (`{other}` and `{key}`). Send the parameter once, as `{name}`."
            ));
        }
        seen.push((name, key.clone(), value));
    }
    let repaired = Value::Object(repair_object(map, schema, aliases));
    serde_json::from_value::<T>(repaired.clone())
        .map_err(|e| format!("Error: invalid arguments for {tool}: {e}. {}", schema_hint(schema)))?;
    Ok(repaired)
}

/// The parameters of a possibly incomplete call with canonical names and coerced values, for
/// labels shown while the arguments are still being checked. Empty when `input` is not an object.
pub(crate) fn repaired(input: &Value, schema: &Value, aliases: &[(&str, &str)]) -> Map<String, Value> {
    match into_object("tool", input.clone()) {
        Ok(map) => repair_object(map, schema, aliases),
        Err(_) => Map::new(),
    }
}

fn into_object(tool: &str, input: Value) -> Result<Map<String, Value>, String> {
    let value = match input {
        Value::String(s) => parse_tool_arguments(&s)?,
        Value::Null => Value::Object(Map::new()),
        v => v,
    };
    match value {
        Value::Object(map) => Ok(map),
        other => Err(format!("Error: arguments for {tool} must be a JSON object, got {}.", type_name(&other))),
    }
}

fn schema_hint(schema: &Value) -> String {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return String::new();
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let fields: Vec<String> = props
        .iter()
        .map(|(name, p)| {
            let ty = p.get("type").and_then(Value::as_str).unwrap_or("any");
            if required.contains(&name.as_str()) {
                format!("{name}: {ty}")
            } else {
                format!("{name}?: {ty}")
            }
        })
        .collect();
    format!("Expected {{{}}}.", fields.join(", "))
}

/// The canonical property a key stands for: itself when the schema has it, else its
/// snake_cased form or alias.
fn canonical_name(key: &str, props: Option<&Map<String, Value>>, aliases: &[(&str, &str)]) -> String {
    if props.is_some_and(|p| !p.contains_key(key)) {
        let snake = snake_case(key);
        return aliases
            .iter()
            .find(|(alias, _)| *alias == snake || *alias == key)
            .map(|(_, canon)| (*canon).to_owned())
            .unwrap_or(snake);
    }
    key.to_owned()
}

fn repair_object(map: Map<String, Value>, schema: &Value, aliases: &[(&str, &str)]) -> Map<String, Value> {
    let props = schema.get("properties").and_then(Value::as_object);
    let mut out = Map::with_capacity(map.len());
    // Canonical names first so an alias never overwrites an explicitly given canonical key.
    let mut pending: Vec<(String, Value)> = Vec::new();
    for (key, value) in map {
        let name = canonical_name(&key, props, aliases);
        if name == key {
            out.insert(name, value);
        } else {
            pending.push((name, value));
        }
    }
    for (name, value) in pending {
        out.entry(name).or_insert(value);
    }
    if let Some(props) = props {
        let keys: Vec<String> = out.keys().cloned().collect();
        for key in keys {
            let Some(prop) = props.get(&key) else { continue };
            let Some(value) = out.remove(&key) else { continue };
            if let Some(v) = coerce(value, prop) {
                out.insert(key, v);
            }
        }
    }
    out
}

/// Returns `None` to drop the field (null for any property).
fn coerce(value: Value, prop: &Value) -> Option<Value> {
    if value.is_null() {
        return None;
    }
    let ty = prop.get("type").and_then(Value::as_str).unwrap_or("");
    Some(match (ty, value) {
        ("integer", Value::String(s)) => match s.trim().parse::<i64>() {
            Ok(n) => Value::from(n),
            Err(_) => match s.trim().parse::<f64>() {
                Ok(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Value::from(f as i64),
                _ => Value::String(s),
            },
        },
        ("integer", Value::Number(n)) if n.as_i64().is_none() && n.as_u64().is_none() => {
            match n.as_f64() {
                Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Value::from(f as i64),
                _ => Value::Number(n),
            }
        }
        ("number", Value::String(s)) => match s.trim().parse::<f64>() {
            Ok(f) => serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::String(s)),
            Err(_) => Value::String(s),
        },
        ("boolean", Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" | "on" => Value::Bool(true),
            "false" | "no" | "0" | "off" | "" => Value::Bool(false),
            _ => Value::String(s),
        },
        ("boolean", Value::Number(n)) => match n.as_i64() {
            Some(0) => Value::Bool(false),
            Some(1) => Value::Bool(true),
            _ => Value::Number(n),
        },
        ("string", Value::Number(n)) => Value::String(n.to_string()),
        ("string", Value::Bool(b)) => Value::String(b.to_string()),
        ("string", v @ (Value::Object(_) | Value::Array(_))) => {
            Value::String(serde_json::to_string_pretty(&v).unwrap_or_default())
        }
        ("array", Value::String(s)) => match serde_json::from_str::<Value>(s.trim()) {
            Ok(Value::Array(items)) => coerce_items(items, prop),
            _ => Value::String(s),
        },
        ("array", Value::Array(items)) => coerce_items(items, prop),
        ("array", v @ Value::Object(_)) => coerce_items(vec![v], prop),
        ("object", Value::String(s)) => match serde_json::from_str::<Value>(s.trim()) {
            Ok(v @ Value::Object(_)) => v,
            _ => Value::String(s),
        },
        (_, v) => v,
    })
}

fn coerce_items(items: Vec<Value>, prop: &Value) -> Value {
    let Some(item_schema) = prop.get("items") else {
        return Value::Array(items);
    };
    let is_object = item_schema.get("type").and_then(Value::as_str) == Some("object");
    Value::Array(
        items
            .into_iter()
            .filter_map(|item| {
                let item = match item {
                    Value::String(s) if is_object && s.trim_start().starts_with('{') => {
                        serde_json::from_str::<Value>(&s).unwrap_or(Value::String(s))
                    }
                    other => other,
                };
                match item {
                    Value::Object(m) if is_object => {
                        Some(Value::Object(repair_object(m, item_schema, &[])))
                    }
                    other => coerce(other, item_schema),
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Args {
        path: String,
        #[serde(default)]
        offset: Option<u64>,
        #[serde(default)]
        flag: bool,
        #[serde(default)]
        items: Vec<Item>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct Item {
        content: String,
        status: String,
    }

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer"},
                "flag": {"type": "boolean"},
                "items": {"type": "array", "items": {"type": "object", "properties": {
                    "content": {"type": "string"}, "status": {"type": "string"}}}}
            },
            "required": ["path"]
        })
    }

    #[test]
    fn repairs_common_mistakes() {
        let input = json!({
            "filePath": "a.txt",
            "offset": "20",
            "flag": "true",
            "items": "[{\"content\":\"x\",\"status\":\"pending\"}]"
        });
        let a: Args = parse_args("t", input, &schema(), &[("file_path", "path")]).unwrap();
        assert_eq!(a.path, "a.txt");
        assert_eq!(a.offset, Some(20));
        assert!(a.flag);
        assert_eq!(a.items, vec![Item { content: "x".into(), status: "pending".into() }]);
    }

    #[test]
    fn canonical_key_wins_over_alias() {
        let input = json!({"path": "real", "file_path": "alias"});
        let a: Args = parse_args("t", input, &schema(), &[("file_path", "path")]).unwrap();
        assert_eq!(a.path, "real");
    }

    #[test]
    fn normalizing_returns_what_parsing_reads() {
        let aliases = [("file_path", "path"), ("file", "path")];
        let input = json!({"filePath": "a.txt", "offset": "20", "flag": "yes", "extra": 1});
        let normalized = normalize_args::<Args>("t", input.clone(), &schema(), &aliases).unwrap();
        assert_eq!(normalized["path"], "a.txt");
        assert_eq!(normalized["offset"], 20);
        assert_eq!(normalized["flag"], true);
        assert!(normalized.get("filePath").is_none());
        // Idempotent: the daemon hands the normalized value to `run`, which parses it again.
        let again = normalize_args::<Args>("t", normalized.clone(), &schema(), &aliases).unwrap();
        assert_eq!(again, normalized);
        let a: Args = parse_args("t", normalized, &schema(), &aliases).unwrap();
        assert_eq!(a.path, "a.txt");
        // Invalid arguments are refused before anything can be approved.
        assert!(normalize_args::<Args>("t", json!({"offset": 1}), &schema(), &aliases).is_err());
        assert!(normalize_args::<Args>("t", json!([1]), &schema(), &aliases).is_err());
    }

    #[test]
    fn two_spellings_with_different_values_are_ambiguous() {
        let aliases = [("file_path", "path"), ("file", "path")];
        let err = normalize_args::<Args>("t", json!({"path": "real", "file_path": "alias"}), &schema(), &aliases).unwrap_err();
        assert!(err.contains("different values for `path`"), "{err}");
        let err = normalize_args::<Args>("t", json!({"Path": "a", "file": "b"}), &schema(), &aliases).unwrap_err();
        assert!(err.contains("different values"), "{err}");
        // The same value spelled twice is fine.
        let ok = normalize_args::<Args>("t", json!({"path": "same", "filePath": "same"}), &schema(), &aliases).unwrap();
        assert_eq!(ok["path"], "same");
    }

    #[test]
    fn null_optional_is_dropped_and_float_integer_accepted() {
        let a: Args = parse_args("t", json!({"path": "p", "offset": null}), &schema(), &[]).unwrap();
        assert_eq!(a.offset, None);
        let a: Args = parse_args("t", json!({"path": "p", "offset": 3.0}), &schema(), &[]).unwrap();
        assert_eq!(a.offset, Some(3));
    }

    #[test]
    fn single_object_becomes_array() {
        let input = json!({"path": "p", "items": {"content": "a", "status": "done"}});
        let a: Args = parse_args("t", input, &schema(), &[]).unwrap();
        assert_eq!(a.items.len(), 1);
    }

    #[test]
    fn stringified_whole_input() {
        let a: Args = parse_args("t", Value::String("{\"path\":\"x\"}".into()), &schema(), &[]).unwrap();
        assert_eq!(a.path, "x");
    }

    #[test]
    fn missing_required_reports_schema() {
        let err = parse_args::<Args>("read", json!({}), &schema(), &[]).unwrap_err();
        assert!(err.contains("missing field `path`"), "{err}");
        assert!(err.contains("path: string"), "{err}");
    }

    #[test]
    fn raw_argument_parsing() {
        assert_eq!(parse_tool_arguments("").unwrap(), json!({}));
        assert_eq!(parse_tool_arguments("  {\"a\": 1} ").unwrap(), json!({"a": 1}));
        assert_eq!(parse_tool_arguments("```json\n{\"a\": 1}\n```").unwrap(), json!({"a": 1}));
        assert_eq!(parse_tool_arguments("\"{\\\"a\\\": 1}\"").unwrap(), json!({"a": 1}));
        assert_eq!(parse_tool_arguments("{\"a\": 1}}").unwrap(), json!({"a": 1}));
        assert!(parse_tool_arguments("{\"a\": ").is_err());
        assert!(parse_tool_arguments("[1,2]").is_err());
    }

    #[test]
    fn snake_case_conversion() {
        assert_eq!(snake_case("oldString"), "old_string");
        assert_eq!(snake_case("replaceAll"), "replace_all");
        assert_eq!(snake_case("timeout_ms"), "timeout_ms");
        assert_eq!(snake_case("run-in-background"), "run_in_background");
        assert_eq!(snake_case("headLimit2"), "head_limit2");
    }
}
