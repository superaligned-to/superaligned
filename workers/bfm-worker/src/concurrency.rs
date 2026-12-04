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
    pub fn for_queue(queue_len: usize, max_concurrency: usize) -> Self {
        Self::new(effective_concurrency(queue_len, max_concurrency))
    }

    #[must_use]
    pub const fn current_limit(&self) -> usize {
        self.current_limit
    }

    #[must_use]
    pub const fn max_limit(&self) -> usize {
        self.max_limit
    }

    #[must_use]
    pub const fn consecutive_ok(&self) -> usize {
        self.consecutive_ok
    }

    #[must_use]
    pub fn is_throttle_error(err: &str) -> bool {
        is_throttle_error(err)
    }

    pub fn on_error(&mut self, err: &str) {
        if Self::is_throttle_error(err) {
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
                AdaptiveConcurrency::is_throttle_error(msg),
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
                !AdaptiveConcurrency::is_throttle_error(msg),
                "did not expect throttle match for {msg:?}"
            );
        }
    }

    #[test]
    fn adaptive_concurrency_backs_off_on_throttle_and_recovers_after_successes() {
        let mut ctrl = AdaptiveConcurrency::for_queue(16, DEFAULT_API_MAX_CONCURRENCY);
        assert_eq!(ctrl.current_limit(), 8);
        assert_eq!(ctrl.max_limit(), 8);
        assert_eq!(ctrl.consecutive_ok(), 0);

        ctrl.on_error("llm returned HTTP 401 Unauthorized");
        assert_eq!(ctrl.current_limit(), 8);

        ctrl.on_error("llm returned HTTP 429 Too Many Requests");
        assert_eq!(ctrl.current_limit(), 4);
        assert_eq!(ctrl.consecutive_ok(), 0);

        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 4);
        assert_eq!(ctrl.consecutive_ok(), 1);

        ctrl.on_error("codex timed out");
        assert_eq!(ctrl.current_limit(), 2);
        assert_eq!(ctrl.consecutive_ok(), 0);

        ctrl.on_error("HTTP 503 Service Unavailable");
        assert_eq!(ctrl.current_limit(), 1);
        ctrl.on_error("HTTP 504 Gateway Timeout");
        assert_eq!(ctrl.current_limit(), 1);

        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 1);
        ctrl.on_success();
        assert_eq!(ctrl.current_limit(), 2);
        assert_eq!(ctrl.consecutive_ok(), 0);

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
