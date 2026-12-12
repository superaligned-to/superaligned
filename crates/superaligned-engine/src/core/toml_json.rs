use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

use crate::core::json::num;
use serde_json::Value as Json;

pub fn parse(text: &str) -> Result<Json, String> {
    let doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    Ok(table_to_json(doc.as_table()))
}

#[must_use]
pub fn to_string(val: &Json) -> String {
    let mut doc = DocumentMut::new();
    if let Json::Object(entries) = val {
        fill(doc.as_table_mut(), entries);
    }
    doc.to_string()
}

fn table_to_json(t: &Table) -> Json {
    Json::Object(
        t.iter()
            .filter_map(|(k, i)| item_to_json(i).map(|v| (k.to_owned(), v)))
            .collect(),
    )
}

fn item_to_json(i: &Item) -> Option<Json> {
    match i {
        Item::None => None,
        Item::Value(v) => Some(value_to_json(v)),
        Item::Table(t) => Some(table_to_json(t)),
        Item::ArrayOfTables(a) => Some(Json::Array(a.iter().map(table_to_json).collect())),
    }
}

fn value_to_json(v: &Value) -> Json {
    match v {
        Value::String(s) => Json::String(s.value().clone()),
        Value::Integer(n) => num(*n.value() as f64),
        Value::Float(f) => num(*f.value()),
        Value::Boolean(b) => Json::Bool(*b.value()),
        Value::Datetime(d) => Json::String(d.value().to_string()),
        Value::Array(a) => Json::Array(a.iter().map(value_to_json).collect()),
        Value::InlineTable(t) => Json::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), value_to_json(v)))
                .collect(),
        ),
    }
}

fn fill(t: &mut Table, entries: &serde_json::Map<String, Json>) {
    for (k, v) in entries {
        if let Some(item) = json_to_item(v) {
            t.insert(k, item);
        }
    }
}

pub fn json_to_item(v: &Json) -> Option<Item> {
    match v {
        Json::Null => None,
        Json::Object(entries) => {
            let mut t = Table::new();
            fill(&mut t, entries);
            Some(Item::Table(t))
        }
        Json::Array(items)
            if !items.is_empty() && items.iter().all(|i| matches!(i, Json::Object(_))) =>
        {
            let mut a = ArrayOfTables::new();
            for i in items {
                if let Json::Object(entries) = i {
                    let mut t = Table::new();
                    fill(&mut t, entries);
                    a.push(t);
                }
            }
            Some(Item::ArrayOfTables(a))
        }
        other => Some(Item::Value(json_to_value(other))),
    }
}

fn json_to_value(v: &Json) -> Value {
    match v {
        Json::Null => Value::from(""),
        Json::Bool(b) => Value::from(*b),
        Json::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => Value::from(i),
            (None, Some(f)) if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => {
                Value::from(f as i64)
            }
            (None, Some(f)) => Value::from(f),
            (None, None) => Value::from(""),
        },
        Json::String(s) => Value::from(s.as_str()),
        Json::Array(items) => Value::Array(items.iter().map(json_to_value).collect::<Array>()),
        Json::Object(entries) => {
            let mut t = InlineTable::new();
            for (k, v) in entries {
                if !matches!(v, Json::Null) {
                    t.insert(k, json_to_value(v));
                }
            }
            Value::InlineTable(t)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_scalars_tables_and_table_arrays() {
        let src = serde_json::json!({
            "listen_address": "~/d",
            "listen_port": 8080,
            "mmr_lambda": 0.7,
            "signal_words": ["a", "b"],
            "namespaces": [{"name": "work"}],
            "agent_overrides": {"x": {"k": 1}},
        });
        let text = to_string(&src);
        assert_eq!(parse(&text).as_ref(), Ok(&src), "{text}");
    }

    #[test]
    fn refuses_malformed_toml() {
        assert!(parse("a = ").is_err());
    }
}
