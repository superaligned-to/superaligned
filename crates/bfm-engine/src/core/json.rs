use serde_json::Value;

const MAX_SAFE: f64 = 9_007_199_254_740_992.0;

#[must_use]
pub fn num(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x.fract() == 0.0 && x.abs() < MAX_SAFE {
        return Value::from(x as i64);
    }
    Value::from(x)
}

fn whole(v: &mut Value) {
    match v {
        Value::Number(n) if n.is_f64() => *v = num(n.as_f64().unwrap_or_default()),
        Value::Array(items) => items.iter_mut().for_each(whole),
        Value::Object(entries) => entries.values_mut().for_each(whole),
        _ => {}
    }
}

#[must_use]
pub fn ser<T: serde::Serialize>(v: &T) -> Value {
    let mut out = serde_json::to_value(v).unwrap_or(Value::Null);
    whole(&mut out);
    out
}

#[must_use]
pub fn s(text: &str) -> Value {
    Value::String(text.to_owned())
}

#[must_use]
pub fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

#[must_use]
pub fn to_num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => s.trim().parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn num_integral_prints_without_fraction() {
        assert_eq!(num(3.0).to_string(), "3");
        assert_eq!(num(-0.0).to_string(), "0");
        assert_eq!(num(0.5).to_string(), "0.5");
    }

    #[test]
    fn ser_writes_whole_numbers_as_integers() {
        #[derive(serde::Serialize)]
        struct Row {
            n: f64,
            r: f64,
            xs: Vec<f64>,
        }
        let row = Row {
            n: 4000.0,
            r: 0.5,
            xs: vec![2.0],
        };
        assert_eq!(ser(&row).to_string(), r#"{"n":4000,"r":0.5,"xs":[2]}"#);
    }

    #[test]
    fn num_non_finite_is_null() {
        assert_eq!(num(f64::NAN), Value::Null);
        assert_eq!(num(f64::INFINITY), Value::Null);
    }

    #[test]
    fn num_large_integral_stays_float() {
        assert!(num(1e300).is_f64());
    }

    #[test]
    fn to_num_coerces_numbers_and_strings() {
        assert_eq!(to_num(&Value::from(2)), 2.0);
        assert_eq!(to_num(&Value::from("  50 ")), 50.0);
        assert_eq!(to_num(&Value::from("1e2")), 100.0);
    }

    #[test]
    fn to_num_other_is_nan() {
        assert!(to_num(&Value::Null).is_nan());
        assert!(to_num(&Value::Bool(true)).is_nan());
        assert!(to_num(&Value::from("x")).is_nan());
        assert!(to_num(&Value::from("")).is_nan());
    }
}
