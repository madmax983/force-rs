//! HTTP error parsing and conversion.

use crate::error::HttpError;
use futures::StreamExt;
use reqwest::Response;

/// Parses Salesforce API error from response body.
///
/// Salesforce error responses typically have this format:
/// ```json
/// [
///   {
///     "errorCode": "INVALID_FIELD",
///     "message": "Field does not exist",
///     "fields": ["InvalidField"]
///   }
/// ]
/// ```
#[derive(serde::Deserialize)]
struct SalesforceError {
    #[serde(rename = "errorCode")]
    error_code: Option<String>,
    message: String,
    #[serde(default)]
    fields: Vec<String>,
}

/// Parses Salesforce API error from response body or returns generic error.
pub fn parse_api_error(status_code: u16, body: &str) -> HttpError {
    // Try to parse as Salesforce error array
    if let Ok(errors) = serde_json::from_str::<Vec<SalesforceError>>(body) {
        if let Some(first_error) = errors.first() {
            let code = first_error.error_code.as_deref().unwrap_or("UNKNOWN");

            // ⚡ Bolt: Pre-allocate a single buffer to avoid multiple heap allocations
            // from intermediate strings and `.join(", ")`.
            // 🔒 Warden: Use saturating math to prevent integer overflow DOS vectors on malformed payloads.
            let mut cap = code
                .len()
                .saturating_add(first_error.message.len())
                .saturating_add(4); // "[{}] "
            if !first_error.fields.is_empty() {
                let fields_len_sum: usize = first_error
                    .fields
                    .iter()
                    .map(|f| f.len())
                    .fold(0, |acc, len| acc.saturating_add(len));
                cap = cap.saturating_add(11).saturating_add(fields_len_sum); // " (fields: )" + field lengths
                if first_error.fields.len() > 1 {
                    cap = cap.saturating_add(
                        first_error.fields.len().saturating_sub(1).saturating_mul(2),
                    ); // ", " separators
                }
            }

            let mut message = String::with_capacity(cap);
            message.push('[');
            message.push_str(code);
            message.push_str("] ");
            message.push_str(&first_error.message);

            if !first_error.fields.is_empty() {
                message.push_str(" (fields: ");
                let mut first = true;
                for field in &first_error.fields {
                    if !first {
                        message.push_str(", ");
                    }
                    first = false;
                    message.push_str(field);
                }
                message.push(')');
            }

            return HttpError::StatusError {
                status_code,
                message,
            };
        }
    }

    // Fallback to generic status error
    HttpError::StatusError {
        status_code,
        message: body.to_string(),
    }
}

/// Builds the typed error for a non-success HTTP status of a request to `url`.
///
/// A `410 GONE` for a URL whose API version is below
/// [`ApiVersion::MIN_SUPPORTED`](crate::types::ApiVersion::MIN_SUPPORTED)
/// becomes [`HttpError::ApiVersionRetired`]: Salesforce answers every request
/// against a retired version with 410, and every version Salesforce has
/// retired or scheduled for retirement is below that floor. A 410 at a
/// supported version means a retired or removed *resource*, so it stays a
/// [`HttpError::StatusError`] (with a display hint), as does every other status.
pub fn status_error_for_url(status_code: u16, message: String, url: &str) -> HttpError {
    if status_code == 410 {
        if let Some(api_version) = api_version_from_url(url).filter(|v| !v.is_supported()) {
            return HttpError::ApiVersionRetired {
                api_version,
                message,
            };
        }
    }
    HttpError::StatusError {
        status_code,
        message,
    }
}

/// Extracts the Salesforce API version from a request URL.
///
/// Recognises the versioned prefixes this crate calls:
/// `/services/data/vNN.0/...` (REST, Tooling, UI, GraphQL, Analytics, ...)
/// and `/services/Soap/{u,c,m,T}/NN.0` (SOAP). Only the segment directly after
/// the prefix counts, so record names or external IDs later in the path
/// never change the result. Returns `None` for any other URL.
pub fn api_version_from_url(url: &str) -> Option<crate::types::ApiVersion> {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let mut segments = path.split('/');
    while let Some(segment) = segments.next() {
        if segment != "services" {
            continue;
        }
        return match segments.next()? {
            "data" => segments.next()?.parse().ok(),
            "Soap" => {
                let _endpoint_kind = segments.next()?;
                let raw = segments.next()?;
                // SOAP URLs carry `NN.0` without the `v` prefix.
                if raw.starts_with('v') {
                    return None;
                }
                format!("v{raw}").parse().ok()
            }
            _ => None,
        };
    }
    None
}

/// Upper bound on the capacity `read_capped_body_bytes` will eagerly
/// pre-allocate from a response's declared `Content-Length`, regardless of
/// how large that header claims to be. `Content-Length` is attacker-
/// controlled (a malicious or misbehaving server can declare a value at or
/// above `limit_bytes` and then send little or nothing), so trusting it
/// without a ceiling would let a single response eagerly reserve up to the
/// full `limit_bytes` before a byte of data has actually arrived -- a
/// bigger DoS-amplification surface than the fixed 4096-byte guess this
/// replaced. 1 MiB is large enough to remove most of the doubling
/// reallocations for realistic multi-MB payloads while bounding the
/// eager-allocation-per-pending-request cost to a fixed, modest amount.
const MAX_EAGER_PREALLOC_BYTES: usize = 1024 * 1024;

/// Reads the body of an HTTP response as bytes up to a specified limit.
/// This prevents memory exhaustion (DoS) attacks from maliciously large error responses.
///
/// It strictly caps the internal allocation and reads chunk by chunk.
///
/// # Errors
///
/// Returns an error if the body is over the limit, or if the connection breaks
/// before all of it arrives.
pub async fn read_capped_body_bytes(
    response: Response,
    limit_bytes: usize,
) -> Result<Vec<u8>, HttpError> {
    // ⚡ Bolt: Pre-allocate using the response's declared Content-Length when
    // present, capped at both `limit_bytes` and `MAX_EAGER_PREALLOC_BYTES`,
    // instead of a fixed 4096-byte guess. A fixed small guess forces
    // `Vec::extend_from_slice` to repeatedly double-and-copy its way up to
    // the real size on any response larger than a few KB, which is wasted
    // memcpy/malloc traffic for large payloads (bulk/report/describe
    // responses routinely run into the MBs); the extra `MAX_EAGER_PREALLOC_BYTES`
    // cap keeps that improvement from becoming a bigger DoS surface than the
    // guess it replaced (see its doc comment).
    let init_cap = response.content_length().map_or_else(
        || std::cmp::min(limit_bytes, 4096),
        |len| {
            std::cmp::min(
                std::cmp::min(limit_bytes, MAX_EAGER_PREALLOC_BYTES),
                usize::try_from(len).unwrap_or(limit_bytes),
            )
        },
    );
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::with_capacity(init_cap);

    while let Some(chunk) = stream.next().await {
        // What arrived before the connection broke can look complete, as CSV does.
        let chunk_bytes = chunk?;
        // Check remaining capacity before extending
        let remaining = limit_bytes.saturating_sub(bytes.len());

        if remaining == 0 {
            return Err(HttpError::PayloadTooLarge { limit_bytes });
        }

        if chunk_bytes.len() > remaining {
            // Return payload too large if we read more than the limit
            return Err(HttpError::PayloadTooLarge { limit_bytes });
        }
        bytes.extend_from_slice(&chunk_bytes);
    }

    Ok(bytes)
}

/// Backward-compatible alias for callers that need raw capped bytes.
pub async fn read_capped_bytes(
    response: Response,
    limit_bytes: usize,
) -> Result<Vec<u8>, HttpError> {
    read_capped_body_bytes(response, limit_bytes).await
}

/// Reads the body of an HTTP response as UTF-8 up to a specified byte limit.
///
/// Reads the body of an HTTP response up to a specified byte limit.
/// This prevents memory exhaustion (DoS) attacks from maliciously large error responses.
///
/// It strictly caps the internal allocation and reads chunk by chunk.
pub async fn read_capped_body(response: Response, limit_bytes: usize) -> Result<String, HttpError> {
    let bytes = read_capped_bytes(response, limit_bytes).await?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Helper function to convert an error response from `reqwest::Response` to `ForceError`.
pub async fn response_to_force_error(
    response: Response,
    fallback_message: &str,
) -> crate::error::ForceError {
    let status_code = response.status().as_u16();
    let url = response.url().to_string();

    let body = match read_capped_body(response, 1024 * 1024).await {
        Ok(body) => body,
        // The status says more than the broken connection does.
        Err(HttpError::RequestFailed(_)) => String::new(),
        Err(e) => return crate::error::ForceError::Http(e),
    };

    let payload = if body.trim().is_empty() {
        fallback_message.to_string()
    } else {
        body
    };
    match parse_api_error(status_code, &payload) {
        HttpError::StatusError {
            status_code,
            message,
        } => status_error_for_url(status_code, message, &url).into(),
        other => other.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_api_error_with_salesforce_format() {
        let body =
            r#"[{"errorCode":"INVALID_FIELD","message":"Field does not exist","fields":["Name"]}]"#;
        let error = parse_api_error(400, body);

        if let HttpError::StatusError {
            status_code,
            message,
        } = error
        {
            assert_eq!(status_code, 400);
            assert_eq!(
                message,
                "[INVALID_FIELD] Field does not exist (fields: Name)"
            );
        } else {
            panic!("Expected StatusError");
        }
    }

    #[test]
    fn test_parse_api_error_fallback() {
        let body = "Some error text";
        let error = parse_api_error(500, body);

        if let HttpError::StatusError {
            status_code,
            message,
        } = error
        {
            assert_eq!(status_code, 500);
            assert_eq!(message, "Some error text");
        } else {
            panic!("Expected StatusError");
        }
    }

    #[test]
    fn test_parse_api_error_object() {
        // Sometimes Salesforce returns a single object instead of an array
        // Though not standard, we should verify it gracefully falls back
        let body = r#"{"errorCode":"INVALID_FIELD","message":"Field does not exist"}"#;
        let error = parse_api_error(400, body);

        if let HttpError::StatusError {
            status_code,
            message,
        } = error
        {
            assert_eq!(status_code, 400);
            // It should fall back to the raw JSON string
            assert_eq!(message, body);
        } else {
            panic!("Expected StatusError");
        }
    }

    #[test]
    fn test_parse_api_error_malformed() {
        let body = "{malformed_json}";
        let error = parse_api_error(500, body);

        if let HttpError::StatusError {
            status_code,
            message,
        } = error
        {
            assert_eq!(status_code, 500);
            assert_eq!(message, body);
        } else {
            panic!("Expected StatusError");
        }
    }

    #[test]
    fn test_parse_api_error_empty() {
        let body = "";
        let error = parse_api_error(500, body);

        if let HttpError::StatusError {
            status_code,
            message,
        } = error
        {
            assert_eq!(status_code, 500);
            assert_eq!(message, "");
        } else {
            panic!("Expected StatusError");
        }
    }

    #[test]
    fn test_parse_api_error_without_error_code() {
        let body = r#"[{"message":"Field does not exist","fields":["Name"]}]"#;
        let error = parse_api_error(400, body);

        if let HttpError::StatusError {
            status_code,
            message,
        } = error
        {
            assert_eq!(status_code, 400);
            assert_eq!(message, "[UNKNOWN] Field does not exist (fields: Name)");
        } else {
            panic!("Expected StatusError");
        }
    }
    #[test]
    fn test_parse_api_error_joins_multiple_fields_with_commas() {
        let body = r#"[{"errorCode":"REQUIRED_FIELD_MISSING","message":"Required fields are missing","fields":["Name","Industry","Phone"]}]"#;
        let HttpError::StatusError {
            status_code,
            message,
        } = parse_api_error(400, body)
        else {
            panic!("Expected StatusError");
        };
        assert_eq!(status_code, 400);
        assert_eq!(
            message,
            "[REQUIRED_FIELD_MISSING] Required fields are missing (fields: Name, Industry, Phone)"
        );
    }

    #[test]
    fn test_parse_api_error_without_fields_omits_suffix() {
        let body = r#"[{"errorCode":"NOT_FOUND","message":"The requested resource does not exist","fields":[]}]"#;
        let HttpError::StatusError { message, .. } = parse_api_error(404, body) else {
            panic!("Expected StatusError");
        };
        assert_eq!(message, "[NOT_FOUND] The requested resource does not exist");
    }

    #[test]
    fn test_parse_api_error_uses_only_first_error() {
        let body =
            r#"[{"errorCode":"FIRST","message":"one"},{"errorCode":"SECOND","message":"two"}]"#;
        let HttpError::StatusError { message, .. } = parse_api_error(400, body) else {
            panic!("Expected StatusError");
        };
        assert_eq!(message, "[FIRST] one");
    }

    #[test]
    fn test_parse_api_error_empty_array_falls_back_to_body() {
        let HttpError::StatusError {
            status_code,
            message,
        } = parse_api_error(502, "[]")
        else {
            panic!("Expected StatusError");
        };
        assert_eq!(status_code, 502);
        assert_eq!(message, "[]");
    }

    #[test]
    fn test_parse_api_error_array_without_message_falls_back_to_body() {
        // `message` is required, so an entry without it is not a Salesforce error.
        let body = r#"[{"errorCode":"X"}]"#;
        let HttpError::StatusError { message, .. } = parse_api_error(400, body) else {
            panic!("Expected StatusError");
        };
        assert_eq!(message, body);
    }

    // ── HTTP 410: retired API version ────────────────────────────────

    #[test]
    fn test_api_version_from_url_rest_path() {
        let v = api_version_from_url("https://na1.salesforce.com/services/data/v31.0/query?q=x");
        assert_eq!(v, Some(crate::types::ApiVersion::new(31)));
    }

    #[test]
    fn test_api_version_from_url_tooling_and_analytics_paths() {
        assert_eq!(
            api_version_from_url("https://x.my.salesforce.com/services/data/v40.0/tooling/query"),
            Some(crate::types::ApiVersion::new(40))
        );
        assert_eq!(
            api_version_from_url(
                "https://x.my.salesforce.com/services/data/v35.0/analytics/reports/00O"
            ),
            Some(crate::types::ApiVersion::new(35))
        );
    }

    #[test]
    fn test_api_version_from_url_soap_path() {
        assert_eq!(
            api_version_from_url("https://x.my.salesforce.com/services/Soap/u/30.0"),
            Some(crate::types::ApiVersion::new(30))
        );
        assert_eq!(
            api_version_from_url("https://x.my.salesforce.com/services/Soap/u/30.0/00Dxx"),
            Some(crate::types::ApiVersion::new(30))
        );
    }

    #[test]
    fn test_api_version_from_url_without_version() {
        assert_eq!(
            api_version_from_url("https://x.my.salesforce.com/services/apexrest/Foo/v2"),
            None
        );
        assert_eq!(
            api_version_from_url("https://login.salesforce.com/services/oauth2/token"),
            None
        );
        assert_eq!(api_version_from_url("not a url"), None);
        assert_eq!(api_version_from_url(""), None);
    }

    #[test]
    fn test_api_version_from_url_ignores_record_segments_that_look_like_versions() {
        // A record name or external ID such as `v12.0` after the version segment
        // must not override the real version.
        assert_eq!(
            api_version_from_url(
                "https://x.my.salesforce.com/services/data/v38.0/sobjects/Thing__c/Ext__c/v12.0"
            ),
            Some(crate::types::ApiVersion::new(38))
        );
    }

    #[test]
    fn test_parse_api_error_410_without_url_stays_status_error() {
        // `parse_api_error` has no URL, so it cannot tell a retired version
        // from a removed resource.
        let body = r#"[{"errorCode":"GONE","message":"The requested resource no longer exists"}]"#;
        let error = parse_api_error(410, body);
        assert!(
            matches!(
                &error,
                HttpError::StatusError { status_code: 410, message }
                    if message == "[GONE] The requested resource no longer exists"
            ),
            "got {error:?}"
        );
    }

    #[test]
    fn test_status_error_for_url_410_below_floor_is_retired() {
        let error = status_error_for_url(
            410,
            "Gone".to_string(),
            "https://x.my.salesforce.com/services/data/v31.0/query",
        );
        assert!(
            matches!(
                &error,
                HttpError::ApiVersionRetired { api_version, message }
                    if api_version.major() == 31 && message == "Gone"
            ),
            "got {error:?}"
        );
        assert_eq!(error.status_code(), Some(410));
    }

    #[test]
    fn test_status_error_for_url_410_at_supported_version_is_status_error() {
        // A 410 at a supported version is a retired or removed resource.
        for url in [
            "https://x.my.salesforce.com/services/data/v68.0/sobjects/Foo",
            "https://x.my.salesforce.com/services/data/v55.0/sobjects/Foo",
            "https://x.my.salesforce.com/services/apexrest/Foo",
        ] {
            let error = status_error_for_url(410, "Gone".to_string(), url);
            assert!(
                matches!(
                    error,
                    HttpError::StatusError {
                        status_code: 410,
                        ..
                    }
                ),
                "{url}: got {error:?}"
            );
        }
    }

    #[test]
    fn test_status_error_for_url_non_410_is_unchanged() {
        let error = status_error_for_url(
            404,
            "nope".to_string(),
            "https://x/services/data/v31.0/sobjects",
        );
        assert!(matches!(
            error,
            HttpError::StatusError {
                status_code: 404,
                ..
            }
        ));
    }

    proptest::proptest! {
        /// Any `/services/data/vN.0/` URL yields exactly version N.
        #[test]
        fn prop_api_version_from_rest_url_roundtrips(major in 1u16..=999, tail in "[a-zA-Z0-9/_]{0,40}") {
            let url = format!("https://x.my.salesforce.com/services/data/v{major}.0/{tail}");
            proptest::prop_assert_eq!(api_version_from_url(&url), Some(crate::types::ApiVersion::new(major)));
        }

        /// The extractor never panics on arbitrary input.
        #[test]
        fn prop_api_version_from_url_total(s in ".{0,200}") {
            let _ = api_version_from_url(&s);
        }

        /// `ApiVersionRetired` iff status is 410 and the URL version is below the floor.
        #[test]
        fn prop_retired_iff_410_below_floor(status in 400u16..600, major in 1u16..=999, body in ".{0,64}") {
            let url = format!("https://x.my.salesforce.com/services/data/v{major}.0/query");
            let error = status_error_for_url(status, body.clone(), &url);
            let expect_retired = status == 410 && major < crate::types::ApiVersion::MIN_SUPPORTED.major();
            match error {
                HttpError::ApiVersionRetired { api_version, message } => {
                    proptest::prop_assert!(expect_retired);
                    proptest::prop_assert_eq!(api_version.major(), major);
                    proptest::prop_assert_eq!(message, body);
                }
                HttpError::StatusError { status_code, message } => {
                    proptest::prop_assert!(!expect_retired);
                    proptest::prop_assert_eq!(status_code, status);
                    proptest::prop_assert_eq!(message, body);
                }
                other => proptest::prop_assert!(false, "unexpected {:?}", other),
            }
        }
    }
}

#[cfg(all(test, feature = "mock"))]
mod integration_tests {
    use super::*;
    use crate::test_utils::must::Must;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn test_response_to_force_error_payload_too_large() {
        let mock_server = MockServer::start().await;

        // Generate a payload that exceeds the limit
        // (1024 * 1024 + 1024 to intentionally break boundary false confidence)
        let large_body = "A".repeat(1024 * 1024 + 1024);

        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(400).set_body_string(large_body))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let url = format!("{}/error", mock_server.uri());
        let response = client.get(&url).send().await.must();

        let error = response_to_force_error(response, "fallback").await;

        if let crate::error::ForceError::Http(HttpError::PayloadTooLarge { limit_bytes }) = error {
            assert_eq!(limit_bytes, 1024 * 1024);
        } else {
            panic!("Expected PayloadTooLarge error, got: {:?}", error);
        }
    }

    #[tokio::test]
    async fn test_response_to_force_error_does_not_truncate_medium_body() {
        let mock_server = MockServer::start().await;

        // Generate a payload between the mutated boundary (2048) and the actual boundary (1048576).
        let medium_body = "A".repeat(5000);

        Mock::given(method("GET"))
            .and(path("/error"))
            .respond_with(ResponseTemplate::new(400).set_body_string(medium_body.clone()))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let url = format!("{}/error", mock_server.uri());
        let response = client.get(&url).send().await.must();

        let error = response_to_force_error(response, "fallback").await;

        assert_eq!(
            error.to_string(),
            format!("HTTP request failed: HTTP 400: {}", medium_body)
        );
    }

    /// Answers one request with `response`, then closes the connection.
    async fn get_raw(response: &'static str) -> Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.must();
        let url = format!("http://{}", listener.local_addr().must());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.must();
            let _ = socket.read(&mut [0; 1024]).await;
            socket.write_all(response.as_bytes()).await.must();
        });
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .must()
            .get(url)
            .send()
            .await
            .must()
    }

    #[tokio::test]
    async fn a_body_that_is_cut_off_is_an_error() {
        // Half a CSV file is still a CSV file, so the caller could not tell.
        for cut in [
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nId\n001\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\nId\n001\n\r\n",
        ] {
            let result = read_capped_body_bytes(get_raw(cut).await, 4096).await;
            assert!(
                matches!(result, Err(HttpError::RequestFailed(_))),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_error_response_that_is_cut_off_keeps_its_status() {
        let cut = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 100\r\n\r\nbusy";
        let error = response_to_force_error(get_raw(cut).await, "query failed").await;
        assert!(
            matches!(
                &error,
                crate::error::ForceError::Http(HttpError::StatusError { status_code: 503, message })
                    if message == "query failed"
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn test_read_capped_body_bytes_payload_too_large() {
        let mock_server = MockServer::start().await;

        let large_body = "A".repeat(5000);

        Mock::given(method("GET"))
            .and(path("/bytes"))
            .respond_with(ResponseTemplate::new(200).set_body_string(large_body))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let url = format!("{}/bytes", mock_server.uri());
        let response = client.get(&url).send().await.must();

        let result = read_capped_body_bytes(response, 4096).await;

        if let Err(HttpError::PayloadTooLarge { limit_bytes }) = result {
            assert_eq!(limit_bytes, 4096);
        } else {
            panic!("Expected PayloadTooLarge error, got: {:?}", result);
        }
    }

    /// A body of exactly `limit_bytes` is accepted; one more byte is not.
    /// Kills `>`/`>=` mutants on the remaining-capacity check.
    #[tokio::test]
    async fn test_read_capped_body_bytes_exact_limit_boundary() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/exact"))
            .respond_with(ResponseTemplate::new(200).set_body_string("A".repeat(4096)))
            .mount(&mock_server)
            .await;
        Mock::given(method("GET"))
            .and(path("/over"))
            .respond_with(ResponseTemplate::new(200).set_body_string("A".repeat(4097)))
            .mount(&mock_server)
            .await;
        Mock::given(method("GET"))
            .and(path("/empty"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let get = |p: &str| client.get(format!("{}{p}", mock_server.uri())).send();

        let exact = read_capped_body_bytes(get("/exact").await.must(), 4096).await;
        assert_eq!(exact.must().len(), 4096);

        let over = read_capped_body_bytes(get("/over").await.must(), 4096).await;
        assert!(
            matches!(over, Err(HttpError::PayloadTooLarge { limit_bytes: 4096 })),
            "expected PayloadTooLarge, got {over:?}"
        );

        let empty = read_capped_body_bytes(get("/empty").await.must(), 4096).await;
        assert_eq!(empty.must(), Vec::<u8>::new());

        // A zero limit accepts only an empty body.
        let zero = read_capped_body_bytes(get("/exact").await.must(), 0).await;
        assert!(matches!(
            zero,
            Err(HttpError::PayloadTooLarge { limit_bytes: 0 })
        ));
    }

    #[tokio::test]
    async fn test_response_to_force_error_410_carries_version_from_url() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v31.0/query"))
            .respond_with(ResponseTemplate::new(410).set_body_string(
                r#"[{"errorCode":"GONE","message":"API version 31.0 is retired"}]"#,
            ))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let url = format!("{}/services/data/v31.0/query", mock_server.uri());
        let response = client.get(&url).send().await.must();

        let error = response_to_force_error(response, "fallback").await;
        match &error {
            crate::error::ForceError::Http(HttpError::ApiVersionRetired {
                api_version, ..
            }) => assert_eq!(*api_version, crate::types::ApiVersion::new(31)),
            other => panic!("Expected ApiVersionRetired, got {other:?}"),
        }
        let shown = error.to_string();
        assert!(shown.contains("v31.0"), "{shown}");
        assert!(shown.contains("retired"), "{shown}");
        assert!(shown.contains("07-troubleshooting.md"), "{shown}");
        assert!(error.is_api_version_retired());
    }

    #[tokio::test]
    async fn test_response_to_force_error_410_empty_body_uses_fallback() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v20.0/limits"))
            .respond_with(ResponseTemplate::new(410))
            .mount(&mock_server)
            .await;

        let client = reqwest::Client::new();
        let url = format!("{}/services/data/v20.0/limits", mock_server.uri());
        let response = client.get(&url).send().await.must();

        let error = response_to_force_error(response, "Limits request failed").await;
        assert!(
            matches!(
                &error,
                crate::error::ForceError::Http(HttpError::ApiVersionRetired { api_version: v, message })
                    if v.major() == 20 && message == "Limits request failed"
            ),
            "got {error:?}"
        );
    }
}
