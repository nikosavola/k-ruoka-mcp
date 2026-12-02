//! Spacing out `/kr-api/` requests process-wide.

use std::time::{Duration, Instant};

use tokio::sync::Mutex;

/// Smallest gap between two `/kr-api/` requests.
///
/// Not a throughput limit; it is about shape. A model looping over a shopping list, or
/// concurrent tool calls, would otherwise arrive as a burst. Slower than a human clicks,
/// deliberately.
pub(super) const DEFAULT_MIN_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

/// Spaces requests out so concurrent callers queue instead of bursting.
///
/// The lock is held across the sleep on purpose: that is what serialises the queue
/// instead of letting everyone wake together.
pub(super) struct RateLimiter {
    min_interval: Duration,
    /// When the next request may go out. `None` until the first one.
    next_allowed: Mutex<Option<Instant>>,
}

impl RateLimiter {
    pub(super) fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            next_allowed: Mutex::new(None),
        }
    }

    /// Returns once the caller may make its request.
    pub(super) async fn acquire(&self) {
        if self.min_interval.is_zero() {
            return;
        }
        let mut slot = self.next_allowed.lock().await;
        let now = Instant::now();
        // A caller that arrives late has already waited; only an early one sleeps.
        if let Some(next) = *slot
            && let Some(wait) = next.checked_duration_since(now)
        {
            tokio::time::sleep(wait).await;
        }
        *slot = Some(Instant::now() + self.min_interval);
    }
}

/// `K_RUOKA_MIN_REQUEST_INTERVAL_MS` overrides the spacing; `0` disables it.
///
/// The live suites deliberately do not set it: a limiter only ever run at a test value is
/// one nobody has exercised. Costs them ~17 s.
pub(super) fn min_request_interval() -> Duration {
    interval_from(
        std::env::var("K_RUOKA_MIN_REQUEST_INTERVAL_MS")
            .ok()
            .as_deref(),
    )
}

fn interval_from(raw: Option<&str>) -> Duration {
    let Some(raw) = raw else {
        return DEFAULT_MIN_REQUEST_INTERVAL;
    };
    if let Ok(ms) = raw.trim().parse::<u64>() {
        Duration::from_millis(ms)
    } else {
        // A typo must not silently remove the limit.
        eprintln!(
            "k-ruoka-mcp: K_RUOKA_MIN_REQUEST_INTERVAL_MS={raw:?} is not a number of \
             milliseconds; using the default"
        );
        DEFAULT_MIN_REQUEST_INTERVAL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first request must not be delayed -- a person waiting on a cart read should
    /// not pay for a limit that exists to stop bursts.
    #[tokio::test]
    async fn the_first_request_is_not_delayed() {
        let limiter = RateLimiter::new(Duration::from_millis(500));
        let start = Instant::now();
        limiter.acquire().await;
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "{:?}",
            start.elapsed()
        );
    }

    /// The property that matters: concurrent callers queue instead of firing together.
    /// rmcp dispatches tool calls in parallel, so this is the realistic shape.
    #[tokio::test]
    async fn concurrent_callers_are_spaced_out_not_batched() {
        let limiter = std::sync::Arc::new(RateLimiter::new(Duration::from_millis(50)));
        let start = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let limiter = std::sync::Arc::clone(&limiter);
            handles.push(tokio::spawn(async move { limiter.acquire().await }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        // Four requests, three gaps: the last cannot have gone out before 150 ms.
        assert!(
            start.elapsed() >= Duration::from_millis(150),
            "went out as a burst: {:?}",
            start.elapsed()
        );
    }

    /// Zero has to mean off rather than "sleep for zero", so the live suites can opt out.
    #[tokio::test]
    async fn a_zero_interval_disables_the_limiter() {
        let limiter = RateLimiter::new(Duration::ZERO);
        let start = Instant::now();
        for _ in 0..20 {
            limiter.acquire().await;
        }
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "{:?}",
            start.elapsed()
        );
    }

    #[test]
    fn an_unparseable_interval_keeps_the_default_limit() {
        assert_eq!(interval_from(None), DEFAULT_MIN_REQUEST_INTERVAL);
        assert_eq!(interval_from(Some(" 250 ")), Duration::from_millis(250));
        assert_eq!(interval_from(Some("0")), Duration::ZERO);
        for typo in ["", "500ms", "-1", "fast"] {
            assert_eq!(
                interval_from(Some(typo)),
                DEFAULT_MIN_REQUEST_INTERVAL,
                "{typo:?}"
            );
        }
    }
}
