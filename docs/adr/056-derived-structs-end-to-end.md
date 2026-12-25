# ADR-056: Save, check and follow structs that derive `SObject`

**Status:** Accepted
**Date:** 2026-12-24
**Deciders:** Mark

## Context

`#[derive(SObject)]` knows a struct's fields, but stopped at queries and request bodies
([ADR-053](053-force-macros-crate.md), [ADR-054](054-sobject-writes-and-children.md)). To
write records you still chose an API, split them into requests, matched results to records and
retried locked rows by hand. `SmartIngest` serialized a derived struct with plain serde, so
read-only fields and parents went into the CSV, and it returned only an error if a later job
failed, without the jobs that had finished.

## Decision

Five features use what the derive knows:

- **`client.save(&records)`** (`bulk`) updates records that have an `Id` and creates the
  others, or matches by an external ID with `upsert_by`. Up to 2,000 records go through sObject
  Collections, more through Bulk API 2.0.
- **`#[force(lookup = "Account.Erp_Id__c")]`** links a parent by its external ID. It is
  written and not selected.
- **`client.insert_nested(&records)`** (`composite`) creates records with their
  `#[force(children)]` through the sObject Tree API.
- **`client.check::<T>()`** (`rest`) compares a struct with describe.
- **`pubsub.changes::<T>(replay)`** (`force-pubsub`) returns each changed record as a `T`.

The rules behind them:

- **One sender and one outcome.** `save` and load plans ([ADR-055](055-bulk-load-plans.md))
  share the Bulk job code and `RowOutcome`. `RowOutcome::Failed` holds an `ApiError`, so code
  can match on `error_code`.
- **`None` means "leave it alone"**, in every path. `clear_when_null` names the exceptions.
- **Only `UNABLE_TO_LOCK_ROW` is retried**, because Salesforce saved nothing of that row. A row
  whose result is not known is `Unknown` and is never sent again: that could create it twice.
- **After a request or job that does not complete, nothing more is sent.** The report still
  covers every record.
- **Two records with one key are refused.** They have no safe order.
- **Bulk results match rows by key, or by the whole row for new records.** Salesforce does not
  keep the order. Equal rows can swap results, which changes nothing.
- **Nested inserts resend without the refused records.** A tree request is all or nothing, so
  one bad record would stop up to 199 good ones.
- **Nested inserts turn lookups into record IDs first.** The tree API refuses a parent named by
  external ID. A describe gives the ID field, and a query gives the IDs.
- **Changes read the record again.** An event carries only the changed fields, no parents or
  formulas, and dates as numbers, so it cannot fill a `T`. Changes that arrive together share
  one query.
- **`changed(field)` is `true` when the event cannot say**, for example for a formula. A
  caller does extra work and misses nothing.
- **`SmartIngest` errors keep the finished jobs** (`ForceError::SmartIngest`), and
  `execute_records` gives derived structs a fixed set of writable columns.

## Consequences

- `changes` delivers at least once, and `record` can be newer than its change. Reading records
  uses API calls: one query for up to 100 records, plus one for each further page.
- `save` holds all records in memory. For a stream, use `SmartIngest::execute_records`.
- `insert_nested` cannot create a record with more than 200 records, 5 levels or 5 types in all.
  It reports such a record as not processed.
- `check` sees what the user sees. A field that field-level security hides looks missing.
- `check` knows a field's Rust type by its name. It does not judge other types, or a field with
  `deserialize_with`.
- The derive writes more metadata, so `SObject` has new methods. All have defaults.

## Verification

Tests run each feature against a mock org: exact bodies and CSV, 200-record requests, results in
another order, equal rows, locked rows, lost connections and retried reads. A property test
compares `save` with the expected outcome of each record for both APIs. There is no Verus proof.
The rules for Collections, Bulk results and change events come from Salesforce's documentation.
Nothing here has run against a live org.
