//! How long to wait before a retry.

use std::time::Duration;

/// A `Retry-After` longer than this is not believed.
pub const RETRY_AFTER_CAP: Duration = Duration::from_secs(30);

/// The wait before retry number `attempt` (from 0): `Retry-After` when the service sent one,
/// else `base` doubled `attempt` times, never more than `max`. No jitter: one client.
pub fn delay(
    attempt: u32,
    retry_after: Option<Duration>,
    base: Duration,
    max: Duration,
) -> Duration {
    if let Some(r) = retry_after {
        return r.min(RETRY_AFTER_CAP);
    }
    base.saturating_mul(1u32.checked_shl(attempt).unwrap_or(u32::MAX))
        .min(max)
}

/// `Retry-After` as whole seconds. The HTTP-date form is not read.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

/// A status worth another try: too many requests, or a server fault.
pub fn retryable(status: u16) -> bool {
    status == 429 || (500..=599).contains(&status)
}

/// Error codes of a 429 that waiting does not cure. Codex CLI maps the same three
/// (`codex-api/src/api_bridge.rs`, `error.rs`).
pub fn is_quota_code(code: &str) -> bool {
    matches!(
        code,
        "usage_limit_reached"
            | "usage_not_included"
            | "insufficient_quota"
            | "credit_balance_exhausted"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn backoff_doubles_and_stops_at_the_max() {
        let d = |n| delay(n, None, MS(500), MS(8000));
        assert_eq!(
            [d(0), d(1), d(2), d(3), d(4), d(5), d(40)],
            [
                MS(500),
                MS(1000),
                MS(2000),
                MS(4000),
                MS(8000),
                MS(8000),
                MS(8000)
            ]
        );
    }

    #[test]
    fn retry_after_wins_but_is_capped() {
        let s = Duration::from_secs;
        assert_eq!(delay(0, Some(s(3)), MS(500), MS(8000)), s(3));
        assert_eq!(delay(0, Some(s(3600)), MS(500), MS(8000)), RETRY_AFTER_CAP);
    }

    #[test]
    fn retry_after_reads_seconds_only() {
        assert_eq!(parse_retry_after(" 7 "), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-1"), None);
    }

    #[test]
    fn which_statuses_retry() {
        for s in [429, 500, 502, 503, 504, 529] {
            assert!(retryable(s), "{s}");
        }
        for s in [200, 400, 401, 403, 404, 422] {
            assert!(!retryable(s), "{s}");
        }
    }
}
