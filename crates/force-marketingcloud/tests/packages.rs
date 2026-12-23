//! Package Manager API tests, using the examples in Salesforce's `OpenAPI` document.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestHarness;
use force_marketingcloud::{
    MarketingCloudError, PackagingJobQuery, PackagingJobRequest, PackagingJobStatus,
};
use serde_json::json;
use wiremock::matchers::{body_json, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

const SNAPSHOT: &str = r#"{"packagingDefinitionName":"Spring 2026 content","serializedSelectionPayload":"{\"elements\":[]}"}"#;

fn completed_job() -> serde_json::Value {
    json!({
        "id": 1_001_234,
        "status": "Completed",
        "createdDate": "2026-11-12T15:04:05Z",
        "definitionSnapshot": SNAPSHOT,
        "packagedDate": "2026-11-12T15:05:30Z",
        "expireDate": "2026-11-13T15:05:30Z",
        "customerKey": "spring-2026-content"
    })
}

#[tokio::test]
async fn create_job_posts_the_documented_body() {
    let harness = TestHarness::start().await;
    Mock::given(method("POST"))
        .and(path("/packaging/v1/packaging/jobs"))
        .and(body_json(json!({
            "packagingDefinitionName": "Spring 2026 content",
            "selectedEntities": { "assets": ["12345", "12346"], "journeys": ["9b3b12d3"] },
            "customerKey": "spring-2026-content"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "job": {
                "id": 1_001_234,
                "status": "Pending",
                "createdDate": "2026-11-12T15:04:05Z",
                "definitionSnapshot": SNAPSHOT,
                "customerKey": "spring-2026-content"
            },
            "isDeduplicated": false
        })))
        .expect(1)
        .mount(&harness.server)
        .await;

    let request = PackagingJobRequest::new("Spring 2026 content")
        .select("assets", ["12345"])
        .select("assets", ["12346"])
        .select("journeys", ["9b3b12d3"])
        .customer_key("spring-2026-content");
    let created = harness
        .client()
        .packages()
        .create_job(&request)
        .await
        .unwrap();

    assert!(!created.is_deduplicated);
    assert_eq!(created.job.id, 1_001_234);
    assert_eq!(created.job.status, PackagingJobStatus::Pending);
    assert!(!created.job.status.is_terminal());
    assert_eq!(created.job.definition_snapshot, SNAPSHOT);
    assert_eq!(created.job.packaged_date, None);
    assert!(created.job.warnings.is_empty());
}

#[tokio::test]
async fn create_job_omits_an_absent_customer_key_and_reports_a_match() {
    let harness = TestHarness::start().await;
    Mock::given(method("POST"))
        .and(path("/packaging/v1/packaging/jobs"))
        .and(body_json(json!({
            "packagingDefinitionName": "P",
            "selectedEntities": {}
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "job": completed_job(), "isDeduplicated": true })),
        )
        .mount(&harness.server)
        .await;

    let created = harness
        .client()
        .packages()
        .create_job(&PackagingJobRequest::new("P"))
        .await
        .unwrap();
    assert!(created.is_deduplicated);
    assert!(created.job.status.is_terminal());
}

#[tokio::test]
async fn list_jobs_sends_paging_and_status() {
    let harness = TestHarness::start().await;
    Mock::given(method("GET"))
        .and(path("/packaging/v1/packaging/jobs"))
        .and(query_param("$page", "2"))
        .and(query_param("$pagesize", "200"))
        .and(query_param("status", "Completed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 2, "pageSize": 200, "count": 201, "items": [completed_job()]
        })))
        .expect(1)
        .mount(&harness.server)
        .await;

    let query = PackagingJobQuery::new()
        .page(2)
        .page_size(200)
        .status(PackagingJobStatus::Completed);
    let page = harness.client().packages().list_jobs(&query).await.unwrap();
    assert_eq!(page.count, Some(201));
    assert_eq!(page.page_size, Some(200));
    assert_eq!(
        page.items[0].expire_date.as_deref(),
        Some("2026-11-13T15:05:30Z")
    );
}

#[tokio::test]
async fn list_jobs_without_filters_has_no_query_string() {
    let harness = TestHarness::start().await;
    Mock::given(method("GET"))
        .and(path("/packaging/v1/packaging/jobs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "page": 1, "pageSize": 50, "count": 0, "items": []
        })))
        .mount(&harness.server)
        .await;

    let client = harness.client();
    let page = client
        .packages()
        .list_jobs(&PackagingJobQuery::new())
        .await
        .unwrap();
    assert!(page.items.is_empty());
    let requests = harness.server.received_requests().await.unwrap();
    assert_eq!(requests.last().unwrap().url.query(), None);
}

#[tokio::test]
async fn get_job_parses_warnings_and_a_status_added_later() {
    let harness = TestHarness::start().await;
    let mut job = completed_job();
    job["status"] = json!("Cancelled");
    job["customerKey"] = json!(null);
    job["warnings"] = json!([{
        "code": "UNSUPPORTED", "message": "Skipped an activity", "elementType": "automations"
    }]);
    Mock::given(method("GET"))
        .and(path("/packaging/v1/packaging/jobs/1001234"))
        .respond_with(ResponseTemplate::new(200).set_body_json(job))
        .mount(&harness.server)
        .await;

    let job = harness
        .client()
        .packages()
        .get_job(1_001_234)
        .await
        .unwrap();
    assert_eq!(
        job.status,
        PackagingJobStatus::Other("Cancelled".to_string())
    );
    assert_eq!(job.status.as_str(), "Cancelled");
    assert!(!job.status.is_terminal());
    assert_eq!(job.customer_key, None);
    assert_eq!(job.warnings[0].code, "UNSUPPORTED");
    assert_eq!(job.warnings[0].message, "Skipped an activity");
    assert_eq!(job.warnings[0].element_type, "automations");
}

#[tokio::test]
async fn download_returns_the_whole_package() {
    let harness = TestHarness::start().await;
    let package = json!({
        "appVersion": "1.0.0.0",
        "id": "1001234",
        "name": "Spring 2026 content",
        "version": 1,
        "modelVersion": "9",
        "references": { "categories/12345": [] },
        "input": [],
        "config": { "preserveCategories": true, "storeImagesAsReferences": false },
        "entities": { "assets": {}, "categories": { "12345": {
            "issues": [], "originID": "12345", "originEID": "mc7k2q9xw4b8n3d6f1hexample",
            "data": { "parentId": "{{mcpm#/entities/categories/12345/data/id}}" }
        }}},
        "selectedEntities": { "assets": [12345], "categories": ["12345"] }
    });
    Mock::given(method("GET"))
        .and(path("/packaging/v1/packaging/jobs/1001234/package"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&package))
        .expect(1)
        .mount(&harness.server)
        .await;

    let downloaded = harness
        .client()
        .packages()
        .for_business_unit("7654321")
        .download(1_001_234)
        .await
        .unwrap();
    assert_eq!(downloaded, package);
}

#[tokio::test]
async fn download_of_an_expired_package_is_a_410() {
    let harness = TestHarness::start().await;
    Mock::given(method("GET"))
        .and(path("/packaging/v1/packaging/jobs/7/package"))
        .respond_with(ResponseTemplate::new(410).set_body_json(json!({
            "message": "The requested package is no longer available.",
            "errorcode": 0,
            "documentation": ""
        })))
        .mount(&harness.server)
        .await;

    let error = harness.client().packages().download(7).await.unwrap_err();
    assert!(
        matches!(&error, MarketingCloudError::Api { status: 410, message, .. }
            if message == "The requested package is no longer available."),
        "{error:?}"
    );
}
