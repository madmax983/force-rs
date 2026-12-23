//! Regression: a request against a retired API version (HTTP 410 GONE)
//! surfaces as the typed `HttpError::ApiVersionRetired`, not a generic
//! status error, and is never retried.
//!
//! Salesforce retires API versions on a fixed schedule (v31.0-v40.0 are
//! unsupported from Summer '27). Callers pinned to an old version need a
//! clear, matchable error. See ADR-035 follow-ups and docs/ROADMAP.md item 1.

#![allow(clippy::unwrap_used)]
#![allow(clippy::expect_used)]

use force::api::RestOperation;
use force::auth::ClientCredentials;
use force::client::builder;
use force::config::ClientConfig;
use force::error::{ForceError, HttpError};
use force::types::ApiVersion;
use serde_json::json;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const GONE_BODY: &str =
    r#"[{"errorCode":"GONE","message":"The requested API version is no longer supported"}]"#;

async fn server_with_token() -> MockServer {
    let s = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path_regex("/services/oauth2/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "tok",
            "instance_url": s.uri(),
            "token_type": "Bearer",
            "issued_at": "1",
            "signature": "s"
        })))
        .mount(&s)
        .await;
    s
}

fn config_with_version(version: &str) -> ClientConfig {
    ClientConfig {
        api_version: version.parse().expect("valid API version"),
        max_retries: 3,
        ..ClientConfig::default()
    }
}

#[tokio::test]
async fn rest_query_on_retired_version_returns_typed_error_without_retry() {
    let s = server_with_token().await;
    Mock::given(method("GET"))
        .and(path("/services/data/v31.0/query"))
        .respond_with(ResponseTemplate::new(410).set_body_string(GONE_BODY))
        .expect(1)
        .mount(&s)
        .await;

    let auth = ClientCredentials::new("id", "sec", format!("{}/services/oauth2/token", s.uri()));
    let client = builder()
        .config(config_with_version("v31.0"))
        .authenticate(auth)
        .build()
        .await
        .unwrap();

    let err = client
        .rest()
        .query::<serde_json::Value>("SELECT Id FROM Account")
        .await
        .unwrap_err();

    assert!(err.is_api_version_retired(), "got {err:?}");
    match &err {
        ForceError::Http(HttpError::ApiVersionRetired {
            api_version,
            message,
        }) => {
            assert_eq!(*api_version, ApiVersion::new(31));
            assert!(message.contains("[GONE]"), "{message}");
        }
        other => panic!("expected ApiVersionRetired, got {other:?}"),
    }
    let shown = err.to_string();
    assert!(shown.contains("v31.0 is retired"), "{shown}");
    assert!(
        shown.contains(&ApiVersion::DEFAULT.to_string()),
        "message should name a safe version: {shown}"
    );
    // `.expect(1)` on the mock verifies no retry happened when `s` drops.
}

#[tokio::test]
async fn gone_at_supported_version_stays_status_error() {
    // At a supported version, 410 means a retired or removed resource.
    let s = server_with_token().await;
    Mock::given(method("GET"))
        .and(path_regex("/services/data/v68.0/query"))
        .respond_with(ResponseTemplate::new(410).set_body_string(GONE_BODY))
        .mount(&s)
        .await;

    let auth = ClientCredentials::new("id", "sec", format!("{}/services/oauth2/token", s.uri()));
    let client = builder().authenticate(auth).build().await.unwrap();
    let err = client
        .rest()
        .query::<serde_json::Value>("SELECT Id FROM Account")
        .await
        .unwrap_err();
    assert!(!err.is_api_version_retired());
    assert!(matches!(
        err,
        ForceError::Http(HttpError::StatusError {
            status_code: 410,
            ..
        })
    ));
}

#[tokio::test]
async fn non_410_errors_keep_status_error() {
    let s = server_with_token().await;
    Mock::given(method("GET"))
        .and(path("/services/data/v31.0/query"))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(
                json!([{"errorCode":"MALFORMED_QUERY","message":"unexpected token"}]),
            ),
        )
        .mount(&s)
        .await;

    let auth = ClientCredentials::new("id", "sec", format!("{}/services/oauth2/token", s.uri()));
    let client = builder()
        .config(config_with_version("v31.0"))
        .authenticate(auth)
        .build()
        .await
        .unwrap();

    let err = client
        .rest()
        .query::<serde_json::Value>("SELECT Id FORM Account")
        .await
        .unwrap_err();
    assert!(!err.is_api_version_retired());
    assert!(matches!(
        err,
        ForceError::Http(HttpError::StatusError {
            status_code: 400,
            ..
        })
    ));
}

#[cfg(feature = "soap")]
#[tokio::test]
async fn soap_call_on_retired_version_returns_typed_error() {
    let s = server_with_token().await;
    Mock::given(method("POST"))
        .and(path("/services/Soap/u/30.0"))
        .respond_with(ResponseTemplate::new(410).set_body_string("Gone"))
        .expect(1)
        .mount(&s)
        .await;

    let auth = ClientCredentials::new("id", "sec", format!("{}/services/oauth2/token", s.uri()));
    let client = builder()
        .config(config_with_version("v30.0"))
        .authenticate(auth)
        .build()
        .await
        .unwrap();

    let err = client.soap().get_server_timestamp().await.unwrap_err();
    match &err {
        ForceError::Http(HttpError::ApiVersionRetired { api_version, .. }) => {
            assert_eq!(*api_version, ApiVersion::new(30));
        }
        other => panic!("expected ApiVersionRetired, got {other:?}"),
    }
}
