//! Change events for a derived struct.

use std::collections::{HashMap, HashSet, VecDeque};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;

use force::api::{RestOperation, SObject};
use force::auth::Authenticator;
use force::client::ForceClient;
use force::error::SerializationError;
use force::types::SalesforceId;
use futures::{FutureExt, Stream, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::cdc::{ChangeEvent, ChangeEventHeader, ChangeType, field_names};
use crate::error::{PubSubError, Result};
use crate::handler::PubSubHandler;
use crate::types::{EventMessage, PubSubEvent, ReplayId};

/// Most records to read again in one query.
const MAX_RECORDS: usize = 100;

/// One changed record.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Change<T> {
    /// What happened to the record.
    pub kind: ChangeType,
    /// The changed record. `None` if Salesforce does not know which one it is: then
    /// `kind` is a `GAP_*` type, and you need to load the object again.
    pub record_id: Option<SalesforceId>,
    /// The record as it is now, which can be newer than this change.
    ///
    /// `None` if it was deleted, or if the user cannot see it.
    pub record: Option<T>,
    /// The event's header: who made the change, when, and in which transaction.
    pub header: Arc<ChangeEventHeader>,
    fields: Arc<ChangedFields>,
}

impl<T> Change<T> {
    /// Whether this change set or cleared the field.
    ///
    /// Use the name from the struct's query, such as `Name` or `BillingCity`. It is
    /// `true` if the event cannot say: for a new or restored record, for a `GAP_*` type,
    /// and for a field that events do not carry, such as a formula. It is `false` for a
    /// deleted record.
    #[must_use]
    pub fn changed(&self, field: &str) -> bool {
        match self.kind {
            ChangeType::Delete | ChangeType::GapDelete => false,
            ChangeType::Update => self.fields.contains(field),
            _ => true,
        }
    }
}

/// Which fields an update touched.
#[derive(Debug)]
struct ChangedFields {
    changed: HashSet<String>,
    /// Every field that the event could have named.
    known: Arc<HashSet<String>>,
}

impl ChangedFields {
    fn contains(&self, field: &str) -> bool {
        let field = field.to_ascii_lowercase();
        self.changed.contains(&field) || !self.known.contains(&field)
    }
}

/// The names of a decoded field, in lower case: a part of a compound field has a name of
/// its own in SOQL (`BillingAddress.City` is `BillingCity`), and changes the whole field.
fn soql_names(decoded: &str) -> Vec<String> {
    let decoded = decoded.to_ascii_lowercase();
    let Some((compound, part)) = decoded.split_once('.') else {
        return vec![decoded];
    };
    let custom = compound.strip_suffix("__c");
    let address = compound.strip_suffix("address");
    let name = custom
        .map(|custom| format!("{custom}__{part}__s"))
        .or_else(|| address.map(|prefix| format!("{prefix}{part}")))
        .unwrap_or_else(|| part.to_string());
    vec![name, compound.to_string(), decoded]
}

/// The change event channel of an object: `/data/AccountChangeEvent`, or
/// `/data/Order__ChangeEvent` for `Order__c`.
pub fn change_topic(object: &str) -> String {
    object.strip_suffix("__c").map_or_else(
        || format!("/data/{object}ChangeEvent"),
        |custom| format!("/data/{custom}__ChangeEvent"),
    )
}

/// A change whose record is still to be read.
#[derive(Debug)]
struct Pending {
    record_id: Option<SalesforceId>,
    header: Arc<ChangeEventHeader>,
    fields: Arc<ChangedFields>,
}

impl Pending {
    /// The record to read, unless it is deleted or not known.
    fn to_read(&self) -> Option<&SalesforceId> {
        match self.header.change_type {
            ChangeType::Delete | ChangeType::GapDelete => None,
            _ => self.record_id.as_ref(),
        }
    }
}

#[derive(Debug)]
enum Step {
    Change(Pending),
    /// Everything up to here has been handed out.
    Position(ReplayId),
}

enum Ready {
    Change(Pending, Option<Record>),
    Position(ReplayId),
}

type Events = Pin<Box<dyn Stream<Item = Result<PubSubEvent<Value>>> + Send>>;

/// The changes to one object. See [`PubSubHandler::changes`].
///
/// The records are read from the org, not taken from the events: an event has only the
/// changed fields, and no parents or formulas. Changes that arrive together are read with
/// one query for each 100.
pub struct Changes<T, A: Authenticator> {
    handler: PubSubHandler<A>,
    client: ForceClient<A>,
    events: Events,
    /// The event that is being decoded.
    event: Option<EventMessage<Value>>,
    /// An error to report after the changes before it.
    error: Option<PubSubError>,
    steps: VecDeque<Step>,
    ready: VecDeque<Ready>,
    /// The fields in each event schema.
    known: HashMap<String, Arc<HashSet<String>>>,
    position: Option<ReplayId>,
    record: PhantomData<fn() -> T>,
}

impl<T, A: Authenticator> std::fmt::Debug for Changes<T, A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changes")
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl<T, A: Authenticator> Changes<T, A> {
    pub(crate) fn new(handler: PubSubHandler<A>, events: Events) -> Self {
        Self {
            client: ForceClient::from_session(Arc::clone(&handler.session)),
            handler,
            events,
            event: None,
            error: None,
            steps: VecDeque::new(),
            ready: VecDeque::new(),
            known: HashMap::new(),
            position: None,
            record: PhantomData,
        }
    }

    /// Where to start next time, with
    /// [`ReplayPreset::Custom`](crate::ReplayPreset::Custom).
    ///
    /// It covers the changes that [`next`](Self::next) has returned, so store it after
    /// you have handled the last one. One event can hold several records. Until the last
    /// of them is returned, the position is before that event, so after a restart you may
    /// see a change twice, but never miss one.
    ///
    /// It also moves on when Salesforce says that there is nothing new, so store it now
    /// and then on a quiet channel: events are kept for 72 hours. `None` until the first
    /// event or such a message.
    #[must_use]
    pub const fn position(&self) -> Option<&ReplayId> {
        self.position.as_ref()
    }
}

impl<T, A> Changes<T, A>
where
    T: SObject + DeserializeOwned,
    A: Authenticator + Send + Sync + 'static,
{
    /// The next change, or `None` when the subscription has ended.
    ///
    /// You can drop the future and call this again: nothing is lost. That makes it safe
    /// in `tokio::select!` and with a timeout.
    ///
    /// # Errors
    ///
    /// If reading the records or the event schema fails, call this again to retry. An
    /// event that cannot be decoded, or a record that does not fit `T`, is an error once
    /// and is then skipped.
    pub async fn next(&mut self) -> Option<Result<Change<T>>> {
        loop {
            while let Some(ready) = self.ready.pop_front() {
                match ready {
                    Ready::Position(position) => self.position = Some(position),
                    Ready::Change(pending, record) => {
                        // The position after an event's last record comes with it.
                        if let Some(Ready::Position(_)) = self.ready.front()
                            && let Some(Ready::Position(position)) = self.ready.pop_front()
                        {
                            self.position = Some(position);
                        }
                        return Some(change(pending, record));
                    }
                }
            }
            if let Err(error) = self.decode().await {
                return Some(Err(error));
            }
            if !self.steps.is_empty() {
                if let Err(error) = self.read().await {
                    return Some(Err(error));
                }
                continue;
            }
            if let Some(error) = self.error.take() {
                return Some(Err(error));
            }
            let event = self.events.next().await?;
            self.accept(event);
        }
    }

    /// Decodes the events that are here, without waiting for more.
    async fn decode(&mut self) -> Result<()> {
        loop {
            if let Some(event) = &self.event {
                // If this fails, the event stays, so the next call tries again.
                let schema = self.handler.event_schema(&event.schema_id).await?;
                if let Some(event) = self.event.take() {
                    self.expand(event, &schema);
                }
            }
            let changes = self.steps.iter().filter(|s| matches!(s, Step::Change(_)));
            if self.error.is_some() || changes.count() >= MAX_RECORDS {
                return Ok(());
            }
            let Some(Some(event)) = self.events.next().now_or_never() else {
                return Ok(());
            };
            self.accept(event);
        }
    }

    fn accept(&mut self, event: Result<PubSubEvent<Value>>) {
        match event {
            Ok(PubSubEvent::Event(event)) => self.event = Some(event),
            Ok(PubSubEvent::KeepAlive { latest_replay_id }) => {
                self.steps.extend(latest_replay_id.map(Step::Position));
            }
            Ok(PubSubEvent::Reconnected { .. }) => {}
            Err(error) => self.error = Some(error),
        }
    }

    /// Splits an event into one step for each record.
    fn expand(&mut self, event: EventMessage<Value>, schema: &apache_avro::Schema) {
        let decoded = ChangeEvent::decode(schema, event.payload)
            .and_then(|change| Ok((change, self.known(&event.schema_id, schema)?)));
        match decoded {
            Ok((change, known)) => {
                if change.header.entity_name.eq_ignore_ascii_case(T::NAME) {
                    self.steps.extend(steps(change, known));
                }
            }
            Err(error) => self.error = Some(error),
        }
        self.steps.push_back(Step::Position(event.replay_id));
    }

    fn known(
        &mut self,
        schema_id: &str,
        schema: &apache_avro::Schema,
    ) -> Result<Arc<HashSet<String>>> {
        if let Some(known) = self.known.get(schema_id) {
            return Ok(Arc::clone(known));
        }
        let names = field_names(schema)?;
        let known: Arc<HashSet<_>> =
            Arc::new(names.iter().flat_map(|name| soql_names(name)).collect());
        self.known.insert(schema_id.to_string(), Arc::clone(&known));
        Ok(known)
    }

    /// Reads the records of the waiting steps. If this fails, the steps stay.
    async fn read(&mut self) -> Result<()> {
        let mut seen = HashSet::new();
        let ids: Vec<&str> = self
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Change(pending) => pending.to_read().map(SalesforceId::as_str),
                Step::Position(_) => None,
            })
            .filter(|id| seen.insert(*id))
            .collect();
        let mut records = HashMap::new();
        for ids in ids.chunks(MAX_RECORDS) {
            let found = read_records::<T, A>(&self.client, ids).await;
            records.extend(found.map_err(PubSubError::Record)?);
        }
        let steps = std::mem::take(&mut self.steps);
        self.ready.extend(steps.into_iter().map(|step| match step {
            Step::Position(position) => Ready::Position(position),
            Step::Change(pending) => {
                let record = pending.to_read().and_then(|id| records.get(id.as_str()));
                let record = record.cloned();
                Ready::Change(pending, record)
            }
        }));
        Ok(())
    }
}

type Record = Map<String, Value>;

/// The records with these IDs that still exist, by ID.
async fn read_records<T: SObject, A: Authenticator>(
    client: &ForceClient<A>,
    ids: &[&str],
) -> force::error::Result<Vec<(String, Record)>> {
    let mut fields = T::fields();
    if !fields.iter().any(|field| field.eq_ignore_ascii_case("id")) {
        fields.push("Id".to_string());
    }
    let soql = T::select()
        .try_select(&fields)?
        .try_where_in("Id", ids)?
        .try_build()?;
    let mut stream = client.rest().query_stream::<Record>(&soql);
    let mut records = Vec::with_capacity(ids.len());
    while let Some(record) = stream.next().await? {
        if let Some(id) = record.get("Id").and_then(Value::as_str) {
            records.push((id.to_string(), record));
        }
    }
    Ok(records)
}

fn steps(change: ChangeEvent, known: Arc<HashSet<String>>) -> Vec<Step> {
    let changed = [
        &change.changed_fields,
        &change.nulled_fields,
        &change.diff_fields,
    ];
    let changed = changed.into_iter().flatten();
    let fields = Arc::new(ChangedFields {
        changed: changed.flat_map(|name| soql_names(name)).collect(),
        known,
    });
    let header = Arc::new(change.header);
    let step = |record_id| {
        Step::Change(Pending {
            record_id,
            header: Arc::clone(&header),
            fields: Arc::clone(&fields),
        })
    };
    // Salesforce sends `001*` instead of an ID if it does not know the record.
    let ids: Vec<_> = header
        .record_ids
        .iter()
        .map(|id| SalesforceId::new(id).ok().map(|id| id.to_18()))
        .collect();
    if ids.is_empty() {
        return vec![step(None)];
    }
    ids.into_iter().map(step).collect()
}

fn change<T: DeserializeOwned>(pending: Pending, record: Option<Record>) -> Result<Change<T>> {
    let record = record
        .map(|record| serde_json::from_value(Value::Object(record)))
        .transpose()
        .map_err(|error| PubSubError::Record(SerializationError::from(error).into()))?;
    Ok(Change {
        kind: pending.header.change_type,
        record_id: pending.record_id,
        record,
        header: pending.header,
        fields: pending.fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topics_follow_the_object_name() {
        assert_eq!(change_topic("Account"), "/data/AccountChangeEvent");
        assert_eq!(change_topic("Order__c"), "/data/Order__ChangeEvent");
        assert_eq!(change_topic("ns__Order__c"), "/data/ns__Order__ChangeEvent");
    }

    #[test]
    fn compound_parts_have_their_soql_names() {
        for (decoded, name) in [
            ("Phone", "phone"),
            ("BillingAddress.City", "billingcity"),
            ("Address.PostalCode", "postalcode"),
            ("Name.FirstName", "firstname"),
            ("Site__c.Latitude", "site__latitude__s"),
        ] {
            assert_eq!(soql_names(decoded)[0], name);
        }
        assert!(soql_names("BillingAddress.City").contains(&"billingaddress".to_string()));
    }
}
