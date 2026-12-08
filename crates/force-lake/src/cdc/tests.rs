//! Sink tests: a wiremock org, a mock catalog and a mock merge runner.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use arrow_array::{Array, Int64Array, RecordBatch, StringArray};
use async_trait::async_trait;
use force::auth::{AccessToken, Authenticator, TokenResponse};
use force_pubsub::apache_avro::Schema as AvroSchema;
use force_pubsub::{EventMessage, PubSubError, PubSubEvent, ReplayId, ReplayPreset};
use futures::stream;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex, query_param_contains};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::catalog::MockCatalog;
use crate::test_fixtures::{describe_json, field_json};

#[derive(Debug, Clone)]
struct TestAuth {
    instance_url: String,
}

#[async_trait]
impl Authenticator for TestAuth {
    async fn authenticate(&self) -> force::error::Result<AccessToken> {
        Ok(AccessToken::from_response(TokenResponse {
            access_token: secrecy::SecretString::new("token".to_owned().into()),
            instance_url: self.instance_url.clone(),
            token_type: "Bearer".to_owned(),
            issued_at: "1704067200000".to_owned(),
            signature: "sig".to_owned(),
            expires_in: Some(7200),
            refresh_token: None,
        }))
    }

    async fn refresh(&self) -> force::error::Result<AccessToken> {
        self.authenticate().await
    }
}

type Sink = CdcSink<TestAuth, MockCatalog, MockMergeRunner>;

struct Harness {
    server: MockServer,
    sink: Sink,
    catalog: MockCatalog,
    merger: MockMergeRunner,
}

fn lake_config() -> LakeConfig {
    LakeConfig::builder()
        .namespace("analytics")
        .table_bucket_arn("arn:aws:s3tables:us-east-1:1:bucket/lake")
        .warehouse("s3://lake/wh")
        .region("us-east-1")
        .build()
        .unwrap()
}

async fn harness(cdc: CdcConfig) -> Harness {
    let server = MockServer::start().await;
    let describe = describe_json(
        "Account",
        vec![
            field_json("Id", "id", json!({"nillable": false})),
            field_json("Name", "string", json!({"nillable": false})),
            field_json("Phone", "phone", json!({})),
            field_json("NumberOfEmployees", "int", json!({})),
            field_json("BillingAddress", "address", json!({})),
        ],
    );
    Mock::given(method("GET"))
        .and(path_regex(r"/sobjects/Account/describe$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(describe))
        .mount(&server)
        .await;
    let client = force::client::builder()
        .authenticate(TestAuth {
            instance_url: server.uri(),
        })
        .build()
        .await
        .unwrap();
    let catalog = MockCatalog::new();
    let merger = MockMergeRunner::new();
    let config = lake_config();
    let target = merge_target(&config).unwrap();
    let sink = CdcSink::new(client, config, cdc, catalog.clone(), merger.clone(), target);
    Harness {
        server,
        sink,
        catalog,
        merger,
    }
}

fn avro_schema() -> AvroSchema {
    AvroSchema::parse_str(
        r#"{
        "type": "record", "name": "AccountChangeEvent",
        "fields": [
            {"name": "ChangeEventHeader", "type": {"type": "record", "name": "ChangeEventHeader",
                "fields": [{"name": "entityName", "type": "string"}]}},
            {"name": "Name", "type": ["null", "string"], "default": null},
            {"name": "Phone", "type": ["null", "string"], "default": null},
            {"name": "NumberOfEmployees", "type": ["null", "int"], "default": null},
            {"name": "BillingAddress", "type": ["null", {"type": "record", "name": "Address",
                "fields": [{"name": "City", "type": ["null", "string"], "default": null}]}],
                "default": null}
        ]}"#,
    )
    .unwrap()
}

fn payload(entity: &str, change_type: &str, ids: &[&str], changed: &[&str], body: Value) -> Value {
    let mut payload = body;
    payload["ChangeEventHeader"] = json!({
        "entityName": entity,
        "recordIds": ids,
        "changeType": change_type,
        "commitTimestamp": 1_712_693_965_000_i64,
        "changedFields": changed,
        "nulledFields": [],
        "diffFields": []
    });
    payload
}

fn decode(payload: Value) -> ChangeEvent {
    ChangeEvent::decode(&avro_schema(), payload).unwrap()
}

fn replay(byte: u8) -> ReplayId {
    ReplayId::from_bytes(vec![0, byte])
}

fn rows(data: &SnapshotData) -> Vec<RecordBatch> {
    ParquetRecordBatchReaderBuilder::try_new(bytes::Bytes::from(data.parquet.clone()))
        .unwrap()
        .build()
        .unwrap()
        .map(|batch| batch.unwrap())
        .collect()
}

fn strings(batch: &RecordBatch, column: &str) -> Vec<Option<String>> {
    let array = batch
        .column_by_name(column)
        .unwrap()
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    (0..array.len())
        .map(|i| (!array.is_null(i)).then(|| array.value(i).to_owned()))
        .collect()
}

fn changes_commits(catalog: &MockCatalog) -> Vec<SnapshotData> {
    catalog
        .log()
        .snapshots
        .into_iter()
        .filter(|s| s.table == "Account_changes")
        .collect()
}

#[test]
fn topic_names_follow_the_standard_channels() {
    assert_eq!(change_event_topic("Account"), "/data/AccountChangeEvent");
    assert_eq!(
        change_event_topic("Invoice__c"),
        "/data/Invoice__ChangeEvent"
    );
}

#[test]
fn config_builder_sets_each_option() {
    let config = CdcConfig::new()
        .max_batch_events(0)
        .batch_window(Duration::from_millis(5))
        .start(CdcStart::Earliest)
        .changes_suffix("_cdc");
    assert_eq!(config.max_batch_events, 1);
    assert_eq!(config.batch_window, Duration::from_millis(5));
    assert_eq!(config.start, CdcStart::Earliest);
    assert_eq!(config.changes_suffix, "_cdc");
}

#[test]
fn hex_round_trips_and_rejects_bad_input() {
    assert_eq!(hex_encode(&[0, 0xab, 0x10]), "00ab10");
    assert_eq!(hex_decode("00ab10").unwrap(), vec![0, 0xab, 0x10]);
    assert!(hex_decode("abc").is_err());
    assert!(hex_decode("zz").is_err());
    assert_eq!(soql_escape(r"a'b\c"), r"a\'b\\c");
}

#[test]
fn merge_target_reads_the_bucket_from_the_arn() {
    let target = merge_target(&lake_config()).unwrap();
    assert_eq!(target.catalog, "s3tablescatalog/lake");
    assert_eq!(target.database, "analytics");

    let bad = LakeConfig::builder()
        .namespace("analytics")
        .table_bucket_arn("arn:aws:s3tables:us-east-1:1:table/x")
        .warehouse("s3://lake/wh")
        .region("us-east-1")
        .build()
        .unwrap();
    assert!(matches!(merge_target(&bad), Err(LakeError::Config(_))));
}

#[tokio::test]
async fn open_creates_both_tables_and_starts_from_the_configured_preset() {
    let h = harness(CdcConfig::new().start(CdcStart::Earliest)).await;
    let table = h.sink.open("Account").await.unwrap();
    assert_eq!(table.object(), "Account");
    assert_eq!(table.changes_table(), "Account_changes");
    assert_eq!(table.next_batch(), 1);
    assert!(matches!(table.resume(), ReplayPreset::Earliest));
    assert_eq!(h.catalog.log().ensured, ["Account", "Account_changes"]);
    assert!(
        table
            .changes_schema()
            .iceberg()
            .field_by_name(OP_COLUMN)
            .is_some()
    );
    assert!(
        table
            .base_schema()
            .iceberg()
            .field_by_name(OP_COLUMN)
            .is_none()
    );
    assert_eq!(h.merger.statements(), Vec::<String>::new());

    let h = harness(CdcConfig::new()).await;
    let table = h.sink.open("Account").await.unwrap();
    assert!(matches!(table.resume(), ReplayPreset::Latest));
    let _ = (
        h.sink.config(),
        h.sink.catalog(),
        h.sink.merger(),
        &h.server,
    );
}

async fn seed_checkpoint(catalog: &MockCatalog, props: &[(&str, &str)]) {
    let mut data = SnapshotData::new("Account_changes", Vec::new(), 0);
    for (k, v) in props {
        data = data.with_property(*k, *v);
    }
    catalog.commit_snapshot(&data).await.unwrap();
}

#[tokio::test]
async fn open_resumes_from_the_checkpoint_and_merges_the_last_batch_again() {
    let h = harness(CdcConfig::new()).await;
    seed_checkpoint(
        &h.catalog,
        &[(BATCH_PROPERTY, "4"), (REPLAY_PROPERTY, "00ff")],
    )
    .await;
    let table = h.sink.open("Account").await.unwrap();
    assert_eq!(table.next_batch(), 5);
    assert!(matches!(table.resume(), ReplayPreset::Custom(id) if id.as_bytes() == [0, 0xff]));
    let statements = h.merger.statements();
    assert_eq!(statements.len(), 1);
    assert!(
        statements[0].contains("\"_sf_batch\" = 4"),
        "{}",
        statements[0]
    );
}

#[tokio::test]
async fn open_ignores_a_snapshot_without_a_checkpoint() {
    let h = harness(CdcConfig::new()).await;
    seed_checkpoint(&h.catalog, &[("other", "x")]).await;
    let table = h.sink.open("Account").await.unwrap();
    assert_eq!(table.next_batch(), 1);
}

#[tokio::test]
async fn open_rejects_a_malformed_checkpoint() {
    for props in [
        vec![(BATCH_PROPERTY, "four"), (REPLAY_PROPERTY, "00")],
        vec![(BATCH_PROPERTY, "4")],
        vec![(BATCH_PROPERTY, "4"), (REPLAY_PROPERTY, "0g")],
    ] {
        let h = harness(CdcConfig::new()).await;
        seed_checkpoint(&h.catalog, &props).await;
        let err = h.sink.open("Account").await.unwrap_err();
        assert!(matches!(err, LakeError::Cdc(_)), "{err}");
    }
}

#[tokio::test]
async fn apply_commits_folded_rows_with_the_checkpoint_then_merges() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = vec![
        decode(payload(
            "Account",
            "CREATE",
            &["001A"],
            &[],
            json!({"Name": "Acme", "Phone": null, "NumberOfEmployees": 5, "BillingAddress": null}),
        )),
        // Bits 1 (Name) and 3 (NumberOfEmployees).
        decode(payload(
            "Account",
            "UPDATE",
            &["001A"],
            &["0xa"],
            json!({"Name": "Acme 2", "NumberOfEmployees": 7}),
        )),
        decode(payload(
            "Account",
            "UPDATE",
            &["001B"],
            &["0x4"],
            json!({"Phone": "555"}),
        )),
        decode(payload("Account", "DELETE", &["001C"], &[], json!({}))),
        decode(payload("Contact", "DELETE", &["003A"], &[], json!({}))),
    ];
    let report = h.sink.apply(&mut table, &events, &replay(9)).await.unwrap();
    assert_eq!(
        report,
        CdcBatchReport {
            batch: 1,
            events: 5,
            records: 3,
            upserts: 2,
            deletes: 1,
            refetched: 0,
            overflow_events: 0,
            merged: true,
        }
    );
    assert_eq!(table.next_batch(), 2);
    assert!(matches!(table.resume(), ReplayPreset::Custom(id) if id.as_bytes() == [0, 9]));

    let commits = changes_commits(&h.catalog);
    assert_eq!(commits.len(), 1);
    assert_eq!(
        commits[0].properties,
        BTreeMap::from([
            (BATCH_PROPERTY.to_owned(), "1".to_owned()),
            (REPLAY_PROPERTY.to_owned(), "0009".to_owned()),
        ])
    );
    let batches = rows(&commits[0]);
    let batch = &batches[0];
    assert_eq!(
        strings(batch, "Id"),
        [
            Some("001A".into()),
            Some("001B".into()),
            Some("001C".into())
        ]
    );
    assert_eq!(
        strings(batch, OP_COLUMN),
        [Some("U".into()), Some("U".into()), Some("D".into())]
    );
    assert_eq!(strings(batch, "Name"), [Some("Acme 2".into()), None, None]);
    assert_eq!(strings(batch, "Phone"), [None, Some("555".into()), None]);
    assert_eq!(
        strings(batch, FIELDS_COLUMN),
        [
            Some(",BillingAddress,Id,Name,NumberOfEmployees,Phone,".into()),
            Some(",Id,Phone,".into()),
            None
        ]
    );
    let batch_col = batch
        .column_by_name(BATCH_COLUMN)
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert!(batch_col.iter().all(|v| v == Some(1)));

    let statements = h.merger.statements();
    assert_eq!(statements.len(), 1);
    assert!(statements[0].contains("\"_sf_batch\" = 1"));
    assert!(statements[0].contains("\"s3tablescatalog/lake\".\"analytics\".\"Account\" AS t"));
}

#[tokio::test]
async fn apply_refetches_gaps_and_compound_changes() {
    let h = harness(CdcConfig::new()).await;
    Mock::given(method("GET"))
        .and(path_regex(r"/query/?$"))
        .and(query_param_contains("q", "WHERE Id IN ('001A', '001B')"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "totalSize": 1,
            "done": false,
            "nextRecordsUrl": "/services/data/v68.0/query/01g-2000",
            "records": [{
                "attributes": {"type": "Account"},
                "Id": "001A000000000001AAA",
                "Name": "Fresh",
                "Phone": null,
                "NumberOfEmployees": 9,
                "BillingAddress": {"city": "Paris"}
            }]
        })))
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"/query/01g-2000$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "totalSize": 1, "done": true, "records": []
        })))
        .mount(&h.server)
        .await;

    let mut table = h.sink.open("Account").await.unwrap();
    let events = vec![
        // Bit 4 is BillingAddress; nested bit 0 is City.
        decode(payload(
            "Account",
            "UPDATE",
            &["001A"],
            &["4-0x1"],
            json!({"BillingAddress": {"City": "Paris"}}),
        )),
        decode(payload("Account", "GAP_UPDATE", &["001B"], &[], json!({}))),
        decode(payload("Account", "GAP_OVERFLOW", &[], &[], json!({}))),
    ];
    let report = h.sink.apply(&mut table, &events, &replay(1)).await.unwrap();
    assert_eq!(report.refetched, 2);
    assert_eq!(report.upserts, 1);
    assert_eq!(report.deletes, 1);
    assert_eq!(report.overflow_events, 1);

    let batch = &rows(&changes_commits(&h.catalog)[0])[0];
    assert_eq!(
        strings(batch, OP_COLUMN),
        [Some("U".into()), Some("D".into())]
    );
    assert_eq!(
        strings(batch, "Id"),
        [Some("001A000000000001AAA".into()), Some("001B".into())],
        "a refetched 15-character ID takes the canonical 18-character one"
    );
    assert_eq!(strings(batch, "Name"), [Some("Fresh".into()), None]);
    assert_eq!(
        strings(batch, "BillingAddress"),
        [Some(r#"{"city":"Paris"}"#.into()), None]
    );
    assert_eq!(
        strings(batch, FIELDS_COLUMN)[0].as_deref(),
        Some(",BillingAddress,Id,Name,NumberOfEmployees,Phone,")
    );
}

#[tokio::test]
async fn apply_with_only_overflow_moves_the_checkpoint_without_a_merge() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = vec![decode(payload(
        "Account",
        "GAP_OVERFLOW",
        &[],
        &[],
        json!({}),
    ))];
    let report = h.sink.apply(&mut table, &events, &replay(3)).await.unwrap();
    assert_eq!(report.records, 0);
    assert!(!report.merged);
    assert_eq!(report.overflow_events, 1);
    assert_eq!(changes_commits(&h.catalog).len(), 1);
    assert_eq!(h.merger.statements(), Vec::<String>::new());
    assert_eq!(table.next_batch(), 2);
}

#[tokio::test]
async fn apply_rejects_an_event_without_records() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = vec![decode(payload(
        "Account",
        "UPDATE",
        &[],
        &["0x2"],
        json!({"Name": "x"}),
    ))];
    let err = h
        .sink
        .apply(&mut table, &events, &replay(1))
        .await
        .unwrap_err();
    assert!(matches!(err, LakeError::Cdc(_)));
    assert!(changes_commits(&h.catalog).is_empty());
}

#[tokio::test]
async fn a_lost_commit_keeps_the_batch_number_and_checkpoint() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    h.catalog.set_fail_commits(true);
    let events = vec![decode(payload(
        "Account",
        "DELETE",
        &["001A"],
        &[],
        json!({}),
    ))];
    assert!(h.sink.apply(&mut table, &events, &replay(1)).await.is_err());
    assert_eq!(table.next_batch(), 1);
    assert!(matches!(table.resume(), ReplayPreset::Latest));
    assert_eq!(h.merger.statements(), Vec::<String>::new());
}

#[tokio::test]
async fn a_lost_merge_is_run_again_on_open() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    h.merger.set_fail(true);
    let events = vec![decode(payload(
        "Account",
        "DELETE",
        &["001A"],
        &[],
        json!({}),
    ))];
    let err = h
        .sink
        .apply(&mut table, &events, &replay(1))
        .await
        .unwrap_err();
    assert!(matches!(err, LakeError::Merge(_)));

    h.merger.set_fail(false);
    let table = h.sink.open("Account").await.unwrap();
    assert_eq!(table.next_batch(), 2);
    let statements = h.merger.statements();
    assert_eq!(statements.len(), 2);
    assert_eq!(statements[0], statements[1]);
}

fn message(byte: u8, payload: Value) -> PubSubEvent<Value> {
    PubSubEvent::Event(EventMessage {
        payload,
        replay_id: replay(byte),
        schema_id: "s1".to_owned(),
        event_id: format!("e{byte}"),
    })
}

fn schemas() -> HashMap<String, AvroSchema> {
    HashMap::from([("s1".to_owned(), avro_schema())])
}

fn delete(id: &str) -> Value {
    payload("Account", "DELETE", &[id], &[], json!({}))
}

#[tokio::test]
async fn follow_batches_by_size_keepalive_and_stream_end() {
    let h = harness(CdcConfig::new().max_batch_events(2)).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = stream::iter(vec![
        Ok(message(1, delete("001A"))),
        Ok(message(2, delete("001B"))),
        Ok(message(3, delete("001C"))),
        Ok(PubSubEvent::KeepAlive {
            latest_replay_id: None,
        }),
        Ok(PubSubEvent::Reconnected {
            replay_id: replay(3),
            attempt: 1,
        }),
        Ok(message(4, delete("001D"))),
    ]);
    let report = h
        .sink
        .follow(&mut table, events, &schemas(), None)
        .await
        .unwrap();
    let sizes: Vec<_> = report.batches.iter().map(|b| (b.batch, b.events)).collect();
    assert_eq!(sizes, [(1, 2), (2, 1), (3, 1)]);
    let replays: Vec<_> = changes_commits(&h.catalog)
        .iter()
        .map(|c| c.properties[REPLAY_PROPERTY].clone())
        .collect();
    assert_eq!(replays, ["0002", "0003", "0004"]);
}

#[tokio::test]
async fn follow_checkpoints_a_keepalive_before_the_first_change() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    assert!(matches!(table.resume(), ReplayPreset::Latest));
    let events = stream::iter(vec![
        Ok(PubSubEvent::KeepAlive {
            latest_replay_id: Some(replay(7)),
        }),
        Ok(PubSubEvent::KeepAlive {
            latest_replay_id: Some(replay(8)),
        }),
    ]);
    let report = h
        .sink
        .follow(&mut table, events, &schemas(), None)
        .await
        .unwrap();
    assert_eq!(report.batches.len(), 1, "only the first keepalive is kept");
    assert!(matches!(table.resume(), ReplayPreset::Custom(_)));
    let replays: Vec<_> = changes_commits(&h.catalog)
        .iter()
        .map(|c| c.properties[REPLAY_PROPERTY].clone())
        .collect();
    assert_eq!(replays, ["0007"]);
    assert_eq!(h.merger.statements(), Vec::<String>::new());

    let reopened = h.sink.open("Account").await.unwrap();
    assert!(matches!(reopened.resume(), ReplayPreset::Custom(_)));
}

#[tokio::test]
async fn follow_refreshes_an_idle_checkpoint_from_keepalives() {
    let h = harness(CdcConfig::new().keepalive_checkpoint(Duration::ZERO)).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = stream::iter(vec![
        Ok(message(1, delete("001A"))),
        Ok(PubSubEvent::KeepAlive {
            latest_replay_id: Some(replay(7)),
        }),
        Ok(PubSubEvent::KeepAlive {
            latest_replay_id: Some(replay(8)),
        }),
        Ok(PubSubEvent::KeepAlive {
            latest_replay_id: Some(replay(9)),
        }),
    ]);
    let report = h
        .sink
        .follow(&mut table, events, &schemas(), None)
        .await
        .unwrap();
    // The first keepalive closes the pending batch at its event's replay ID.
    assert_eq!(report.batches.len(), 3);
    let replays: Vec<_> = changes_commits(&h.catalog)
        .iter()
        .map(|c| c.properties[REPLAY_PROPERTY].clone())
        .collect();
    assert_eq!(replays, ["0001", "0008", "0009"]);
}

#[tokio::test]
async fn follow_stops_after_max_batches() {
    let h = harness(CdcConfig::new().max_batch_events(1)).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = stream::iter(vec![
        Ok(message(1, delete("001A"))),
        Ok(message(2, delete("001B"))),
        Ok(message(3, delete("001C"))),
    ]);
    let report = h
        .sink
        .follow(&mut table, events, &schemas(), Some(2))
        .await
        .unwrap();
    assert_eq!(report.batches.len(), 2);
    assert_eq!(table.next_batch(), 3);
}

#[tokio::test]
async fn follow_closes_a_batch_when_its_window_ends() {
    let h = harness(CdcConfig::new().batch_window(Duration::from_millis(20))).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let (tx, rx) = futures::channel::mpsc::unbounded();
    tx.unbounded_send(Ok(message(1, delete("001A")))).unwrap();
    let schemas = schemas();
    let follow = h.sink.follow(&mut table, rx, &schemas, Some(1));
    let report = tokio::time::timeout(Duration::from_secs(5), follow)
        .await
        .expect("window closes the batch")
        .unwrap();
    assert_eq!(report.batches.len(), 1);
    drop(tx);
}

#[tokio::test]
async fn follow_returns_stream_and_schema_errors_without_committing() {
    let h = harness(CdcConfig::new()).await;
    let mut table = h.sink.open("Account").await.unwrap();
    let events = stream::iter(vec![
        Ok(message(1, delete("001A"))),
        Err(PubSubError::Config("boom".to_owned())),
    ]);
    let err = h
        .sink
        .follow(&mut table, events, &schemas(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, LakeError::PubSub(ref e) if matches!(**e, PubSubError::Config(_))));
    assert!(changes_commits(&h.catalog).is_empty());

    let events = stream::iter(vec![Ok(message(1, delete("001A")))]);
    let err = h
        .sink
        .follow(&mut table, events, &HashMap::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        LakeError::PubSub(ref e) if matches!(**e, PubSubError::SchemaNotFound { .. })
    ));
}

mod athena {
    use super::*;
    use aws_sdk_athena::config::{BehaviorVersion, Credentials, Region};
    use wiremock::matchers::path;

    fn start() -> wiremock::MockBuilder {
        Mock::given(method("POST")).and(path("/query-executions"))
    }

    fn get() -> wiremock::MockBuilder {
        Mock::given(method("GET")).and(path("/query-executions/q1"))
    }

    fn stop() -> wiremock::MockBuilder {
        Mock::given(method("POST")).and(path("/query-executions/q1/stop"))
    }

    fn service_error(message: &str) -> ResponseTemplate {
        ResponseTemplate::new(400)
            .insert_header("content-type", "application/json")
            .insert_header("x-amzn-errortype", "InvalidRequestException")
            .set_body_json(json!({"message": message}))
    }

    fn client(uri: &str) -> aws_sdk_athena::Client {
        let config = aws_sdk_athena::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .credentials_provider(Credentials::new("akid", "secret", None, None, "test"))
            .endpoint_url(uri)
            .retry_config(aws_sdk_athena::config::retry::RetryConfig::disabled())
            .build();
        aws_sdk_athena::Client::from_conf(config)
    }

    fn runner(uri: &str) -> AthenaMergeRunner {
        AthenaMergeRunner::new(client(uri), merge_target(&lake_config()).unwrap())
            .workgroup("lake")
            .output_location("s3://results/")
            .poll_interval(Duration::from_millis(1))
    }

    fn json_response(body: Value) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/json")
            .set_body_json(body)
    }

    async fn mock_start(server: &MockServer) {
        start()
            .respond_with(json_response(json!({"QueryExecutionId": "q1"})))
            .mount(server)
            .await;
    }

    fn state(state: &str) -> Value {
        json!({"QueryExecution": {"QueryExecutionId": "q1", "Status": {
            "State": state,
            "StateChangeReason": "reason text",
            "AthenaError": {"ErrorMessage": "MERGE failed: bad column"}
        }}})
    }

    #[tokio::test]
    async fn runs_until_the_query_succeeds() {
        let server = MockServer::start().await;
        mock_start(&server).await;
        get()
            .respond_with(json_response(state("RUNNING")))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        get()
            .respond_with(json_response(state("SUCCEEDED")))
            .mount(&server)
            .await;
        let runner = runner(&server.uri());
        assert_eq!(runner.target().catalog, "s3tablescatalog/lake");
        runner.run("MERGE INTO x").await.unwrap();

        let requests = server.received_requests().await.unwrap();
        let start: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(start["QueryString"], "MERGE INTO x");
        assert_eq!(start["WorkGroup"], "lake");
        assert_eq!(
            start["QueryExecutionContext"]["Catalog"],
            "s3tablescatalog/lake"
        );
        assert_eq!(start["QueryExecutionContext"]["Database"], "analytics");
        assert_eq!(
            start["ResultConfiguration"]["OutputLocation"],
            "s3://results/"
        );
        assert_eq!(requests.len(), 4);
    }

    #[tokio::test]
    async fn reports_the_athena_error_of_a_failed_query() {
        let server = MockServer::start().await;
        mock_start(&server).await;
        get()
            .respond_with(json_response(state("FAILED")))
            .mount(&server)
            .await;
        let err = runner(&server.uri()).run("MERGE").await.unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("q1 failed: MERGE failed: bad column"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn stops_a_query_that_outlives_the_timeout() {
        let server = MockServer::start().await;
        mock_start(&server).await;
        get()
            .respond_with(json_response(state("QUEUED")))
            .mount(&server)
            .await;
        stop()
            .respond_with(json_response(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let err = runner(&server.uri())
            .timeout(Duration::from_millis(30))
            .poll_interval(Duration::from_millis(10))
            .run("MERGE")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("did not finish"), "{err}");
    }

    #[tokio::test]
    async fn surfaces_service_errors_and_missing_fields() {
        let server = MockServer::start().await;
        start()
            .respond_with(service_error("nope"))
            .mount(&server)
            .await;
        let err = runner(&server.uri()).run("MERGE").await.unwrap_err();
        assert!(err.to_string().contains("nope"), "{err}");

        let server = MockServer::start().await;
        start()
            .respond_with(json_response(json!({})))
            .mount(&server)
            .await;
        let err = runner(&server.uri()).run("MERGE").await.unwrap_err();
        assert!(err.to_string().contains("no query execution ID"), "{err}");

        let server = MockServer::start().await;
        mock_start(&server).await;
        get()
            .respond_with(json_response(
                json!({"QueryExecution": {"QueryExecutionId": "q1"}}),
            ))
            .mount(&server)
            .await;
        let err = runner(&server.uri()).run("MERGE").await.unwrap_err();
        assert!(err.to_string().contains("has no state"), "{err}");

        let server = MockServer::start().await;
        mock_start(&server).await;
        get()
            .respond_with(service_error("gone"))
            .mount(&server)
            .await;
        let err = runner(&server.uri()).run("MERGE").await.unwrap_err();
        assert!(err.to_string().contains("gone"), "{err}");
    }

    #[tokio::test]
    async fn from_config_targets_the_bucket_catalog() {
        let runner = AthenaMergeRunner::from_config(&lake_config())
            .await
            .unwrap();
        assert_eq!(runner.target().database, "analytics");
    }
}
