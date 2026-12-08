# ADR-050: sObject Tree API in the `composite` feature

**Status:** Accepted
**Date:** 2026-12-08
**Deciders:** Mark

## Context

`force` had Composite Batch and Composite Graph but no sObject Tree
(`POST /composite/tree/{sObject}`). Tree is the simplest way to insert a parent and its
children atomically: no `@{ref.id}` wiring, the parent id flows to children through the
child relationship. Salesforce limits: 200 records across all trees, 5 levels deep (root
included), 5 sObject types, root records of the URL's type, unique reference ids made of
letters, digits and underscores (starting with a letter or digit). One failing record
fails the whole request with HTTP 400 and a body listing the failing reference ids.

## Decision

- Ship it under the existing `composite` feature, as `client.composite().tree(sobject)`.
  It is a Composite resource, needs no new dependency, and a separate flag would only
  add docs and CI surface. (`composite_graph` stays separate for history, not as the
  pattern.)
- `SObjectTree` is a typed record builder: `new(type, reference_id)`, `field`,
  `fields(&impl Serialize)`, `child(relationship, tree)`, `children(..)`. It serializes
  to the wire shape (`attributes.type`, `attributes.referenceId`, fields,
  `Relationship: { records: [...] }`) by hand, so a field cannot shadow `attributes` or a
  relationship.
- `TreeRequest::validate` checks every limit above before any I/O, and `execute` calls
  it. A bad tree costs no API call and gets a precise `ForceError::InvalidInput`.
- `execute` returns `TreeResponse` for both per-record outcomes: 201 (ids) and 400 with
  a `{hasErrors, results}` body (per-reference-id `ApiError`s). Any other failure, a 400
  without that shape included, is a normal HTTP error. This mirrors Batch's `has_errors`.
- `TreeResponse::id(ref)`, `errors()` and `into_ids()` map results back by reference id.
  `into_ids` turns a failed tree into `ForceError::Api`, message prefixed with the
  reference id. Record ids are `SalesforceId`.

## Consequences

- No new feature flag, no breaking change. `ForceError` is unchanged.
- Callers who want `?` semantics write `.execute().await?.into_ids()?`; callers who want
  every failing record read `errors()`.
- Client-side limits can drift from Salesforce's. They are `pub const`s
  (`MAX_TREE_RECORDS`, `MAX_TREE_DEPTH`, `MAX_TREE_TYPES`) and one place to change.
- XML request bodies are not supported. JSON only.

## Verification

`crates/force/src/api/composite/tree.rs` unit tests: wire-shape serialization, relationship
grouping, struct fields, reference-id rules, limits at and over each boundary (200
records, 5 levels, 5 types), root-type mismatch, duplicate reference ids, field/
relationship collisions; wiremock tests for 201 id mapping, 400 tree errors, 400 request
errors, other statuses, and that an invalid tree is never sent.
