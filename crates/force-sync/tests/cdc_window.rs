//! Bounded CDC capture windows: resume, limits, and poison-event quarantine.

// The stream item type is fixed by force-pubsub, and its error is large.
#![allow(clippy::result_large_err)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use force_pubsub::{EventMessage, PubSubError, PubSubEvent, ReplayId, ReplayPreset};
use futures::{StreamExt, stream};
use serde_json::{Value, json};

use force_sync::{
    CdcEventStream, CdcSource, CdcStart, CdcStream, CdcWindow, CdcWindowEnd, ForceSyncError,
    ObjectSync, PgStore, SyncEngine, capture_cdc_window,
};

type Item = Result<PubSubEvent<Value>, PubSubError>;

#[derive(Debug, Clone)]
struct StaticAuth;

#[async_trait]
impl force::auth::Authenticator for StaticAuth {
    async fn authenticate(&self) -> force::error::Result<force::auth::AccessToken> {
        Ok(force::auth::AccessToken::from_response(
            force::auth::TokenResponse {
                access_token: secrecy::SecretString::new("token".to_owned().into()),
                instance_url: "https://unused.invalid".to_owned(),
                token_type: "Bearer".to_owned(),
                issued_at: "1704067200000".to_owned(),
                signature: "sig".to_owned(),
                expires_in: Some(7200),
                refresh_token: None,
            },
        ))
    }

    async fn refresh(&self) -> force::error::Result<force::auth::AccessToken> {
        self.authenticate().await
    }
}

/// A CDC source that replays a scripted list of items, then idles or ends.
///
/// It records each replay preset that it is asked to start from.
struct ScriptedSource {
    script: Mutex<Vec<Vec<Item>>>,
    end_after_script: bool,
    presets: Mutex<Vec<String>>,
}

impl ScriptedSource {
    fn new(windows: Vec<Vec<Item>>, end_after_script: bool) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(windows.into_iter().rev().collect()),
            end_after_script,
            presets: Mutex::new(Vec::new()),
        })
    }

    fn presets(&self) -> Vec<String> {
        self.presets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

fn describe(preset: &ReplayPreset) -> String {
    match preset {
        ReplayPreset::Latest => "latest".to_owned(),
        ReplayPreset::Earliest => "earliest".to_owned(),
        ReplayPreset::Custom(id) => format!("custom:{:?}", id.as_bytes()),
    }
}

#[async_trait]
impl CdcSource for ScriptedSource {
    async fn subscribe(
        &self,
        _topic: &str,
        replay: ReplayPreset,
    ) -> Result<CdcEventStream, ForceSyncError> {
        self.presets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(describe(&replay));
        let items = self
            .script
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop()
            .unwrap_or_default();
        let head = stream::iter(items);
        Ok(if self.end_after_script {
            head.boxed()
        } else {
            head.chain(stream::pending()).boxed()
        })
    }
}

fn event(replay: u8, external_id: Option<&str>) -> PubSubEvent<Value> {
    let mut payload = json!({
        "ChangeEventHeader": {"entityName": "Account", "changeType": "UPDATE"},
        "Name": format!("Acme {replay}"),
    });
    if let Some(external_id) = external_id {
        payload["ExternalId__c"] = json!(external_id);
    }
    PubSubEvent::Event(EventMessage {
        payload,
        replay_id: ReplayId::from_bytes(vec![replay]),
        schema_id: "schema-1".to_owned(),
        event_id: format!("evt-{replay}"),
    })
}

fn account_stream() -> CdcStream {
    CdcStream::new("tenant", "Account").starting_at(CdcStart::Earliest)
}

fn account() -> ObjectSync {
    ObjectSync::new("Account").external_id("ExternalId__c")
}

const fn short_window(max_events: usize) -> CdcWindow {
    CdcWindow {
        max_duration: Duration::from_millis(300),
        max_events,
    }
}

async fn fresh_store() -> Result<(deadpool_postgres::Pool, PgStore), ForceSyncError> {
    let pool = support::postgres::test_pool();
    support::postgres::reset_schema(&pool).await?;
    force_sync::migrate(&pool).await?;
    Ok((pool.clone(), PgStore::new(pool)))
}

async fn count(pool: &deadpool_postgres::Pool, sql: &str) -> Result<i64, ForceSyncError> {
    Ok(pool.get().await?.query_one(sql, &[]).await?.get(0))
}

async fn checkpoint(pool: &deadpool_postgres::Pool) -> Result<Option<i64>, ForceSyncError> {
    Ok(pool
        .get()
        .await?
        .query_opt(
            "select cursor_position from sync_checkpoint where stream_name = 'salesforce:Account'",
            &[],
        )
        .await?
        .map(|row| row.get(0)))
}

#[test]
fn cdc_stream_derives_channel_and_checkpoint_names() {
    let standard = CdcStream::new("tenant", "Account");
    assert_eq!(standard.topic(), "/data/AccountChangeEvent");
    assert_eq!(standard.name(), "salesforce:Account");
    assert_eq!(standard.start(), CdcStart::Latest);

    let custom = CdcStream::new("tenant", "Invoice__c");
    assert_eq!(custom.topic(), "/data/Invoice__ChangeEvent");

    let renamed = CdcStream::new("tenant", "Account")
        .with_topic("/data/AccountsOnly__chn")
        .with_name("salesforce:Account:custom");
    assert_eq!(renamed.topic(), "/data/AccountsOnly__chn");
    assert_eq!(renamed.name(), "salesforce:Account:custom");
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn window_captures_then_next_window_resumes_from_the_checkpoint() -> Result<(), ForceSyncError>
{
    let (pool, store) = fresh_store().await?;
    let source = ScriptedSource::new(
        vec![
            vec![Ok(event(1, Some("ext-1"))), Ok(event(2, Some("ext-2")))],
            vec![Ok(event(3, Some("ext-3")))],
        ],
        false,
    );

    let first = capture_cdc_window(
        &store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await?;
    assert_eq!(first.captured, 2);
    assert_eq!(first.end, CdcWindowEnd::Deadline);
    assert_eq!(checkpoint(&pool).await?, Some(2));

    let second = capture_cdc_window(
        &store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await?;
    assert_eq!(second.captured, 1);
    assert_eq!(checkpoint(&pool).await?, Some(3));

    assert_eq!(source.presets(), vec!["earliest", "custom:[2]"]);
    assert_eq!(
        count(
            &pool,
            "select count(*) from sync_task where task_kind = 'apply'"
        )
        .await?,
        3
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn window_stops_at_max_events() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let source = ScriptedSource::new(
        vec![
            (1..=5)
                .map(|n| Ok(event(n, Some(&format!("ext-{n}")))))
                .collect(),
        ],
        false,
    );

    let report = capture_cdc_window(
        &store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(3),
    )
    .await?;

    assert_eq!(report.captured, 3);
    assert_eq!(report.end, CdcWindowEnd::MaxEvents);
    assert_eq!(checkpoint(&pool).await?, Some(3));
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn event_without_external_id_is_quarantined_and_does_not_wedge_the_stream()
-> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let source = ScriptedSource::new(
        vec![vec![Ok(event(1, None)), Ok(event(2, Some("ext-2")))]],
        true,
    );

    let report = capture_cdc_window(
        &store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await?;

    assert_eq!(report.quarantined, 1);
    assert_eq!(report.captured, 1);
    assert_eq!(report.end, CdcWindowEnd::StreamEnded);
    assert_eq!(checkpoint(&pool).await?, Some(2));

    let row = pool
        .get()
        .await?
        .query_one(
            "select tenant, object_name, error_message, payload->>'Name'
             from sync_dead_letter",
            &[],
        )
        .await?;
    assert_eq!(row.get::<_, Option<String>>(0).as_deref(), Some("tenant"));
    assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("Account"));
    assert!(row.get::<_, String>(2).contains("no ExternalId__c value"));
    assert_eq!(row.get::<_, Option<String>>(3).as_deref(), Some("Acme 1"));
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn redelivered_events_count_as_duplicates() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let source = ScriptedSource::new(
        vec![vec![
            Ok(event(1, Some("ext-1"))),
            Ok(event(1, Some("ext-1"))),
            Ok(event(2, Some("ext-2"))),
        ]],
        true,
    );

    let report = capture_cdc_window(
        &store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await?;

    assert_eq!(report.captured, 2);
    assert_eq!(report.duplicates, 1);
    assert_eq!(count(&pool, "select count(*) from sync_journal").await?, 2);
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn stream_error_fails_the_window_but_keeps_committed_events() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let source = ScriptedSource::new(
        vec![vec![
            Ok(event(1, Some("ext-1"))),
            Err(PubSubError::Config("stream dropped".to_owned())),
        ]],
        false,
    );

    let result = capture_cdc_window(
        &store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await;

    let Err(error) = result else {
        panic!("a stream error must fail the window");
    };
    assert!(error.to_string().contains("stream dropped"), "{error}");
    assert_eq!(checkpoint(&pool).await?, Some(1));
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn engine_window_requires_a_configured_object() -> Result<(), ForceSyncError> {
    let (_pool, store) = fresh_store().await?;
    let client = force::client::builder()
        .authenticate(StaticAuth)
        .build()
        .await
        .unwrap_or_else(|error| panic!("client: {error}"));
    let engine = force_sync::SyncEngine::builder(client)
        .postgres(store)
        .object(ObjectSync::new("Contact").external_id("ExternalId__c"))
        .build()?;
    let source = ScriptedSource::new(vec![vec![Ok(event(1, Some("ext-1")))]], true);

    let result = engine
        .run_cdc_window(source.as_ref(), &account_stream(), short_window(10))
        .await;

    assert!(matches!(
        result,
        Err(ForceSyncError::MissingConfiguration {
            field: "object sync"
        })
    ));
    assert!(
        source.presets().is_empty(),
        "no subscription without config"
    );
    Ok(())
}

/// A source that stays quiet, then sends one keepalive after `delay`.
struct QuietSource {
    delay: Duration,
    latest: u8,
    presets: Mutex<Vec<String>>,
}

#[async_trait]
impl CdcSource for QuietSource {
    async fn subscribe(
        &self,
        _topic: &str,
        replay: ReplayPreset,
    ) -> Result<CdcEventStream, ForceSyncError> {
        self.presets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(describe(&replay));
        let delay = self.delay;
        let latest = self.latest;
        let keepalive = stream::once(async move {
            tokio::time::sleep(delay).await;
            Ok(PubSubEvent::KeepAlive {
                latest_replay_id: Some(ReplayId::from_bytes(vec![latest])),
            })
        });
        Ok(keepalive.chain(stream::pending()).boxed())
    }
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn keepalive_checkpoints_a_quiet_stream_so_the_next_window_misses_nothing()
-> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let source = QuietSource {
        delay: Duration::ZERO,
        latest: 7,
        presets: Mutex::new(Vec::new()),
    };
    let quiet = CdcStream::new("tenant", "Account");

    let first = capture_cdc_window(&store, &source, &quiet, &account(), short_window(10)).await?;
    assert_eq!(first.captured, 0);
    assert_eq!(checkpoint(&pool).await?, Some(7));

    capture_cdc_window(&store, &source, &quiet, &account(), short_window(10)).await?;
    let presets = source
        .presets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        presets,
        vec!["latest", "custom:[7]"],
        "a second Latest subscription would skip the events between windows"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn fresh_latest_stream_holds_its_first_window_until_it_can_resume()
-> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let source = QuietSource {
        delay: Duration::from_millis(900),
        latest: 5,
        presets: Mutex::new(Vec::new()),
    };
    let quiet = CdcStream::new("tenant", "Account");

    let started = std::time::Instant::now();
    let report = capture_cdc_window(&store, &source, &quiet, &account(), short_window(10)).await?;

    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "the window ended at {:?}, before it had a position to resume from",
        started.elapsed()
    );
    assert_eq!(report.end, CdcWindowEnd::Deadline);
    assert_eq!(checkpoint(&pool).await?, Some(5));
    Ok(())
}

// ── Sparse change events, shaped as Salesforce sends them ────────────
//
// An update or delete event carries the changed fields only. Every other
// field is null, the external ID included. The record ID is in
// `ChangeEventHeader.recordIds`.

const RECORD_ID: &str = "001000000000001AAA";

// Every script item is a `Result`, so this helper returns one too.
#[allow(clippy::unnecessary_wraps)]
fn cdc(replay: u8, change_type: &str, record_ids: &[&str], body: &Value) -> Item {
    let mut payload = body.clone();
    payload["ChangeEventHeader"] = json!({
        "entityName": "Account",
        "changeType": change_type,
        "recordIds": record_ids,
        "commitTimestamp": 1_704_067_200_000_i64,
    });
    Ok(PubSubEvent::Event(EventMessage {
        payload,
        replay_id: ReplayId::from_bytes(vec![replay]),
        schema_id: "schema-1".to_owned(),
        event_id: format!("evt-{replay}"),
    }))
}

async fn capture_script(
    store: &PgStore,
    items: Vec<Item>,
) -> Result<force_sync::CdcWindowReport, ForceSyncError> {
    let source = ScriptedSource::new(vec![items], true);
    capture_cdc_window(
        store,
        source.as_ref(),
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await
}

/// The journal rows, oldest first, as `(external_id, operation, payload)`.
async fn journal_rows(
    pool: &deadpool_postgres::Pool,
) -> Result<Vec<(String, String, Value)>, ForceSyncError> {
    Ok(pool
        .get()
        .await?
        .query(
            "select external_id, operation, payload::text from sync_journal order by journal_id",
            &[],
        )
        .await?
        .iter()
        .map(|row| {
            let payload: String = row.get(2);
            (
                row.get(0),
                row.get(1),
                serde_json::from_str(&payload).unwrap_or(Value::Null),
            )
        })
        .collect())
}

async fn dead_letter_messages(
    pool: &deadpool_postgres::Pool,
) -> Result<Vec<String>, ForceSyncError> {
    Ok(pool
        .get()
        .await?
        .query(
            "select error_message from sync_dead_letter order by dead_letter_id",
            &[],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn sparse_update_after_a_create_resolves_its_key_by_record_id() -> Result<(), ForceSyncError>
{
    let (pool, store) = fresh_store().await?;
    let report = capture_script(
        &store,
        vec![
            cdc(
                1,
                "CREATE",
                &[RECORD_ID],
                &json!({"ExternalId__c": "ext-1", "Name": "Acme", "Phone": null}),
            ),
            cdc(
                2,
                "UPDATE",
                &[RECORD_ID],
                &json!({"ExternalId__c": null, "Name": null, "Phone": "555-0100"}),
            ),
        ],
    )
    .await?;

    assert_eq!(report.captured, 2, "{report:?}");
    assert_eq!(
        report.quarantined,
        0,
        "{:?}",
        dead_letter_messages(&pool).await?
    );
    let rows = journal_rows(&pool).await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        (
            "ext-1".to_owned(),
            "upsert".to_owned(),
            json!({"Id": RECORD_ID, "ExternalId__c": "ext-1", "Name": "Acme", "Phone": null}),
        ),
        "a create keeps its nulls, drops the header and carries the record ID"
    );
    assert_eq!(
        rows[1],
        (
            "ext-1".to_owned(),
            "upsert".to_owned(),
            json!({"Id": RECORD_ID, "Phone": "555-0100"}),
        ),
        "an update keeps only the changed fields"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn sparse_update_resolves_its_key_from_a_linked_record() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    // The record was created from Postgres, so only its link knows the ID.
    store
        .put_link(&force_sync::SyncLink {
            tenant: "tenant".to_owned(),
            object_name: "Account".to_owned(),
            external_id: "ext-pg".to_owned(),
            salesforce_id: Some(RECORD_ID.to_owned()),
            postgres_id: None,
            last_source: Some("postgres".to_owned()),
            last_source_cursor: None,
            last_payload_hash: None,
            tombstone: false,
        })
        .await?;

    let report = capture_script(
        &store,
        vec![cdc(
            1,
            "UPDATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": null, "Name": "Renamed"}),
        )],
    )
    .await?;

    assert_eq!(
        report.captured,
        1,
        "{:?}",
        dead_letter_messages(&pool).await?
    );
    let rows = journal_rows(&pool).await?;
    assert_eq!(rows[0].0, "ext-pg");
    assert_eq!(rows[0].2, json!({"Id": RECORD_ID, "Name": "Renamed"}));
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn sparse_delete_resolves_its_key_by_record_id() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let report = capture_script(
        &store,
        vec![
            cdc(
                1,
                "CREATE",
                &[RECORD_ID],
                &json!({"ExternalId__c": "ext-1", "Name": "Acme"}),
            ),
            cdc(
                2,
                "DELETE",
                &[RECORD_ID],
                &json!({"ExternalId__c": null, "Name": null}),
            ),
        ],
    )
    .await?;

    assert_eq!(
        report.captured,
        2,
        "{:?}",
        dead_letter_messages(&pool).await?
    );
    let rows = journal_rows(&pool).await?;
    assert_eq!(
        rows[1],
        (
            "ext-1".to_owned(),
            "delete".to_owned(),
            json!({"Id": RECORD_ID}),
        )
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn sparse_update_of_an_unknown_record_is_quarantined() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let report = capture_script(
        &store,
        vec![cdc(
            1,
            "UPDATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": null, "Name": "Renamed"}),
        )],
    )
    .await?;

    assert_eq!(report.quarantined, 1);
    let messages = dead_letter_messages(&pool).await?;
    assert!(messages[0].contains(RECORD_ID), "{messages:?}");
    assert!(messages[0].contains("ExternalId__c"), "{messages:?}");
    assert_eq!(checkpoint(&pool).await?, Some(1));
    Ok(())
}

const OTHER_ID: &str = "001000000000002AAA";

async fn journal_cursors(pool: &deadpool_postgres::Pool) -> Result<Vec<String>, ForceSyncError> {
    Ok(pool
        .get()
        .await?
        .query(
            "select source_cursor from sync_journal order by journal_id",
            &[],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn an_event_for_several_records_fans_out_one_row_per_record() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let report = capture_script(
        &store,
        vec![
            cdc(
                1,
                "CREATE",
                &[RECORD_ID],
                &json!({"ExternalId__c": "ext-1"}),
            ),
            cdc(2, "CREATE", &[OTHER_ID], &json!({"ExternalId__c": "ext-2"})),
            cdc(
                3,
                "UPDATE",
                &[RECORD_ID, OTHER_ID],
                &json!({"ExternalId__c": null, "Phone": "555-0100"}),
            ),
        ],
    )
    .await?;

    assert_eq!(
        report.captured,
        4,
        "{:?}",
        dead_letter_messages(&pool).await?
    );
    assert_eq!(report.quarantined, 0);
    let rows = journal_rows(&pool).await?;
    assert_eq!(
        rows[2..],
        [
            (
                "ext-1".to_owned(),
                "upsert".to_owned(),
                json!({"Id": RECORD_ID, "Phone": "555-0100"})
            ),
            (
                "ext-2".to_owned(),
                "upsert".to_owned(),
                json!({"Id": OTHER_ID, "Phone": "555-0100"})
            ),
        ]
    );
    let cursors = journal_cursors(&pool).await?;
    assert_eq!(
        cursors[2..],
        [
            format!("salesforce-replay-record:3:{RECORD_ID}"),
            format!("salesforce-replay-record:3:{OTHER_ID}"),
        ]
    );
    assert_eq!(checkpoint(&pool).await?, Some(3));

    // A redelivery of the same event is a duplicate for each record.
    let again = capture_script(
        &store,
        vec![cdc(
            3,
            "UPDATE",
            &[RECORD_ID, OTHER_ID],
            &json!({"ExternalId__c": null, "Phone": "555-0100"}),
        )],
    )
    .await?;
    assert_eq!(again.duplicates, 2);
    assert_eq!(again.captured, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_fanned_out_record_with_no_key_is_quarantined_alone() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let report = capture_script(
        &store,
        vec![
            cdc(
                1,
                "CREATE",
                &[RECORD_ID],
                &json!({"ExternalId__c": "ext-1"}),
            ),
            cdc(
                2,
                "UPDATE",
                &[RECORD_ID, OTHER_ID],
                // A shared external ID in the body must not key either record.
                &json!({"ExternalId__c": "shared", "Phone": "555-0100"}),
            ),
        ],
    )
    .await?;

    assert_eq!(report.captured, 2);
    assert_eq!(report.quarantined, 1);
    let rows = journal_rows(&pool).await?;
    assert_eq!(rows[1].0, "ext-1");
    let messages = dead_letter_messages(&pool).await?;
    assert!(
        messages[0].contains(&format!("record {OTHER_ID}")),
        "{messages:?}"
    );
    assert_eq!(checkpoint(&pool).await?, Some(2));
    Ok(())
}

/// A scripted source that also serves the event schema, so capture decodes
/// the field bitmaps.
struct SchemaSource {
    inner: Arc<ScriptedSource>,
    schema: force_pubsub::apache_avro::Schema,
}

#[async_trait]
impl CdcSource for SchemaSource {
    async fn subscribe(
        &self,
        topic: &str,
        replay: ReplayPreset,
    ) -> Result<CdcEventStream, ForceSyncError> {
        self.inner.subscribe(topic, replay).await
    }

    async fn event_schema(
        &self,
        schema_id: &str,
    ) -> Result<Option<force_pubsub::apache_avro::Schema>, ForceSyncError> {
        assert_eq!(schema_id, "schema-1");
        Ok(Some(self.schema.clone()))
    }
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn decoded_bitmaps_capture_an_explicit_null() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let schema = force_pubsub::apache_avro::Schema::parse_str(
        r#"{"type": "record", "name": "AccountChangeEvent", "fields": [
            {"name": "ChangeEventHeader", "type": "string"},
            {"name": "ExternalId__c", "type": ["null", "string"], "default": null},
            {"name": "Name", "type": ["null", "string"], "default": null},
            {"name": "Phone", "type": ["null", "string"], "default": null}
        ]}"#,
    )
    .unwrap_or_else(|error| panic!("schema: {error}"));
    let mut update = cdc(
        2,
        "UPDATE",
        &[RECORD_ID],
        &json!({"ExternalId__c": null, "Name": "Renamed", "Phone": null}),
    );
    if let Ok(PubSubEvent::Event(message)) = &mut update {
        // Changed: Name (bit 2). Nulled: Phone (bit 3).
        message.payload["ChangeEventHeader"]["changedFields"] = json!(["0x4"]);
        message.payload["ChangeEventHeader"]["nulledFields"] = json!(["0x8"]);
    }
    let source = SchemaSource {
        inner: ScriptedSource::new(
            vec![vec![
                cdc(
                    1,
                    "CREATE",
                    &[RECORD_ID],
                    &json!({"ExternalId__c": "ext-1", "Phone": "555"}),
                ),
                update,
            ]],
            true,
        ),
        schema,
    };
    let report = capture_cdc_window(
        &store,
        &source,
        &account_stream(),
        &account(),
        short_window(100),
    )
    .await?;

    assert_eq!(
        report.captured,
        2,
        "{:?}",
        dead_letter_messages(&pool).await?
    );
    let rows = journal_rows(&pool).await?;
    assert_eq!(
        rows[1].2,
        json!({"Id": RECORD_ID, "Name": "Renamed", "Phone": null}),
        "the nulled Phone is kept as null; the unchanged external ID is not"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_gap_event_is_quarantined() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let report = capture_script(
        &store,
        vec![
            cdc(
                1,
                "CREATE",
                &[RECORD_ID],
                &json!({"ExternalId__c": "ext-1", "Name": "Acme"}),
            ),
            cdc(2, "GAP_UPDATE", &[RECORD_ID], &json!({})),
        ],
    )
    .await?;

    assert_eq!(report.captured, 1);
    assert_eq!(report.quarantined, 1);
    let messages = dead_letter_messages(&pool).await?;
    assert!(messages[0].contains("GAP_UPDATE"), "{messages:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_captured_create_projects_its_record_id_onto_the_link() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    capture_script(
        &store,
        vec![cdc(
            1,
            "CREATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": "ext-1", "Name": "Acme"}),
        )],
    )
    .await?;

    let client = force::client::builder()
        .authenticate(StaticAuth)
        .build()
        .await
        .unwrap_or_else(|error| panic!("client: {error}"));
    let engine = force_sync::SyncEngine::builder(client)
        .postgres(store.clone())
        .object(account())
        .build()?;
    assert_eq!(engine.run_apply_once().await?, 1);

    let link = store
        .get_link("tenant", "Account", "ext-1")
        .await?
        .unwrap_or_else(|| panic!("the applied create must leave a link"));
    assert_eq!(link.salesforce_id.as_deref(), Some(RECORD_ID));
    let _ = pool;
    Ok(())
}

async fn engine_for(
    store: &PgStore,
    object: ObjectSync,
) -> Result<SyncEngine<StaticAuth>, ForceSyncError> {
    let client = force::client::builder()
        .authenticate(StaticAuth)
        .build()
        .await
        .unwrap_or_else(|error| panic!("client: {error}"));
    force_sync::SyncEngine::builder(client)
        .postgres(store.clone())
        .object(object)
        .build()
}

async fn capture_and_apply(
    store: &PgStore,
    engine: &SyncEngine<StaticAuth>,
    object: &ObjectSync,
    items: Vec<Item>,
) -> Result<(), ForceSyncError> {
    let source = ScriptedSource::new(vec![items], true);
    capture_cdc_window(
        store,
        source.as_ref(),
        &account_stream(),
        object,
        short_window(100),
    )
    .await?;
    while engine.run_apply_once().await? > 0 {}
    Ok(())
}

async fn task_outcomes(
    pool: &deadpool_postgres::Pool,
) -> Result<Vec<(String, Option<String>)>, ForceSyncError> {
    Ok(pool
        .get()
        .await?
        .query(
            "select status, last_error from sync_task where task_kind = 'apply' order by task_id",
            &[],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn a_sparse_delete_of_an_applied_record_tombstones_its_link() -> Result<(), ForceSyncError> {
    let (_pool, store) = fresh_store().await?;
    let engine = engine_for(&store, account()).await?;
    capture_and_apply(
        &store,
        &engine,
        &account(),
        vec![cdc(
            1,
            "CREATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": "ext-1", "Name": "Acme"}),
        )],
    )
    .await?;
    // On a second subscription, as in production, the delete arrives later.
    capture_and_apply(
        &store,
        &engine,
        &account(),
        vec![cdc(
            2,
            "DELETE",
            &[RECORD_ID],
            &json!({"ExternalId__c": null, "Name": null}),
        )],
    )
    .await?;

    let link = store
        .get_link("tenant", "Account", "ext-1")
        .await?
        .unwrap_or_else(|| panic!("the record must stay linked"));
    assert!(
        link.tombstone,
        "a sparse delete must tombstone the link: {link:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires FORCE_SYNC_TEST_DATABASE_URL"]
async fn applied_sparse_changes_accumulate_the_record_state() -> Result<(), ForceSyncError> {
    let (pool, store) = fresh_store().await?;
    let object = account().field_owner("Phone", force_sync::Owner::Salesforce);
    let engine = engine_for(&store, object.clone()).await?;
    capture_and_apply(
        &store,
        &engine,
        &object,
        vec![cdc(
            1,
            "CREATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": "ext-1", "Name": "Acme", "Phone": "555-0100"}),
        )],
    )
    .await?;
    capture_and_apply(
        &store,
        &engine,
        &object,
        vec![cdc(
            2,
            "UPDATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": null, "Name": null, "Phone": "555-0199"}),
        )],
    )
    .await?;
    // `Name` has no owner and the record state knows it, so changing it is a
    // conflict. A planner that saw only the last sparse row would miss it.
    capture_and_apply(
        &store,
        &engine,
        &object,
        vec![cdc(
            3,
            "UPDATE",
            &[RECORD_ID],
            &json!({"ExternalId__c": null, "Name": "Renamed", "Phone": null}),
        )],
    )
    .await?;

    let outcomes = task_outcomes(&pool).await?;
    assert_eq!(outcomes[0], ("done".to_owned(), None), "{outcomes:?}");
    assert_eq!(outcomes[1], ("done".to_owned(), None), "{outcomes:?}");
    assert_eq!(outcomes[2].0, "failed", "{outcomes:?}");
    assert!(
        outcomes[2]
            .1
            .as_deref()
            .is_some_and(|error| error.contains("Name")),
        "{outcomes:?}"
    );
    Ok(())
}
