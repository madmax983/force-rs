//! Change Data Capture ingestion (feature `cdc`).
//!
//! [`CdcSink`] keeps a snapshot table current from the object's change events
//! on the Pub/Sub API:
//!
//! 1. Read events from `/data/{Object}ChangeEvent` ([`change_event_topic`]),
//!    decoding each event's field bitmaps against its Avro schema.
//! 2. Fold a batch of events into at most one change per record
//!    ([`compact`]). Events the payload cannot apply (gap events, compound
//!    fields, diffed long text) are re-read from Salesforce by ID.
//! 3. Append the batch to the change table `{Object}_changes`, with the
//!    batch number and the last replay ID in the same Iceberg commit's
//!    snapshot summary. That commit is the checkpoint.
//! 4. Run a `MERGE` of the batch into the snapshot table through a
//!    [`MergeRunner`], such as [`AthenaMergeRunner`].
//!
//! # Delivery
//!
//! A batch is committed before it is merged, and the next batch starts only
//! after the merge succeeds, so only the last batch can be unmerged.
//! [`CdcSink::open`] merges it again, which is safe because a batch `MERGE`
//! is idempotent. A batch that fails before its commit is read again from
//! the previous checkpoint. Start the subscription no later than the
//! snapshot (or replay from `Earliest`, within Salesforce's 72-hour window):
//! replaying events the snapshot already holds converges to the same rows.
//!
//! # Limits
//!
//! * Formula fields are not in change events; a create leaves them null and
//!   an update leaves them as they were. A new snapshot refreshes them.
//! * A `GAP_OVERFLOW` event covers unknown records. It is counted in
//!   [`CdcBatchReport::overflow_events`]; take a new snapshot.
//! * A stored replay ID older than the retention window cannot resume; take
//!   a new snapshot and start from `Latest`.

mod athena;
mod change;
mod merge;
mod table;

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use async_trait::async_trait;
use force::api::RestOperation;
use force::auth::Authenticator;
use force::client::ForceClient;
use force_pubsub::apache_avro::Schema as AvroSchema;
use force_pubsub::cdc::ChangeEvent;
use force_pubsub::{PubSubError, PubSubEvent, PubSubHandler, ReplayId, ReplayPreset};
use futures::{Stream, StreamExt};
use serde_json::Value;

pub use athena::{AthenaMergeRunner, merge_target};
pub use change::{ChangeOp, EventChanges, RecordChange, changes_from_event, compact};
pub use merge::{MergeRunner, MergeTarget, MockMergeRunner, merge_sql};
pub use table::{
    BATCH_COLUMN, COMMIT_TS_COLUMN, FIELDS_COLUMN, OP_COLUMN, change_row, changes_schema,
    fields_list,
};

use crate::catalog::{LakeCatalog, SnapshotData};
use crate::config::LakeConfig;
use crate::error::{LakeError, Result};
use crate::parquet_writer::write_parquet;
use crate::record_batch::build_record_batch;
use crate::schema_map::{MappedSchema, map_schema};

/// Snapshot summary property holding the last committed batch number.
pub const BATCH_PROPERTY: &str = "force-lake.cdc.batch";
/// Snapshot summary property holding the replay ID (hex) of the last event in
/// the last committed batch.
pub const REPLAY_PROPERTY: &str = "force-lake.cdc.replay-id";

/// IDs per refetch query. Keeps the SOQL well under its length limit.
const REFETCH_CHUNK: usize = 200;

/// The Pub/Sub channel of an object's change events:
/// `/data/AccountChangeEvent`, or `/data/Invoice__ChangeEvent` for
/// `Invoice__c`.
#[must_use]
pub fn change_event_topic(sobject: &str) -> String {
    sobject.strip_suffix("__c").map_or_else(
        || format!("/data/{sobject}ChangeEvent"),
        |base| format!("/data/{base}__ChangeEvent"),
    )
}

/// Where a change stream starts when its change table has no checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CdcStart {
    /// Only events published after subscribing.
    #[default]
    Latest,
    /// Every event in the retention window (72 hours).
    Earliest,
}

/// Settings for [`CdcSink`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcConfig {
    max_batch_events: usize,
    batch_window: Duration,
    start: CdcStart,
    changes_suffix: String,
    keepalive_checkpoint: Duration,
}

impl Default for CdcConfig {
    fn default() -> Self {
        Self {
            max_batch_events: 1_000,
            batch_window: Duration::from_secs(5),
            start: CdcStart::Latest,
            changes_suffix: "_changes".to_owned(),
            keepalive_checkpoint: Duration::from_secs(3600),
        }
    }
}

impl CdcConfig {
    /// Defaults: batches of up to 1,000 events or 5 seconds, start at
    /// `Latest`, change table `{Object}_changes`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Most events in one batch (at least 1).
    #[must_use]
    pub fn max_batch_events(mut self, events: usize) -> Self {
        self.max_batch_events = events.max(1);
        self
    }

    /// How often an idle stream commits a keepalive's replay position as the
    /// checkpoint (default one hour). This keeps the stored replay ID inside
    /// the event retention window while no change arrives.
    #[must_use]
    pub const fn keepalive_checkpoint(mut self, interval: Duration) -> Self {
        self.keepalive_checkpoint = interval;
        self
    }

    /// How long a batch waits for more events after its first one.
    #[must_use]
    pub const fn batch_window(mut self, window: Duration) -> Self {
        self.batch_window = window;
        self
    }

    /// Where to start without a checkpoint.
    #[must_use]
    pub const fn start(mut self, start: CdcStart) -> Self {
        self.start = start;
        self
    }

    /// Suffix of the change table name (default `_changes`).
    #[must_use]
    pub fn changes_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.changes_suffix = suffix.into();
        self
    }
}

/// Looks up the Avro schema of an event by its schema ID.
#[async_trait]
pub trait EventSchemas: Send + Sync {
    /// The schema for `schema_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the schema is unknown or cannot be fetched.
    async fn schema(&self, schema_id: &str) -> Result<AvroSchema>;
}

#[async_trait]
impl<A: Authenticator + Send + Sync + 'static> EventSchemas for PubSubHandler<A> {
    async fn schema(&self, schema_id: &str) -> Result<AvroSchema> {
        Ok(self.event_schema(schema_id).await?)
    }
}

#[async_trait]
impl<S: std::hash::BuildHasher + Send + Sync> EventSchemas for HashMap<String, AvroSchema, S> {
    async fn schema(&self, schema_id: &str) -> Result<AvroSchema> {
        self.get(schema_id).cloned().ok_or_else(|| {
            LakeError::from(PubSubError::SchemaNotFound {
                schema_id: schema_id.to_owned(),
            })
        })
    }
}

/// One object's CDC state: its schemas, columns and checkpoint.
#[derive(Debug, Clone)]
pub struct CdcTable {
    object: String,
    changes_table: String,
    base: MappedSchema,
    changes: MappedSchema,
    columns: Vec<String>,
    column_set: BTreeSet<String>,
    next_batch: i64,
    resume: ReplayPreset,
}

impl CdcTable {
    /// The Salesforce object, also the snapshot table name.
    #[must_use]
    pub fn object(&self) -> &str {
        &self.object
    }

    /// The change table name.
    #[must_use]
    pub fn changes_table(&self) -> &str {
        &self.changes_table
    }

    /// The number the next batch gets.
    #[must_use]
    pub const fn next_batch(&self) -> i64 {
        self.next_batch
    }

    /// Where to subscribe: the checkpoint, or the configured start.
    #[must_use]
    pub const fn resume(&self) -> &ReplayPreset {
        &self.resume
    }

    /// The snapshot table schema.
    #[must_use]
    pub const fn base_schema(&self) -> &MappedSchema {
        &self.base
    }

    /// The change table schema.
    #[must_use]
    pub const fn changes_schema(&self) -> &MappedSchema {
        &self.changes
    }
}

/// What one batch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdcBatchReport {
    /// The batch number.
    pub batch: i64,
    /// Events read, other objects' events included.
    pub events: usize,
    /// Rows written to the change table (one per record).
    pub records: usize,
    /// Upsert rows.
    pub upserts: usize,
    /// Delete rows.
    pub deletes: usize,
    /// Records re-read from Salesforce.
    pub refetched: usize,
    /// `GAP_OVERFLOW` events: take a new snapshot when this is not zero.
    pub overflow_events: usize,
    /// Whether a `MERGE` ran (a batch with no rows only moves the checkpoint).
    pub merged: bool,
}

/// What [`CdcSink::follow`] did before it returned.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CdcFollowReport {
    /// One report per committed batch.
    pub batches: Vec<CdcBatchReport>,
}

/// Keeps snapshot tables current from Change Data Capture events.
#[derive(Debug, Clone)]
pub struct CdcSink<A: Authenticator, C: LakeCatalog, M: MergeRunner> {
    client: ForceClient<A>,
    config: LakeConfig,
    cdc: CdcConfig,
    catalog: C,
    merger: M,
    target: MergeTarget,
}

impl<A: Authenticator, C: LakeCatalog, M: MergeRunner> CdcSink<A, C, M> {
    /// A sink that writes through `catalog` and merges with `merger`, whose
    /// tables `target` names.
    #[must_use]
    pub fn new(
        client: ForceClient<A>,
        config: LakeConfig,
        cdc: CdcConfig,
        catalog: C,
        merger: M,
        target: MergeTarget,
    ) -> Self {
        Self {
            client,
            config,
            cdc,
            catalog,
            merger,
            target,
        }
    }

    /// The lake configuration.
    #[must_use]
    pub const fn config(&self) -> &LakeConfig {
        &self.config
    }

    /// The catalog.
    #[must_use]
    pub const fn catalog(&self) -> &C {
        &self.catalog
    }

    /// The merge runner.
    #[must_use]
    pub const fn merger(&self) -> &M {
        &self.merger
    }

    /// Prepares `sobject` for change ingestion: describes it, creates the
    /// snapshot and change tables when missing, reads the checkpoint, and
    /// merges the last committed batch again in case its merge was lost.
    ///
    /// # Errors
    ///
    /// Returns an error if describe, table creation, the checkpoint read, or
    /// the merge fails, or [`LakeError::Cdc`] if the checkpoint is malformed.
    pub async fn open(&self, sobject: &str) -> Result<CdcTable> {
        let describe = self.client.rest().describe(sobject).await?;
        let base = map_schema(&describe)?;
        let changes = MappedSchema::from_iceberg(changes_schema(base.iceberg())?)?;
        let columns: Vec<String> = describe.fields.iter().map(|f| f.name.clone()).collect();
        let changes_table = format!("{sobject}{}", self.cdc.changes_suffix);

        self.catalog.ensure_table(sobject, base.iceberg()).await?;
        self.catalog
            .ensure_table(&changes_table, changes.iceberg())
            .await?;

        let (next_batch, resume) = match self.catalog.snapshot_properties(&changes_table).await? {
            Some(props) if props.contains_key(BATCH_PROPERTY) => {
                let batch = props[BATCH_PROPERTY].parse::<i64>().map_err(|_| {
                    LakeError::cdc(format!(
                        "{changes_table} checkpoint batch {} is not a number",
                        props[BATCH_PROPERTY]
                    ))
                })?;
                let replay = props.get(REPLAY_PROPERTY).ok_or_else(|| {
                    LakeError::cdc(format!("{changes_table} checkpoint has no replay ID"))
                })?;
                let replay = ReplayId::from_bytes(hex_decode(replay)?);
                self.merger
                    .run(&merge_sql(
                        &self.target,
                        sobject,
                        &changes_table,
                        &columns,
                        batch,
                    ))
                    .await?;
                (batch + 1, ReplayPreset::Custom(replay))
            }
            _ => (
                1,
                match self.cdc.start {
                    CdcStart::Latest => ReplayPreset::Latest,
                    CdcStart::Earliest => ReplayPreset::Earliest,
                },
            ),
        };

        Ok(CdcTable {
            object: sobject.to_owned(),
            changes_table,
            base,
            changes,
            column_set: columns.iter().cloned().collect(),
            columns,
            next_batch,
            resume,
        })
    }

    /// Applies one batch of decoded events: folds them, re-reads what needs
    /// it, commits the change rows with `replay_id` as the checkpoint, and
    /// merges them. Events for other objects are skipped.
    ///
    /// # Errors
    ///
    /// Returns an error if an event cannot be read, a refetch query fails,
    /// or the commit or merge fails. After a merge failure, [`Self::open`]
    /// merges the batch again.
    pub async fn apply(
        &self,
        table: &mut CdcTable,
        events: &[ChangeEvent],
        replay_id: &ReplayId,
    ) -> Result<CdcBatchReport> {
        let batch = table.next_batch;
        let mut overflow_events = 0;
        let mut changes = Vec::new();
        for event in events {
            if event.header.entity_name != table.object {
                continue;
            }
            let read = changes_from_event(event, &table.column_set)?;
            if read.overflow {
                tracing::warn!(
                    object = %table.object,
                    "GAP_OVERFLOW change event: take a new snapshot of the object"
                );
                overflow_events += 1;
            }
            changes.extend(read.changes);
        }
        let mut changes = compact(changes);
        let refetched = self.resolve_refetches(table, &mut changes).await?;

        let rows = changes
            .iter()
            .map(|change| change_row(change, batch))
            .collect::<Result<Vec<Value>>>()?;
        let upserts = changes.iter().filter(|c| c.op == ChangeOp::Upsert).count();
        let deletes = changes.len() - upserts;

        let arrow = table.changes.arrow();
        let batches = if rows.is_empty() {
            vec![build_record_batch(&arrow, &[])?]
        } else {
            rows.chunks(self.config.batch_size())
                .map(|chunk| build_record_batch(&arrow, chunk))
                .collect::<Result<Vec<_>>>()?
        };
        let parquet = write_parquet(&arrow, &batches)?;
        let data = SnapshotData::new(&table.changes_table, parquet, rows.len())
            .with_property(BATCH_PROPERTY, batch.to_string())
            .with_property(REPLAY_PROPERTY, hex_encode(replay_id.as_bytes()));
        self.catalog.commit_snapshot(&data).await?;
        table.resume = ReplayPreset::Custom(replay_id.clone());

        let merged = !rows.is_empty();
        if merged {
            self.merger
                .run(&merge_sql(
                    &self.target,
                    &table.object,
                    &table.changes_table,
                    &table.columns,
                    batch,
                ))
                .await?;
        }
        table.next_batch = batch + 1;

        Ok(CdcBatchReport {
            batch,
            events: events.len(),
            records: rows.len(),
            upserts,
            deletes,
            refetched,
            overflow_events,
            merged,
        })
    }

    /// Reads events from `stream` and applies them in batches of up to
    /// [`CdcConfig::max_batch_events`], closing a batch when its window ends,
    /// on a keepalive, or on a reconnect. Returns when the stream ends or
    /// after `max_batches` batches.
    ///
    /// Subscribe with [`CdcTable::resume`] on [`change_event_topic`].
    ///
    /// # Errors
    ///
    /// Returns the first stream, decode, or [`Self::apply`] error. Events of
    /// an unfinished batch are not committed and are read again on resume.
    pub async fn follow<S, L>(
        &self,
        table: &mut CdcTable,
        mut stream: S,
        schemas: &L,
        max_batches: Option<usize>,
    ) -> Result<CdcFollowReport>
    where
        S: Stream<Item = std::result::Result<PubSubEvent<Value>, PubSubError>> + Unpin + Send,
        L: EventSchemas + ?Sized,
    {
        let mut report = CdcFollowReport::default();
        let mut pending: Vec<ChangeEvent> = Vec::new();
        let mut last_replay: Option<ReplayId> = None;
        let mut deadline: Option<tokio::time::Instant> = None;
        let mut checkpointed_at = tokio::time::Instant::now();

        loop {
            if max_batches.is_some_and(|max| report.batches.len() >= max) {
                return Ok(report);
            }
            let item = if let Some(at) = deadline {
                let Ok(item) = tokio::time::timeout_at(at, stream.next()).await else {
                    // The batch window ended.
                    self.flush(table, &mut pending, &mut last_replay, &mut report)
                        .await?;
                    deadline = None;
                    continue;
                };
                item
            } else {
                stream.next().await
            };
            match item {
                None => {
                    self.flush(table, &mut pending, &mut last_replay, &mut report)
                        .await?;
                    return Ok(report);
                }
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(PubSubEvent::Event(message))) => {
                    let schema = schemas.schema(&message.schema_id).await?;
                    pending.push(ChangeEvent::decode(&schema, message.payload)?);
                    last_replay = Some(message.replay_id);
                    if deadline.is_none() {
                        deadline = Some(tokio::time::Instant::now() + self.cdc.batch_window);
                    }
                    if pending.len() >= self.cdc.max_batch_events {
                        self.flush(table, &mut pending, &mut last_replay, &mut report)
                            .await?;
                        deadline = None;
                    }
                }
                Some(Ok(PubSubEvent::KeepAlive {
                    latest_replay_id: Some(position),
                })) if pending.is_empty()
                    && (!matches!(table.resume, ReplayPreset::Custom(_))
                        || checkpointed_at.elapsed() >= self.cdc.keepalive_checkpoint) =>
                {
                    // Checkpoint the keepalive's position when nothing is
                    // checkpointed yet, so a restart does not start at Latest
                    // and skip what was published while stopped, and then at
                    // most once per interval, so an idle stream's replay ID
                    // stays inside the retention window.
                    last_replay = Some(position);
                    self.flush(table, &mut pending, &mut last_replay, &mut report)
                        .await?;
                    deadline = None;
                    checkpointed_at = tokio::time::Instant::now();
                }
                Some(Ok(PubSubEvent::KeepAlive { .. } | PubSubEvent::Reconnected { .. })) => {
                    self.flush(table, &mut pending, &mut last_replay, &mut report)
                        .await?;
                    deadline = None;
                }
            }
        }
    }

    async fn flush(
        &self,
        table: &mut CdcTable,
        pending: &mut Vec<ChangeEvent>,
        last_replay: &mut Option<ReplayId>,
        report: &mut CdcFollowReport,
    ) -> Result<()> {
        let Some(replay) = last_replay.take() else {
            return Ok(());
        };
        let events = std::mem::take(pending);
        report
            .batches
            .push(self.apply(table, &events, &replay).await?);
        Ok(())
    }

    /// Re-reads every [`ChangeOp::Refetch`] record: a record found becomes an
    /// upsert of every column, one not found a delete. Returns how many were
    /// re-read.
    async fn resolve_refetches(
        &self,
        table: &CdcTable,
        changes: &mut [RecordChange],
    ) -> Result<usize> {
        let ids: Vec<String> = changes
            .iter()
            .filter(|c| c.op == ChangeOp::Refetch)
            .map(|c| c.record_id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(0);
        }
        let mut found: HashMap<String, serde_json::Map<String, Value>> = HashMap::new();
        let field_list = table.columns.join(", ");
        for chunk in ids.chunks(REFETCH_CHUNK) {
            let quoted = chunk
                .iter()
                .map(|id| format!("'{}'", soql_escape(id)))
                .collect::<Vec<_>>()
                .join(", ");
            let soql = format!(
                "SELECT {field_list} FROM {} WHERE Id IN ({quoted})",
                table.object
            );
            let mut page = self.client.rest().query::<Value>(&soql).await?;
            loop {
                for record in page.records {
                    if let Value::Object(mut fields) = record {
                        fields.remove("attributes");
                        if let Some(Value::String(id)) = fields.get("Id") {
                            found.insert(id.clone(), fields);
                        }
                    }
                }
                match page.next_records_url {
                    Some(next) if !page.done => {
                        page = self.client.rest().query_more::<Value>(&next).await?;
                    }
                    _ => break,
                }
            }
        }
        for change in changes.iter_mut().filter(|c| c.op == ChangeOp::Refetch) {
            // Salesforce returns 18-character IDs; events may too, but match
            // a 15-character one by its prefix.
            let fields = found.remove(&change.record_id).or_else(|| {
                let key = found
                    .keys()
                    .find(|id| id.starts_with(&change.record_id))
                    .cloned()?;
                found.remove(&key)
            });
            if let Some(fields) = fields {
                // Key the row by the canonical 18-character ID, so the MERGE
                // matches the snapshot row.
                if let Some(Value::String(id)) = fields.get("Id") {
                    change.record_id.clone_from(id);
                }
                change.op = ChangeOp::Upsert;
                change.set_columns = table.column_set.clone();
                change.values = fields;
            } else {
                change.op = ChangeOp::Delete;
                change.values.clear();
                change.set_columns.clear();
            }
        }
        Ok(ids.len())
    }
}

fn soql_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\'', "\\'")
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let invalid = || LakeError::cdc(format!("checkpoint replay ID {text} is not hex"));
    if !text.len().is_multiple_of(2) {
        return Err(invalid());
    }
    (0..text.len())
        .step_by(2)
        .map(|i| {
            text.get(i..i + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(invalid)
        })
        .collect()
}
