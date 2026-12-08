//! Composite Graph apply lane: a Postgres child whose parent has no
//! Salesforce ID yet is written together with the parent in one graph.

mod support;

use async_trait::async_trait;
use force::{
    auth::{AccessToken, Authenticator, TokenResponse},
    client::{ForceClient, builder},
    error::Result as ForceResult,
};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, method, path},
};

use force_sync::{
    ChangeEnvelope, ChangeOperation, ForceSyncError, ObjectSync, PgStore, SourceCursor,
    SourceSystem, SyncEngine, SyncKey, jiff::Timestamp,
};

const OPP_ID: &str = "006000000000001AAA";
const OLI_ID: &str = "00k000000000001AAA";
const OPP_2_ID: &str = "006000000000002AAA";
const OLI_2_ID: &str = "00k000000000002AAA";
const GRAPH_PATH: &str = "/services/data/v68.0/composite/graph";
const OPP_PATH: &str = "/services/data/v68.0/sobjects/Opportunity/ExternalId__c/opp-1";
const OLI_PATH: &str = "/services/data/v68.0/sobjects/OpportunityLineItem/ExternalId__c/oli-1";

#[derive(Debug, Clone)]
struct MockAuthenticator {
    instance_url: String,
}

#[async_trait]
impl Authenticator for MockAuthenticator {
    async fn authenticate(&self) -> ForceResult<AccessToken> {
        Ok(AccessToken::from_response(TokenResponse {
            access_token: secrecy::SecretString::new("test_token".into()),
            instance_url: self.instance_url.clone(),
            token_type: "Bearer".to_string(),
            issued_at: "1704067200000".to_string(),
            signature: "test_sig".to_string(),
            expires_in: Some(7200),
            refresh_token: None,
        }))
    }

    async fn refresh(&self) -> ForceResult<AccessToken> {
        self.authenticate().await
    }
}

async fn test_client(mock_server: &MockServer) -> ForceClient<MockAuthenticator> {
    builder()
        .authenticate(MockAuthenticator {
            instance_url: mock_server.uri(),
        })
        .build()
        .await
        .unwrap_or_else(|error| panic!("unexpected client build error: {error}"))
}

fn opportunity() -> Value {
    json!({"Name": "Deal", "StageName": "Prospecting"})
}

fn line_item() -> Value {
    json!({"Quantity": 2, "OpportunityId": "opp-1"})
}

async fn insert_outbox_row(
    pool: &deadpool_postgres::Pool,
    object_name: &str,
    external_id: &str,
    cursor: &str,
    payload: &Value,
) -> Result<(), ForceSyncError> {
    pool.get()
        .await?
        .execute(
            "insert into force_sync_outbox
                (tenant, object_name, external_id, source_cursor, op, tombstone, payload)
             values ('tenant', $1, $2, $3, 'upsert', false, $4::jsonb)",
            &[&object_name, &external_id, &cursor, payload],
        )
        .await?;
    Ok(())
}

async fn engine(
    mock_server: &MockServer,
) -> Result<(SyncEngine<MockAuthenticator>, deadpool_postgres::Pool), ForceSyncError> {
    let pool = support::postgres::test_pool();
    support::postgres::reset_schema(&pool).await?;
    force_sync::migrate(&pool).await?;
    let engine = SyncEngine::builder(test_client(mock_server).await)
        .postgres(PgStore::new(pool.clone()))
        .object(ObjectSync::new("Opportunity").external_id("ExternalId__c"))
        .object(
            ObjectSync::new("OpportunityLineItem")
                .external_id("ExternalId__c")
                .parent("OpportunityId", "Opportunity"),
        )
        .build()?;
    Ok((engine, pool))
}

async fn link(
    pool: &deadpool_postgres::Pool,
    object_name: &str,
    external_id: &str,
) -> Result<Option<(Option<String>, Option<String>)>, ForceSyncError> {
    let row = pool
        .get()
        .await?
        .query_opt(
            "select salesforce_id, last_source_cursor from sync_link
             where tenant = 'tenant' and object_name = $1 and external_id = $2",
            &[&object_name, &external_id],
        )
        .await?;
    Ok(row.map(|row| (row.get(0), row.get(1))))
}

async fn record_state(
    pool: &deadpool_postgres::Pool,
    object_name: &str,
) -> Result<Option<Value>, ForceSyncError> {
    let row = pool
        .get()
        .await?
        .query_opt(
            "select payload from sync_record_state
             where tenant = 'tenant' and object_name = $1",
            &[&object_name],
        )
        .await?;
    Ok(row.map(|row| row.get(0)))
}

async fn tasks(
    pool: &deadpool_postgres::Pool,
) -> Result<Vec<(String, String, Option<String>)>, ForceSyncError> {
    let rows = pool
        .get()
        .await?
        .query(
            "select j.object_name, t.status, t.last_error
             from sync_task t
             join sync_journal j on (t.payload->>'journal_id')::bigint = j.journal_id
             order by t.task_id",
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect())
}

fn graph_request() -> Value {
    json!({"graphs": [{
        "graphId": "force_sync",
        "compositeRequest": [
            {
                "method": "PATCH",
                "url": "/services/data/v68.0/sobjects/Opportunity/ExternalId__c/opp-1",
                "referenceId": "parent0",
                "body": opportunity()
            },
            {
                "method": "PATCH",
                "url": "/services/data/v68.0/sobjects/OpportunityLineItem/ExternalId__c/oli-1",
                "referenceId": "child",
                "body": {"Quantity": 2, "OpportunityId": "@{parent0.id}"}
            }
        ]
    }]})
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_child_before_its_parent_writes_both_in_one_graph() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .and(body_json(graph_request()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"graphs": [{
            "graphId": "force_sync",
            "isSuccessful": true,
            "graphResponse": {"compositeResponse": [
                {"referenceId": "parent0", "httpStatusCode": 201,
                 "body": {"id": OPP_ID, "created": true, "success": true, "errors": []}},
                {"referenceId": "child", "httpStatusCode": 201,
                 "body": {"id": OLI_ID, "created": true, "success": true, "errors": []}}
            ]}
        }]})))
        .expect(1)
        .mount(&mock_server)
        .await;
    // The parent's own task finds its state already written.
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);

    assert_eq!(engine.run_apply_once().await?, 1, "the child task applies");
    assert_eq!(
        link(&pool, "OpportunityLineItem", "oli-1").await?,
        Some((
            Some(OLI_ID.to_owned()),
            Some("postgres-lsn:lsn-1".to_owned())
        ))
    );
    assert_eq!(
        link(&pool, "Opportunity", "opp-1").await?,
        Some((
            Some(OPP_ID.to_owned()),
            Some("postgres-lsn:lsn-2".to_owned())
        ))
    );
    assert_eq!(
        record_state(&pool, "OpportunityLineItem").await?,
        Some(line_item()),
        "the stored state keeps the parent's external ID"
    );
    assert_eq!(
        record_state(&pool, "Opportunity").await?,
        Some(opportunity())
    );

    assert_eq!(
        engine.run_apply_once().await?,
        0,
        "the parent task is a no-op"
    );
    assert_eq!(
        tasks(&pool).await?,
        [
            ("OpportunityLineItem".to_owned(), "done".to_owned(), None),
            ("Opportunity".to_owned(), "done".to_owned(), None)
        ]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_child_of_a_linked_parent_writes_through_rest_with_its_id() -> Result<(), ForceSyncError>
{
    let mock_server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .and(body_json(opportunity()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": OPP_ID, "success": true, "created": true, "errors": []
        })))
        .expect(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(OLI_PATH))
        .and(body_json(json!({"Quantity": 2, "OpportunityId": OPP_ID})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": OLI_ID, "success": true, "created": true, "errors": []
        })))
        .expect(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-1", &opportunity()).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-2", &line_item()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);

    assert_eq!(engine.run_apply_once().await?, 1);
    assert_eq!(engine.run_apply_once().await?, 1);
    assert_eq!(
        link(&pool, "OpportunityLineItem", "oli-1").await?,
        Some((
            Some(OLI_ID.to_owned()),
            Some("postgres-lsn:lsn-2".to_owned())
        ))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_rolled_back_graph_fails_the_child_with_the_failed_node() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"graphs": [{
            "graphId": "force_sync",
            "isSuccessful": false,
            "graphResponse": {"compositeResponse": [
                {"referenceId": "parent0", "httpStatusCode": 400, "body": [
                    {"errorCode": "PROCESSING_HALTED", "message": "rolled back"}
                ]},
                {"referenceId": "child", "httpStatusCode": 400, "body": [
                    {"errorCode": "FIELD_INTEGRITY_EXCEPTION", "message": "no pricebook entry"}
                ]}
            ]}
        }]})))
        .expect(1)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);

    assert_eq!(engine.run_apply_once().await?, 0);
    let tasks = tasks(&pool).await?;
    assert_eq!(tasks[0].1, "failed");
    assert_eq!(
        tasks[0].2.as_deref(),
        Some(
            "Composite Graph rolled back: OpportunityLineItem oli-1: \
             FIELD_INTEGRITY_EXCEPTION: no pricebook entry"
        )
    );
    assert_eq!(tasks[1].1, "ready", "the parent's own task is untouched");
    assert_eq!(link(&pool, "Opportunity", "opp-1").await?, None);
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_child_of_an_unknown_parent_fails_without_a_call() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 1);

    assert_eq!(engine.run_apply_once().await?, 0);
    let tasks = tasks(&pool).await?;
    assert_eq!(
        tasks,
        [(
            "OpportunityLineItem".to_owned(),
            "failed".to_owned(),
            Some(
                "parent Opportunity opp-1 has no Salesforce ID and no Postgres change to write"
                    .to_owned()
            )
        )]
    );
    assert!(
        mock_server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
    Ok(())
}

fn graph_success() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"graphs": [{
        "graphId": "force_sync",
        "isSuccessful": true,
        "graphResponse": {"compositeResponse": [
            {"referenceId": "parent0", "httpStatusCode": 201,
             "body": {"id": OPP_ID, "created": true, "success": true, "errors": []}},
            {"referenceId": "child", "httpStatusCode": 201,
             "body": {"id": OLI_ID, "created": true, "success": true, "errors": []}}
        ]}
    }]}))
}

fn upserted(id: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": id, "success": true, "created": false, "errors": []
    }))
}

/// Journals a Salesforce upsert and enqueues its apply task ahead of the
/// others.
async fn salesforce_change(
    pool: &deadpool_postgres::Pool,
    object_name: &str,
    external_id: &str,
    replay_id: i64,
    payload: Value,
) -> Result<(), ForceSyncError> {
    let store = PgStore::new(pool.clone());
    let envelope = ChangeEnvelope::new(
        SyncKey::new("tenant", object_name, external_id)?,
        SourceSystem::Salesforce,
        ChangeOperation::Upsert,
        Timestamp::now(),
        payload,
    )
    .with_cursor(SourceCursor::SalesforceReplayId(replay_id));
    let journal_id = store.append_journal(&envelope).await?;
    store.enqueue_apply_task(journal_id, 10).await?;
    Ok(())
}

async fn object_state(
    pool: &deadpool_postgres::Pool,
    object_name: &str,
    external_id: &str,
) -> Result<Option<Value>, ForceSyncError> {
    let row = pool
        .get()
        .await?
        .query_opt(
            "select payload from sync_record_state
             where tenant = 'tenant' and object_name = $1 and external_id = $2",
            &[&object_name, &external_id],
        )
        .await?;
    Ok(row.map(|row| row.get(0)))
}

async fn conflict_count(pool: &deadpool_postgres::Pool) -> Result<i64, ForceSyncError> {
    Ok(pool
        .get()
        .await?
        .query_one("select count(*) from sync_conflict", &[])
        .await?
        .get(0))
}

async fn request_bodies(mock_server: &MockServer, request_path: &str) -> Vec<Value> {
    mock_server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| request.url.path() == request_path)
        .filter_map(|request| serde_json::from_slice(&request.body).ok())
        .collect()
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_graph_folds_every_pending_parent_change() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    let folded = json!({"Name": "Deal", "StageName": "Prospecting", "Description": "Big"});
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .and(body_json(json!({"graphs": [{
            "graphId": "force_sync",
            "compositeRequest": [
                {
                    "method": "PATCH",
                    "url": "/services/data/v68.0/sobjects/Opportunity/ExternalId__c/opp-1",
                    "referenceId": "parent0",
                    "body": folded
                },
                {
                    "method": "PATCH",
                    "url": "/services/data/v68.0/sobjects/OpportunityLineItem/ExternalId__c/oli-1",
                    "referenceId": "child",
                    "body": {"Quantity": 2, "OpportunityId": "@{parent0.id}"}
                }
            ]
        }]})))
        .respond_with(graph_success())
        .expect(1)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    insert_outbox_row(
        &pool,
        "Opportunity",
        "opp-1",
        "lsn-3",
        &json!({"Description": "Big"}),
    )
    .await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 3);

    assert_eq!(engine.run_apply_once().await?, 1, "the child task applies");
    assert_eq!(
        object_state(&pool, "Opportunity", "opp-1").await?,
        Some(folded),
        "the parent keeps the fields of its earlier change"
    );
    assert_eq!(
        link(&pool, "Opportunity", "opp-1").await?,
        Some((
            Some(OPP_ID.to_owned()),
            Some("postgres-lsn:lsn-3".to_owned())
        ))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_salesforce_echo_keeps_the_parent_external_id() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .respond_with(graph_success())
        .expect(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(upserted(OPP_ID))
        .mount(&mock_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(OLI_PATH))
        .respond_with(upserted(OLI_ID))
        .expect(1)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);
    assert_eq!(engine.run_apply_once().await?, 1);

    // The CDC echo of the child names its parent by Salesforce ID.
    salesforce_change(
        &pool,
        "OpportunityLineItem",
        "oli-1",
        1,
        json!({"Quantity": 2, "OpportunityId": OPP_ID}),
    )
    .await?;
    engine.run_apply_once().await?;
    assert_eq!(conflict_count(&pool).await?, 0, "the echo is no conflict");
    assert_eq!(
        object_state(&pool, "OpportunityLineItem", "oli-1").await?,
        Some(line_item()),
        "the stored state keeps the parent's external ID"
    );

    // A later Postgres change still resolves the parent.
    insert_outbox_row(
        &pool,
        "OpportunityLineItem",
        "oli-1",
        "lsn-3",
        &json!({"Description": "Rush"}),
    )
    .await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 1);
    engine.run_apply_once().await?;
    engine.run_apply_once().await?;
    let bodies = request_bodies(&mock_server, OLI_PATH).await;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["OpportunityId"], OPP_ID);
    assert_eq!(bodies[0]["Description"], "Rush");
    let tasks = tasks(&pool).await?;
    assert!(
        tasks.iter().all(|(_, status, _)| status == "done"),
        "{tasks:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_stored_salesforce_parent_id_resolves_through_the_record_map()
-> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    let oli_2_path = "/services/data/v68.0/sobjects/OpportunityLineItem/ExternalId__c/oli-2";
    Mock::given(method("PATCH"))
        .and(path(oli_2_path))
        .respond_with(upserted(OLI_2_ID))
        .expect(1)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    // The parent is unknown when the child's Salesforce change applies.
    salesforce_change(
        &pool,
        "OpportunityLineItem",
        "oli-2",
        1,
        json!({"Id": OLI_2_ID, "Quantity": 1, "OpportunityId": OPP_2_ID}),
    )
    .await?;
    assert_eq!(engine.run_apply_once().await?, 1);
    assert_eq!(
        object_state(&pool, "OpportunityLineItem", "oli-2")
            .await?
            .and_then(|state| state.get("OpportunityId").cloned()),
        Some(json!(OPP_2_ID))
    );

    // A later change event names the parent.
    pool.get()
        .await?
        .execute(
            "insert into sync_salesforce_record (tenant, object_name, salesforce_id, external_id)
             values ('tenant', 'Opportunity', $1, 'opp-2')",
            &[&OPP_2_ID],
        )
        .await?;
    insert_outbox_row(
        &pool,
        "OpportunityLineItem",
        "oli-2",
        "lsn-1",
        &json!({"Description": "Rush"}),
    )
    .await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 1);
    assert_eq!(engine.run_apply_once().await?, 1);
    let bodies = request_bodies(&mock_server, oli_2_path).await;
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["OpportunityId"], OPP_2_ID);
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_child_defers_while_its_parent_applies() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .respond_with(graph_success())
        .expect(0)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-1", &opportunity()).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-2", &line_item()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);
    // Another worker holds the parent's task.
    let store = PgStore::new(pool.clone());
    let leased = store
        .lease_ready_tasks("other-worker", 1, std::time::Duration::from_secs(60))
        .await?;
    assert_eq!(leased.len(), 1);

    assert_eq!(engine.run_apply_once().await?, 0);
    assert_eq!(
        tasks(&pool).await?[1],
        (
            "OpportunityLineItem".to_owned(),
            "ready".to_owned(),
            Some("a parent's own apply is in flight".to_owned())
        )
    );
    let claims: i64 = pool
        .get()
        .await?
        .query_one("select count(*) from sync_graph_claim", &[])
        .await?
        .get(0);
    assert_eq!(claims, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_parent_defers_while_a_graph_claims_it() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(upserted(OPP_ID))
        .expect(1)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);
    // Another worker's graph apply of the child claims the parent.
    let store = PgStore::new(pool.clone());
    let leased = store
        .lease_ready_tasks("other-worker", 1, std::time::Duration::from_secs(60))
        .await?;
    let child_task = leased[0].task_id;
    pool.get()
        .await?
        .execute(
            "insert into sync_graph_claim (tenant, object_name, external_id, claimer_task_id)
             values ('tenant', 'Opportunity', 'opp-1', $1)",
            &[&child_task],
        )
        .await?;

    assert_eq!(engine.run_apply_once().await?, 0);
    assert_eq!(
        tasks(&pool).await?[1],
        (
            "Opportunity".to_owned(),
            "ready".to_owned(),
            Some("record is claimed by a Composite Graph apply".to_owned())
        )
    );

    // Once the claiming task settles, the claim holds nothing.
    store.ack_task(child_task).await?;
    pool.get()
        .await?
        .execute(
            "update sync_task set next_attempt_at = now() where status = 'ready'",
            &[],
        )
        .await?;
    assert_eq!(engine.run_apply_once().await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn parent_tasks_a_graph_covered_do_not_apply_again() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .and(body_json(graph_request()))
        .respond_with(graph_success())
        .expect(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&mock_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(upserted(OPP_ID))
        .expect(0)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    pool.get()
        .await?
        .execute(
            "insert into force_sync_outbox
                (tenant, object_name, external_id, source_cursor, op, tombstone, payload)
             values ('tenant', 'Opportunity', 'opp-1', 'lsn-3', 'delete', true, '{}'::jsonb)",
            &[],
        )
        .await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-4", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 4);

    assert_eq!(engine.run_apply_once().await?, 1, "the graph writes both");
    for _ in 0..3 {
        assert_eq!(engine.run_apply_once().await?, 0, "a covered parent task");
    }
    let tasks = tasks(&pool).await?;
    assert!(
        tasks.iter().all(|(_, status, _)| status == "done"),
        "{tasks:?}"
    );
    assert_eq!(
        link(&pool, "Opportunity", "opp-1").await?,
        Some((
            Some(OPP_ID.to_owned()),
            Some("postgres-lsn:lsn-4".to_owned())
        ))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_postponed_change_still_applies_after_a_later_one() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(ResponseTemplate::new(409))
        .up_to_n_times(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(upserted(OPP_ID))
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(
        &pool,
        "Opportunity",
        "opp-1",
        "lsn-1",
        &json!({"Name": "Deal", "Description": "Big"}),
    )
    .await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 1);
    assert_eq!(engine.run_apply_once().await?, 0, "the first call fails");
    insert_outbox_row(
        &pool,
        "Opportunity",
        "opp-1",
        "lsn-2",
        &json!({"Name": "Deal", "StageName": "Prospecting"}),
    )
    .await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 1);
    assert_eq!(
        engine.run_apply_once().await?,
        1,
        "the later change applies"
    );

    // The postponed change comes due after the later change moved the link.
    pool.get()
        .await?
        .execute(
            "update sync_task set next_attempt_at = now() where status = 'ready'",
            &[],
        )
        .await?;
    engine.run_apply_once().await?;
    let tasks = tasks(&pool).await?;
    assert!(
        tasks.iter().all(|(_, status, _)| status == "done"),
        "{tasks:?}"
    );
    let patches = request_bodies(&mock_server, OPP_PATH).await;
    assert_eq!(
        patches.len(),
        3,
        "the postponed change is retried, not skipped: {patches:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_salesforce_projection_does_not_replay_folded_parent_changes()
-> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(GRAPH_PATH))
        .and(body_json(graph_request()))
        .respond_with(graph_success())
        .expect(1)
        .mount(&mock_server)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(204))
        .expect(0)
        .mount(&mock_server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(upserted(OPP_ID))
        .expect(0)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    pool.get()
        .await?
        .execute(
            "insert into force_sync_outbox
                (tenant, object_name, external_id, source_cursor, op, tombstone, payload)
             values ('tenant', 'Opportunity', 'opp-1', 'lsn-3', 'delete', true, '{}'::jsonb)",
            &[],
        )
        .await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-4", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 4);
    assert_eq!(engine.run_apply_once().await?, 1, "the graph writes both");

    // A Salesforce change with a field the graph did not write projects onto
    // the parent's link before the parent's own tasks run.
    pool.get()
        .await?
        .execute(
            "update sync_task set next_attempt_at = now() + interval '1 hour'
             where status = 'ready'",
            &[],
        )
        .await?;
    salesforce_change(
        &pool,
        "Opportunity",
        "opp-1",
        7,
        json!({"Id": OPP_ID, "Name": "Deal", "StageName": "Prospecting", "Amount": 10}),
    )
    .await?;
    engine.run_apply_once().await?;
    pool.get()
        .await?
        .execute(
            "update sync_task set next_attempt_at = now() where status = 'ready'",
            &[],
        )
        .await?;
    for _ in 0..3 {
        assert_eq!(engine.run_apply_once().await?, 0, "a folded parent task");
    }
    let tasks = tasks(&pool).await?;
    assert!(
        tasks.iter().all(|(_, status, _)| status == "done"),
        "{tasks:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_parent_leased_while_a_claim_commits_waits_and_defers() -> Result<(), ForceSyncError> {
    let mock_server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path(OPP_PATH))
        .respond_with(upserted(OPP_ID))
        .expect(0)
        .mount(&mock_server)
        .await;

    let (engine, pool) = engine(&mock_server).await?;
    insert_outbox_row(&pool, "OpportunityLineItem", "oli-1", "lsn-1", &line_item()).await?;
    insert_outbox_row(&pool, "Opportunity", "opp-1", "lsn-2", &opportunity()).await?;
    assert_eq!(engine.run_capture_postgres_once().await?, 2);
    let store = PgStore::new(pool.clone());
    let leased = store
        .lease_ready_tasks("other-worker", 1, std::time::Duration::from_secs(60))
        .await?;
    let child_task = leased[0].task_id;

    // Another worker is writing its claim on the parent: it holds the record
    // key and has not committed yet.
    let mut claimer = pool.get().await?;
    let claim = claimer.transaction().await?;
    claim
        .execute(
            "select pg_advisory_xact_lock(hashtextextended($1 || chr(31) || $2 || chr(31) || $3, 0))",
            &[&"tenant", &"Opportunity", &"opp-1"],
        )
        .await?;
    claim
        .execute(
            "insert into sync_graph_claim (tenant, object_name, external_id, claimer_task_id)
             values ('tenant', 'Opportunity', 'opp-1', $1)",
            &[&child_task],
        )
        .await?;

    let apply = tokio::spawn({
        let engine = engine.clone();
        async move { engine.run_apply_once().await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!apply.is_finished(), "the claim check waits for the claim");
    claim.commit().await?;
    let applied = apply
        .await
        .unwrap_or_else(|error| panic!("apply task panicked: {error}"))?;
    assert_eq!(applied, 0);
    assert_eq!(
        tasks(&pool).await?[1],
        (
            "Opportunity".to_owned(),
            "ready".to_owned(),
            Some("record is claimed by a Composite Graph apply".to_owned())
        )
    );
    Ok(())
}
