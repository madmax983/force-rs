# ADR-044: force-sync Composite Graph apply lane for parent references

**Status:** Accepted
**Date:** 2026-12-07
**Deciders:** Mark

## Context

`force-sync` keys every record by `(tenant, object_name, external_id)`. A Postgres
change to a child, such as an `OpportunityLineItem`, names its parent by that same
external ID. Salesforce wants the parent's Salesforce ID in `OpportunityId`, and the
parent may not have one yet: it can be in the same capture batch, or its own task can
be behind the child's.

The planner already had `ApplyLane::CompositeGraph` for "dependent records", but
nothing set `has_dependencies`, and `plan_apply` failed the lane as unsupported. The
`docs/vantage/force-sync-engine.md` spec tracked the gap; this ADR replaces it.
`force` exposed Composite Graph (`composite_graph`) but had no upsert-by-external-ID
node, so a graph could not upsert a parent and hand its ID to a child.

## Decision

### Configuration

`ObjectSync::parent(field, parent_object)` declares a lookup whose Postgres value is
the parent's sync external ID. The parent object must also be synced with an external
ID field. One field maps to one parent object; declaring it again replaces it.

### Prepare resolves each parent

Only a Postgres upsert references parents. A Salesforce change already carries
Salesforce IDs, and a delete writes no fields. For each declared field, prepare reads
the value from the incoming payload and from the current state (the merge may keep
either) and resolves the parent:

| Parent state | Result |
|--------------|--------|
| Link with a Salesforce ID | `Linked`: the ID goes on the wire |
| Tombstoned link, latest Postgres change is a delete, object not synced, no external ID field, merge conflict | `Unresolved`: the child task fails with the reason |
| No Salesforce ID, latest Postgres journal row is an upsert | `Pending`: write the parent in the same graph |
| No Salesforce ID and no Postgres change | `Unresolved` |

`has_dependencies` is true when any parent is pending, so the planner picks
`CompositeGraph`. `plan_apply` decides from the merged payload: a pending parent makes
a `RemoteCall::GraphUpsert` whatever lane the planner chose, and linked parents go into
the `references` map of a REST or bulk upsert.

### The stored state keeps external IDs

`references` overwrites the field only in the wire payload. `sync_record_state` keeps
the external ID, so the next identical Postgres change still plans as a no-op.

### The graph

One graph (`force_sync`): an upsert-by-external-ID node per pending parent
(`parent0`, `parent1`, ...), then the child node with each parent field set to
`@{parentN.id}`. Two fields that name the same parent share one node.
`force::api::composite::Graph::upsert` adds the `PATCH sobjects/{type}/{field}/{value}`
node with a percent-encoded value.

A graph is atomic. On failure, the outcome names each failed node as
`Object external-id: CODE: message` and skips nodes that only report
`PROCESSING_HALTED`. It is a retry when every failure is transient (HTTP 429 or 5xx,
`UNABLE_TO_LOCK_ROW`, `REQUEST_LIMIT_EXCEEDED`, `SERVER_UNAVAILABLE`), and a rejection
otherwise. A parent failure fails the child too, with the parent named. The parent's
own task is untouched and applies on its own.

### Finalize writes every link

On success, finalize writes the child's link and state, then each parent's link (new
Salesforce ID, the parent journal row's cursor and payload hash) and its merged state.
When the parent's own task runs later, its payload matches the stored state, so it is a
no-op and makes no call.

### Two levels only

A pending parent's own parent references must already be linked. A grandparent with no
Salesforce ID fails the child with a reason that says so. Deeper graphs stay out of
scope, as the original spec said.

### Durable mode

`RemoteCall::GraphUpsert` and the new `references` and `parent_salesforce_ids` fields
serialize with defaults, so activity results recorded before this change still read.
The durable workflow runs the same prepare, execute and finalize.

## Consequences

- A child no longer has to wait for its parent's task. Child-then-parent order costs
  one graph call and no call for the parent task.
- An unresolvable parent fails the child at once instead of sending a bad ID to
  Salesforce. It is not retried: fix the data and re-enqueue.
- Migration 4 adds `sync_journal_key_idx` on `(tenant, object_name, external_id,
  journal_id desc)` for the parent lookup. It also serves the planner's
  current-payload fallback.
- Prepare reads up to two links, a journal row and a record state per parent field.

## Verification

- `src/apply/steps.rs` unit tests: linked, pending, unresolved, null and non-string
  references; one node per parent; graph shape; outcomes for success, child failure,
  parent failure, halted nodes, lock and 5xx retries; serde compatibility.
- `tests/composite_graph_apply.rs` (Postgres + wiremock): child before parent writes one
  graph and both links, and the parent task is then a no-op; a linked parent goes
  through REST with its ID; a rolled-back graph fails the child with the node error; an
  unknown parent fails without a call.
- `force` unit tests for `Graph::upsert`.
