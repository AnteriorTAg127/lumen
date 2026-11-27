use std::time::{Duration, SystemTime};

use lumen_core::error::FailureKind;
use lumen_llm::util::{classify_http_failure, classify_reqwest_error, classify_stream_error_text};

#[test]
fn http_failures_follow_governance_rules() {
    use FailureKind::*;
    for (status, kind, retry, switch, exclude) in [
        (429, RateLimit, true, true, false),
        (500, ServerError, true, true, false),
        (529, ServerError, true, true, false),
        (408, Timeout, true, true, false),
        (401, Auth, false, true, true),
        (403, Auth, false, true, true),
        (402, Payment, false, true, true),
        (400, BadRequest, false, false, false),
        (422, BadRequest, false, false, false),
        (404, NotFound, false, false, false),
        (409, Unknown, false, false, false),
    ] {
        let failure = classify_http_failure(status, None, "", "prov_x", "model_x");
        assert_eq!(failure.status, Some(status));
        assert_eq!(failure.kind, kind);
        assert_eq!(failure.provider, "prov_x");
        assert_eq!(failure.model, "model_x");
        assert_eq!(failure.retryable, retry);
        assert_eq!(failure.switchable, switch);
        assert_eq!(failure.same_provider_excluded, exclude);
        assert_eq!(failure.counts_for_breaker, retry);
    }
    let body = r#"{"error":{"code":"insufficient_quota"}}"#;
    let failure = classify_http_failure(429, None, body, "prov", "model");
    assert_eq!(failure.kind, Payment);
    assert!(!failure.retryable && failure.switchable && failure.same_provider_excluded);
    assert!(!failure.counts_for_breaker);
}

#[test]
fn retry_after_accepts_seconds_and_http_dates() {
    let delay = |value| classify_http_failure(429, Some(value), "", "p", "m").retry_after_ms;
    assert_eq!(delay("3"), Some(3000));
    assert_eq!(delay("-5"), None);
    assert_eq!(delay("Wed, 21 Oct 2015 07:28:00 GMT"), Some(0));
    let future = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(60));
    assert!((57_000..=60_000).contains(&delay(&future).unwrap()));
}

#[test]
fn stream_payloads_use_explicit_error_classes() {
    use FailureKind::*;
    for (data, kind) in [
        (
            r#"{"type":"error","error":{"type":"rate_limit_error"}}"#,
            RateLimit,
        ),
        (r#"{"error":{"type":"overloaded_error"}}"#, ServerError),
        (r#"{"error":{"status":"UNAVAILABLE"}}"#, ServerError),
        (r#"{"error":{"status":"INTERNAL"}}"#, ServerError),
        (r#"{"error":{"status":"RESOURCE_EXHAUSTED"}}"#, RateLimit),
        (
            r#"{"error":{"status":"RESOURCE_EXHAUSTED","message":"billing disabled"}}"#,
            Payment,
        ),
        (r#"{"type":"error"}"#, Unknown),
    ] {
        let failure = classify_stream_error_text(data, "p", "m").unwrap();
        assert_eq!(failure.kind, kind);
        assert_eq!(failure.status, None);
    }
    assert!(classify_stream_error_text(r#"{"error":null,"choices":[]}"#, "p", "m").is_none());
}

#[test]
fn diagnostics_are_utf8_safe_and_not_serialized() {
    let long_body = "错".repeat(3000);
    let failure = classify_http_failure(500, None, &long_body, "p", "m");
    assert!(failure.message.chars().count() <= 512);
    assert!(failure.raw.as_ref().unwrap().len() <= 8192);
    assert!(serde_json::to_value(failure).unwrap().get("raw").is_none());
}

#[tokio::test]
async fn classifies_bad_addresses_and_connection_refusals() {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let err = client.get("not a URL").send().await.unwrap_err();
    let failure = classify_reqwest_error(&err, "p", "m");
    assert_eq!(failure.kind, FailureKind::BadRequest);
    assert!(!failure.retryable);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let err = client
        .get(format!("http://{addr}"))
        .send()
        .await
        .unwrap_err();
    let failure = classify_reqwest_error(&err, "p", "m");
    assert_eq!(failure.kind, FailureKind::Network);
    assert!(failure.retryable && failure.switchable && failure.counts_for_breaker);
}
