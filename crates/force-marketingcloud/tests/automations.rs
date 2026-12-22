//! Automation Studio tests: addressing by `CustomerKey` or id, and each route.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestHarness;
use force_marketingcloud::{AutomationRef, MarketingCloudError};
use proptest::prelude::*;
use serde_json::json;
use wiremock::matchers::{body_json, body_string, header, method, path};
use wiremock::{Mock, ResponseTemplate};

const ID: &str = "62157360-59ec-4933-9058-f96b1f4e5b23";

/// The example response of `getAutomation` in Salesforce's `OpenAPI` document.
fn documented_automation() -> serde_json::Value {
    json!({
        "id": ID,
        "name": "Scheduled Automation",
        "description": "",
        "key": "nightly-import",
        "typeId": 1,
        "type": "scheduled",
        "statusId": 2,
        "status": "Ready",
        "categoryId": 1_157_180,
        "schedule": { "scheduleStatus": "none" },
        "steps": [{
            "id": "b002f81e-dec9-4ff3-984c-b9964cbd9b23",
            "name": "",
            "step": 1,
            "activities": [{
                "id": "1f5779e5-7ed1-4f16-b38a-137d21815a66",
                "name": "Bounce",
                "activityObjectId": "f9e9a893-3db0-e311-8f5c-ac162da3b19c",
                "objectTypeId": 45,
                "displayOrder": 1
            }]
        }]
    })
}

#[tokio::test]
async fn get_by_key_uses_one_request_and_parses_the_automation() {
    let harness = TestHarness::start().await;
    Mock::given(method("GET"))
        .and(path("/automation/v1/automations/key:nightly-import"))
        .and(header("authorization", "Bearer mock-access-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(documented_automation()))
        .expect(1)
        .mount(&harness.server)
        .await;

    let automation = harness
        .client()
        .automations()
        .get(&AutomationRef::key("nightly-import"))
        .await
        .unwrap();

    assert_eq!(automation.id.as_deref(), Some(ID));
    assert_eq!(automation.key.as_deref(), Some("nightly-import"));
    assert_eq!(automation.type_id, Some(1));
    assert_eq!(automation.automation_type.as_deref(), Some("scheduled"));
    assert_eq!(automation.status_id, Some(2));
    assert_eq!(automation.status.as_deref(), Some("Ready"));
    assert_eq!(automation.category_id, Some(1_157_180));
    assert_eq!(automation.last_run_time, None);
    assert_eq!(automation.steps[0].step, Some(1));
    let activity = &automation.steps[0].activities[0];
    assert_eq!(activity.name.as_deref(), Some("Bounce"));
    assert_eq!(activity.object_type_id, Some(45));
    assert_eq!(
        activity.activity_object_id.as_deref(),
        Some("f9e9a893-3db0-e311-8f5c-ac162da3b19c")
    );
    assert_eq!(activity.display_order, Some(1));
}

#[tokio::test]
async fn get_by_id_has_no_key_prefix() {
    let harness = TestHarness::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/automation/v1/automations/{ID}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": ID })))
        .expect(1)
        .mount(&harness.server)
        .await;

    let automation = harness
        .client()
        .automations()
        .get(&AutomationRef::id(ID))
        .await
        .unwrap();
    assert_eq!(automation.id.as_deref(), Some(ID));
    assert!(automation.steps.is_empty());
}

#[tokio::test]
async fn update_patches_the_given_fields() {
    let harness = TestHarness::start().await;
    Mock::given(method("PATCH"))
        .and(path("/automation/v1/automations/key:nightly-import"))
        .and(body_json(json!({ "description": "Runs at 02:00" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(documented_automation()))
        .expect(1)
        .mount(&harness.server)
        .await;

    harness
        .client()
        .automations()
        .update(
            &AutomationRef::key("nightly-import"),
            &json!({ "description": "Runs at 02:00" }),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn delete_by_key_accepts_an_empty_response() {
    let harness = TestHarness::start().await;
    Mock::given(method("DELETE"))
        .and(path("/automation/v1/automations/key:nightly-import"))
        .and(body_string(""))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&harness.server)
        .await;

    harness
        .client()
        .automations()
        .delete(&AutomationRef::key("nightly-import"))
        .await
        .unwrap();
}

/// A started automation must not look like a failure, or callers would start it twice.
#[tokio::test]
async fn run_once_succeeds_whatever_the_success_body_is() {
    for body in [
        "\"Automation Started Successfully\"",
        "Automation Started Successfully",
        "",
    ] {
        let harness = TestHarness::start().await;
        Mock::given(method("POST"))
            .and(path(
                "/automation/v1/automations/key:nightly-import/actions/runallonce",
            ))
            .respond_with(ResponseTemplate::new(201).set_body_string(body))
            .expect(1)
            .mount(&harness.server)
            .await;

        harness
            .client()
            .automations()
            .run_once(&AutomationRef::key("nightly-import"))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn run_once_reports_an_automation_that_is_already_running() {
    let harness = TestHarness::start().await;
    let message = "A run for this automation has already been started, you must wait for that run to complete before the automation can be started again.";
    Mock::given(method("POST"))
        .and(path(format!(
            "/automation/v1/automations/{ID}/actions/runallonce"
        )))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(json!({ "errors": [{ "message": message }] })),
        )
        .mount(&harness.server)
        .await;

    let error = harness
        .client()
        .automations()
        .run_once(&AutomationRef::id(ID))
        .await
        .unwrap_err();
    match error {
        MarketingCloudError::Api {
            status, message: m, ..
        } => {
            assert_eq!(status, 400);
            assert_eq!(m, message);
        }
        other => panic!("expected Api error, got {other:?}"),
    }
}

#[tokio::test]
async fn file_trigger_is_switched_by_key() {
    let harness = TestHarness::start().await;
    Mock::given(method("PATCH"))
        .and(path("/automation/v1/automations/filetrigger/key:file-drop"))
        .and(body_json(json!({ "isActive": false })))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&harness.server)
        .await;

    harness
        .client()
        .automations()
        .set_file_trigger_active(&AutomationRef::key("file-drop"), false)
        .await
        .unwrap();
}

#[tokio::test]
async fn unusable_references_are_refused_before_any_request() {
    let harness = TestHarness::start_with_token(1080, Some(0)).await;
    let client = harness.client();
    for target in [
        AutomationRef::key(""),
        AutomationRef::id(""),
        AutomationRef::id("."),
        AutomationRef::id(".."),
    ] {
        let error = client.automations().delete(&target).await.unwrap_err();
        assert!(
            matches!(error, MarketingCloudError::InvalidUrl(_)),
            "{target:?}: {error:?}"
        );
    }
}

#[tokio::test]
async fn business_unit_override_requests_that_units_token() {
    let harness = TestHarness::start().await;
    Mock::given(method("GET"))
        .and(path("/automation/v1/automations/key:k"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&harness.server)
        .await;

    harness
        .client()
        .automations()
        .for_business_unit("7654321")
        .get(&AutomationRef::key("k"))
        .await
        .unwrap();

    let requests = harness.server.received_requests().await.unwrap();
    let token: serde_json::Value = requests[0].body_json().unwrap();
    assert_eq!(token["account_id"], json!("7654321"));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// No key or id can reach another endpoint: the request always has the four
    /// expected path segments, and the last one decodes back to the reference.
    #[test]
    fn a_reference_never_leaves_its_path_segment(
        value in prop_oneof![any::<String>(), "[./?#%:a ]{1,12}"],
        by_key in any::<bool>(),
    ) {
        let target = if by_key {
            AutomationRef::key(value.clone())
        } else {
            AutomationRef::id(value.clone())
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (outcome, requests) = runtime.block_on(async {
            let harness = TestHarness::start().await;
            Mock::given(method("DELETE"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&harness.server)
                .await;
            let outcome = harness.client().automations().delete(&target).await;
            (outcome, harness.server.received_requests().await.unwrap())
        });
        let refused = value.is_empty() || (!by_key && (value == "." || value == ".."));
        prop_assert_eq!(outcome.is_err(), refused);
        if !refused {
            let url = &requests.last().unwrap().url;
            let segments: Vec<_> = url.path_segments().unwrap().collect();
            prop_assert_eq!(&segments[..3], &["automation", "v1", "automations"]);
            prop_assert_eq!(segments.len(), 4);
            prop_assert!(url.query().is_none());
            let raw = if by_key { segments[3].strip_prefix("key:").unwrap() } else { segments[3] };
            let decoded = percent_encoding::percent_decode_str(raw).decode_utf8().unwrap();
            prop_assert_eq!(decoded, value);
        }
    }
}
