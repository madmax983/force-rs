//! End-to-end DPoP tests against a mock token endpoint and REST API.

use super::*;
use crate::auth::ClientCredentials;
use crate::client::builder;
use crate::error::{AuthenticationError, ForceError};
use crate::test_utils::must::Must;
use p256::ecdsa::VerifyingKey;
use p256::ecdsa::signature::Verifier as _;
use serde_json::json;
use wiremock::matchers::{header, header_exists, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const TOKEN_PATH: &str = "/services/oauth2/token";
const LIMITS_PATH: &str = "/services/data/v68.0/limits";

fn token_body(server: &MockServer, token_type: &str) -> serde_json::Value {
    json!({
        "access_token": "00Dbound",
        "instance_url": server.uri(),
        "token_type": token_type,
        "issued_at": "1",
        "signature": "s"
    })
}

/// Decodes and verifies a proof JWT with the key in its own header.
fn verified_claims(proof: &str) -> serde_json::Value {
    let parts: Vec<&str> = proof.split('.').collect();
    assert_eq!(parts.len(), 3, "not a JWS: {proof}");
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).must()).must();
    let jwk = &header["jwk"];
    let mut sec1 = vec![0x04];
    sec1.extend(URL_SAFE_NO_PAD.decode(jwk["x"].as_str().must()).must());
    sec1.extend(URL_SAFE_NO_PAD.decode(jwk["y"].as_str().must()).must());
    let vk = VerifyingKey::from_sec1_bytes(&sec1).must();
    let sig = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).must()).must();
    vk.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
        .must();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).must()).must()
}

fn proof_of(req: &Request) -> serde_json::Value {
    verified_claims(req.headers.get(DPOP_HEADER).must().to_str().must())
}

async fn requests_to(server: &MockServer, p: &str) -> Vec<Request> {
    server
        .received_requests()
        .await
        .must()
        .into_iter()
        .filter(|r| r.url.path() == p)
        .collect()
}

fn limits_body() -> serde_json::Value {
    json!({"DailyApiRequests": {"Max": 15000, "Remaining": 14998}})
}

fn auth(server: &MockServer, dpop: &Dpop) -> ClientCredentials {
    ClientCredentials::new("id", "secret", format!("{}{TOKEN_PATH}", server.uri()))
        .with_dpop(dpop.clone())
}

#[tokio::test]
async fn token_nonce_challenge_then_signed_api_call() {
    let server = MockServer::start().await;
    // First token request: nonce challenge.
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(
            ResponseTemplate::new(400)
                .insert_header(DPOP_NONCE_HEADER, "n-token")
                .set_body_json(json!({
                    "error": "use_dpop_nonce",
                    "error_description": "Authorization server requires nonce in DPoP proof"
                })),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(header_exists(DPOP_HEADER))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "DPoP")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LIMITS_PATH))
        .and(header("authorization", "DPoP 00Dbound"))
        .respond_with(ResponseTemplate::new(200).set_body_json(limits_body()))
        .expect(1)
        .mount(&server)
        .await;

    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    let token = client.token().await.must();
    assert!(token.is_dpop_bound());
    assert!(token.dpop().is_some());
    client.rest().limits().await.must();

    let token_calls = requests_to(&server, TOKEN_PATH).await;
    assert_eq!(token_calls.len(), 2);
    let first = proof_of(&token_calls[0]);
    let second = proof_of(&token_calls[1]);
    assert!(first.get("nonce").is_none());
    assert_eq!(second["nonce"], "n-token");
    assert_eq!(second["htm"], "POST");
    assert_eq!(second["htu"], format!("{}{TOKEN_PATH}", server.uri()));
    assert!(second.get("ath").is_none());
    assert_ne!(first["jti"], second["jti"]);

    let api = requests_to(&server, LIMITS_PATH).await;
    let claims = proof_of(&api[0]);
    assert_eq!(claims["htm"], "GET");
    assert_eq!(claims["htu"], format!("{}{LIMITS_PATH}", server.uri()));
    assert_eq!(claims["ath"], ath("00Dbound"));
}

#[tokio::test]
async fn resource_nonce_challenge_is_retried_once_without_refresh() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "DPoP")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LIMITS_PATH))
        .respond_with(
            ResponseTemplate::new(401)
                .insert_header("WWW-Authenticate", r#"DPoP error="use_dpop_nonce""#)
                .insert_header(DPOP_NONCE_HEADER, "n-api"),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LIMITS_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(limits_body()))
        .expect(1)
        .mount(&server)
        .await;

    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    client.rest().limits().await.must();

    let api = requests_to(&server, LIMITS_PATH).await;
    assert_eq!(api.len(), 2);
    assert!(proof_of(&api[0]).get("nonce").is_none());
    assert_eq!(proof_of(&api[1])["nonce"], "n-api");
    assert_ne!(proof_of(&api[0])["jti"], proof_of(&api[1])["jti"]);
}

#[tokio::test]
async fn bearer_token_with_dpop_configured_sends_no_proof_to_apis() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "Bearer")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LIMITS_PATH))
        .and(header("authorization", "Bearer 00Dbound"))
        .respond_with(ResponseTemplate::new(200).set_body_json(limits_body()))
        .expect(1)
        .mount(&server)
        .await;

    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    client.rest().limits().await.must();
    let api = requests_to(&server, LIMITS_PATH).await;
    assert!(api[0].headers.get(DPOP_HEADER).is_none());
}

#[tokio::test]
async fn non_nonce_token_error_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(
            ResponseTemplate::new(400)
                .insert_header(DPOP_NONCE_HEADER, "n")
                .set_body_json(json!({
                    "error": "invalid_dpop_proof",
                    "error_description": "bad proof"
                })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    let err = client.token().await.err().must();
    assert!(err.to_string().contains("invalid_dpop_proof"), "{err}");
}

#[tokio::test]
async fn repeated_nonce_challenge_fails_after_one_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(
            ResponseTemplate::new(400)
                .insert_header(DPOP_NONCE_HEADER, "n")
                .set_body_json(json!({"error": "use_dpop_nonce", "error_description": "nonce"})),
        )
        .expect(2)
        .mount(&server)
        .await;
    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    let err = client.token().await.err().must();
    assert!(err.to_string().contains("use_dpop_nonce"), "{err}");
}

#[cfg(feature = "soap")]
#[tokio::test]
async fn soap_refuses_a_dpop_bound_token_without_sending_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "DPoP")))
        .mount(&server)
        .await;
    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    let err = client.soap().get_server_timestamp().await.err().must();
    assert!(
        matches!(
            err,
            ForceError::Authentication(AuthenticationError::UnsupportedTokenType(_))
        ),
        "{err}"
    );
    let soap_calls = server
        .received_requests()
        .await
        .must()
        .into_iter()
        .filter(|r| r.url.path().starts_with("/services/Soap"))
        .count();
    assert_eq!(soap_calls, 0);
}

#[tokio::test]
async fn dpop_bound_token_without_signer_still_fails_fast() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "DPoP")))
        .mount(&server)
        .await;
    let auth = ClientCredentials::new("id", "secret", format!("{}{TOKEN_PATH}", server.uri()));
    let client = builder().authenticate(auth).build().await.must();
    let err = client.token().await.err().must();
    assert!(err.to_string().contains("with_dpop"), "{err}");
}

#[cfg(feature = "saml_bearer")]
#[tokio::test]
async fn saml_bearer_token_request_carries_a_proof_and_binds_the_token() {
    use crate::auth::{SamlAssertion, SamlBearerFlow};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(header_exists(DPOP_HEADER))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "DPoP")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LIMITS_PATH))
        .and(header("authorization", "DPoP 00Dbound"))
        .and(header_exists(DPOP_HEADER))
        .respond_with(ResponseTemplate::new(200).set_body_json(limits_body()))
        .expect(1)
        .mount(&server)
        .await;
    let dpop = Dpop::new(DpopKey::generate().must());
    let flow = SamlBearerFlow::with_assertion(
        SamlAssertion::xml("<saml:Assertion/>"),
        format!("{}{TOKEN_PATH}", server.uri()),
    )
    .with_dpop(dpop);
    let client = builder().authenticate(flow).build().await.must();
    client.rest().limits().await.must();

    let token_proof = proof_of(&requests_to(&server, TOKEN_PATH).await[0]);
    assert_eq!(token_proof["htm"], "POST");
    assert!(token_proof.get("ath").is_none());
    let api_proof = proof_of(&requests_to(&server, LIMITS_PATH).await[0]);
    assert_eq!(api_proof["htm"], "GET");
    assert!(api_proof["ath"].is_string());
}

#[cfg(feature = "metadata")]
#[tokio::test]
async fn metadata_refuses_a_dpop_bound_token_without_sending_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_body(&server, "DPoP")))
        .mount(&server)
        .await;
    let dpop = Dpop::new(DpopKey::generate().must());
    let client = builder()
        .authenticate(auth(&server, &dpop))
        .build()
        .await
        .must();
    let id = crate::api::metadata::AsyncProcessId::new("0Af000000000001AAA").must();
    let err = client
        .metadata()
        .check_deploy_status(&id, false)
        .await
        .err()
        .must();
    assert!(
        matches!(
            err,
            ForceError::Authentication(AuthenticationError::UnsupportedTokenType(_))
        ),
        "{err}"
    );
    let soap_calls = server
        .received_requests()
        .await
        .must()
        .into_iter()
        .filter(|r| r.url.path().starts_with("/services/Soap"))
        .count();
    assert_eq!(soap_calls, 0);
}
