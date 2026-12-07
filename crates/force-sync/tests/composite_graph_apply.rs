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

use force_sync::{ForceSyncError, ObjectSync, PgStore, SyncEngine};

const OPP_ID: &str = "006000000000001AAA";
const OLI_ID: &str = "00k000000000001AAA";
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
