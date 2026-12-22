//! Metadata handler tests.

use super::*;
#[cfg(feature = "mock")]
use crate::test_utils::must::Must;

#[test]
fn poll_policy_backoff_doubles_and_caps() {
    let p = MetadataPollPolicy {
        initial_interval: Duration::from_millis(100),
        max_interval: Duration::from_secs(1),
        timeout: Duration::from_secs(10),
    };
    let got: Vec<u128> = (0..6).map(|a| p.interval_for(a).as_millis()).collect();
    assert_eq!(got, vec![100, 200, 400, 800, 1000, 1000]);
    assert_eq!(p.interval_for(u32::MAX), p.max_interval);
}

proptest::proptest! {
    /// Intervals never exceed the cap and never shrink.
    #[test]
    fn prop_backoff_monotone_and_capped(init in 0u64..5000, max in 0u64..60_000, a in 0u32..64) {
        let p = MetadataPollPolicy {
            initial_interval: Duration::from_millis(init),
            max_interval: Duration::from_millis(max),
            timeout: Duration::from_secs(1),
        };
        proptest::prop_assert!(p.interval_for(a) <= p.max_interval);
        proptest::prop_assert!(p.interval_for(a) <= p.interval_for(a.saturating_add(1)));
    }
}

#[cfg(feature = "mock")]
mod integration {
    use super::*;
    use crate::client::builder;
    use crate::error::ForceError;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use base64::Engine;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const EP: &str = "/services/Soap/m/68.0";
    const ID: &str = "0Af000000000001AAA";

    fn envelope(op: &str, result: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/" xmlns="http://soap.sforce.com/2006/04/metadata"><soapenv:Body><{op}Response><result>{result}</result></{op}Response></soapenv:Body></soapenv:Envelope>"#
        )
    }

    fn ok(op: &str, result: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_string(envelope(op, result))
    }

    async fn client(server: &MockServer) -> crate::client::ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("tok", &server.uri());
        builder().authenticate(auth).build().await.must()
    }

    fn fast() -> MetadataPollPolicy {
        MetadataPollPolicy {
            initial_interval: Duration::from_millis(1),
            max_interval: Duration::from_millis(2),
            timeout: Duration::from_secs(5),
        }
    }

    #[tokio::test]
    async fn deploy_sends_zip_and_session_and_returns_id() {
        let server = MockServer::start().await;
        let zip = b"PK\x03\x04zip".to_vec();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&zip);
        Mock::given(method("POST"))
            .and(path(EP))
            .and(header("SOAPAction", "\"\""))
            .and(body_string_contains("<met:sessionId>tok</met:sessionId>"))
            .and(body_string_contains(format!(
                "<met:ZipFile>{b64}</met:ZipFile>"
            )))
            .and(body_string_contains("<met:checkOnly>true</met:checkOnly>"))
            .respond_with(ok("deploy", &format!("<done>false</done><id>{ID}</id>")))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server).await;
        let opts = DeployOptions {
            check_only: Some(true),
            ..DeployOptions::default()
        };
        let id = c.metadata().deploy(&zip, &opts).await.must();
        assert_eq!(id.as_str(), ID);
    }

    #[tokio::test]
    async fn deploy_and_wait_polls_then_fetches_details() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:deploy>"))
            .respond_with(ok("deploy", &format!("<id>{ID}</id>")))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains(
                "<met:includeDetails>false</met:includeDetails>",
            ))
            .respond_with(ok(
                "checkDeployStatus",
                &format!("<done>false</done><id>{ID}</id><status>InProgress</status>"),
            ))
            .up_to_n_times(2)
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:includeDetails>false</met:includeDetails>"))
            .respond_with(ok(
                "checkDeployStatus",
                &format!("<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success>"),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:includeDetails>true</met:includeDetails>"))
            .respond_with(ok(
                "checkDeployStatus",
                &format!(
                    "<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success>\
<numberComponentsDeployed>2</numberComponentsDeployed><details><componentSuccesses><fullName>A</fullName><success>true</success></componentSuccesses></details>"
                ),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server).await;
        let r = c
            .metadata()
            .deploy_and_wait(b"zip", &DeployOptions::default(), fast())
            .await
            .must();
        assert!(r.success);
        assert_eq!(r.number_components_deployed, 2);
        assert_eq!(r.details.component_successes.len(), 1);
    }

    #[tokio::test]
    async fn failed_deploy_is_structured_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ok(
                "checkDeployStatus",
                &format!(
                    "<done>true</done><id>{ID}</id><status>Failed</status><success>false</success>\
<details><componentFailures><fullName>Foo</fullName><fileName>classes/Foo.cls</fileName><lineNumber>3</lineNumber>\
<problem>Unexpected token</problem><problemType>Error</problemType></componentFailures></details>"
                ),
            ))
            .mount(&server)
            .await;
        let c = client(&server).await;
        let id = AsyncProcessId::new(ID).must();
        let err = c.metadata().poll_deploy(&id, fast()).await.err().must();
        let ForceError::Metadata(MetadataError::DeployFailed(result)) = &err else {
            panic!("expected DeployFailed, got {err:?}");
        };
        assert_eq!(
            result.details.component_failures[0].problem.as_deref(),
            Some("Unexpected token")
        );
        assert!(
            err.to_string()
                .contains("[Foo (classes/Foo.cls:3): Unexpected token]")
        );
    }

    #[tokio::test]
    async fn poll_times_out_with_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ok(
                "checkDeployStatus",
                &format!("<done>false</done><id>{ID}</id><status>Pending</status>"),
            ))
            .mount(&server)
            .await;
        let c = client(&server).await;
        let id = AsyncProcessId::new(ID).must();
        let policy = MetadataPollPolicy {
            timeout: Duration::from_millis(20),
            ..fast()
        };
        let err = c.metadata().poll_deploy(&id, policy).await.err().must();
        assert!(
            matches!(&err, ForceError::Metadata(MetadataError::Timeout { id: got, .. }) if got.as_str() == ID),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn poll_deploy_bounds_a_slow_status_call_by_the_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ok(
                    "checkDeployStatus",
                    &format!("<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success>"),
                )
                .set_delay(Duration::from_secs(30)),
            )
            .mount(&server)
            .await;
        let c = client(&server).await;
        let id = AsyncProcessId::new(ID).must();
        let policy = MetadataPollPolicy {
            timeout: Duration::from_millis(100),
            ..fast()
        };
        let started = std::time::Instant::now();
        let err = c.metadata().poll_deploy(&id, policy).await.err().must();
        assert!(
            matches!(&err, ForceError::Metadata(MetadataError::Timeout { .. })),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn poll_retrieve_bounds_the_final_zip_fetch_by_the_timeout() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:includeZip>true</met:includeZip>"))
            .respond_with(
                ok(
                    "checkRetrieveStatus",
                    &format!("<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success>"),
                )
                .set_delay(Duration::from_secs(30)),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ok(
                "checkRetrieveStatus",
                &format!("<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success>"),
            ))
            .mount(&server)
            .await;
        let c = client(&server).await;
        let id = AsyncProcessId::new(ID).must();
        let policy = MetadataPollPolicy {
            timeout: Duration::from_millis(200),
            ..fast()
        };
        let started = std::time::Instant::now();
        let err = c.metadata().poll_retrieve(&id, policy).await.err().must();
        assert!(
            matches!(&err, ForceError::Metadata(MetadataError::Timeout { .. })),
            "{err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn poll_stops_at_the_deadline_without_another_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ok(
                "checkDeployStatus",
                &format!("<done>false</done><id>{ID}</id><status>Pending</status>"),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server).await;
        let id = AsyncProcessId::new(ID).must();
        let policy = MetadataPollPolicy {
            initial_interval: Duration::from_mins(1),
            max_interval: Duration::from_mins(1),
            timeout: Duration::from_millis(50),
        };
        let err = c.metadata().poll_deploy(&id, policy).await.err().must();
        assert!(
            matches!(&err, ForceError::Metadata(MetadataError::Timeout { .. })),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn retrieve_and_wait_fetches_zip_once() {
        let server = MockServer::start().await;
        let zip = super::zip::zip_entries([("package.xml", b"<Package/>")]).must();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&zip);
        Mock::given(method("POST"))
            .and(body_string_contains("<met:retrieve>"))
            .and(body_string_contains(
                "<met:apiVersion>68.0</met:apiVersion>",
            ))
            .and(body_string_contains("<met:name>ApexClass</met:name>"))
            .respond_with(ok("retrieve", &format!("<id>{ID}</id>")))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:includeZip>false</met:includeZip>"))
            .respond_with(ok(
                "checkRetrieveStatus",
                &format!("<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success>"),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:includeZip>true</met:includeZip>"))
            .respond_with(ok(
                "checkRetrieveStatus",
                &format!(
                    "<done>true</done><id>{ID}</id><status>Succeeded</status><success>true</success><zipFile>{b64}</zipFile>"
                ),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server).await;
        let req = RetrieveRequest::unpackaged(vec![PackageTypeMembers::new("ApexClass", ["*"])]);
        let r = c.metadata().retrieve_and_wait(&req, fast()).await.must();
        let entries = super::zip::read_entries(
            r.zip_file.as_deref().must(),
            super::zip::UnzipLimits::default(),
        )
        .must();
        assert_eq!(entries[0].0, "package.xml");
    }

    #[tokio::test]
    async fn failed_retrieve_is_structured_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ok(
                "checkRetrieveStatus",
                &format!(
                    "<done>true</done><id>{ID}</id><status>Failed</status><success>false</success>\
<errorStatusCode>INVALID_CROSS_REFERENCE_KEY</errorStatusCode><errorMessage>no package</errorMessage>"
                ),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server).await;
        let id = AsyncProcessId::new(ID).must();
        let err = c.metadata().poll_retrieve(&id, fast()).await.err().must();
        assert!(
            matches!(err, ForceError::Metadata(MetadataError::RetrieveFailed(_))),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn cancel_and_quick_deploy() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:cancelDeploy>"))
            .respond_with(ok(
                "cancelDeploy",
                &format!("<done>false</done><id>{ID}</id>"),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:deployRecentValidation>"))
            .respond_with(ok("deployRecentValidation", "0Af000000000009AAA"))
            .expect(1)
            .mount(&server)
            .await;
        let c = client(&server).await;
        let md = c.metadata();
        let id = AsyncProcessId::new(ID).must();
        assert!(!md.cancel_deploy(&id).await.must().done);
        assert_eq!(
            md.deploy_recent_validation(&id).await.must().as_str(),
            "0Af000000000009AAA"
        );
    }

    #[tokio::test]
    async fn fault_is_soap_error_and_invalid_session_retries_once() {
        let server = MockServer::start().await;
        let fault = |code: &str| {
            format!(
                r#"<soapenv:Envelope xmlns:soapenv="http://schemas.xmlsoap.org/soap/envelope/"><soapenv:Body><soapenv:Fault><faultcode>sf:{code}</faultcode><faultstring>{code}: nope</faultstring><detail><sf:x xmlns:sf="urn:fault.partner.soap.sforce.com"><sf:exceptionCode>{code}</sf:exceptionCode></sf:x></detail></soapenv:Fault></soapenv:Body></soapenv:Envelope>"#
            )
        };
        Mock::given(method("POST"))
            .and(body_string_contains("<met:cancelDeploy>"))
            .respond_with(ResponseTemplate::new(500).set_body_string(fault("INVALID_SESSION_ID")))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:cancelDeploy>"))
            .respond_with(ok(
                "cancelDeploy",
                &format!("<done>true</done><id>{ID}</id>"),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<met:checkDeployStatus>"))
            .respond_with(ResponseTemplate::new(500).set_body_string(fault("INVALID_ID_FIELD")))
            .mount(&server)
            .await;
        let c = client(&server).await;
        let md = c.metadata();
        let id = AsyncProcessId::new(ID).must();
        assert!(md.cancel_deploy(&id).await.must().done);
        let err = md.check_deploy_status(&id, false).await.err().must();
        assert!(matches!(err, ForceError::Soap(_)), "{err:?}");
    }

    #[tokio::test]
    async fn latest_alias_is_rejected() {
        let server = MockServer::start().await;
        let auth = MockAuthenticator::new("tok", &server.uri());
        let c = builder()
            .config(crate::config::ClientConfig {
                api_version: crate::types::ApiVersionSetting::Latest,
                ..Default::default()
            })
            .authenticate(auth)
            .build()
            .await
            .must();
        let err = c
            .metadata()
            .retrieve(&RetrieveRequest::packages(["P"]))
            .await
            .err()
            .must();
        assert!(matches!(err, ForceError::InvalidInput(_)), "{err:?}");
    }
}
