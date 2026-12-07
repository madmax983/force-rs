//! Change events → per-record lake changes, and compaction within a batch.

use std::collections::{BTreeSet, HashMap};

use force_pubsub::cdc::{ChangeEvent, ChangeType};
use serde_json::{Map, Value};

use crate::error::{LakeError, Result};

/// What a batch does to one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeOp {
    /// Set the columns in [`RecordChange::set_columns`]; insert the record if
    /// the snapshot table does not have it.
    Upsert,
    /// Delete the record.
    Delete,
    /// The event cannot be applied from its payload (a gap event, a compound
    /// field such as an address, or a diffed long text field). The sink reads
    /// the record from Salesforce and turns this into an upsert of every
    /// column, or a delete when the record is gone.
    Refetch,
}

/// The change one batch makes to one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordChange {
    /// The record ID.
    pub record_id: String,
    /// What to do with the record.
    pub op: ChangeOp,
    /// Column values, for an upsert. Only [`Self::set_columns`] are applied.
    pub values: Map<String, Value>,
    /// Columns an upsert sets, `Id` included. A column outside it keeps its
    /// value in the snapshot table.
    pub set_columns: BTreeSet<String>,
    /// Latest commit timestamp of the events folded into this change, in
    /// epoch milliseconds.
    pub commit_timestamp: i64,
}

/// Per-record changes read from one event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EventChanges {
    /// One change per record the event names.
    pub changes: Vec<RecordChange>,
    /// True for a `GAP_OVERFLOW` event: the records it covers are unknown,
    /// so the object needs a new snapshot.
    pub overflow: bool,
}

/// Reads the per-record changes of one change event, keeping only `columns`
/// (the snapshot table's columns).
///
/// * A create or undelete sets every column its payload carries. Formula
///   fields are not in change events, so they stay as they are.
/// * An update sets its decoded `changedFields` and `nulledFields`. Without
///   bitmaps (an event from another transport) it sets its non-null fields.
/// * An update that touches a compound field (`BillingAddress.City`) or a
///   diffed long text field becomes [`ChangeOp::Refetch`], and so does a
///   create that carries a compound value: the lake stores compound columns
///   in the REST shape, which the event does not have.
/// * `GAP_CREATE`, `GAP_UPDATE` and `GAP_UNDELETE` become refetches;
///   `DELETE` and `GAP_DELETE` become deletes.
///
/// # Errors
///
/// Returns [`LakeError::Cdc`] if an event other than `GAP_OVERFLOW` names no
/// record.
pub fn changes_from_event(event: &ChangeEvent, columns: &BTreeSet<String>) -> Result<EventChanges> {
    let header = &event.header;
    let (op, values, set_columns) = match header.change_type {
        ChangeType::GapOverflow => {
            return Ok(EventChanges {
                changes: Vec::new(),
                overflow: true,
            });
        }
        ChangeType::Delete | ChangeType::GapDelete => {
            (ChangeOp::Delete, Map::new(), BTreeSet::new())
        }
        ChangeType::GapCreate | ChangeType::GapUpdate | ChangeType::GapUndelete => {
            (ChangeOp::Refetch, Map::new(), BTreeSet::new())
        }
        ChangeType::Create | ChangeType::Undelete => full_change(event, columns),
        ChangeType::Update => sparse_change(event, columns),
    };
    if header.record_ids.is_empty() {
        return Err(LakeError::cdc(format!(
            "{:?} event for {} names no record",
            header.change_type, header.entity_name
        )));
    }

    let changes = header
        .record_ids
        .iter()
        .map(|record_id| {
            let mut values = values.clone();
            let mut set_columns = set_columns.clone();
            if op == ChangeOp::Upsert {
                values.insert("Id".to_owned(), Value::String(record_id.clone()));
                set_columns.insert("Id".to_owned());
            }
            RecordChange {
                record_id: record_id.clone(),
                op,
                values,
                set_columns,
                commit_timestamp: header.commit_timestamp,
            }
        })
        .collect();
    Ok(EventChanges {
        changes,
        overflow: false,
    })
}

fn full_change(
    event: &ChangeEvent,
    columns: &BTreeSet<String>,
) -> (ChangeOp, Map<String, Value>, BTreeSet<String>) {
    let mut values = Map::new();
    let mut set_columns = BTreeSet::new();
    for (name, value) in &event.fields {
        if !columns.contains(name) {
            continue;
        }
        if value.is_object() {
            return (ChangeOp::Refetch, Map::new(), BTreeSet::new());
        }
        values.insert(name.clone(), value.clone());
        set_columns.insert(name.clone());
    }
    (ChangeOp::Upsert, values, set_columns)
}

fn sparse_change(
    event: &ChangeEvent,
    columns: &BTreeSet<String>,
) -> (ChangeOp, Map<String, Value>, BTreeSet<String>) {
    let refetch = || (ChangeOp::Refetch, Map::new(), BTreeSet::new());
    if event.diff_fields.iter().any(|name| touches(name, columns)) {
        return refetch();
    }
    let mut values = Map::new();
    let mut set_columns = BTreeSet::new();

    if event.changed_fields.is_empty() && event.nulled_fields.is_empty() {
        for (name, value) in &event.fields {
            if value.is_null() || !columns.contains(name) {
                continue;
            }
            if value.is_object() {
                return refetch();
            }
            values.insert(name.clone(), value.clone());
            set_columns.insert(name.clone());
        }
        return (ChangeOp::Upsert, values, set_columns);
    }

    for name in event.changed_fields.iter().chain(&event.nulled_fields) {
        if !touches(name, columns) {
            continue;
        }
        if name.contains('.') {
            return refetch();
        }
        let value = event.fields.get(name).cloned().unwrap_or(Value::Null);
        if value.is_object() {
            return refetch();
        }
        values.insert(name.clone(), value);
        set_columns.insert(name.clone());
    }
    for name in &event.nulled_fields {
        if columns.contains(name) {
            values.insert(name.clone(), Value::Null);
        }
    }
    (ChangeOp::Upsert, values, set_columns)
}

/// True when a decoded field name is a lake column, or a part of one
/// (`BillingAddress.City` touches `BillingAddress`).
fn touches(name: &str, columns: &BTreeSet<String>) -> bool {
    let top = name.split_once('.').map_or(name, |(parent, _)| parent);
    columns.contains(top)
}

/// Folds the changes of one batch into at most one change per record, in the
/// order each record first appears.
///
/// * A delete wins over what came before it.
/// * An upsert after a delete replaces it (a create or undelete).
/// * Two upserts merge: later values win, and the set columns join.
/// * A refetch absorbs what came before, and an upsert after a refetch adds
///   nothing, because the record is read after the whole batch.
#[must_use]
pub fn compact(changes: Vec<RecordChange>) -> Vec<RecordChange> {
    let mut order: Vec<String> = Vec::new();
    let mut folded: HashMap<String, RecordChange> = HashMap::new();
    for next in changes {
        match folded.remove(&next.record_id) {
            None => {
                order.push(next.record_id.clone());
                folded.insert(next.record_id.clone(), next);
            }
            Some(prev) => {
                let merged = fold(prev, next);
                folded.insert(merged.record_id.clone(), merged);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| folded.remove(&id))
        .collect()
}

fn fold(prev: RecordChange, next: RecordChange) -> RecordChange {
    let commit_timestamp = prev.commit_timestamp.max(next.commit_timestamp);
    let mut merged = match (prev.op, next.op) {
        (_, ChangeOp::Delete | ChangeOp::Refetch) | (ChangeOp::Delete, ChangeOp::Upsert) => next,
        (ChangeOp::Refetch, ChangeOp::Upsert) => prev,
        (ChangeOp::Upsert, ChangeOp::Upsert) => {
            let mut prev = prev;
            prev.values.extend(next.values);
            prev.set_columns.extend(next.set_columns);
            prev
        }
    };
    merged.commit_timestamp = commit_timestamp;
    merged
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_value)]
mod tests {
    use super::*;
    use force_pubsub::cdc::ChangeEventHeader;
    use serde_json::json;

    fn columns() -> BTreeSet<String> {
        [
            "Id",
            "Name",
            "Phone",
            "Industry",
            "BillingAddress",
            "Description",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    }

    fn event(change_type: ChangeType, ids: &[&str], fields: Value) -> ChangeEvent {
        ChangeEvent {
            header: ChangeEventHeader {
                entity_name: "Account".to_owned(),
                record_ids: ids.iter().map(|s| (*s).to_owned()).collect(),
                change_type,
                change_origin: None,
                transaction_key: None,
                sequence_number: None,
                commit_timestamp: 1_000,
                commit_number: None,
                commit_user: None,
                changed_fields: Vec::new(),
                nulled_fields: Vec::new(),
                diff_fields: Vec::new(),
            },
            fields: fields.as_object().cloned().unwrap_or_default(),
            changed_fields: Vec::new(),
            nulled_fields: Vec::new(),
            diff_fields: Vec::new(),
        }
    }

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn one(event: &ChangeEvent) -> RecordChange {
        let mut out = changes_from_event(event, &columns()).unwrap();
        assert!(!out.overflow);
        assert_eq!(out.changes.len(), 1);
        out.changes.remove(0)
    }

    #[test]
    fn create_sets_every_carried_column_including_nulls() {
        let change = one(&event(
            ChangeType::Create,
            &["001A"],
            json!({"Name": "Acme", "Phone": null, "LastViewed__c": "x", "BillingAddress": null}),
        ));
        assert_eq!(change.op, ChangeOp::Upsert);
        assert_eq!(
            change.set_columns,
            set(&["BillingAddress", "Id", "Name", "Phone"])
        );
        assert_eq!(change.values["Id"], "001A");
        assert_eq!(change.values["Phone"], Value::Null);
        assert!(!change.values.contains_key("LastViewed__c"));
        assert_eq!(change.commit_timestamp, 1_000);
    }

    #[test]
    fn create_with_a_compound_value_is_refetched() {
        let change = one(&event(
            ChangeType::Undelete,
            &["001A"],
            json!({"Name": "Acme", "BillingAddress": {"City": "Paris"}}),
        ));
        assert_eq!(change.op, ChangeOp::Refetch);
        assert!(change.values.is_empty() && change.set_columns.is_empty());
    }

    #[test]
    fn update_sets_changed_and_nulled_fields_only() {
        let mut e = event(
            ChangeType::Update,
            &["001A"],
            json!({"Name": "New", "Phone": null, "Industry": null}),
        );
        e.changed_fields = names(&["Name", "LastModifiedDate"]);
        e.nulled_fields = names(&["Phone"]);
        let change = one(&e);
        assert_eq!(change.op, ChangeOp::Upsert);
        assert_eq!(change.set_columns, set(&["Id", "Name", "Phone"]));
        assert_eq!(change.values["Name"], "New");
        assert_eq!(change.values["Phone"], Value::Null);
        assert!(!change.values.contains_key("Industry"));
    }

    #[test]
    fn update_without_bitmaps_sets_non_null_fields() {
        let change = one(&event(
            ChangeType::Update,
            &["001A"],
            json!({"Name": "New", "Phone": null}),
        ));
        assert_eq!(change.set_columns, set(&["Id", "Name"]));
    }

    #[test]
    fn update_without_bitmaps_and_a_compound_value_is_refetched() {
        let change = one(&event(
            ChangeType::Update,
            &["001A"],
            json!({"BillingAddress": {"City": "Paris"}}),
        ));
        assert_eq!(change.op, ChangeOp::Refetch);
    }

    #[test]
    fn update_of_a_compound_part_is_refetched() {
        let mut e = event(ChangeType::Update, &["001A"], json!({}));
        e.changed_fields = names(&["BillingAddress.City"]);
        assert_eq!(one(&e).op, ChangeOp::Refetch);

        let mut e = event(ChangeType::Update, &["001A"], json!({}));
        e.nulled_fields = names(&["BillingAddress.Street"]);
        assert_eq!(one(&e).op, ChangeOp::Refetch);
    }

    #[test]
    fn update_with_an_object_value_for_a_changed_field_is_refetched() {
        let mut e = event(
            ChangeType::Update,
            &["001A"],
            json!({"BillingAddress": {"City": "Paris"}}),
        );
        e.changed_fields = names(&["BillingAddress"]);
        assert_eq!(one(&e).op, ChangeOp::Refetch);
    }

    #[test]
    fn compound_parts_outside_the_table_are_ignored() {
        let mut e = event(ChangeType::Update, &["001A"], json!({"Name": "N"}));
        e.changed_fields = names(&["Name", "MailingAddress.City"]);
        let change = one(&e);
        assert_eq!(change.op, ChangeOp::Upsert);
        assert_eq!(change.set_columns, set(&["Id", "Name"]));
    }

    #[test]
    fn diffed_long_text_is_refetched() {
        let mut e = event(
            ChangeType::Update,
            &["001A"],
            json!({"Description": "@@ -1 +1 @@"}),
        );
        e.diff_fields = names(&["Description"]);
        assert_eq!(one(&e).op, ChangeOp::Refetch);

        // A diff on a column the table does not have changes nothing.
        let mut e = event(ChangeType::Update, &["001A"], json!({"Name": "N"}));
        e.changed_fields = names(&["Name"]);
        e.diff_fields = names(&["Notes__c"]);
        assert_eq!(one(&e).op, ChangeOp::Upsert);
    }

    #[test]
    fn deletes_and_gaps_map_to_their_ops() {
        for (kind, op) in [
            (ChangeType::Delete, ChangeOp::Delete),
            (ChangeType::GapDelete, ChangeOp::Delete),
            (ChangeType::GapCreate, ChangeOp::Refetch),
            (ChangeType::GapUpdate, ChangeOp::Refetch),
            (ChangeType::GapUndelete, ChangeOp::Refetch),
        ] {
            let change = one(&event(kind, &["001A"], json!({"Name": "ignored"})));
            assert_eq!(change.op, op, "{kind:?}");
            assert!(change.values.is_empty());
        }
    }

    #[test]
    fn overflow_is_flagged_without_changes() {
        let out = changes_from_event(&event(ChangeType::GapOverflow, &[], json!({})), &columns())
            .unwrap();
        assert!(out.overflow);
        assert_eq!(out.changes, Vec::new());
    }

    #[test]
    fn event_without_records_is_an_error() {
        let err =
            changes_from_event(&event(ChangeType::Update, &[], json!({})), &columns()).unwrap_err();
        assert!(err.to_string().contains("names no record"), "{err}");
    }

    #[test]
    fn multi_record_event_fans_out_with_each_id() {
        let mut e = event(
            ChangeType::Update,
            &["001A", "001B"],
            json!({"Industry": "Tech"}),
        );
        e.changed_fields = names(&["Industry"]);
        let out = changes_from_event(&e, &columns()).unwrap();
        let ids: Vec<_> = out.changes.iter().map(|c| c.values["Id"].clone()).collect();
        assert_eq!(ids, [json!("001A"), json!("001B")]);
        assert!(out.changes.iter().all(|c| c.values["Industry"] == "Tech"));
    }

    fn upsert(id: &str, ts: i64, values: Value) -> RecordChange {
        let values = values.as_object().cloned().unwrap_or_default();
        RecordChange {
            record_id: id.to_owned(),
            op: ChangeOp::Upsert,
            set_columns: values.keys().cloned().collect(),
            values,
            commit_timestamp: ts,
        }
    }

    fn bare(id: &str, ts: i64, op: ChangeOp) -> RecordChange {
        RecordChange {
            record_id: id.to_owned(),
            op,
            values: Map::new(),
            set_columns: BTreeSet::new(),
            commit_timestamp: ts,
        }
    }

    #[test]
    fn compact_merges_upserts_and_keeps_first_seen_order() {
        let out = compact(vec![
            upsert("B", 1, json!({"Name": "b"})),
            upsert("A", 2, json!({"Name": "a1", "Phone": "1"})),
            upsert("A", 3, json!({"Name": "a2"})),
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].record_id, "B");
        let a = &out[1];
        assert_eq!(a.values["Name"], "a2");
        assert_eq!(a.values["Phone"], "1");
        assert_eq!(a.set_columns, set(&["Name", "Phone"]));
        assert_eq!(a.commit_timestamp, 3);
    }

    #[test]
    fn compact_fold_rules() {
        // Delete wins.
        let out = compact(vec![
            upsert("A", 1, json!({"Name": "a"})),
            bare("A", 2, ChangeOp::Delete),
        ]);
        assert_eq!(out[0].op, ChangeOp::Delete);
        // Upsert after delete replaces it.
        let out = compact(vec![
            bare("A", 1, ChangeOp::Delete),
            upsert("A", 2, json!({"Name": "a"})),
        ]);
        assert_eq!(out[0].op, ChangeOp::Upsert);
        assert_eq!(out[0].values["Name"], "a");
        // Refetch absorbs earlier upserts and later ones add nothing.
        let out = compact(vec![
            upsert("A", 1, json!({"Name": "a"})),
            bare("A", 2, ChangeOp::Refetch),
            upsert("A", 5, json!({"Name": "b"})),
        ]);
        assert_eq!(out[0].op, ChangeOp::Refetch);
        assert!(out[0].values.is_empty());
        assert_eq!(out[0].commit_timestamp, 5);
        // Delete after refetch still deletes.
        let out = compact(vec![
            bare("A", 1, ChangeOp::Refetch),
            bare("A", 2, ChangeOp::Delete),
        ]);
        assert_eq!(out[0].op, ChangeOp::Delete);
        // Refetch after delete reads the record again.
        let out = compact(vec![
            bare("A", 1, ChangeOp::Delete),
            bare("A", 2, ChangeOp::Refetch),
        ]);
        assert_eq!(out[0].op, ChangeOp::Refetch);
        assert_eq!(compact(Vec::new()), Vec::new());
    }
}
