# Architecture Decision Records (ADRs)

Each ADR records one design decision for force-rs: the problem, the options, the choice and why, and the consequences.

## Format

Title (number and name), **Status**, **Date**, **Deciders**, **Context**, **Decision Drivers**, **Considered Options**, **Decision Outcome**, **Consequences**, **Validation**, **Related Decisions**, **References**.

## Index

| ADR | Title | Status | Date |
|-----|-------|--------|------|
| [001](001-workspace-structure.md) | Workspace Structure and Module Organization | Accepted | 2026-02-07 |
| [002](002-authentication-strategy.md) | Authentication Strategy and Trait Design | Accepted | 2026-02-07 |
| [003](003-error-handling.md) | Error Handling Strategy with thiserror | Accepted | 2026-02-07 |
| [004](004-feature-gates.md) | Feature Flag Strategy for API Surfaces | Accepted | 2026-02-07 |
| [005](005-compile-time-auth-safety.md) | Compile-Time Auth Safety with Phantom Types | Accepted | 2026-02-07 |
| [006](006-handler-pattern.md) | Handler Pattern for API Operations | Accepted | 2026-02-07 |
| [007](007-rest-api-design.md) | REST API Design Decisions | Accepted | 2026-02-07 |
| [008](008-bulk-api-design.md) | Bulk API 2.0 Design Decisions | Accepted | 2026-02-08 |
| [009](009-decouple-storage-from-core.md) | Decouple Storage from Core | Superseded | 2026-02-17 |
| [010](010-internal-shared-state.md) | Internal Shared State Pattern | Accepted | 2026-02-17 |
| [011](011-remove-pub-sub-support.md) | Remove Pub/Sub Support | Accepted | 2024-05-22 |
| [012](012-http-layer-refactoring.md) | HTTP Layer Refactoring & Observability | Accepted | 2026-02-17 |
| [013](013-rename-inner-to-session.md) | Rename Inner to Session | Accepted | 2026-02-18 |
| [014](014-query-plan-support.md) | Query Plan Support | Accepted | 2026-02-18 |
| [015](015-merge-storage-into-auth.md) | Merge Storage Logic into Auth | Accepted | 2026-02-18 |
| [016](016-isolate-auth-types.md) | Isolate Auth Types | Accepted | 2026-03-02 |
| [017](017-decomposed-rest-api.md) | Decomposed REST API Module | Accepted | 2026-03-05 |
| [018](018-force-pubsub-crate.md) | Implement Pub/Sub as a Separate Workspace Crate | Accepted | 2026-03-17 |
| [019](019-tooling-api-design.md) | RestOperation Trait and Tooling API Design | Accepted | 2026-03-19 |
| [020](020-ui-api-design.md) | UI API Design | Accepted | 2026-03-20 |
| [021](021-graphql-api-design.md) | GraphQL API Design | Accepted | 2026-03-20 |
| [022](022-data-cloud-api-design.md) | Data Cloud API Design | Accepted | 2026-03-21 |
| [023](023-apex-rest-cpq-design.md) | Apex REST and CPQ API Design | Accepted | 2026-03-21 |
| [024](024-consent-portability-api-design.md) | Consent & Portability API Design | Accepted | 2026-03-21 |
| [025](025-username-password-auth.md) | Username-Password Authentication Flow | Accepted | 2026-03-22 |
| [026](026-force-sync-crate.md) | Create `force-sync` as a Postgres-First Sync Engine | Accepted | 2026-03-25 |
| [027](027-authorization-code-pkce-auth.md) | OAuth 2.0 Authorization Code Flow with PKCE | Accepted | 2026-07-13 |
| [028](028-agentforce-api-design.md) | Agentforce API Design (Models + Agent) | Accepted | 2026-07-12 |
| [029](029-account-engagement-api-design.md) | Account Engagement (Pardot) API v5 Design | Accepted | 2026-07-13 |
| [030](030-force-lake-crate.md) | Create `force-lake` as a Salesforce → Iceberg Snapshot Sink | Accepted | 2026-07-13 |
| [031](031-reports-dashboards-api-design.md) | Reports & Dashboards (Analytics) API Design | Accepted | 2026-07-13 |
| [032](032-soap-api-design.md) | SOAP API Design | Accepted | 2026-07-13 |
| [033](033-live-contract-test-harness.md) | Tiered, Env-Gated Live-Contract Test Harness | Accepted | 2026-07-13 |
| [034](034-marketing-cloud-engagement-crate.md) | Create `force-marketingcloud` as a Standalone Engagement Crate | Accepted | 2026-07-12 |
| [035](035-winter-27-v68-adoption.md) | Winter '27 (API v68.0) Adoption | Accepted | 2026-10-28 |
| [036](036-durable-sync-on-autumn-harvest.md) | Durable force-sync on autumn-harvest | Accepted | 2026-10-30 |
| [037](037-cdc-sparse-change-events.md) | Sparse Salesforce change events in force-sync capture | Accepted | 2026-10-31 |
| [038](038-jiff-date-time.md) | jiff for date and time, replacing chrono | Accepted | 2026-11-30 |
| [039](039-data-cloud-query-connect.md) | Data Cloud Query Connect (`ssot/query-sql`) | Accepted | 2026-12-06 |
| [040](040-saml-bearer-flow.md) | SAML bearer assertion flow | Accepted | 2026-12-06 |
| [041](041-metadata-api-design.md) | Metadata API Design | Accepted | 2026-12-06 |
| [042](042-dpop-support.md) | DPoP (RFC 9449) proof-of-possession support | Accepted | 2026-12-06 |
| [043](043-force-lake-cdc.md) | force-lake CDC ingestion with a change table and Athena MERGE | Accepted | 2026-12-07 |
| [044](044-force-sync-composite-graph-lane.md) | force-sync Composite Graph apply lane for parent references | Accepted | 2026-12-07 |
| [045](045-agentforce-follow-ups.md) | Agentforce follow-ups: feedback, Prompt Templates, Testing, Invocable Actions | Accepted | 2026-12-07 |
| [046](046-bulk-pk-chunking.md) | Bulk PK chunking relies on Bulk API 2.0, with a blocker check | Accepted | 2026-12-07 |
| [047](047-streaming-api-cometd.md) | Streaming API over CometD long polling | Accepted | 2026-12-07 |
| [048](048-marketing-cloud-soap.md) | Marketing Cloud SOAP API in force-marketingcloud | Accepted | 2026-12-07 |
| [049](049-device-flow.md) | OAuth 2.0 Device Flow | Accepted | 2026-12-08 |
| [050](050-sobject-tree-api.md) | sObject Tree API in the `composite` feature | Accepted | 2026-12-08 |
| [051](051-ci-on-xtask-smop.md) | CI tasks run through `cargo xtask`, scripted with smop | Accepted | 2026-12-11 |
| [052](052-typed-ids-and-api-version.md) | Typed IDs in URLs, a typed API version, and typed force-sync row IDs | Accepted | 2026-12-22 |
| [053](053-force-macros-crate.md) | A `force-macros` crate for `#[derive(SObject)]` and `soql!` | Accepted | 2026-12-22 |
| [054](054-sobject-writes-and-children.md) | Safe writes and child records in `#[derive(SObject)]` | Accepted | 2026-12-23 |
| [055](055-bulk-load-plans.md) | Load plans: preview, apply and undo a Bulk load | Accepted | 2026-12-24 |
| [056](056-derived-structs-end-to-end.md) | Save, check and follow structs that derive `SObject` | Accepted | 2026-12-24 |

## Relationships Between ADRs

```mermaid
graph TD
    ADR001[ADR-001: Workspace Structure] --> ADR002[ADR-002: Authentication]
    ADR001 --> ADR003[ADR-003: Error Handling]
    ADR001 --> ADR004[ADR-004: Feature Gates]
    ADR001 --> ADR006[ADR-006: Handler Pattern]

    ADR002 --> ADR003
    ADR002 --> ADR004
    ADR002 --> ADR005[ADR-005: Compile-Time Auth Safety]

    ADR004 --> ADR006
    ADR006 --> ADR002
    ADR006 --> ADR007[ADR-007: REST API Design]
    ADR006 --> ADR008[ADR-008: Bulk API Design]
    ADR003 --> ADR007

    ADR002 --> ADR009[ADR-009: Decouple Storage]

    ADR009 -.->|Superseded by| ADR015[ADR-015: Merge Storage into Auth]
    ADR006 --> ADR010[ADR-010: Internal Shared State]
    ADR006 --> ADR012[ADR-012: HTTP Layer Refactoring]
    ADR010 --> ADR013[ADR-013: Rename Inner to Session]
    ADR007 --> ADR017[ADR-017: Decomposed REST API]

    style ADR001 fill:#4a9eff
    style ADR002 fill:#ffd43b
    style ADR003 fill:#ff6b6b
    style ADR004 fill:#51cf66
    style ADR005 fill:#a78bfa
    style ADR006 fill:#f472b6
    style ADR007 fill:#fb923c
    style ADR008 fill:#fb923c
    style ADR009 fill:#a78bfa
```

## Key Decisions Summary

- **ADR-001: Workspace Structure.** Use Cargo workspace with single `force` library crate in `crates/force/`. Why: ready for future expansion while keeping initial complexity low. Impact: clear module boundaries, workspace-level lints.
- **ADR-002: Authentication Strategy.** Trait-based `Authenticator` with generic `ForceClient<Auth>`. Why: compile-time auth safety, zero-cost abstraction, extensible. Impact: can't create unauthenticated clients, type-safe auth flows.
- **ADR-003: Error Handling.** Hierarchical error types with `thiserror`. Why: type-safe error handling, clear error context for callers. Impact: users can match on specific errors, `?` operator works seamlessly.
- **ADR-004: Feature Gates.** Fine-grained features for API surfaces (default: `rest`). Why: zero-cost abstraction, only compile what's needed. Impact: fast compile times, small binaries, opt-in dependencies.
- **ADR-005: Compile-Time Auth Safety.** Phantom type state pattern for builder. Why: prevent unauthenticated clients at compile time. Impact: `ForceClientBuilder<State>` with type transitions, zero runtime cost.
- **ADR-006: Handler Pattern.** Lightweight handler objects for API operations (`client.rest()`, `client.bulk()`). Why: clear namespacing, feature isolation, organized documentation. Impact: slightly longer calls but better organization and discoverability.
- **ADR-007: REST API Design.** Hybrid approach with both dynamic (`query()`) and typed (`query_typed<T>()`) methods. Why: flexibility for dynamic queries, type safety when needed, zero-cost abstraction. Impact: two query patterns to learn, but clear upgrade path from dynamic to typed.
- **ADR-008: Bulk API Design.** Use typestate pattern for job lifecycle and feature gates. Why: compile-time safety for complex job states, optional bloat. Impact: safe but verbose API, smaller binaries for non-bulk users.
- **ADR-009: Decouple Storage from Core (superseded by ADR-015).** Move persistence logic to a dedicated crate/boundary. Why: resolve circular dependencies and improve build times. Impact: modular architecture but increased complexity.
- **ADR-033: Tiered, Env-Gated Live-Contract Test Harness.** Add sibling live-test binaries (`live_core`, `live_special`, `live_account_engagement`, and the MC crate's `live_marketingcloud`) plus a shared `tests/common/mod.rs`, leaving `live_salesforce.rs` untouched. Why: broader live coverage with per-surface env tiers, skip-not-fail, and a single credential contract, without editing the contention-prone existing file. Impact: more live coverage and clean partial-credential CI runs, at the cost of a duplicated auth loader between the two harnesses.

## Contributing ADRs

1. Take the next number (for example `039-title.md`) and follow the format above.
2. Add mermaid diagrams for architecture.
3. Link related ADRs both ways.
4. Add the ADR to the index above.
5. Get a review before marking it Accepted.

## Status Meanings

- **Proposed** - Under discussion, not yet decided
- **Accepted** - Decision made and documented
- **Deprecated** - No longer applicable
- **Superseded** - Replaced by another ADR (link to successor)

## References

- [ADR Template](https://github.com/joelparkerhenderson/architecture-decision-record)
- [Why ADRs](https://cognitect.com/blog/2011/11/15/documenting-architecture-decisions)
- [Mark's Coding Standards](../../CLAUDE.md) - "ADRs for significant decisions"
