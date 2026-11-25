use serde_json::{Map, Value};

pub(super) fn check(schema: &Value, val: &Value) -> Result<(), String> {
    walk(schema, val, "$")
}

fn walk(schema: &Value, val: &Value, path: &str) -> Result<(), String> {
    if let Some(ty) = schema.get("type") {
        check_type(ty, val, path)?;
    }

    if let Some(Value::Array(opts)) = schema.get("enum")
        && !opts.contains(val)
    {
        return Err(format!("{path}: not one of {}", list(opts)));
    }

    match val {
        Value::Object(entries) => object(schema, entries, path),
        Value::Array(items) => array(schema, items, path),
        Value::String(s) => string(schema, s, path),
        Value::Number(n) => number(schema, n.as_f64().unwrap_or_default(), path),
        _ => Ok(()),
    }
}

fn check_type(ty: &Value, val: &Value, path: &str) -> Result<(), String> {
    let names: Vec<&str> = match ty {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => return Ok(()),
    };

    if names.iter().any(|n| is_type(n, val)) {
        return Ok(());
    }

    Err(format!(
        "{path}: expected {}, got {}",
        names.join(" or "),
        kind(val)
    ))
}

fn is_type(name: &str, val: &Value) -> bool {
    match (name, val) {
        ("null", Value::Null)
        | ("boolean", Value::Bool(_))
        | ("number", Value::Number(_))
        | ("string", Value::String(_))
        | ("array", Value::Array(_))
        | ("object", Value::Object(_)) => true,
        ("integer", Value::Number(n)) => {
            n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        _ => false,
    }
}

fn kind(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn list(opts: &[Value]) -> String {
    opts.iter()
        .map(Value::to_string)
        .collect::<Vec<String>>()
        .join(", ")
}

fn object(schema: &Value, entries: &Map<String, Value>, path: &str) -> Result<(), String> {
    if let Some(Value::Array(req)) = schema.get("required") {
        for key in req.iter().filter_map(Value::as_str) {
            if !entries.iter().any(|(k, _)| k == key) {
                return Err(format!("{path}: missing required property \"{key}\""));
            }
        }
    }

    let props = schema.get("properties");
    let closed = matches!(schema.get("additionalProperties"), Some(Value::Bool(false)));

    for (k, v) in entries {
        match props.and_then(|p| p.get(k)) {
            Some(sub) => walk(sub, v, &format!("{path}.{k}"))?,
            None if closed => return Err(format!("{path}: unexpected property \"{k}\"")),
            None => {}
        }
    }

    Ok(())
}

fn array(schema: &Value, items: &[Value], path: &str) -> Result<(), String> {
    let Some(sub) = schema.get("items") else {
        return Ok(());
    };

    for (i, item) in items.iter().enumerate() {
        walk(sub, item, &format!("{path}[{i}]"))?;
    }

    Ok(())
}

fn string(schema: &Value, s: &str, path: &str) -> Result<(), String> {
    let Some(min) = schema.get("minLength").and_then(Value::as_f64) else {
        return Ok(());
    };

    if (s.chars().count() as f64) < min {
        return Err(format!("{path}: shorter than {min} characters"));
    }

    Ok(())
}

fn number(schema: &Value, n: f64, path: &str) -> Result<(), String> {
    if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
        && n < min
    {
        return Err(format!("{path}: below the minimum {min}"));
    }

    if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
        && n > max
    {
        return Err(format!("{path}: above the maximum {max}"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(s: &str) -> Value {
        serde_json::from_str::<Value>(s).unwrap_or(Value::Null)
    }

    fn fails(schema: &str, val: &str) -> String {
        match check(&json(schema), &json(val)) {
            Ok(()) => String::new(),
            Err(e) => e,
        }
    }

    #[test]
    fn a_matching_value_passes() {
        let schema = r#"{"type":"object","required":["a"],"properties":{"a":{"type":"string"}}}"#;
        assert_eq!(check(&json(schema), &json(r#"{"a":"x"}"#)), Ok(()));
    }

    #[test]
    fn a_wrong_type_names_the_path_and_both_types() {
        let schema = r#"{"type":"object","properties":{"a":{"type":"string"}}}"#;
        assert_eq!(
            fails(schema, r#"{"a":1}"#),
            "$.a: expected string, got number"
        );
    }

    #[test]
    fn a_type_list_accepts_any_listed_type() {
        let schema = r#"{"type":["string","null"]}"#;
        assert_eq!(check(&json(schema), &json("null")), Ok(()));
        assert_eq!(check(&json(schema), &json("\"x\"")), Ok(()));
        assert_eq!(fails(schema, "1"), "$: expected string or null, got number");
    }

    #[test]
    fn an_integer_rejects_a_fraction() {
        assert_eq!(check(&json(r#"{"type":"integer"}"#), &json("3")), Ok(()));
        assert_eq!(
            fails(r#"{"type":"integer"}"#, "3.5"),
            "$: expected integer, got number"
        );
    }

    #[test]
    fn a_value_outside_the_enum_lists_the_options() {
        assert_eq!(
            fails(r#"{"enum":["fact","decision"]}"#, "\"moment\""),
            "$: not one of \"fact\", \"decision\""
        );
    }

    #[test]
    fn a_missing_required_property_is_named() {
        assert_eq!(
            fails(r#"{"type":"object","required":["a"]}"#, "{}"),
            "$: missing required property \"a\""
        );
    }

    #[test]
    fn a_closed_object_rejects_an_unknown_property() {
        let schema = r#"{"type":"object","properties":{"a":{}},"additionalProperties":false}"#;
        assert_eq!(
            fails(schema, r#"{"a":1,"b":2}"#),
            "$: unexpected property \"b\""
        );
    }

    #[test]
    fn an_open_object_allows_an_unknown_property() {
        let schema = r#"{"type":"object","properties":{"a":{}}}"#;
        assert_eq!(check(&json(schema), &json(r#"{"a":1,"b":2}"#)), Ok(()));
    }

    #[test]
    fn an_array_item_error_carries_its_index() {
        let schema = r#"{"type":"array","items":{"type":"string"}}"#;
        assert_eq!(
            fails(schema, r#"["a",2]"#),
            "$[1]: expected string, got number"
        );
    }

    #[test]
    fn a_short_string_fails_min_length() {
        assert_eq!(
            fails(r#"{"type":"string","minLength":2}"#, "\"a\""),
            "$: shorter than 2 characters"
        );
    }

    #[test]
    fn a_number_outside_the_bounds_fails() {
        let schema = r#"{"type":"number","minimum":0,"maximum":1}"#;
        assert_eq!(fails(schema, "-1"), "$: below the minimum 0");
        assert_eq!(fails(schema, "2"), "$: above the maximum 1");
        assert_eq!(check(&json(schema), &json("0.5")), Ok(()));
    }

    #[test]
    fn nested_errors_join_the_whole_path() {
        let schema = r#"{"type":"object","properties":{"a":{"type":"array","items":{"type":"object","properties":{"b":{"type":"integer"}}}}}}"#;
        assert_eq!(
            fails(schema, r#"{"a":[{"b":1},{"b":"x"}]}"#),
            "$.a[1].b: expected integer, got string"
        );
    }
}
