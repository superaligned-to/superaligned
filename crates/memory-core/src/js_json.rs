//! ECMAScript-shaped JSON values for memory frontmatter.
//!
//! `serde_json`'s object type is a sorted map, and the frontmatter writer must
//! emit the bytes the Node writer emitted for the same record: `JSON.parse`
//! preserves an object's key order and `JSON.stringify` re-emits it, so a
//! sorted map loses what the file format carries. This module models a JSON
//! value the way ECMAScript does — objects as ordered key/value lists (a
//! repeated key keeps its first position and its last value), numbers as
//! `f64` — and prints it the way `JSON.stringify` does. Parsing still runs
//! through `serde_json`, so the accepted grammar is the same one.
//!
//! Divergences from `JSON.parse`, all on input no writer of ours produces:
//!
//! - a numeric literal that overflows `f64` (`1e999`) is refused instead of
//!   becoming `Infinity`;
//! - a lone surrogate escape (`"\ud800"`) is refused instead of becoming a
//!   lone surrogate, which a Rust `String` cannot hold;
//! - nesting deeper than `serde_json`'s recursion limit (128) is refused.

use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

/// Serde integration: a `JsonValue` serializes as the JSON it prints, so a
/// wire type that carries one as a field (the cost ledger's `rawUsage`)
/// emits plain JSON rather than a tagged enum. Deserialization already goes
/// through the value's own visitor below.
impl serde::Serialize for JsonValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::Error;
        let raw: serde_json::Value = serde_json::from_str(&self.to_json_string())
            .map_err(|error| S::Error::custom(format!("JsonValue is not serializable: {error}")))?;
        raw.serialize(serializer)
    }
}

/// A JSON value with ECMAScript value semantics (ordered objects, `f64`
/// numbers). See the module docs for the divergences from `JSON.parse`.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// The counterpart of `JSON.parse`.
    pub fn from_json_str(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }

    /// The counterpart of `JSON.stringify`, compact.
    #[must_use]
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(value) => Some(value),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Number(value) => Some(*value),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(items) => Some(items),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            JsonValue::Object(entries) => Some(entries),
            _ => None,
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value)
    }

    /// A property write with ECMAScript semantics: a key already present keeps
    /// its position and takes the new value.
    pub fn object_insert(&mut self, key: impl Into<String>, value: JsonValue) {
        let key = key.into();
        if let JsonValue::Object(entries) = self {
            if let Some(slot) = entries.iter_mut().find(|(entry_key, _)| *entry_key == key) {
                slot.1 = value;
                return;
            }
            entries.push((key, value));
        }
    }

    /// `Number(value)`: what an unboxed conversion produces.
    ///
    /// The port needs this where a raw request value is coerced: `Number("  50  ")`
    /// is 50, `Number("1e2")` is 100, `Number("")` is 0, `Number(true)` is 1,
    /// `Number(null)` is 0, and anything unparseable is NaN (which every caller
    /// then refuses). Strings follow the ES grammar the store actually sees:
    /// surrounding whitespace, a sign, decimal digits with an optional fraction
    /// and exponent, `Infinity`, and the `0x`/`0b`/`0o` radix prefixes. A value
    /// this crate cannot represent (a nested object, or a string like
    /// `"0b2"` that JavaScript also refuses) answers NaN, which is the same
    /// answer JavaScript gives.
    #[must_use]
    pub fn to_number(&self) -> f64 {
        match self {
            JsonValue::Number(value) => *value,
            JsonValue::Bool(true) => 1.0,
            JsonValue::Bool(false) => 0.0,
            JsonValue::Null => 0.0,
            JsonValue::String(text) => string_to_number(text),
            JsonValue::Array(items) => {
                // `Number(array)` is `Number(array.join(","))`; an empty array
                // joins to "" and is therefore 0.
                match items.as_slice() {
                    [] => 0.0,
                    [single] => single.to_number(),
                    _ => f64::NAN,
                }
            }
            JsonValue::Object(_) => f64::NAN,
        }
    }

    /// `String(value)`: what a JavaScript template literal or a `+` renders.
    ///
    /// The frontmatter writer never needs this — it emits JSON — but the
    /// supersession key interpolates attribute values into a string, and that
    /// interpolation is `String(v)`, not `JSON.stringify(v)`: a number loses
    /// its exactness the way JS prints it, an array joins with commas, and a
    /// nested object becomes `[object Object]`.
    #[must_use]
    pub fn to_display_string(&self) -> String {
        match self {
            JsonValue::Null => "null".to_owned(),
            JsonValue::Bool(true) => "true".to_owned(),
            JsonValue::Bool(false) => "false".to_owned(),
            JsonValue::Number(value) => number_to_string(*value),
            JsonValue::String(value) => value.clone(),
            JsonValue::Array(items) => items
                .iter()
                .map(|item| match item {
                    // `[null, 1].join(",")` renders a null element as empty.
                    JsonValue::Null => String::new(),
                    other => other.to_display_string(),
                })
                .collect::<Vec<_>>()
                .join(","),
            JsonValue::Object(_) => "[object Object]".to_owned(),
        }
    }

    /// The counterpart of `JSON.stringify(value, null, 2)`: the frozen-format
    /// writer the settings store needs (`settings.json` is two-space JSON with
    /// a trailing newline the caller adds). Same escaping and number
    /// formatting as [`JsonValue::to_json_string`], one entry per line.
    #[must_use]
    pub fn to_json_pretty_string(&self) -> String {
        let mut out = String::new();
        self.write_json_pretty(&mut out, 0);
        out
    }

    fn write_json_pretty(&self, out: &mut String, indent: usize) {
        let pad = |out: &mut String, level: usize| {
            for _ in 0..level {
                out.push_str("  ");
            }
        };
        match self {
            JsonValue::Array(items) if !items.is_empty() => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    pad(out, indent + 1);
                    item.write_json_pretty(out, indent + 1);
                }
                out.push('\n');
                pad(out, indent);
                out.push(']');
            }
            JsonValue::Object(entries) if !entries.is_empty() => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    pad(out, indent + 1);
                    write_json_string(key, out);
                    out.push_str(": ");
                    value.write_json_pretty(out, indent + 1);
                }
                out.push('\n');
                pad(out, indent);
                out.push('}');
            }
            other => other.write_json(out),
        }
    }

    fn write_json(&self, out: &mut String) {
        match self {
            JsonValue::Null => out.push_str("null"),
            JsonValue::Bool(true) => out.push_str("true"),
            JsonValue::Bool(false) => out.push_str("false"),
            JsonValue::Number(value) => out.push_str(&number_to_string(*value)),
            JsonValue::String(value) => write_json_string(value, out),
            JsonValue::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            JsonValue::Object(entries) => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_json_string(key, out);
                    out.push(':');
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

impl From<&str> for JsonValue {
    fn from(value: &str) -> Self {
        JsonValue::String(value.to_owned())
    }
}

impl From<String> for JsonValue {
    fn from(value: String) -> Self {
        JsonValue::String(value)
    }
}

impl From<bool> for JsonValue {
    fn from(value: bool) -> Self {
        JsonValue::Bool(value)
    }
}

impl From<f64> for JsonValue {
    fn from(value: f64) -> Self {
        JsonValue::Number(value)
    }
}

/// Integers become `f64`, which is what `JSON.parse` does with every number.
impl From<i64> for JsonValue {
    fn from(value: i64) -> Self {
        JsonValue::Number(value as f64)
    }
}

/// Integers become `f64`, which is what `JSON.parse` does with every number.
impl From<u64> for JsonValue {
    fn from(value: u64) -> Self {
        JsonValue::Number(value as f64)
    }
}

impl fmt::Display for JsonValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_json_string())
    }
}

/// ECMAScript `StringNumericLiteral`: the grammar `Number(string)` accepts.
fn string_to_number(text: &str) -> f64 {
    let trimmed = crate::js_text::js_trim(text);
    if trimmed.is_empty() {
        return 0.0;
    }
    let (negative, body) = match trimmed.strip_prefix('-') {
        Some(body) => (true, body),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if body.is_empty() {
        return f64::NAN;
    }
    if let Some(rest) = body.strip_prefix("Infinity") {
        if !rest.is_empty() {
            return f64::NAN;
        }
        return if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    for (prefix, radix) in [
        ("0x", 16u32),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(digits) = body.strip_prefix(prefix) {
            // A radix prefix cannot take a sign.
            if negative || digits.is_empty() {
                return f64::NAN;
            }
            return i64::from_str_radix(digits, radix).map_or(f64::NAN, |value| value as f64);
        }
    }
    // Decimal: <digits>[.<digits>][(e|E)[+|-]<digits>], or a leading-dot form.
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut seen_exponent = false;
    let mut previous = '\0';
    for character in body.chars() {
        match character {
            '0'..='9' => seen_digit = true,
            '.' if !seen_dot && !seen_exponent => seen_dot = true,
            'e' | 'E' if seen_digit && !seen_exponent => seen_exponent = true,
            '+' | '-' if seen_exponent && matches!(previous, 'e' | 'E') => {}
            _ => return f64::NAN,
        }
        previous = character;
    }
    if !seen_digit {
        return f64::NAN;
    }
    // JS refuses an exponent with no digits and a trailing dot is fine
    // (`Number("5.")` is 5), so only the exponent tail needs checking.
    if let Some((_, exponent)) = body.split_once(['e', 'E'])
        && (exponent.is_empty() || exponent == "+" || exponent == "-")
    {
        return f64::NAN;
    }
    let signed = if negative {
        format!("-{body}")
    } else {
        body.to_owned()
    };
    signed.parse::<f64>().unwrap_or(f64::NAN)
}

/// `JSON.stringify` number formatting. Both languages print the shortest
/// decimal that round-trips; they differ in where the exponent form starts
/// (`|x| < 1e-6` or `|x| >= 1e21`) and in the `+` a positive exponent carries.
fn number_to_string(value: f64) -> String {
    if !value.is_finite() {
        // JSON.stringify prints non-finite numbers as `null`.
        return "null".to_owned();
    }
    if value == 0.0 {
        // Prints `-0` as `0` too.
        return "0".to_owned();
    }
    let magnitude = value.abs();
    if (1e-6..1e21).contains(&magnitude) {
        if value.fract() == 0.0 {
            format!("{value:.0}")
        } else {
            format!("{value}")
        }
    } else {
        let formatted = format!("{value:e}");
        match formatted.split_once('e') {
            Some((mantissa, exponent)) if !exponent.starts_with('-') => {
                format!("{mantissa}e+{exponent}")
            }
            _ => formatted,
        }
    }
}

/// `JSON.stringify` string escaping: quotes, backslashes and the C0 controls
/// (via the short forms where one exists); everything else is emitted raw,
/// including non-ASCII. A Rust `String` cannot hold a lone surrogate, which is
/// the one escape this differs on — it cannot represent what it would escape.
fn write_json_string(value: &str, out: &mut String) {
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{09}' => out.push_str("\\t"),
            '\u{0a}' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\u{0d}' => out.push_str("\\r"),
            control if control < '\u{20}' => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

impl<'de> Deserialize<'de> for JsonValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(JsonValueVisitor)
    }
}

struct JsonValueVisitor;

impl<'de> Visitor<'de> for JsonValueVisitor {
    type Value = JsonValue;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<JsonValue, E> {
        Ok(JsonValue::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<JsonValue, E> {
        Ok(JsonValue::Number(value as f64))
    }

    fn visit_u64<E>(self, value: u64) -> Result<JsonValue, E> {
        Ok(JsonValue::Number(value as f64))
    }

    fn visit_f64<E>(self, value: f64) -> Result<JsonValue, E> {
        Ok(JsonValue::Number(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<JsonValue, E> {
        Ok(JsonValue::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<JsonValue, E> {
        Ok(JsonValue::String(value))
    }

    fn visit_none<E>(self) -> Result<JsonValue, E> {
        Ok(JsonValue::Null)
    }

    fn visit_unit<E>(self) -> Result<JsonValue, E> {
        Ok(JsonValue::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<JsonValue, D::Error>
    where
        D: Deserializer<'de>,
    {
        JsonValue::deserialize(deserializer)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<JsonValue, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(JsonValue::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<JsonValue, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = JsonValue::Object(Vec::new());
        while let Some((key, value)) = map.next_entry::<String, JsonValue>()? {
            object.object_insert(key, value);
        }
        Ok(object)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pretty_printing_matches_json_stringify_two_space() {
        let value = match JsonValue::from_json_str(
            r#"{"a":[1,{"b":"x"}],"c":{},"d":[],"e":{"f":null},"g":"tab\there"}"#,
        ) {
            Ok(value) => value,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(
            value.to_json_pretty_string(),
            "{\n  \"a\": [\n    1,\n    {\n      \"b\": \"x\"\n    }\n  ],\n  \"c\": {},\n  \"d\": [],\n  \"e\": {\n    \"f\": null\n  },\n  \"g\": \"tab\\there\"\n}"
        );
        let empty = JsonValue::Object(Vec::new());
        assert_eq!(empty.to_json_pretty_string(), "{}");
    }

    use super::JsonValue;

    /// Vectors recorded from Node 22 (`JSON.stringify(JSON.parse(text))`).
    const STRINGIFY_VECTORS: &[(&str, &str)] = &[
        ("1", "1"),
        ("1.0", "1"),
        ("1.5", "1.5"),
        ("-0", "0"),
        ("0", "0"),
        ("100.0", "100"),
        ("1e2", "100"),
        ("1e-2", "0.01"),
        ("1e21", "1e+21"),
        ("1e20", "100000000000000000000"),
        ("1.5e-7", "1.5e-7"),
        ("0.000001", "0.000001"),
        ("0.30000000000000004", "0.30000000000000004"),
        ("123456789012345678901234567890", "1.2345678901234568e+29"),
        ("9007199254740993", "9007199254740992"),
        ("\"\"", "\"\""),
        ("\"x\"", "\"x\""),
        (
            "\"he said \\\"hi\\\" \\\\ 日本語 — ✓\"",
            "\"he said \\\"hi\\\" \\\\ 日本語 — ✓\"",
        ),
        (
            "\"\\u0001\\u001f\\b\\t\\n\\f\\r\"",
            "\"\\u0001\\u001f\\b\\t\\n\\f\\r\"",
        ),
        ("\"\\u2028\\u2029\"", "\"\u{2028}\u{2029}\""),
        ("true", "true"),
        ("false", "false"),
        ("null", "null"),
        ("[]", "[]"),
        ("{}", "{}"),
        ("[1,2,3]", "[1,2,3]"),
        ("{\"b\":1,\"a\":2}", "{\"b\":1,\"a\":2}"),
        ("{\"a\":1,\"b\":2,\"a\":3}", "{\"a\":3,\"b\":2}"),
        (
            "{\"z\":[{\"y\":1,\"x\":2}],\"a\":null}",
            "{\"z\":[{\"y\":1,\"x\":2}],\"a\":null}",
        ),
        ("[[[]]]", "[[[]]]"),
        ("  { \"a\" : [ 1 , 2 ] }  ", "{\"a\":[1,2]}"),
    ];

    fn json(text: &str) -> JsonValue {
        match JsonValue::from_json_str(text) {
            Ok(value) => value,
            Err(error) => panic!("vector failed to parse: {text}: {error}"),
        }
    }

    #[test]
    fn stringify_matches_the_recorded_node_vectors() {
        for (input, expected) in STRINGIFY_VECTORS {
            assert_eq!(
                json(input).to_json_string(),
                *expected,
                "JSON.stringify(JSON.parse({input}))"
            );
        }
    }

    #[test]
    fn non_finite_numbers_print_as_null() {
        assert_eq!(JsonValue::Number(f64::NAN).to_json_string(), "null");
        assert_eq!(JsonValue::Number(f64::INFINITY).to_json_string(), "null");
    }

    #[test]
    fn a_repeated_key_keeps_its_first_position_and_takes_the_last_value() {
        let value = json("{\"a\":1,\"b\":2,\"a\":3}");
        let entries = value.as_object().unwrap_or(&[]);
        assert_eq!(
            entries,
            [
                ("a".to_owned(), JsonValue::Number(3.0)),
                ("b".to_owned(), JsonValue::Number(2.0)),
            ]
        );
    }

    #[test]
    fn object_insert_creates_and_replaces_in_place() {
        let mut object = JsonValue::Object(Vec::new());
        object.object_insert("b", JsonValue::Bool(true));
        object.object_insert("a", JsonValue::Number(1.0));
        object.object_insert("b", JsonValue::Bool(false));
        assert_eq!(object.to_json_string(), "{\"b\":false,\"a\":1}");
    }

    #[test]
    fn accessors_answer_only_for_their_own_kind() {
        assert_eq!(json("\"x\"").as_str(), Some("x"));
        assert_eq!(json("1").as_str(), None);
        assert_eq!(json("1.5").as_f64(), Some(1.5));
        assert_eq!(json("true").as_bool(), Some(true));
        assert_eq!(json("[1]").as_array().map(<[JsonValue]>::len), Some(1));
        assert_eq!(
            json("{\"a\":1}").get("a").and_then(JsonValue::as_f64),
            Some(1.0)
        );
        assert_eq!(json("{\"a\":1}").get("b"), None);
        assert_eq!(json("null").as_str(), None);
    }

    #[test]
    fn malformed_json_is_refused() {
        for text in ["", "1 2", "{", "\"unterminated", "01", "1.", "1e999"] {
            assert!(
                JsonValue::from_json_str(text).is_err(),
                "expected {text:?} to be refused"
            );
        }
    }

    #[test]
    fn the_display_form_is_javascripts_string_conversion() {
        assert_eq!(json("1.5").to_display_string(), "1.5");
        assert_eq!(json("1").to_display_string(), "1");
        assert_eq!(json("true").to_display_string(), "true");
        assert_eq!(json("null").to_display_string(), "null");
        assert_eq!(json("\"x\"").to_display_string(), "x");
        assert_eq!(json("[1,null,2]").to_display_string(), "1,,2");
        assert_eq!(json("[[\"a\"]]").to_display_string(), "a");
        assert_eq!(json("{\"a\":1}").to_display_string(), "[object Object]");
        assert_eq!(json("[]").to_display_string(), "");
    }

    #[test]
    fn number_conversion_follows_the_string_numeric_literal_grammar() {
        // Vectors recorded from Node 22 (`Number(value)`).
        let cases: &[(&str, f64)] = &[
            ("0", 0.0),
            ("50", 50.0),
            ("  50  ", 50.0),
            ("1e2", 100.0),
            ("+5", 5.0),
            ("5.0", 5.0),
            ("5.", 5.0),
            (".5", 0.5),
            ("-0", 0.0),
            ("-1", -1.0),
            ("1.5", 1.5),
            ("Infinity", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("0x10", 16.0),
            ("0b101", 5.0),
            ("0o17", 15.0),
            ("x", f64::NAN),
            ("", 0.0),
            ("1 2", f64::NAN),
            ("1e", f64::NAN),
            ("0b2", f64::NAN),
            ("-0x10", f64::NAN),
        ];
        for (text, expected) in cases {
            let actual = JsonValue::String((*text).to_owned()).to_number();
            if expected.is_nan() {
                assert!(
                    actual.is_nan(),
                    "Number({text:?}) should be NaN, got {actual}"
                );
            } else {
                assert_eq!(actual, *expected, "Number({text:?})");
            }
        }
        assert_eq!(json("true").to_number(), 1.0);
        assert_eq!(json("false").to_number(), 0.0);
        assert_eq!(json("null").to_number(), 0.0);
        assert_eq!(json("17").to_number(), 17.0);
        assert_eq!(json("[]").to_number(), 0.0);
        assert_eq!(json("[50]").to_number(), 50.0);
        assert!(
            json("[1,2]").to_number().is_nan(),
            "join is \"1,2\", which is not a number"
        );
        assert!(json("{\"a\":1}").to_number().is_nan());
    }

    #[test]
    fn integers_are_exactly_the_doubles_javascript_holds() {
        // 2^53 + 1 lands on 2^53, which is what JSON.parse does with it.
        assert_eq!(json("9007199254740993").as_f64(), Some(9007199254740992.0));
    }
}
