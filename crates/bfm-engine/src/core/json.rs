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
    fn num_non_finite_is_null() {
        assert_eq!(num(f64::NAN), Value::Null);
        assert_eq!(num(f64::INFINITY), Value::Null);
    }

    #[test]
    fn num_large_integral_stays_float() {
        assert!(num(1e300).is_f64());
    }
}
