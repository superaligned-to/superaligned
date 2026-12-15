use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub sampled: bool,
    pub tracestate: Option<String>,
}

fn is_lower_hex(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_all_zero(s: &str) -> bool {
    s.bytes().all(|b| b == b'0')
}

#[must_use]
pub fn parse_traceparent(raw: &str) -> Option<(String, String, bool)> {
    let trimmed = raw.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() < 4 {
        return None;
    }
    let version = parts[0];
    if version.len() != 2 || !is_lower_hex(version) || version == "ff" {
        return None;
    }
    if version == "00" && parts.len() != 4 {
        return None;
    }
    let trace_id = parts[1];
    let parent_id = parts[2];
    let flags = parts[3];
    if trace_id.len() != 32 || !is_lower_hex(trace_id) || is_all_zero(trace_id) {
        return None;
    }
    if parent_id.len() != 16 || !is_lower_hex(parent_id) || is_all_zero(parent_id) {
        return None;
    }
    if flags.len() != 2 || !is_lower_hex(flags) {
        return None;
    }
    let flag_byte = u8::from_str_radix(flags, 16).ok()?;
    Some((
        trace_id.to_owned(),
        parent_id.to_owned(),
        (flag_byte & 0x01) != 0,
    ))
}

#[must_use]
pub fn sanitize_tracestate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if trimmed.bytes().any(|b| !(0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(trimmed.to_owned())
}

#[must_use]
pub fn new_trace_id() -> String {
    Uuid::new_v4().simple().to_string()
}

#[must_use]
pub fn new_span_id() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    let mut out = String::with_capacity(16);
    for b in &bytes[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    if is_all_zero(&out) {
        return "0000000000000001".to_owned();
    }
    out
}

#[must_use]
pub fn should_sample(trace_id: &str, sample_ratio: f64) -> bool {
    if !sample_ratio.is_finite() || sample_ratio <= 0.0 {
        return false;
    }
    if sample_ratio >= 1.0 {
        return true;
    }
    let tail = trace_id.get(16..32).unwrap_or(trace_id);
    let Ok(val) = u64::from_str_radix(tail, 16) else {
        return false;
    };
    let threshold = (sample_ratio * (u64::MAX as f64)).round() as u64;
    val <= threshold
}

impl TraceContext {
    #[must_use]
    pub fn from_incoming(
        traceparent: Option<&str>,
        tracestate: Option<&str>,
        sample_ratio: f64,
    ) -> Self {
        if let Some((trace_id, parent_id, sampled)) = traceparent.and_then(parse_traceparent) {
            return Self {
                trace_id,
                span_id: new_span_id(),
                parent_span_id: Some(parent_id),
                sampled,
                tracestate: tracestate.and_then(sanitize_tracestate),
            };
        }
        let trace_id = new_trace_id();
        let sampled = should_sample(&trace_id, sample_ratio);
        Self {
            trace_id,
            span_id: new_span_id(),
            parent_span_id: None,
            sampled,
            tracestate: None,
        }
    }

    #[must_use]
    pub fn child(&self) -> Self {
        Self {
            trace_id: self.trace_id.clone(),
            span_id: new_span_id(),
            parent_span_id: Some(self.span_id.clone()),
            sampled: self.sampled,
            tracestate: self.tracestate.clone(),
        }
    }

    #[must_use]
    pub fn to_traceparent(&self) -> String {
        let flags = if self.sampled { "01" } else { "00" };
        format!("00-{}-{}-{flags}", self.trace_id, self.span_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_w3c_traceparent_and_rejects_malformed() {
        let valid = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert_eq!(
            parse_traceparent(valid),
            Some((
                "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
                "00f067aa0ba902b7".to_owned(),
                true,
            ))
        );
        let unsampled = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
        assert_eq!(
            parse_traceparent(unsampled),
            Some((
                "4bf92f3577b34da6a3ce929d0e0e4736".to_owned(),
                "00f067aa0ba902b7".to_owned(),
                false,
            ))
        );
        let future = "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra";
        assert!(parse_traceparent(future).is_some());

        for bad in [
            "",
            "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
            "ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-extra",
            "00-short-00f067aa0ba902b7-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-short-01",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-1",
        ] {
            assert_eq!(parse_traceparent(bad), None, "{bad}");
        }
    }

    #[test]
    fn parent_based_sampling_honors_incoming_and_generates_child_span() {
        let incoming = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
        let ctx = TraceContext::from_incoming(Some(incoming), Some("vendor=1"), 1.0);
        assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(ctx.parent_span_id.as_deref(), Some("00f067aa0ba902b7"));
        assert_ne!(ctx.span_id, "00f067aa0ba902b7");
        assert!(!ctx.sampled);
        assert_eq!(ctx.tracestate.as_deref(), Some("vendor=1"));
        assert!(ctx.to_traceparent().ends_with("-00"));

        let child = ctx.child();
        assert_eq!(child.trace_id, ctx.trace_id);
        assert_eq!(child.parent_span_id.as_deref(), Some(ctx.span_id.as_str()));
        assert_ne!(child.span_id, ctx.span_id);
        assert_eq!(child.sampled, ctx.sampled);
    }

    #[test]
    fn root_sampling_respects_zero_and_one_ratios() {
        let off = TraceContext::from_incoming(None, None, 0.0);
        assert!(!off.sampled);
        assert!(off.parent_span_id.is_none());
        assert_eq!(off.trace_id.len(), 32);
        assert_eq!(off.span_id.len(), 16);

        let on = TraceContext::from_incoming(None, None, 1.0);
        assert!(on.sampled);
        assert!(on.to_traceparent().ends_with("-01"));
    }

    #[test]
    fn tracestate_rejects_control_chars_and_oversized_values() {
        assert_eq!(
            sanitize_tracestate("congo=t61rcWkgMzE"),
            Some("congo=t61rcWkgMzE".to_owned())
        );
        assert_eq!(sanitize_tracestate(""), None);
        assert_eq!(sanitize_tracestate("bad\nline"), None);
        assert_eq!(sanitize_tracestate(&"a".repeat(513)), None);
    }
}
