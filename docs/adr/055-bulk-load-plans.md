# ADR-055: Load plans in the `bulk` feature

**Status:** Accepted
**Date:** 2026-12-24
**Deciders:** Mark

## Context

A Bulk load is blind. You learn what it changed after it ran, only as counts, and there is
no way back. The usual safe path is by hand: export the records, diff them in a spreadsheet,
upload the difference, and keep the export in case. `force` already has the parts: describe,
Bulk queries and Bulk ingest.

## Decision

`client.bulk().load_plan(object, key)` checks rows against describe, compares them with the
org and returns a `LoadPlan`. `Display` shows it, `apply` sends it, and
`undo_load(&report.undo_log())` reverses it.

- **It is part of `bulk`.** It needs no new dependency. Arrow or Polars would add a large
  one, and the diff is a map lookup.
- **Blank means "leave it alone".** Bulk API 2.0 ignores an empty cell and clears a field for
  `#N/A`. A `None` that clears a field by accident loses data, so only fields named in
  `clear_when_null` are cleared. That includes new records, where the field may have a
  default. The literal text `#N/A` is refused.
- **Values are compared as their field type.** `1.50` equals `1.5`, a 15-character ID equals
  its 18-character form, and `2026-01-01T01:00:00+01:00` equals `2026-01-01T00:00:00Z`.
- **Limits apply to values that are sent.** A record can hold a value that Salesforce no longer
  accepts, such as a retired picklist entry. A row that repeats it is still valid.
- **Creates use `insert`, not `upsert`.** If someone creates the same key between the plan and
  `apply`, the row fails if the key field is unique. An upsert would overwrite a record that
  the plan did not show.
- **Updates go by record ID and hold only fields that differ.** One CSV serves all rows; a
  cell that a row does not change stays empty.
- **A plan is all or nothing by default.** One invalid row, or more changes than
  `max_creates` / `max_updates`, and `apply` sends nothing. `skip_invalid` loads the rest.
- **Results match rows by key.** Salesforce does not promise the order of results. Keys are
  unique in a plan, so the match is exact.
- **A lost connection is `Unknown`, not `Failed`.** After a job that does not complete, later
  jobs are not sent, and the report keeps the results of the finished ones.
- **Undo compares first.** It restores or deletes a record only if the loaded fields still
  hold what the load wrote. `UndoLog` is serde data, so it can be saved.

## Consequences

- Loading the same rows twice sends nothing the second time.
- A plan cannot predict validation rules, triggers, flows or duplicate rules. Their errors
  arrive per row in the report.
- The org can change between the plan and `apply`. A record edited in that time is
  overwritten in the planned fields.
- Undo does not reverse automation, and does not notice edits to fields that were not loaded.
- Reading the org costs one Bulk query job for each ~80,000 characters of keys.
- All rows are in memory. For loads that do not fit, use `SmartIngest`.
- A field that Salesforce rewrites on save, such as rich text or a value rounded by a trigger,
  shows as changed each time.

## Verification

`crates/force/src/api/bulk/load_plan/tests.rs` runs plans, loads and undoes against a wiremock
org that keeps records in memory: exact CSV sent, repeat loads, undo back to the first state,
conflicts, refused rows, failed jobs and lost connections. `cell.rs` has property tests for
number forms. The `#N/A` and result-order rules come from Salesforce's documentation, not from
a live org.
