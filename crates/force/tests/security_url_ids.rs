//! IDs that go into a URL path cannot change which endpoint is called.
//!
//! `client.bulk().delete_job("../../sobjects/Account/001...")` once sent a
//! `DELETE` for the Account. These methods now take typed IDs, so the only ways
//! in are the ID constructors and server responses. Both are covered here.
#![cfg(all(
    feature = "bulk",
    feature = "ui",
    feature = "analytics",
    feature = "files",
    feature = "consent",
    feature = "account_engagement"
))]
#![allow(clippy::unwrap_used)]

use force::api::RestOperation;
use force::api::account_engagement::AccountEngagementId;
use force::api::consent::PortabilityRequestId;
use force::auth::{AccessToken, Authenticator, TokenResponse};
use force::client::{ForceClient, builder};
use force::config::ClientConfig;
use force::types::{ApiVersion, ApiVersionSetting, SalesforceId};
use serde_json::json;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HOSTILE_IDS: [&str; 7] = [
    "../../sobjects/Account/001000000000001AAA",
    "..",
    "750/../../sob",
    "750000000000?x=",
    "750000000000#aa",
    "750%2F..%2F0001",
    "",
];

#[derive(Debug, Clone)]
struct MockAuth {
    instance_url: String,
}

#[async_trait::async_trait]
impl Authenticator for MockAuth {
    async fn authenticate(&self) -> force::error::Result<AccessToken> {
        Ok(AccessToken::from_response(TokenResponse {
            access_token: "token".to_string().into(),
            instance_url: self.instance_url.clone(),
            token_type: "Bearer".to_string(),
            issued_at: "1704067200000".to_string(),
            signature: "sig".to_string(),
            expires_in: None,
            refresh_token: None,
        }))
    }

    async fn refresh(&self) -> force::error::Result<AccessToken> {
        self.authenticate().await
    }
}

async fn client(server: &MockServer, api_version: ApiVersionSetting) -> ForceClient<MockAuth> {
    builder()
        .config(ClientConfig {
            api_version,
            ..ClientConfig::default()
        })
        .authenticate(MockAuth {
            instance_url: server.uri(),
        })
        .build()
        .await
        .unwrap()
}

#[test]
fn id_types_reject_path_changing_input() {
    for id in HOSTILE_IDS {
        assert!(SalesforceId::new(id).is_err(), "SalesforceId {id:?}");
        assert!(
            PortabilityRequestId::new(id).is_err(),
            "PortabilityRequestId {id:?}"
        );
        assert!(
            serde_json::from_value::<PortabilityRequestId>(json!(id)).is_err(),
            "deserialized PortabilityRequestId {id:?}"
        );
        assert!(
            serde_json::from_value::<AccountEngagementId>(json!(id)).is_err(),
            "AccountEngagementId {id:?}"
        );
    }
}

#[tokio::test]
async fn typed_ids_reach_only_their_own_endpoints() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let client = client(&server, ApiVersion::V68.into()).await;
    let id = |s: &str| SalesforceId::new(s).unwrap();

    client
        .bulk()
        .delete_job(&id("750000000000001AAA"))
        .await
        .unwrap();
    client
        .bulk()
        .delete_query_job(&id("750000000000002AAA"))
        .await
        .unwrap();
    client
        .analytics()
        .delete_report_instance(&id("00O000000000001"), &id("0LG000000000001"))
        .await
        .unwrap();
    client
        .ui()
        .delete_favorite(&id("0MV000000000001GAA"))
        .await
        .unwrap();
    client
        .files()
        .download(&id("068000000000001AAA"))
        .await
        .unwrap();
    client
        .account_engagement("0Uv000000000001AAA")
        .with_host(server.uri())
        .delete_prospect(5.into())
        .await
        .unwrap();

    let seen: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert_eq!(
        seen,
        [
            "DELETE /services/data/v68.0/jobs/ingest/750000000000001AAA",
            "DELETE /services/data/v68.0/jobs/query/750000000000002AAA",
            "DELETE /services/data/v68.0/analytics/reports/00O000000000001/instances/0LG000000000001",
            "DELETE /services/data/v68.0/ui-api/favorites/0MV000000000001GAA",
            "GET /services/data/v68.0/sobjects/ContentVersion/068000000000001AAA/VersionData",
            "DELETE /api/v5/objects/prospects/5",
        ]
    );
}

/// Every Account Engagement call that takes an ID puts it last in its own path.
#[tokio::test]
async fn account_engagement_ids_reach_only_their_own_endpoints() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 7})))
        .mount(&server)
        .await;
    let client = client(&server, ApiVersion::V68.into()).await;
    let ae = client
        .account_engagement("0Uv000000000001AAA")
        .with_host(server.uri());
    let id = AccountEngagementId::new(7);

    let list = ae.get_list(id, "id").await.unwrap();
    assert_eq!(list.id.map(AccountEngagementId::get), Some(7));
    ae.update_list(id, &list).await.unwrap();
    ae.delete_list(id).await.unwrap();
    let membership = ae.get_list_membership(id, "id").await.unwrap();
    ae.update_list_membership(id, &membership).await.unwrap();
    ae.get_campaign(id, "id").await.unwrap();
    let field = ae.get_custom_field(id, "id").await.unwrap();
    ae.update_custom_field(id, &field).await.unwrap();
    ae.delete_custom_field(id).await.unwrap();
    ae.get_email(id, "id").await.unwrap();
    ae.get_form(id, "id").await.unwrap();
    ae.delete_form(id).await.unwrap();

    let seen: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert_eq!(
        seen,
        [
            "GET /api/v5/objects/lists/7",
            "PATCH /api/v5/objects/lists/7",
            "DELETE /api/v5/objects/lists/7",
            "GET /api/v5/objects/list-memberships/7",
            "PATCH /api/v5/objects/list-memberships/7",
            "GET /api/v5/objects/campaigns/7",
            "GET /api/v5/objects/custom-fields/7",
            "PATCH /api/v5/objects/custom-fields/7",
            "DELETE /api/v5/objects/custom-fields/7",
            "GET /api/v5/objects/emails/7",
            "GET /api/v5/objects/forms/7",
            "DELETE /api/v5/objects/forms/7",
        ]
    );
}

/// A job ID from a response is used to build later URLs, so it is checked too.
#[tokio::test]
async fn a_hostile_id_in_a_response_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/services/data/v68.0/jobs/query/750000000000001AAA"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "../../sobjects/Account/001000000000001AAA",
            "operation": "query",
            "state": "JobComplete",
            "createdDate": "2026-01-01T00:00:00.000+0000",
            "createdById": "005000000000001AAA"
        })))
        .mount(&server)
        .await;
    let client = client(&server, ApiVersion::V68.into()).await;
    let id = SalesforceId::new("750000000000001AAA").unwrap();
    assert!(client.bulk().get_query_job(&id).await.is_err());
}

/// `"68.0"` once built `/services/data/68.0/...`. It no longer parses.
#[tokio::test]
async fn configured_version_is_always_a_valid_path_segment() {
    assert!("68.0".parse::<ApiVersionSetting>().is_err());

    for (setting, segment) in [
        (ApiVersion::V66.into(), "v66.0"),
        (ApiVersionSetting::Latest, "latest"),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/services/data/{segment}/sobjects")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"encoding": "UTF-8", "maxBatchSize": 200, "sobjects": []}),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;
        let client = client(&server, setting).await;
        client.rest().describe_global().await.unwrap();
    }
}
