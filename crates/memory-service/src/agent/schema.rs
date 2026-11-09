use memory_core::js_json::JsonValue;

pub fn check(schema: &JsonValue, val: &JsonValue) -> Result<(), String> {
    walk(schema, val, "$")
}

fn walk(schema: &JsonValue, val: &JsonValue, path: &str) -> Result<(), String> {
    if let Some(ty) = schema.get("type") {
        check_type(ty, val, path)?;
    }

    if let Some(JsonValue::Array(opts)) = schema.get("enum")
        && !opts.contains(val)
    {
        return Err(format!("{path}: not one of {}", list(opts)));
    }

    match val {
        JsonValue::Object(entries) => object(schema, entries, path),
        JsonValue::Array(items) => array(schema, items, path),
        JsonValue::String(s) => string(schema, s, path),
        JsonValue::Number(n) => number(schema, *n, path),
        _ => Ok(()),
    }
}

fn check_type(ty: &JsonValue, val: &JsonValue, path: &str) -> Result<(), String> {
    let names: Vec<&str> = match ty {
        JsonValue::String(s) => vec![s.as_str()],
        JsonValue::Array(a) => a.iter().filter_map(JsonValue::as_str).collect(),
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

fn is_type(name: &str, val: &JsonValue) -> bool {
    match (name, val) {
        ("null", JsonValue::Null)
        | ("boolean", JsonValue::Bool(_))
        | ("number", JsonValue::Number(_))
        | ("string", JsonValue::String(_))
        | ("array", JsonValue::Array(_))
        | ("object", JsonValue::Object(_)) => true,
        ("integer", JsonValue::Number(n)) => n.fract() == 0.0,
        _ => false,
    }
}

fn kind(val: &JsonValue) -> &'static str {
    match val {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

fn list(opts: &[JsonValue]) -> String {
    opts.iter()
        .map(JsonValue::to_json_string)
        .collect::<Vec<String>>()
        .join(", ")
}

fn object(schema: &JsonValue, entries: &[(String, JsonValue)], path: &str) -> Result<(), String> {
    if let Some(JsonValue::Array(req)) = schema.get("required") {
        for key in req.iter().filter_map(JsonValue::as_str) {
            if !entries.iter().any(|(k, _)| k == key) {
                return Err(format!("{path}: missing required property \"{key}\""));
            }
        }
    }

    let props = schema.get("properties");
    let closed = matches!(
        schema.get("additionalProperties"),
        Some(JsonValue::Bool(false))
    );

    for (k, v) in entries {
        match props.and_then(|p| p.get(k)) {
            Some(sub) => walk(sub, v, &format!("{path}.{k}"))?,
            None if closed => return Err(format!("{path}: unexpected property \"{k}\"")),
            None => {}
        }
    }

    Ok(())
}

fn array(schema: &JsonValue, items: &[JsonValue], path: &str) -> Result<(), String> {
    let Some(sub) = schema.get("items") else {
        return Ok(());
    };

    for (i, item) in items.iter().enumerate() {
        walk(sub, item, &format!("{path}[{i}]"))?;
    }

    Ok(())
}

fn string(schema: &JsonValue, s: &str, path: &str) -> Result<(), String> {
    let Some(min) = schema.get("minLength").and_then(JsonValue::as_f64) else {
        return Ok(());
    };

    if (s.chars().count() as f64) < min {
        return Err(format!("{path}: shorter than {min} characters"));
    }

    Ok(())
}

fn number(schema: &JsonValue, n: f64, path: &str) -> Result<(), String> {
    if let Some(min) = schema.get("minimum").and_then(JsonValue::as_f64)
        && n < min
    {
        return Err(format!("{path}: below the minimum {min}"));
    }

    if let Some(max) = schema.get("maximum").and_then(JsonValue::as_f64)
        && n > max
    {
        return Err(format!("{path}: above the maximum {max}"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(s: &str) -> JsonValue {
        JsonValue::from_json_str(s).unwrap_or(JsonValue::Null)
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
