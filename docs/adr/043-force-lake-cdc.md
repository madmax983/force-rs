# ADR-043: force-lake CDC ingestion with a change table and Athena MERGE

**Status:** Accepted
**Date:** 2026-12-07
**Deciders:** Mark

## Context

[ADR-030](030-force-lake-crate.md) shipped `force-lake` as a snapshot sink and left
two follow-ups: Change Data Capture ingestion through `force-pubsub`, and row-level
upsert through Athena `MERGE`. They are one feature. A change stream needs updates
and deletes on existing rows, and iceberg-rust 0.9 cannot write row-level deletes.

Three facts about change events on the Pub/Sub API shape the design:

- `changedFields`, `nulledFields` and `diffFields` are bitmaps over the event's Avro
  schema field order, not names. Without decoding them, an update that sets a field
  to null looks like "unchanged" (the problem [ADR-037](037-cdc-sparse-change-events.md)
  worked around in `force-sync`).
- Compound fields (`BillingAddress`, Contact `Name`) arrive as nested records whose
  parts do not match the REST shape the snapshot stores. Long text can arrive as a
  diff. Gap events carry no values at all.
- One event can name several records. `GAP_OVERFLOW` names none.

## Decision

### Bitmap decoding lives in `force-pubsub`

`force_pubsub::cdc` parses `ChangeEventHeader` (`ChangeType` includes the `GAP_*`
types) and decodes the bitmaps into `Field` / `Compound.Nested` names:
`ChangeEvent::decode(&schema, payload)`. The first entry (`0x…`) is a bitmap over the
top-level fields, bit `i` of the number meaning field `i`; `{pos}-0x…` entries cover
the nested fields of the compound field at `pos`, following named type references.
This matches Salesforce's reference decoder (`ChangeEventHeaderUtility.py`).
`PubSubHandler::event_schema` returns the cached schema for an event's `schema_id`.
`force-sync` can reuse both for its own follow-up.

### Change table plus MERGE

`force_lake::cdc::CdcSink` (feature `cdc`), per batch:

1. **Fold.** Each event becomes one change per record. Create/undelete sets the
   fields it carries; update sets its decoded changed and nulled fields. A compound
   value, a compound part, a diffed column or a `GAP_CREATE/UPDATE/UNDELETE` becomes
   a *refetch*; `DELETE`/`GAP_DELETE` a delete; `GAP_OVERFLOW` is counted and
   reported. Changes fold to one per record (delete wins; refetch absorbs; upserts
   merge their columns).
2. **Refetch.** The sink queries `SELECT <columns> FROM <object> WHERE Id IN (…)` in
   chunks of 200. A record found becomes an upsert of every column; a missing record
   a delete.
3. **Commit.** One row per record goes to `{Object}_changes`: the object's columns
   (all optional) plus `_sf_batch`, `_sf_op` (`U`/`D`), `_sf_fields` (`,A,B,`) and
   `_sf_commit_ts`. The Iceberg commit carries `force-lake.cdc.batch` and
   `force-lake.cdc.replay-id` in its snapshot summary and as table properties, so
   data and checkpoint commit atomically. The checkpoint is read from the table
   properties: S3 Tables compaction commits snapshots without the summary, and table
   properties survive it. `LakeCatalog` gained `snapshot_properties` and
   `SnapshotData` gained `properties` for this. An idle stream commits a keepalive's
   replay ID as the checkpoint before the first change and then once an hour
   (`CdcConfig::keepalive_checkpoint`), so the stored replay ID stays inside the
   72-hour retention window.
4. **Merge.** A `MergeRunner` runs:

```sql
MERGE INTO base t USING (SELECT * FROM changes WHERE _sf_batch = N) s ON t.Id = s.Id
WHEN MATCHED AND s._sf_op = 'D' THEN DELETE
WHEN MATCHED THEN UPDATE SET c = CASE WHEN strpos(s._sf_fields, ',c,') > 0 THEN s.c ELSE t.c END, …
WHEN NOT MATCHED AND s._sf_op = 'U' THEN INSERT (…) VALUES (…)
```

`AthenaMergeRunner` runs it on Athena against `s3tablescatalog/<bucket>` with the
namespace as database, polling `GetQueryExecution` and stopping the query on timeout.

```mermaid
sequenceDiagram
    participant PS as Pub/Sub
    participant Sink as CdcSink
    participant SF as Salesforce REST
    participant Cat as S3 Tables
    participant Ath as Athena

    Sink->>Cat: snapshot_properties(Account_changes)
    Sink->>Ath: MERGE last batch again (idempotent)
    Sink->>PS: subscribe(/data/AccountChangeEvent, checkpoint)
    loop each batch
        PS-->>Sink: events
        Sink->>SF: refetch gap / compound records
        Sink->>Cat: append rows + {batch, replay-id}
        Sink->>Ath: MERGE batch N
    end
```

### Delivery guarantee

A batch is committed before it is merged, and the next batch starts only after the
merge succeeds. So every batch but the last is merged, and the last may not be.
`CdcSink::open` merges the last batch again. That is safe because a batch `MERGE`
is idempotent: it sets values and deletes rows, with no increments. A failure before
the commit leaves the old checkpoint, and the events are read again. The snapshot
and the stream may overlap: replaying a suffix of the change log that covers
everything after the snapshot converges to the same rows.

## Alternatives considered

- **Equality deletes from Rust.** Not available in iceberg-rust 0.9 (ADR-030).
- **MERGE straight from the stream without a change table.** Athena reads its
  source from a table; inlining rows as `VALUES` hits the query-size limit and loses
  the replayable record of what each batch did.
- **Store the checkpoint in a separate store.** Two writes that can disagree. Table
  properties commit with the data.
- **Decode bitmaps inside `force-lake`.** The decoder is about the Pub/Sub event
  format, not the lake, and `force-sync` needs it too.
- **Map compound parts to flat columns** (`BillingAddress.City` → `BillingCity`). The
  compound column itself stores the REST shape, and Contact `Name` (full name) is
  not in the event. A refetch is one query per 200 records and is always right.

## Consequences

- Snapshot tables stay current with row-level updates and deletes.
- New optional dependencies behind `cdc`: `force-pubsub` and `aws-sdk-athena`.
  Users of the snapshot sink pay nothing.
- Breaking for `LakeCatalog` implementors (new `snapshot_properties`) and for code
  that builds `SnapshotData` or `MockCatalogLog` with struct literals. `PubSubError`
  gained `ChangeEvent`.
- Formula fields are not in change events. They are null after a create and stale
  after an update until the next snapshot or refetch.
- A `GAP_OVERFLOW` event needs a new snapshot; the sink reports it but cannot repair it.
- A checkpoint older than the 72-hour retention window cannot resume.

## Validation

- `force_pubsub::cdc` unit tests cover the bitmap format, including the Salesforce
  doc example `0x650004E0`, nested entries, named references and bad input.
- `force_lake::cdc` tests run the sink against a wiremock org, a mock catalog and a
  mock merge runner: folding, refetch with paging, overflow, lost commit, lost merge
  re-run on open, batching by size, window, keepalive and stream end.
- `AthenaMergeRunner` is tested against a wiremock Athena endpoint (success, failure
  reason, timeout with stop, service errors).
- `S3TablesCatalog` commits a snapshot with summary properties and reads them back
  through iceberg-rust's in-memory catalog.
