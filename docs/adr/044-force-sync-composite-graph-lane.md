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

Only a Postgres upsert references parents. A delete writes no fields. A Salesforce
upsert names its parents by Salesforce ID: prepare rewrites each declared field to the
parent's external ID (from the record map or a sync link) before the planner compares
it with the stored state, so a CDC echo of a graph child is no conflict. A parent the
map does not know keeps its Salesforce ID, and resolving it later as a parent finds it
by that ID. For each declared field, prepare reads
the value from the incoming payload and from the current state (the merge may keep
either) and resolves the parent:

| Parent state | Result |
|--------------|--------|
| Link with a Salesforce ID | `Linked`: the ID goes on the wire |
| Tombstoned link, latest Postgres change is a delete, object not synced, no external ID field, merge conflict | `Unresolved`: the child task fails with the reason |
| No Salesforce ID, latest Postgres journal row is an upsert | `Pending`: write the parent in the same graph, with every Postgres change after the link's cursor folded onto its state |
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
It also records every Postgres journal row it folded in `sync_graph_folded` (migration
6). A Postgres task whose journal row is recorded there is a no-op. So the parent's own
tasks for the changes the graph folded make no call, and an older delete among them
cannot remove the parent the graph just wrote. The skip does not compare against the
link's cursor: an ordinary apply of a later change, or a Salesforce projection, moves
that cursor without applying the rows before it, and those rows must still run.

A task reads its record again once no claim blocks it. A graph that finalized after the
first read has written the record by then, and while the task is leased no new graph
can claim it, so the plan sees the graph's state.

### Claims keep parent applies out of the way

The child holds only its own record's concurrency key, so without more a parent's own
task could apply a newer change between the graph's prepare and finalize and then be
overwritten by the graph's older payload. `sync_graph_claim` (migration 5) closes that:

- A child with pending parents claims them, then reads them again. The claim fails,
  and the child defers for five seconds, while any apply task of a parent is leased.
- A task whose record another leased task has claimed defers the same way
  (`ApplyPlan::Defer`, a retry with no Salesforce call).
- Claiming and the claim check both take an advisory lock on the record key (exclusive
  to claim, shared to check). A task leased while a claim is being written waits for
  that commit and then defers. A task that checked first is already leased, so the
  claim fails.
- Finalize releases the claimer's claims. A claim whose task is no longer leased holds
  nothing, so a crashed claimer blocks no one.

The claim locks the parent's open tasks for its check, so a lease cannot start between
the check and the commit.

In durable mode a deferred plan waits on a durable timer (5 seconds) and prepares again
inside the same run, up to 120 times. Past that, finalize returns the task to `ready`
and the run fails, because the workflow reuse policy starts a fresh run only after a
failed one.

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
- Prepare reads up to two links, the pending journal rows and a record state per
  parent field, and a claim check per task.
- A parent's own task and a graph child defer each other while one runs. Neither
  waits on the other to finish anything else, so they cannot deadlock.

## Verification

- `src/apply/steps.rs` unit tests: linked, pending, unresolved, null and non-string
  references; one node per parent; graph shape; outcomes for success, child failure,
  parent failure, halted nodes, lock and 5xx retries; serde compatibility.
- `tests/composite_graph_apply.rs` (Postgres + wiremock): child before parent writes one
  graph and both links, and the parent task is then a no-op; a linked parent goes
  through REST with its ID; a rolled-back graph fails the child with the node error; an
  unknown parent fails without a call; a graph folds every pending parent change; a
  Salesforce echo keeps the parent's external ID; a stored Salesforce parent ID
  resolves through the record map; a child defers while its parent applies; a parent
  defers while a graph claims it.
- `force` unit tests for `Graph::upsert`.
