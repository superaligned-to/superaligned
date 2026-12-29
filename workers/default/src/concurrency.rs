pub const DEFAULT_HARNESS_MAX_CONCURRENCY: usize = 4;
pub const DEFAULT_API_MAX_CONCURRENCY: usize = 8;

#[must_use]
pub fn effective_concurrency(queue_len: usize, max_concurrency: usize) -> usize {
    if queue_len <= 2 || max_concurrency <= 1 {
        return 1;
    }
    queue_len.div_ceil(2).clamp(1, max_concurrency)
}

#[must_use]
pub fn is_throttle_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    [
        "429",
        "rate limit",
        "rate_limit",
        "too many requests",
        "timed out",
        "timeout",
        "504",
        "503",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[must_use]
pub fn is_usage_limit(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    [
        "usage limit",
        "usage_limit",
        "limit reached",
        "insufficient_quota",
        "out of quota",
        "quota exceeded",
        "exceeded your current quota",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
        || lower
            .split_once("hit your ")
            .is_some_and(|(_, rest)| rest.split_whitespace().take(3).any(|w| w == "limit"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdaptiveConcurrency {
    current_limit: usize,
    max_limit: usize,
    consecutive_ok: usize,
}

impl AdaptiveConcurrency {
    #[must_use]
    pub fn new(max_limit: usize) -> Self {
        let cap = max_limit.max(1);
        Self {
            current_limit: cap,
            max_limit: cap,
            consecutive_ok: 0,
        }
    }

    #[must_use]
    pub const fn current_limit(&self) -> usize {
        self.current_limit
    }

    pub fn on_error(&mut self, err: &str) {
        if is_throttle_error(err) {
            self.current_limit = (self.current_limit / 2).max(1);
            self.consecutive_ok = 0;
        }
    }

    pub fn on_success(&mut self) {
        self.consecutive_ok = self.consecutive_ok.saturating_add(1);
        if self.consecutive_ok >= 2 && self.current_limit < self.max_limit {
            self.current_limit += 1;
            self.consecutive_ok = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reached_usage_limit_is_told_apart_from_other_errors() {
        for msg in [
            "claude-code exited with exit status: 1: You've hit your weekly limit · resets 11am (Europe/Berlin)",
            "claude-code exited with exit status: 1: You've hit your limit · resets 3pm",
            "claude-code exited with exit status: 1: 5-hour limit reached",
            "codex exited with exit status: 1: You've hit your usage limit. Try again at 7:10 PM.",
            "openai: HTTP 429: You exceeded your current quota (insufficient_quota)",
        ] {
            assert!(is_usage_limit(msg), "{msg}");
        }
        for msg in [
            "HTTP 429: Too Many Requests",
            "claude-code exited with exit status: 1: not signed in",
            "codex timed out after 300s",
            "a disk quota is set for this folder",
        ] {
            assert!(!is_usage_limit(msg), "{msg}");
        }
    }

    #[test]
    fn effective_concurrency_scales_with_queue_len_and_respects_cap() {
        assert_eq!(effective_concurrency(0, 8), 1);
        assert_eq!(effective_concurrency(1, 8), 1);
        assert_eq!(effective_concurrency(2, 8), 1);
        assert_eq!(effective_concurrency(3, 8), 2);
        assert_eq!(effective_concurrency(4, 8), 2);
        assert_eq!(effective_concurrency(5, 8), 3);
        assert_eq!(effective_concurrency(6, 8), 3);
        assert_eq!(effective_concurrency(7, 8), 4);
        assert_eq!(effective_concurrency(8, 8), 4);
        assert_eq!(effective_concurrency(9, 8), 5);
        assert_eq!(effective_concurrency(15, 8), 8);
        assert_eq!(effective_concurrency(16, 8), 8);
        assert_eq!(effective_concurrency(50, 8), 8);

        assert_eq!(
            effective_concurrency(10, DEFAULT_HARNESS_MAX_CONCURRENCY),
            4
        );
        assert_eq!(effective_concurrency(10, 1), 1);
        assert_eq!(effective_concurrency(10, 0), 1);
        assert_eq!(effective_concurrency(6, 2), 2);
    }

    #[test]
    fn throttle_detection_matches_rate_limits_timeouts_and_gateway_errors() {
        for msg in [
            "llm returned HTTP 429 Too Many Requests",
            "API Rate Limit exceeded",
            "error: rate_limit_exceeded",
            "Too Many Requests from client",
            "codex timed out",
            "request timeout after 120s",
            "HTTP 504 Gateway Timeout",
            "apply: HTTP 503 Service Unavailable",
        ] {
            assert!(
                is_throttle_error(msg),
                "expected throttle match for {msg:?}"
            );
        }

        for msg in [
            "llm returned HTTP 401 Unauthorized",
            "invalid graph name: Bad-Graph",
            "decode llm response: expected value",
            "No such file or directory",
        ] {
            assert!(
                !is_throttle_error(msg),
                "did not expect throttle match for {msg:?}"
            );
        }
    }

    #[test]
    fn adaptive_concurrency_backs_off_on_throttle_and_recovers_after_successes() {
        let mut ctrl =
            AdaptiveConcurrency::new(effective_concurrency(16, DEFAULT_API_MAX_CONCURRENCY));
        assert_eq!(ctrl.current_limit(), 8);

        ctrl.on_error("llm returned HTTP 401 Unauthorized");
        assert_eq!(ctrl.current_limit(), 8);

        ctrl.on_error("llm returned HTTP 429 Too Many Requests");
        assert_eq!(ctrl.current_limit(), 4);

        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 4);

        ctrl.on_error("codex timed out");
        assert_eq!(ctrl.current_limit(), 2);

        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 2);

        ctrl.on_error("HTTP 503 Service Unavailable");
        assert_eq!(ctrl.current_limit(), 1);
        ctrl.on_error("HTTP 504 Gateway Timeout");
        assert_eq!(ctrl.current_limit(), 1);

        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 1);
        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 2);

        for _ in 0..12 {
            ctrl.on_success();
        }
        assert_eq!(ctrl.current_limit(), 8);

        for _ in 0..4 {
            ctrl.on_success();
        }
        assert_eq!(ctrl.current_limit(), 8);
    }
}
