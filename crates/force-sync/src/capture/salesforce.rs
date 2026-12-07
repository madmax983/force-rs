//! Stream-driven Salesforce CDC capture.

use std::{pin::Pin, time::Duration};

use async_trait::async_trait;
use force::auth::Authenticator;
use force_pubsub::apache_avro::Schema as AvroSchema;
use force_pubsub::cdc::ChangeEvent;
use force_pubsub::{PubSubError, PubSubEvent, PubSubHandler, ReplayId, ReplayPreset};
use futures::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_postgres::GenericClient;

use crate::{
    ObjectSync,
    error::ForceSyncError,
    identity::SyncKey,
    model::{ChangeEnvelope, ChangeOperation, SourceCursor, SourceSystem},
    store::pg::{AppendResult, DeadLetter, PgStore, record_map},
};

/// A stream of decoded Change Data Capture events.
pub type CdcEventStream =
    Pin<Box<dyn Stream<Item = Result<PubSubEvent<Value>, PubSubError>> + Send>>;

/// A source of Salesforce Change Data Capture events.
///
/// [`PubSubHandler`] implements it. A test or another transport can provide
/// its own.
#[async_trait]
pub trait CdcSource: Send + Sync {
    /// Subscribes to `topic`, starting at `replay`.
    ///
    /// # Errors
    ///
    /// Returns an error if the subscription cannot be opened.
    async fn subscribe(
        &self,
        topic: &str,
        replay: ReplayPreset,
    ) -> Result<CdcEventStream, ForceSyncError>;

    /// The Avro schema of events with `schema_id`, used to decode the
    /// `changedFields` and `nulledFields` bitmaps of an update.
    ///
    /// The default returns `None`: capture then keeps an update's non-null
    /// fields, and cannot tell an explicit null from an unchanged field.
    ///
    /// # Errors
    ///
    /// Returns an error if the schema cannot be fetched.
    async fn event_schema(&self, _schema_id: &str) -> Result<Option<AvroSchema>, ForceSyncError> {
        Ok(None)
    }
}

#[async_trait]
impl<A: Authenticator + 'static> CdcSource for PubSubHandler<A> {
    async fn subscribe(
        &self,
        topic: &str,
        replay: ReplayPreset,
    ) -> Result<CdcEventStream, ForceSyncError> {
        Ok(Self::subscribe(self, topic, replay).await?)
    }

    async fn event_schema(&self, schema_id: &str) -> Result<Option<AvroSchema>, ForceSyncError> {
        Ok(Some(Self::event_schema(self, schema_id).await?))
    }
}

/// Where a CDC stream starts when it has no checkpoint yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcStart {
    /// Only events published after the first subscription.
    #[default]
    Latest,
    /// Every event in the Salesforce retention window (72 hours).
    Earliest,
}

/// One Salesforce Change Data Capture subscription for one synced object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdcStream {
    name: String,
    topic: String,
    tenant: String,
    object_name: String,
    start: CdcStart,
}

impl CdcStream {
    /// A stream on the standard change event channel of `object_name`.
    ///
    /// The channel is `/data/{Object}ChangeEvent`, or
    /// `/data/{Object}__ChangeEvent` for a custom object (`Invoice__c`). The
    /// checkpoint name is `salesforce:{object_name}`.
    #[must_use]
    pub fn new(tenant: impl Into<String>, object_name: impl Into<String>) -> Self {
        let object_name = object_name.into();
        let channel = object_name
            .strip_suffix("__c")
            .map_or_else(|| object_name.clone(), |base| format!("{base}__"));
        Self {
            name: format!("salesforce:{object_name}"),
            topic: format!("/data/{channel}ChangeEvent"),
            tenant: tenant.into(),
            object_name,
            start: CdcStart::default(),
        }
    }

    /// Uses another channel, such as a custom channel.
    #[must_use]
    pub fn with_topic(mut self, topic: impl Into<String>) -> Self {
        self.topic = topic.into();
        self
    }

    /// Uses another checkpoint name. It must be unique per stream.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Sets where the stream starts when it has no checkpoint.
    #[must_use]
    pub const fn starting_at(mut self, start: CdcStart) -> Self {
        self.start = start;
        self
    }

    /// The checkpoint name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The Pub/Sub channel.
    #[must_use]
    pub fn topic(&self) -> &str {
        &self.topic
    }

    /// The tenant of the captured records.
    #[must_use]
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// The synced object name.
    #[must_use]
    pub fn object_name(&self) -> &str {
        &self.object_name
    }

    /// Where the stream starts when it has no checkpoint.
    #[must_use]
    pub const fn start(&self) -> CdcStart {
        self.start
    }
}

/// The bounds of one capture window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdcWindow {
    /// The longest time the window stays subscribed.
    pub max_duration: Duration,
    /// The most events the window reads.
    pub max_events: usize,
}

impl Default for CdcWindow {
    fn default() -> Self {
        Self {
            max_duration: Duration::from_secs(50),
            max_events: 1000,
        }
    }
}

/// Why a capture window ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CdcWindowEnd {
    /// The window reached its `max_duration`.
    Deadline,
    /// The window read `max_events` events.
    MaxEvents,
    /// The source ended the stream.
    StreamEnded,
}

/// What one capture window did.
///
/// Counts are per record: an event that names several records counts once
/// for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdcWindowReport {
    /// Records written to the journal, each with an apply task.
    pub captured: usize,
    /// Records already in the journal, such as a redelivery after a restart.
    pub duplicates: usize,
    /// Events or records moved to `sync_dead_letter` because their content
    /// is invalid.
    pub quarantined: usize,
    /// Why the window ended.
    pub end: CdcWindowEnd,
}

/// What capturing one event did, per record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct EventOutcome {
    captured: usize,
    duplicates: usize,
    quarantined: usize,
}

/// How long the first window of a [`CdcStart::Latest`] stream with no
/// checkpoint waits for a position to resume from.
///
/// Salesforce sends a keepalive with the latest replay ID when a channel has
/// had no event for about 270 seconds.
pub const FIRST_POSITION_WAIT: Duration = Duration::from_secs(300);

/// Stores the latest replay ID of a keepalive as the stream checkpoint.
///
/// A keepalive follows every event before it, and the window commits events
/// in order. So no event at or before this position is still uncommitted.
async fn checkpoint_keepalive(
    store: &PgStore,
    stream_name: &str,
    latest: &ReplayId,
) -> Result<(), ForceSyncError> {
    let position = replay_id_to_position(latest)?;
    let cursor = SourceCursor::SalesforceReplayId(position).as_db_value();
    store
        .advance_checkpoint_if_greater(stream_name, position, cursor)
        .await?;
    Ok(())
}

/// Whether `error` comes from the content of one event.
///
/// Such an event can never be captured, so it is quarantined. A
/// configuration or database error fails the window instead.
const fn event_content_error(error: &ForceSyncError) -> bool {
    matches!(
        error,
        ForceSyncError::UncapturableCdcEvent { .. } | ForceSyncError::EmptySyncKeyPart { .. }
    )
}

const fn uncapturable(reason: String) -> ForceSyncError {
    ForceSyncError::UncapturableCdcEvent { reason }
}

/// One record of a change event, split into the parts that capture uses.
#[derive(Debug, Clone, PartialEq)]
struct CdcEvent {
    operation: ChangeOperation,
    /// The record, from `ChangeEventHeader.recordIds`.
    record_id: Option<String>,
    /// The record fields, without the header.
    body: Value,
    /// The fields before an update was cut down to its changed fields. An
    /// enriched channel sends the external ID even when it did not change,
    /// so the key is read from here.
    key_fields: Value,
    /// Whether the body's external ID keys the record. Not for an event that
    /// names several records: they share one body.
    key_from_body: bool,
    /// Whether the event named several records, so each record needs its own
    /// journal cursor.
    fanned_out: bool,
}

/// Reads a change event payload into one [`CdcEvent`] per record it names.
///
/// The header leaves the body. An update names its changed fields:
///
/// * With the event `schema`, the `changedFields` and `nulledFields`
///   bitmaps are decoded. The body keeps exactly those fields, and a nulled
///   field stays as an explicit null.
/// * Without a schema, or when the bitmaps are absent or do not fit it,
///   every null is dropped, so a null never overwrites a known value.
///
/// A delete drops its nulls; a create keeps them. The record ID joins the
/// body as `Id`, so the applied change projects it onto the sync link. An
/// event that names several records (one transaction made the same change
/// to each) becomes one event per record.
///
/// # Errors
///
/// Returns [`ForceSyncError::UncapturableCdcEvent`] for a gap event, which
/// carries no field values.
fn read_cdc_event(
    mut payload: Value,
    schema: Option<&AvroSchema>,
) -> Result<Vec<CdcEvent>, ForceSyncError> {
    let change_type = payload
        .get("ChangeEventHeader")
        .and_then(|header| header.get("changeType"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if change_type.starts_with("GAP_") {
        return Err(uncapturable(format!(
            "a {change_type} event carries no field values, so reconcile the record"
        )));
    }

    let decoded = match (change_type.as_str(), schema) {
        ("UPDATE", Some(schema)) => match ChangeEvent::decode(schema, payload.clone()) {
            Ok(event) => Some(event),
            Err(error) => {
                tracing::warn!(%error, "change event bitmaps not decoded; dropping its nulls");
                None
            }
        },
        _ => None,
    };

    let header = payload
        .as_object_mut()
        .and_then(|body| body.remove("ChangeEventHeader"))
        .unwrap_or(Value::Null);
    let record_ids: Vec<String> = header
        .get("recordIds")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let operation = if change_type == "DELETE" {
        ChangeOperation::Delete
    } else {
        ChangeOperation::Upsert
    };
    let key_fields = payload.clone();
    match decoded {
        Some(event) if !(event.changed_fields.is_empty() && event.nulled_fields.is_empty()) => {
            payload = Value::Object(sparse_body(
                &event.fields,
                &event.changed_fields,
                &event.nulled_fields,
            ));
        }
        _ => {
            if matches!(change_type.as_str(), "UPDATE" | "DELETE") {
                strip_nulls(&mut payload);
            }
        }
    }

    if record_ids.is_empty() {
        return Ok(vec![CdcEvent {
            operation,
            record_id: None,
            body: payload,
            key_fields,
            key_from_body: true,
            fanned_out: false,
        }]);
    }
    let fanned_out = record_ids.len() > 1;
    Ok(record_ids
        .into_iter()
        .map(|id| {
            let mut body = payload.clone();
            if let Some(fields) = body.as_object_mut() {
                fields
                    .entry("Id")
                    .or_insert_with(|| Value::String(id.clone()));
            }
            CdcEvent {
                operation,
                record_id: Some(id),
                body,
                key_fields: key_fields.clone(),
                key_from_body: !fanned_out,
                fanned_out,
            }
        })
        .collect())
}

/// The fields an update names: changed fields with their values, nulled
/// fields as explicit nulls. `Compound.Part` names nest under `Compound`.
fn sparse_body(
    fields: &Map<String, Value>,
    changed: &[String],
    nulled: &[String],
) -> Map<String, Value> {
    let mut body = Map::new();
    let named = changed
        .iter()
        .map(|name| (name, false))
        .chain(nulled.iter().map(|name| (name, true)));
    for (name, is_null) in named {
        match name.split_once('.') {
            None => {
                let value = if is_null {
                    Value::Null
                } else {
                    fields.get(name).cloned().unwrap_or(Value::Null)
                };
                body.insert(name.clone(), value);
            }
            Some((parent, part)) => {
                let value = if is_null {
                    Value::Null
                } else {
                    fields
                        .get(parent)
                        .and_then(|compound| compound.get(part))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                let entry = body
                    .entry(parent.to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !entry.is_object() {
                    *entry = Value::Object(Map::new());
                }
                if let Value::Object(compound) = entry {
                    compound.insert(part.to_owned(), value);
                }
            }
        }
    }
    body
}

/// Drops every null field, and every object that has no field left.
fn strip_nulls(value: &mut Value) {
    if let Value::Object(fields) = value {
        fields.retain(|_, field| {
            strip_nulls(field);
            !field.is_null() && !matches!(field, Value::Object(inner) if inner.is_empty())
        });
    }
}

/// Finds the external ID that keys the record of `event`.
///
/// The event body has it when the field is set or changed. A sparse event
/// has only the record ID, so the key comes from an earlier event of the
/// record or from its sync link. An event body that has both values
/// updates the record map.
async fn resolve_external_id_in_tx<C>(
    client: &C,
    tenant: &str,
    object: &ObjectSync,
    event: &CdcEvent,
) -> Result<String, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let field = object
        .external_id_field()
        .ok_or(ForceSyncError::MissingConfiguration {
            field: "external_id_field",
        })?;
    let in_body = event
        .key_fields
        .get(field)
        .and_then(Value::as_str)
        .filter(|external_id| event.key_from_body && !external_id.is_empty());

    match (in_body, event.record_id.as_deref()) {
        (Some(external_id), Some(record_id)) => {
            record_map::remember_salesforce_record_in_tx(
                client,
                tenant,
                object.object_name(),
                record_id,
                external_id,
            )
            .await?;
            Ok(external_id.to_owned())
        }
        (Some(external_id), None) => Ok(external_id.to_owned()),
        (None, Some(record_id)) => record_map::external_id_for_salesforce_record_in_tx(
            client,
            tenant,
            object.object_name(),
            record_id,
        )
        .await?
        .ok_or_else(|| {
            uncapturable(format!(
                "the event has no {field} value, and no earlier event or sync link knows record {record_id}"
            ))
        }),
        (None, None) => Err(uncapturable(format!(
            "the event has no {field} value and no record ID"
        ))),
    }
}

fn replay_id_to_position(replay_id: &ReplayId) -> Result<i64, ForceSyncError> {
    if replay_id.as_bytes().len() > 8 {
        return Err(ForceSyncError::InvalidStoredValue {
            field: "replay_id",
            value: format!("{} bytes", replay_id.as_bytes().len()),
        });
    }

    let mut padded = [0u8; 8];
    let start = 8 - replay_id.as_bytes().len();
    padded[start..].copy_from_slice(replay_id.as_bytes());

    let unsigned = u64::from_be_bytes(padded);
    i64::try_from(unsigned).map_err(|_| ForceSyncError::InvalidStoredValue {
        field: "replay_id",
        value: unsigned.to_string(),
    })
}

fn replay_id_from_position(position: i64) -> Result<ReplayId, ForceSyncError> {
    let unsigned = u64::try_from(position).map_err(|_| ForceSyncError::InvalidStoredValue {
        field: "cursor_position",
        value: position.to_string(),
    })?;
    let bytes = unsigned.to_be_bytes();
    let first_non_zero = bytes.iter().position(|byte| *byte != 0).unwrap_or(7);
    Ok(ReplayId::from_bytes(bytes[first_non_zero..].to_vec()))
}

/// Builds the journal envelope of one record of a change event.
async fn build_envelope_in_tx<C>(
    client: &C,
    tenant: &str,
    object: &ObjectSync,
    event: CdcEvent,
    replay_position: i64,
) -> Result<ChangeEnvelope, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let external_id = resolve_external_id_in_tx(client, tenant, object, &event).await?;
    let cursor = match (&event.record_id, event.fanned_out) {
        (Some(record_id), true) => SourceCursor::SalesforceReplayRecord {
            replay_id: replay_position,
            record_id: record_id.clone(),
        },
        _ => SourceCursor::SalesforceReplayId(replay_position),
    };

    Ok(ChangeEnvelope::new(
        SyncKey::new(
            tenant.to_owned(),
            object.object_name().to_owned(),
            external_id,
        )?,
        SourceSystem::Salesforce,
        event.operation,
        jiff::Timestamp::now(),
        event.body,
    )
    .with_cursor(cursor))
}

async fn capture_event_in_tx<C>(
    client: &C,
    stream_name: &str,
    tenant: &str,
    object: &ObjectSync,
    payload: Value,
    replay_id: &ReplayId,
) -> Result<usize, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let replay_position = replay_id_to_position(replay_id)?;
    let mut inserted = 0;
    for event in read_cdc_event(payload, None)? {
        let envelope = build_envelope_in_tx(client, tenant, object, event, replay_position).await?;
        if journal_envelope_in_tx(client, &envelope).await? {
            inserted += 1;
        }
    }
    advance_checkpoint_in_tx(client, stream_name, replay_position).await?;
    Ok(inserted)
}

async fn journal_envelope_in_tx<C>(
    client: &C,
    envelope: &ChangeEnvelope,
) -> Result<bool, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    Ok(
        match PgStore::append_journal_if_new_in_tx(client, envelope).await? {
            AppendResult::Inserted { journal_id } => {
                PgStore::enqueue_apply_task_in_tx(client, journal_id, 0).await?;
                true
            }
            AppendResult::Duplicate => false,
        },
    )
}

async fn advance_checkpoint_in_tx<C>(
    client: &C,
    stream_name: &str,
    replay_position: i64,
) -> Result<(), ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let cursor = SourceCursor::SalesforceReplayId(replay_position).as_db_value();
    PgStore::advance_checkpoint_if_greater_in_tx(client, stream_name, replay_position, &cursor)
        .await?;
    Ok(())
}

/// Captures one event, or quarantines what of it is invalid.
///
/// An event that cannot be read at all (a gap event) goes to the dead
/// letter whole. Otherwise each record it names is captured, or
/// quarantined alone when its key cannot be resolved. The journal rows, the
/// apply tasks, any dead letters, and the checkpoint commit together. A
/// crash before the commit leaves the checkpoint behind the event, so the
/// next subscription delivers it again.
async fn capture_or_quarantine_in_tx<C>(
    client: &C,
    stream: &CdcStream,
    object: &ObjectSync,
    payload: Value,
    schema: Option<&AvroSchema>,
    replay_id: &ReplayId,
) -> Result<EventOutcome, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let replay_position = replay_id_to_position(replay_id)?;
    let mut outcome = EventOutcome::default();
    let quarantine = |record_id: Option<&str>, error: &ForceSyncError| {
        let record = record_id.map_or_else(String::new, |id| format!(" record {id}"));
        DeadLetter {
            task_id: None,
            tenant: Some(stream.tenant().to_owned()),
            object_name: Some(stream.object_name().to_owned()),
            external_id: None,
            error_message: format!(
                "CDC event {}{record} on {}: {error}",
                SourceCursor::SalesforceReplayId(replay_position).as_db_value(),
                stream.topic()
            ),
            payload: Some(payload.clone()),
        }
    };

    match read_cdc_event(payload.clone(), schema) {
        Ok(events) => {
            for event in events {
                let record_id = event.record_id.clone();
                match build_envelope_in_tx(client, stream.tenant(), object, event, replay_position)
                    .await
                {
                    Ok(envelope) => {
                        if journal_envelope_in_tx(client, &envelope).await? {
                            outcome.captured += 1;
                        } else {
                            outcome.duplicates += 1;
                        }
                    }
                    Err(error) if event_content_error(&error) => {
                        let dead_letter = quarantine(record_id.as_deref(), &error);
                        crate::store::pg::dead_letter::insert_dead_letter_in_tx(
                            client,
                            &dead_letter,
                        )
                        .await?;
                        outcome.quarantined += 1;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Err(error) if event_content_error(&error) => {
            let dead_letter = quarantine(None, &error);
            crate::store::pg::dead_letter::insert_dead_letter_in_tx(client, &dead_letter).await?;
            outcome.quarantined += 1;
        }
        Err(error) => return Err(error),
    }
    advance_checkpoint_in_tx(client, stream.name(), replay_position).await?;
    Ok(outcome)
}

/// Captures one bounded window of a CDC stream.
///
/// The window subscribes from the stream checkpoint, or from
/// [`CdcStream::start`] when there is none. It ends after `window` elapses,
/// after `window.max_events` events, or when the source ends the stream. A
/// keepalive with a replay ID moves the checkpoint to that ID. The first
/// window of a [`CdcStart::Latest`] stream with no checkpoint stays open
/// past `window.max_duration`, up to [`FIRST_POSITION_WAIT`], until an event
/// or a keepalive gives it a position, so the next window cannot skip
/// events. Each
/// event commits its journal row, apply task and checkpoint in one
/// transaction. An event whose content is invalid, such as one with no
/// external ID, goes to `sync_dead_letter` and the checkpoint moves past it.
///
/// Call it in a loop to follow a stream. The durable runtime does that in a
/// harvest workflow.
///
/// # Errors
///
/// Returns an error if the object has no external ID field, the
/// subscription or the stream fails, or a database write fails. The events
/// committed before the error stay committed.
pub async fn capture_cdc_window(
    store: &PgStore,
    source: &dyn CdcSource,
    stream: &CdcStream,
    object: &ObjectSync,
    window: CdcWindow,
) -> Result<CdcWindowReport, ForceSyncError> {
    object
        .external_id_field()
        .ok_or(ForceSyncError::MissingConfiguration {
            field: "external_id_field",
        })?;

    let checkpoint = load_replay_id(store, stream.name()).await?;
    // Only a Latest stream with no checkpoint has no position to resume
    // from. Earliest always replays the retention window again.
    let mut resumable = checkpoint.is_some() || stream.start() == CdcStart::Earliest;
    let replay = checkpoint.map_or_else(
        || match stream.start() {
            CdcStart::Latest => ReplayPreset::Latest,
            CdcStart::Earliest => ReplayPreset::Earliest,
        },
        ReplayPreset::Custom,
    );
    let mut events = source.subscribe(stream.topic(), replay).await?;
    let opened = tokio::time::Instant::now();
    let deadline = opened + window.max_duration;
    // A window that ends with no position makes the next one subscribe at
    // Latest again, and the events between the two are lost. So the window
    // stays open until the first event or keepalive gives it a position.
    let hold_until = opened + window.max_duration.max(FIRST_POSITION_WAIT);
    let mut report = CdcWindowReport {
        captured: 0,
        duplicates: 0,
        quarantined: 0,
        end: CdcWindowEnd::Deadline,
    };
    let mut read = 0usize;

    while read < window.max_events {
        let until = if resumable { deadline } else { hold_until };
        let Ok(next) = tokio::time::timeout_at(until, events.next()).await else {
            report.end = CdcWindowEnd::Deadline;
            return Ok(report);
        };
        let Some(item) = next else {
            report.end = CdcWindowEnd::StreamEnded;
            return Ok(report);
        };
        let message = match item? {
            PubSubEvent::Event(message) => message,
            PubSubEvent::KeepAlive {
                latest_replay_id: Some(latest),
            } => {
                checkpoint_keepalive(store, stream.name(), &latest).await?;
                resumable = true;
                continue;
            }
            PubSubEvent::KeepAlive {
                latest_replay_id: None,
            }
            | PubSubEvent::Reconnected { .. } => continue,
        };
        resumable = true;
        read += 1;
        let schema = source.event_schema(&message.schema_id).await?;
        let stream = stream.clone();
        let object = object.clone();
        let outcome = store
            .with_transaction(|tx| {
                Box::pin(async move {
                    capture_or_quarantine_in_tx(
                        tx,
                        &stream,
                        &object,
                        message.payload,
                        schema.as_ref(),
                        &message.replay_id,
                    )
                    .await
                })
            })
            .await?;
        report.captured += outcome.captured;
        report.duplicates += outcome.duplicates;
        report.quarantined += outcome.quarantined;
    }

    report.end = CdcWindowEnd::MaxEvents;
    Ok(report)
}

/// Captures a decoded CDC stream into the sync journal and checkpoints replay positions.
///
/// Returns the number of records captured; an event that names several
/// records captures each. With no event schemas here, an update keeps only
/// its non-null fields. [`capture_cdc_window`] decodes the field bitmaps
/// through [`CdcSource::event_schema`] and keeps explicit nulls.
///
/// # Errors
///
/// Returns an error if Pub/Sub decoding, journal writes, or checkpoint updates fail.
pub async fn capture_stream<S>(
    store: &PgStore,
    stream_name: &str,
    tenant: &str,
    object: &ObjectSync,
    mut stream: S,
) -> Result<usize, ForceSyncError>
where
    S: Stream<Item = Result<PubSubEvent<Value>, force_pubsub::PubSubError>> + Unpin,
{
    let mut captured = 0usize;

    while let Some(item) = stream.next().await {
        match item? {
            PubSubEvent::Event(message) => {
                let stream_name = stream_name.to_owned();
                let tenant = tenant.to_owned();
                let object = object.clone();
                captured += store
                    .with_transaction(|tx| {
                        Box::pin(async move {
                            capture_event_in_tx(
                                tx,
                                &stream_name,
                                &tenant,
                                &object,
                                message.payload,
                                &message.replay_id,
                            )
                            .await
                        })
                    })
                    .await?;
            }
            PubSubEvent::KeepAlive {
                latest_replay_id: Some(latest),
            } => checkpoint_keepalive(store, stream_name, &latest).await?,
            PubSubEvent::KeepAlive {
                latest_replay_id: None,
            }
            | PubSubEvent::Reconnected { .. } => {}
        }
    }

    Ok(captured)
}

/// Loads the stored replay cursor for a CDC stream.
///
/// # Errors
///
/// Returns an error if the checkpoint cannot be loaded or decoded.
pub async fn load_replay_id(
    store: &PgStore,
    stream_name: &str,
) -> Result<Option<ReplayId>, ForceSyncError> {
    let checkpoint = store.get_checkpoint(stream_name).await?;
    checkpoint
        .map(|checkpoint| replay_id_from_position(checkpoint.cursor_position))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ── read_cdc_event ────────────────────────────────────────────────

    fn read_all(payload: &Value, schema: Option<&AvroSchema>) -> Vec<CdcEvent> {
        read_cdc_event(payload.clone(), schema).unwrap_or_else(|error| panic!("read: {error}"))
    }

    fn read(payload: &Value) -> CdcEvent {
        let mut events = read_all(payload, None);
        assert_eq!(events.len(), 1);
        events.remove(0)
    }

    /// An Account change event schema: Name (1), Phone (2), Industry (3),
    /// `BillingAddress` (4) with City (0) and Street (1).
    fn schema() -> AvroSchema {
        AvroSchema::parse_str(
            r#"{
            "type": "record", "name": "AccountChangeEvent",
            "fields": [
                {"name": "ChangeEventHeader", "type": "string"},
                {"name": "Name", "type": ["null", "string"], "default": null},
                {"name": "Phone", "type": ["null", "string"], "default": null},
                {"name": "Industry", "type": ["null", "string"], "default": null},
                {"name": "BillingAddress", "type": ["null", {"type": "record", "name": "Address",
                    "fields": [
                        {"name": "City", "type": ["null", "string"], "default": null},
                        {"name": "Street", "type": ["null", "string"], "default": null}
                    ]}], "default": null}
            ]}"#,
        )
        .unwrap_or_else(|error| panic!("schema: {error}"))
    }

    fn update(changed: &[&str], nulled: &[&str], ids: &[&str], body: &Value) -> Value {
        let mut payload = body.clone();
        payload["ChangeEventHeader"] = json!({
            "entityName": "Account",
            "changeType": "UPDATE",
            "recordIds": ids,
            "commitTimestamp": 1,
            "changedFields": changed,
            "nulledFields": nulled,
        });
        payload
    }

    #[test]
    fn decoded_bitmaps_keep_changed_fields_and_explicit_nulls() {
        // Changed: Name (bit 1). Nulled: Phone (bit 2), BillingAddress.Street.
        let payload = update(
            &["0x2"],
            &["0x4", "4-0x2"],
            &["001A"],
            &json!({"Name": "Acme", "Phone": null, "Industry": null,
                    "BillingAddress": {"City": null, "Street": null}}),
        );
        let events = read_all(&payload, Some(&schema()));
        assert_eq!(
            events[0].body,
            json!({"Id": "001A", "Name": "Acme", "Phone": null,
                   "BillingAddress": {"Street": null}})
        );
        assert!(events[0].key_from_body);
        assert!(!events[0].fanned_out);
    }

    #[test]
    fn an_enriched_external_id_keys_a_sparse_update() {
        // Only Name changed, but the enriched channel also sends Ext__c.
        let payload = update(
            &["0x2"],
            &[],
            &["001A"],
            &json!({"Name": "Acme", "Ext__c": "EXT-1", "Phone": null}),
        );
        let event = &read_all(&payload, Some(&schema()))[0];
        assert_eq!(event.body, json!({"Id": "001A", "Name": "Acme"}));
        assert_eq!(event.key_fields.get("Ext__c"), Some(&json!("EXT-1")));
        assert!(event.key_from_body);
    }

    #[test]
    fn a_changed_compound_part_keeps_its_value() {
        let payload = update(
            &["4-0x1"],
            &[],
            &["001A"],
            &json!({"BillingAddress": {"City": "Paris", "Street": null}}),
        );
        let body = &read_all(&payload, Some(&schema()))[0].body;
        assert_eq!(
            body,
            &json!({"Id": "001A", "BillingAddress": {"City": "Paris"}})
        );
    }

    #[test]
    fn sparse_body_replaces_a_scalar_parent_with_an_object() {
        let fields = json!({"BillingAddress": "flat"});
        let fields = fields.as_object().cloned().unwrap_or_default();
        let body = sparse_body(
            &fields,
            &[
                "BillingAddress".to_owned(),
                "BillingAddress.City".to_owned(),
            ],
            &[],
        );
        assert_eq!(
            Value::Object(body),
            json!({"BillingAddress": {"City": null}})
        );
    }

    #[test]
    fn bitmaps_that_do_not_fit_the_schema_fall_back_to_dropping_nulls() {
        let payload = update(
            &["0x80"],
            &[],
            &["001A"],
            &json!({"Name": "Acme", "Phone": null}),
        );
        let body = &read_all(&payload, Some(&schema()))[0].body;
        assert_eq!(body, &json!({"Id": "001A", "Name": "Acme"}));
    }

    #[test]
    fn an_update_without_bitmaps_drops_nulls_even_with_a_schema() {
        let payload = update(&[], &[], &["001A"], &json!({"Name": "Acme", "Phone": null}));
        let body = &read_all(&payload, Some(&schema()))[0].body;
        assert_eq!(body, &json!({"Id": "001A", "Name": "Acme"}));
    }

    #[test]
    fn a_multi_record_event_fans_out_one_event_per_record() {
        let payload = update(
            &["0x8"],
            &[],
            &["001A", "001B"],
            &json!({"Industry": "Tech"}),
        );
        let events = read_all(&payload, Some(&schema()));
        assert_eq!(events.len(), 2);
        for (event, id) in events.iter().zip(["001A", "001B"]) {
            assert_eq!(event.record_id.as_deref(), Some(id));
            assert_eq!(event.body, json!({"Id": id, "Industry": "Tech"}));
            assert!(event.fanned_out);
            assert!(!event.key_from_body);
        }
    }

    fn operation_of(change_type: &str) -> ChangeOperation {
        read(&json!({"ChangeEventHeader": {"changeType": change_type}})).operation
    }

    #[test]
    fn a_delete_event_reads_as_a_delete() {
        assert_eq!(operation_of("DELETE"), ChangeOperation::Delete);
    }

    #[test]
    fn create_update_and_undelete_events_read_as_upserts() {
        for change_type in ["CREATE", "UPDATE", "UNDELETE"] {
            assert_eq!(operation_of(change_type), ChangeOperation::Upsert);
        }
    }

    #[test]
    fn an_event_with_no_header_or_change_type_reads_as_an_upsert() {
        assert_eq!(
            read(&json!({"Name": "Acme"})).operation,
            ChangeOperation::Upsert
        );
        assert_eq!(
            read(&json!({"ChangeEventHeader": {"entityName": "Account"}})).operation,
            ChangeOperation::Upsert
        );
    }

    #[test]
    fn the_header_leaves_the_body_and_the_record_id_joins_it() {
        let event = read(&json!({
            "ChangeEventHeader": {"changeType": "CREATE", "recordIds": ["001A"]},
            "Name": "Acme",
            "Phone": null,
        }));
        assert_eq!(event.record_id.as_deref(), Some("001A"));
        assert_eq!(
            event.body,
            json!({"Id": "001A", "Name": "Acme", "Phone": null})
        );
    }

    #[test]
    fn an_update_drops_unchanged_nulls_at_every_level() {
        let event = read(&json!({
            "ChangeEventHeader": {"changeType": "UPDATE", "recordIds": ["003A"]},
            "Name": {"FirstName": null, "LastName": "Doe", "Salutation": null},
            "MailingAddress": {"City": null, "Street": null},
            "Phone": null,
            "Tags": [null, "vip"],
        }));
        assert_eq!(
            event.body,
            json!({"Id": "003A", "Name": {"LastName": "Doe"}, "Tags": [null, "vip"]})
        );
    }

    #[test]
    fn a_payload_id_is_kept_over_the_header_record_id() {
        let event = read(&json!({
            "ChangeEventHeader": {"changeType": "UPDATE", "recordIds": ["001A"]},
            "Id": "001B",
        }));
        assert_eq!(event.body["Id"], json!("001B"));
    }

    #[test]
    fn gap_events_are_uncapturable() {
        for change_type in ["GAP_OVERFLOW", "GAP_UPDATE"] {
            let payload = json!({"ChangeEventHeader": {"changeType": change_type}});
            let Err(error) = read_cdc_event(payload, Some(&schema())) else {
                panic!("the event must be uncapturable");
            };
            assert!(event_content_error(&error), "{error}");
        }
    }

    // ── replay_id_to_position ─────────────────────────────────────────

    #[test]
    fn replay_id_to_position_single_byte() {
        let replay = ReplayId::from_bytes(vec![42]);
        let Ok(pos) = replay_id_to_position(&replay) else {
            panic!("expected Ok for single-byte replay id");
        };
        assert_eq!(pos, 42);
    }

    #[test]
    fn replay_id_to_position_multi_byte() {
        // 256 = 0x01 0x00
        let replay = ReplayId::from_bytes(vec![1, 0]);
        let Ok(pos) = replay_id_to_position(&replay) else {
            panic!("expected Ok for multi-byte replay id");
        };
        assert_eq!(pos, 256);
    }

    #[test]
    fn replay_id_to_position_full_8_bytes() {
        let replay = ReplayId::from_bytes(vec![0, 0, 0, 0, 0, 0, 1, 0]);
        let Ok(pos) = replay_id_to_position(&replay) else {
            panic!("expected Ok for 8-byte replay id");
        };
        assert_eq!(pos, 256);
    }

    #[test]
    fn replay_id_to_position_rejects_more_than_8_bytes() {
        let replay = ReplayId::from_bytes(vec![0; 9]);
        assert!(matches!(
            replay_id_to_position(&replay),
            Err(ForceSyncError::InvalidStoredValue { .. })
        ));
    }

    #[test]
    fn replay_id_to_position_rejects_value_exceeding_i64_max() {
        // 0xFF repeated 8 times = u64::MAX which exceeds i64::MAX
        let replay = ReplayId::from_bytes(vec![0xFF; 8]);
        assert!(matches!(
            replay_id_to_position(&replay),
            Err(ForceSyncError::InvalidStoredValue { .. })
        ));
    }

    // ── replay_id_from_position ───────────────────────────────────────

    #[test]
    fn replay_id_from_position_small_value() {
        let Ok(replay) = replay_id_from_position(42) else {
            panic!("expected Ok for small position");
        };
        assert_eq!(replay.as_bytes(), &[42]);
    }

    #[test]
    fn replay_id_from_position_multi_byte_value() {
        let Ok(replay) = replay_id_from_position(256) else {
            panic!("expected Ok for multi-byte position");
        };
        assert_eq!(replay.as_bytes(), &[1, 0]);
    }

    #[test]
    fn replay_id_from_position_zero() {
        let Ok(replay) = replay_id_from_position(0) else {
            panic!("expected Ok for zero position");
        };
        assert_eq!(replay.as_bytes(), &[0]);
    }

    #[test]
    fn replay_id_from_position_rejects_negative() {
        assert!(matches!(
            replay_id_from_position(-1),
            Err(ForceSyncError::InvalidStoredValue { .. })
        ));
    }

    // ── round-trip ────────────────────────────────────────────────────

    #[test]
    fn replay_id_round_trip_preserves_value() {
        let original_position: i64 = 123_456;
        let Ok(replay) = replay_id_from_position(original_position) else {
            panic!("expected Ok for from_position");
        };
        let Ok(recovered) = replay_id_to_position(&replay) else {
            panic!("expected Ok for to_position");
        };
        assert_eq!(recovered, original_position);
    }
}
