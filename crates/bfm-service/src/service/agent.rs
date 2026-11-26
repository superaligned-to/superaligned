//! The observe event names and the clamp for numeric request settings.

pub const OBSERVE_EVENTS: [&str; 4] = [
    "context.resolve",
    "message.received",
    "tool.completed",
    "session.ended",
];

/// `val` held inside `lo..=hi`, or `fallback` when it is absent or not finite.
#[must_use]
pub fn clamp(val: Option<f64>, lo: f64, hi: f64, fallback: f64) -> f64 {
    match val {
        Some(v) if v.is_finite() => v.max(lo).min(hi),
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_falls_back_on_anything_but_a_finite_number() {
        assert_eq!(clamp(None, 1.0, 5.0, 3.0), 3.0);
        assert_eq!(clamp(Some(f64::NAN), 1.0, 5.0, 3.0), 3.0);
        assert_eq!(clamp(Some(9.0), 1.0, 5.0, 3.0), 5.0);
        assert_eq!(clamp(Some(-9.0), 1.0, 5.0, 3.0), 1.0);
    }
}
