# Vantage Specs

Design backlog and product-spec notes for incubating `force-rs` capabilities. These documents were moved out of the repo root so release-facing docs stay focused on shipped crates and active project documentation.

## Streaming and Integration

> The Streaming API (CometD/Bayeux) shipped as the `streaming` feature, see
> [ADR-047](../adr/047-streaming-api-cometd.md).
>
> Bulk PK chunking was closed by [ADR-046](../adr/046-bulk-pk-chunking.md): Bulk API
> 2.0 chunks on its own, and `chunking_blockers` warns about clauses that stop it.
>
> Apex REST, Consent & Portability, Data Cloud, SOAP, and Data Faker shipped and
> moved to [`docs/guide/surfaces/`](../guide/surfaces/README.md); their vantage
> specs were removed as superseded. Data Seeder shipped its generate-and-insert
> path, but its spec is narrowed and kept — see
> [`data-seeder.md`](data-seeder.md) — for the one acceptance criterion that
> didn't ship: structured per-record failure reporting.
>
> The `force-pubsub` crate and most of the `force::schema` module (Avro,
> BigQuery, DBML, GraphQL SDL, JSON Schema, OpenAPI, Postman, Prisma, Protobuf,
> Pydantic, Rust struct, SQL DDL, TypeScript, Zod generators, plus the schema
> changelog, linter, visualizer, and field usage scanner) shipped the same way
> (see [CHANGELOG.md](../../CHANGELOG.md)); their vantage specs described these
> as unbuilt gaps and were removed as superseded. `force-sync` shipped too, and
> its last open piece, the Composite Graph apply lane, shipped in
> [ADR-044](../adr/044-force-sync-composite-graph-lane.md), so its spec was
> removed. The schema analyzer, `analyze_query_plan`, and `SoqlQueryBuilder`
> also shipped, but each had one acceptance criterion that didn't — their
> specs are narrowed and kept (see `schema-analyzer.md`,
> `query-plan-analyzer.md`, `soql-query-builder.md` below). None of these
> surfaces has a [`docs/guide/surfaces/`](../guide/surfaces/README.md) page
> yet — tracked as a separate coverage gap, not a vantage spec.

## Metadata and Tooling

- [`query-plan-analyzer.md`](query-plan-analyzer.md): configurable relative-cost threshold for the shipped `analyze_query_plan` (narrowed — see the status banner in that file).

## Content and Files

- [`salesforce-files-api.md`](salesforce-files-api.md): streaming (async reader/writer) upload/download for Salesforce Files, on top of the shipped in-memory `files` handler.

## Data Utilities

- [`data-seeder.md`](data-seeder.md): structured per-record failure reporting for the shipped `DataSeeder` (narrowed — see the status banner in that file).
- [`soql-query-builder.md`](soql-query-builder.md): nested relationship (subquery) support for the shipped `SoqlQueryBuilder` (narrowed — see the status banner in that file).
- [`schema-analyzer.md`](schema-analyzer.md): zombie-field detection and an org-wide report for the shipped `analyze_schema` (narrowed — see the status banner in that file).

