//! The in-page `fetch()` and what its raw response means.

use anyhow::{Context, Result};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::{Page, error::CdpError};
use serde::Deserialize;

use super::ApiError;
use super::cloudflare::cloudflare_marker;

/// A raw `/kr-api/` response, before classification.
#[derive(Debug, Deserialize)]
pub(super) struct RawResponse {
    status: u16,
    pub(super) build: Option<String>,
    #[serde(rename = "cfMitigated")]
    cf_mitigated: Option<String>,
    #[serde(rename = "contentType")]
    content_type: Option<String>,
    body: String,
}

/// Shape of K-Ruoka's own error bodies, e.g.
/// `{"error":{"message":"Client version is too old - reload"}}`.
#[derive(Debug, Deserialize)]
pub(super) struct ApiErrorBody {
    error: ApiErrorInner,
}

#[derive(Debug, Deserialize)]
pub(super) struct ApiErrorInner {
    message: String,
}

/// Turn a raw response into either a parsed body or a typed failure.
///
/// The discriminator, established empirically: Cloudflare answers with
/// a `cf-mitigated` header or an HTML body, while the application answers with
/// JSON even when it is refusing. A 403 with a JSON body is the app; a 409 with a
/// JSON body is the app; an HTML body is not.
pub(super) fn classify(raw: RawResponse) -> Result<serde_json::Value, ApiError> {
    // Product descriptions can contain challenge markers as plain text.
    if (200..300).contains(&raw.status) && raw.cf_mitigated.is_none() {
        return serde_json::from_str(&raw.body)
            .context("K-Ruoka returned a success status with a body that is not JSON")
            .map_err(ApiError::Other);
    }

    let looks_html = raw
        .content_type
        .as_deref()
        .is_some_and(|c| c.contains("text/html"))
        || raw.body.trim_start().starts_with('<');

    // "HTML body" alone is too loose a test: K-Ruoka serves an ordinary HTML 404
    // for an unknown /kr-api/ path, and calling that a block would send us into a
    // pointless browser relaunch. Require an actual Cloudflare fingerprint --
    // either the header, a known challenge marker, or one of the statuses
    // Cloudflare itself serves.
    let challenge_marker = cloudflare_marker(&raw.body).is_some();
    // Statuses where an *unmarked* HTML body is most likely an edge block and where
    // relaunching is actually the right remedy. 429 is deliberately excluded: a
    // relaunch does not fix rate limiting, and retrying straight away makes it
    // worse, so that should surface as a plain API error instead.
    let cf_status = matches!(raw.status, 403 | 503);

    if raw.cf_mitigated.is_some() || challenge_marker || (looks_html && cf_status) {
        let mitigated = raw
            .cf_mitigated
            .as_deref()
            .map(|m| format!(", cf-mitigated: {m}"))
            .unwrap_or_default();
        return Err(ApiError::Cloudflare {
            detail: format!("API response, status {}{mitigated}", raw.status),
        });
    }

    let message = serde_json::from_str::<ApiErrorBody>(&raw.body)
        .ok()
        .map(|b| b.error.message);

    // Both of these are "<something> - reload" messages with near-identical shape
    // and completely different meanings, so match on them before falling back to
    // the status code.
    if let Some(msg) = &message {
        if msg.contains("Client version is too old") {
            return Err(ApiError::StaleBuild { wanted: raw.build });
        }
        if msg.contains("Token renewal error") {
            return Err(ApiError::AuthExpired);
        }
    }
    if raw.status == 401 {
        return Err(ApiError::AuthExpired);
    }
    Err(ApiError::Api {
        status: raw.status,
        message: message.unwrap_or_else(|| raw.body.chars().take(300).collect()),
    })
}

/// Build the in-page `fetch` call.
///
/// Doing the request inside the page rather than from Rust is what makes it
/// same-origin, so the browser attaches the session and Cloudflare cookies itself
/// and we never handle them by hand.
pub(super) fn fetch_script(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    build: Option<&str>,
) -> String {
    let body_js = match body {
        Some(b) => format!("JSON.stringify({b})"),
        None => "undefined".to_string(),
    };
    format!(
        r"(async () => {{
             const headers = {{ 'Accept': 'application/json' }};
             const build = {build};
             if (build) headers['X-K-Build-Number'] = build;
             const body = {body_js};
             if (body !== undefined) headers['Content-Type'] = 'application/json';
             const r = await fetch({path}, {{
               method: {method},
               headers,
               body,
               credentials: 'include',
             }});
             return {{
               status: r.status,
               build: r.headers.get('k-ruoka-build'),
               cfMitigated: r.headers.get('cf-mitigated'),
               contentType: r.headers.get('content-type'),
               body: await r.text(),
             }};
           }})()",
        build = serde_json::json!(build),
        path = serde_json::json!(path),
        method = serde_json::json!(method),
    )
}

/// `Ws`/`ChannelSendError`/`Io` are what a Chrome that has stopped existing produces, and
/// relaunching is the fix. `JavascriptException` and friends stay `Other`: a page bug must
/// not trigger relaunches.
pub(super) fn cdp_error_to_api_error(what: &str, e: CdpError) -> ApiError {
    match e {
        CdpError::Timeout => ApiError::Other(anyhow::anyhow!("{what} timed out")),
        CdpError::Ws(_) | CdpError::ChannelSendError(_) | CdpError::Io(_) => {
            ApiError::BrowserGone {
                detail: format!("{what}: {e}"),
            }
        }
        other => ApiError::Other(anyhow::anyhow!("{what}: {other}")),
    }
}

pub(crate) async fn evaluate(page: &Page, expr: &str) -> Result<serde_json::Value, ApiError> {
    let params = EvaluateParams::builder()
        .expression(expr)
        .await_promise(true)
        .return_by_value(true)
        .build()
        .map_err(|e| ApiError::Other(anyhow::anyhow!("building EvaluateParams: {e}")))?;
    let result = page
        .evaluate(params)
        .await
        .map_err(|e| cdp_error_to_api_error("page evaluation", e))?;
    Ok(result.value().cloned().unwrap_or(serde_json::Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(status: u16, body: &str, ct: &str, cf: Option<&str>) -> RawResponse {
        RawResponse {
            status,
            build: Some("31844".into()),
            cf_mitigated: cf.map(str::to_string),
            content_type: Some(ct.into()),
            body: body.into(),
        }
    }

    const JSON: &str = "application/json; charset=utf-8";

    #[test]
    fn success_returns_parsed_body() {
        let v = classify(raw(200, r#"{"id":"abc"}"#, JSON, None)).unwrap();
        assert_eq!(v["id"], "abc");
    }

    #[test]
    fn mitigation_header_takes_priority_over_success() {
        assert!(matches!(
            classify(raw(200, "{}", JSON, Some("challenge"))),
            Err(ApiError::Cloudflare { .. })
        ));
    }

    #[test]
    fn malformed_success_is_a_decode_error() {
        assert!(matches!(
            classify(raw(200, "<html>", "text/html", None)),
            Err(ApiError::Other(_))
        ));
    }

    #[test]
    fn stale_build_is_recoverable_and_carries_the_wanted_value() {
        let body = r#"{"error":{"message":"Client version is too old - reload"}}"#;
        match classify(raw(409, body, JSON, None)) {
            Err(ApiError::StaleBuild { wanted }) => assert_eq!(wanted.as_deref(), Some("31844")),
            other => panic!("expected StaleBuild, got {other:?}"),
        }
    }

    /// The two "- reload" messages look alike and mean opposite things: one is a
    /// retry, the other must never retry or touch the profile.
    #[test]
    fn token_renewal_is_auth_expiry_not_a_stale_build() {
        let body = r#"{"error":{"message":"Token renewal error - reload"}}"#;
        assert!(matches!(
            classify(raw(409, body, JSON, None)),
            Err(ApiError::AuthExpired)
        ));
        assert!(matches!(
            classify(raw(401, "{}", JSON, None)),
            Err(ApiError::AuthExpired)
        ));
    }

    #[test]
    fn html_body_or_cf_header_is_a_cloudflare_block() {
        let html = "<!DOCTYPE html><title>Just a moment...</title>";
        assert!(matches!(
            classify(raw(403, html, "text/html", None)),
            Err(ApiError::Cloudflare { .. })
        ));
        // The `cf-mitigated` header alone is enough, even with a JSON body.
        match classify(raw(403, "{}", JSON, Some("challenge"))) {
            Err(ApiError::Cloudflare { detail }) => {
                assert!(detail.contains("cf-mitigated: challenge"), "{detail}");
            }
            other => panic!("expected Cloudflare, got {other:?}"),
        }
    }

    /// Relaunching does not fix rate limiting, and retrying immediately makes it
    /// worse, so a 429 must not take the Cloudflare branch.
    #[test]
    fn html_429_is_not_treated_as_a_relaunchable_block() {
        let html = "<html><body>Too many requests</body></html>";
        assert!(matches!(
            classify(raw(429, html, "text/html", None)),
            Err(ApiError::Api { status: 429, .. })
        ));
    }

    /// Anonymous calls to auth-only endpoints (`/kr-api/user/...`, `/kr-api/cards/getAll`,
    /// `/kr-api/v2/shoppinghistory`) were all observed returning 401 live, and all
    /// classified here -- so this branch is verified, not merely written.
    #[test]
    fn bare_401_is_auth_expiry() {
        assert!(matches!(
            classify(raw(401, "", "application/json", None)),
            Err(ApiError::AuthExpired)
        ));
    }

    /// A successful basket embeds a multi-KB `productDetails` blob of marketing and
    /// category text per item. A challenge marker turning up in that free text must
    /// not turn a good 200 into a bogus block and a pointless browser relaunch.
    #[test]
    fn a_2xx_whose_body_mentions_a_challenge_marker_is_not_a_block() {
        let body = r#"{"id":"b1","items":[{"id":"1","name":{"finnish":"Just a moment"}}]}"#;
        let v = classify(raw(200, body, JSON, None)).expect("a 200 must stay a success");
        assert_eq!(v["id"], "b1");
    }

    /// Observed live: an unknown `/kr-api/` path returns an ordinary HTML 404.
    /// Treating that as a block would trigger a useless browser relaunch.
    #[test]
    fn html_404_is_not_a_cloudflare_block() {
        let html = "<!DOCTYPE html><html><body>Not found</body></html>";
        assert!(matches!(
            classify(raw(404, html, "text/html", None)),
            Err(ApiError::Api { status: 404, .. })
        ));
    }

    /// A JSON 4xx is the application refusing, and must not trigger a relaunch.
    #[test]
    fn json_error_is_an_api_error_not_a_block() {
        let body = r#"{"error":{"message":"Basket not found"}}"#;
        match classify(raw(404, body, JSON, None)) {
            Err(ApiError::Api { status, message }) => {
                assert_eq!(status, 404);
                assert_eq!(message, "Basket not found");
            }
            other => panic!("expected Api, got {other:?}"),
        }
    }

    /// A killed Chrome must reach the retryable variant, not the catch-all.
    #[test]
    fn a_dead_transport_is_reported_as_browser_gone() {
        let io_err = CdpError::Io(std::io::Error::other("connection reset"));
        assert!(matches!(
            cdp_error_to_api_error("page evaluation", io_err),
            ApiError::BrowserGone { .. }
        ));
    }

    /// The literal `oneshot canceled` a user sees when Chrome dies mid-call.
    #[tokio::test]
    async fn a_canceled_response_channel_is_reported_as_browser_gone() {
        let (tx, rx) = futures::channel::oneshot::channel::<()>();
        drop(tx);
        let canceled = rx.await.unwrap_err();
        let e = CdpError::ChannelSendError(chromiumoxide::error::ChannelError::Canceled(canceled));
        assert!(matches!(
            cdp_error_to_api_error("page evaluation", e),
            ApiError::BrowserGone { .. }
        ));
    }

    /// A script bug must surface, not become an infinite relaunch loop.
    #[test]
    fn a_non_transport_cdp_error_stays_the_opaque_other() {
        assert!(matches!(
            cdp_error_to_api_error("page evaluation", CdpError::NotFound),
            ApiError::Other(_)
        ));
        assert!(matches!(
            cdp_error_to_api_error("page evaluation", CdpError::Timeout),
            ApiError::Other(_)
        ));
    }

    #[test]
    fn fetch_script_escapes_its_inputs() {
        let s = fetch_script("POST", "/kr-api/basket/active", None, Some("31844"));
        assert!(s.contains(r#"const build = "31844""#));
        assert!(s.contains(r#"fetch("/kr-api/basket/active""#));
        assert!(s.contains("const body = undefined"));
    }

    /// The body is interpolated into JS source too, and `item_id` reaches it from
    /// caller-supplied input. A quote or backslash must not be able to break out of
    /// the string and become code.
    #[test]
    fn fetch_script_escapes_the_body() {
        let hostile = r#"a"); alert('x'); //\"#;
        let body = serde_json::json!([{ "type": "REMOVE-ITEM", "itemId": hostile }]);
        let s = fetch_script("PATCH", "/kr-api/basket/by-id/1", Some(&body), None);

        // The dangerous characters survive only in escaped form.
        assert!(
            !s.contains(r#"itemId":"a");"#),
            "raw injection present:\n{s}"
        );
        assert!(
            s.contains(r#"\"); alert('x'); //\\"#),
            "not escaped as expected:\n{s}"
        );

        // And the escaped form round-trips back to the original through JSON.
        let line = s
            .lines()
            .find(|l| l.contains("JSON.stringify("))
            .expect("the body line");
        let json = line
            .trim()
            .trim_start_matches("const body = JSON.stringify(")
            .trim_end_matches(';')
            .trim_end_matches(')');
        let parsed: serde_json::Value = serde_json::from_str(json).expect("valid JSON literal");
        assert_eq!(parsed[0]["itemId"], hostile);
    }

    /// Either sign of HTML is enough on a status Cloudflare serves: a header without a
    /// `<` body, or a `<` body under some other content type.
    #[test]
    fn either_html_signal_counts_on_a_cloudflare_status() {
        for response in [
            raw(503, "Service unavailable", "text/html", None),
            raw(
                403,
                "<html><body>Forbidden</body></html>",
                "text/plain",
                None,
            ),
        ] {
            assert!(matches!(
                classify(response),
                Err(ApiError::Cloudflare { .. })
            ));
        }
    }

    /// A challenge marker in a failed response is a block whatever the status or type.
    #[test]
    fn a_challenge_marker_alone_marks_a_failure_as_a_block() {
        assert!(matches!(
            classify(raw(
                502,
                "see cdn-cgi/challenge-platform",
                "text/plain",
                None
            )),
            Err(ApiError::Cloudflare { .. })
        ));
    }
}
