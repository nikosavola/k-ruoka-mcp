//! Getting the shop page past Cloudflare, and telling a challenge from a refusal.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use chromiumoxide::Page;

use super::wire::{cdp_error_to_api_error, evaluate};
use super::{ApiError, SHOP_ORIGIN, SHOP_URL, closed_underneath_us};

/// `starts_with(SHOP_ORIGIN)` also accepts `www.k-ruoka.fi.example.net` and
/// `www.k-ruoka.fi@evil.example`, so the next character has to be a boundary. No URL
/// parser needed: this is Chrome's own serialized URL, already normalized.
pub(super) fn on_shop_origin(url: &str) -> bool {
    match url.strip_prefix(SHOP_ORIGIN) {
        Some(rest) => rest.is_empty() || rest.starts_with(['/', '?', '#']),
        None => false,
    }
}

/// A refusal: we are being turned away and waiting will not change that.
///
/// `Pyyntö estetty` ("request blocked") is K-Ruoka's own WAF page; `Attention
/// Required` is Cloudflare's.
pub(super) const BLOCK_MARKERS: &[&str] = &["Pyyntö estetty", "Attention Required"];

/// A challenge *in progress*. Not a refusal: a real browser runs the JavaScript and
/// it clears itself, which is the entire premise of this design. During a
/// page load these mean "not ready yet, keep waiting", NOT "give up" -- conflating
/// the two would stop the browser from doing the one thing it is here to do.
pub(super) const CHALLENGE_MARKERS: &[&str] = &["Just a moment", "cdn-cgi/challenge"];

pub(super) fn first_marker(text: &str, markers: &[&'static str]) -> Option<&'static str> {
    markers.iter().copied().find(|m| text.contains(m))
}

/// Any Cloudflare fingerprint at all. Correct for classifying an API *response*: a
/// challenge page arriving in place of JSON is a failure for that request, however
/// transient the underlying condition.
pub(super) fn cloudflare_marker(text: &str) -> Option<&'static str> {
    first_marker(text, BLOCK_MARKERS).or_else(|| first_marker(text, CHALLENGE_MARKERS))
}
pub(super) const CLEARANCE_TIMEOUT: Duration = Duration::from_secs(45);

pub(super) const CLEARANCE_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Outcome of one poll; plain data (not `Page`) so precedence below is testable without Chrome.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClearanceStep {
    Ready,
    /// Typed as `Cloudflare` so the caller relaunches instead of failing bare.
    Refused(&'static str),
    ShuttingDown,
    TimedOut,
    KeepWaiting,
}

/// Precedence when several conditions hold at once: a block marker, then an arrived page,
/// then shutdown, then the deadline. A page that cleared is reported ready even while
/// shutting down, since there is nothing left to wait for.
pub(super) fn clearance_step(
    origin: &str,
    text: Option<&str>,
    shutting_down: bool,
    past_deadline: bool,
) -> ClearanceStep {
    if let Some(marker) = text.and_then(|t| first_marker(t, BLOCK_MARKERS)) {
        return ClearanceStep::Refused(marker);
    }

    // Not keyed on nav-label text like "Tuotteet": that ties readiness to third-party UI
    // copy, so a rename or A/B test would misreport as a Cloudflare block instead of just working.
    let challenged = text.is_some_and(|t| first_marker(t, CHALLENGE_MARKERS).is_some());
    if !challenged && origin == SHOP_ORIGIN && text.is_some_and(|t| !t.trim().is_empty()) {
        return ClearanceStep::Ready;
    }
    if shutting_down {
        return ClearanceStep::ShuttingDown;
    }
    if past_deadline {
        return ClearanceStep::TimedOut;
    }
    ClearanceStep::KeepWaiting
}

/// Navigate to the shop and wait for Cloudflare, polling rather than sleeping a
/// fixed duration -- a fixed sleep makes failures indistinguishable from slowness.
pub(super) async fn navigate_and_clear(
    page: &Page,
    shutting_down: &AtomicBool,
) -> Result<(), ApiError> {
    // Skip the round trip entirely if a shutdown is already requested.
    if shutting_down.load(Ordering::Relaxed) {
        return Err(closed_underneath_us());
    }
    page.goto(SHOP_URL)
        .await
        .map_err(|e| cdp_error_to_api_error(&format!("navigating to {SHOP_URL}"), e))?;
    let deadline = Instant::now() + CLEARANCE_TIMEOUT;
    loop {
        // Ask for the origin as well as the text: readiness is "we are on
        // k-ruoka.fi and nothing is blocking us", not "the SPA has finished
        // hydrating". The same-origin `fetch` only needs the document's origin.
        let result = match evaluate(
            page,
            "({ origin: location.origin, text: document.body ? document.body.innerText : null })",
        )
        .await
        {
            Ok(v) => Some(v),
            // Swallowing this polled a dead browser for the full 45s, then blamed Cloudflare.
            Err(e @ ApiError::BrowserGone { .. }) => return Err(e),
            Err(_) => None,
        };
        let probe = result
            .as_ref()
            .and_then(|v| v.value())
            .unwrap_or(&serde_json::Value::Null);
        let origin = probe["origin"].as_str().unwrap_or_default();
        let text = probe["text"].as_str();

        match clearance_step(
            origin,
            text,
            shutting_down.load(Ordering::Relaxed),
            Instant::now() > deadline,
        ) {
            ClearanceStep::Ready => return Ok(()),
            ClearanceStep::Refused(marker) => {
                return Err(ApiError::Cloudflare {
                    detail: format!(
                        "page load rejected ({marker:?}) -- the browser fingerprint is being \
                         refused; a UA containing HeadlessChrome is the usual cause"
                    ),
                });
            }
            // `ApiError::Other`, not Cloudflare-shaped, so `plan_recovery` gives up instead of relaunching.
            ClearanceStep::ShuttingDown => return Err(closed_underneath_us()),
            ClearanceStep::TimedOut => {
                // Also bot mitigation, just quieter, so the same remedy applies.
                return Err(ApiError::Cloudflare {
                    detail: format!(
                        "challenge did not clear within {}s",
                        CLEARANCE_TIMEOUT.as_secs()
                    ),
                });
            }
            ClearanceStep::KeepWaiting => {}
        }
        tokio::time::sleep(CLEARANCE_POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A challenge is transient and must be waited out during a page load, not
    /// treated as a refusal -- letting real Chrome clear it is the whole design.
    /// In an API *response* it is still a failure for that request.
    #[test]
    fn a_challenge_is_distinguished_from_a_refusal() {
        assert!(first_marker("Just a moment...", CHALLENGE_MARKERS).is_some());
        assert!(first_marker("Just a moment...", BLOCK_MARKERS).is_none());

        assert!(first_marker("Pyyntö estetty (CF/WB)", BLOCK_MARKERS).is_some());
        assert!(first_marker("Pyyntö estetty (CF/WB)", CHALLENGE_MARKERS).is_none());

        // Both are Cloudflare as far as response classification goes.
        assert!(cloudflare_marker("Just a moment...").is_some());
        assert!(cloudflare_marker("Pyyntö estetty (CF/WB)").is_some());
        // The real shop page is neither.
        assert!(cloudflare_marker("Tuotteet Kaupat Reseptit Ostoskori").is_none());
    }

    #[test]
    fn a_shutdown_request_interrupts_a_still_open_challenge() {
        assert_eq!(
            clearance_step("https://example.com", Some("Just a moment..."), true, false),
            ClearanceStep::ShuttingDown,
            "without this, a shutdown mid-challenge would fall through to KeepWaiting \
             and hold the live lock for up to CLEARANCE_TIMEOUT"
        );
    }

    #[test]
    fn shutting_down_does_not_override_an_already_cleared_page() {
        assert_eq!(
            clearance_step(SHOP_ORIGIN, Some("Tervetuloa K-Ruokaan"), true, false),
            ClearanceStep::Ready
        );
    }

    #[test]
    fn a_block_marker_still_refuses_during_a_shutdown() {
        assert_eq!(
            clearance_step(
                "https://example.com",
                Some("Attention Required"),
                true,
                false
            ),
            ClearanceStep::Refused("Attention Required")
        );
    }

    #[test]
    fn a_past_deadline_still_times_out_without_a_shutdown_request() {
        assert_eq!(
            clearance_step("https://example.com", Some("Just a moment..."), false, true),
            ClearanceStep::TimedOut
        );
    }

    #[test]
    fn keeps_waiting_when_nothing_terminal_has_happened() {
        assert_eq!(
            clearance_step(
                "https://example.com",
                Some("Just a moment..."),
                false,
                false
            ),
            ClearanceStep::KeepWaiting
        );
    }

    /// The lookalikes start with `SHOP_ORIGIN`, so a prefix match accepts every one.
    #[test]
    fn only_urls_actually_on_the_shop_origin_pass() {
        let cases: &[(&str, bool)] = &[
            ("https://www.k-ruoka.fi", true),
            (SHOP_URL, true),
            ("https://www.k-ruoka.fi/kauppa?x=1", true),
            ("https://www.k-ruoka.fi/kauppa#section", true),
            ("https://www.k-ruoka.fi.example.net/kauppa", false),
            ("https://www.k-ruoka.film/", false),
            ("https://www.k-ruoka.fi:9222/", false),
            ("https://www.k-ruoka.fi@evil.example/kauppa", false),
            (
                "https://login.kesko.fi/?redirect=https://www.k-ruoka.fi",
                false,
            ),
            ("http://www.k-ruoka.fi", false),
        ];
        for (url, expected) in cases {
            assert_eq!(on_shop_origin(url), *expected, "url: {url}");
        }
    }

    /// A page with text on some other origin, such as a redirect away from the shop,
    /// has not arrived.
    #[test]
    fn a_page_on_another_origin_is_not_ready() {
        assert_eq!(
            clearance_step("https://example.com", Some("Welcome"), false, false),
            ClearanceStep::KeepWaiting
        );
        assert_eq!(
            clearance_step(SHOP_ORIGIN, Some("   "), false, false),
            ClearanceStep::KeepWaiting
        );
    }
}
