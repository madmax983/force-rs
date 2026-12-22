# GraphQL API

Specific fields, relationships and several objects in one request to
`/services/data/vXX.0/graphql`. GraphQL errors come back as `Err`, or you can
inspect partial success.

- **Feature flag:** `graphql`
- **Accessor:** `client.graphql()` → `GraphqlHandler`

```toml
force = { version = "...", features = ["graphql"] }
```

## Query

Build requests with `GraphqlRequest::new(...)`, optionally chaining
`.with_variables(json)` and `.with_operation_name(...)`.

```rust
use force::api::graphql::GraphqlRequest;

let request = GraphqlRequest::new(r#"
    query { uiapi { query { Account(first: 5) {
        edges { node { Id Name { value } } }
    } } } }
"#);

// Typed: errors-without-data become Err(ForceError::GraphQL)
let data: MyType = client.graphql().query(&request).await?;
```

## Variants

```rust
// Full envelope (data + errors) for partial success / extensions
let envelope = client.graphql().query_with_errors::<MyType>(&request).await?;

// Raw string → serde_json::Value (data field only)
let value = client.graphql().query_raw("query { ... }", None).await?;
```

`GraphqlRequest::with_operation_name` is sent as `operationName`.

## Label language

`with_language` sends `Accept-Language`, so labels come back in that language
instead of the calling user's. It takes one locale (`fr`, `zh_CN`), not a
weighted list; anything else is `ForceError::InvalidInput`.

```rust
let french = client.graphql().with_language("fr");
let labels = french
    .query_raw(r#"{ uiapi { objectInfos(apiNames: ["Account"]) { label } } }"#, None)
    .await?;
```

A `locale` argument in the query wins over the header. The header applies to
`objectInfos`, `platform.labels` and `platform.i18n` (v68.0+) and
`recordLayouts` (v69.0+).

## GET queries

`via_get` sends read-only queries as GET, with the request object URL-encoded in
`queryInput`. It is documented from v69.0; older API versions may reject it.

```rust
let data = client.graphql()
    .via_get()
    .query_raw("{ uiapi { query { Account(first: 5) { edges { node { Id } } } } } }", None)
    .await?;
```

- Mutations need POST, the default.
- GET uses the read retry policy, which retries more failures than POST.
- The query and variables are in the URL: they can appear in logs, and long
  queries can exceed the server's URL limit. Keep those on POST.

Both settings apply to every query made through the returned handler, including
`lookup_values`, and can be combined.

## Lookup values (v68.0+)

`lookup_values` wraps `uiapi.lookupValues`: recent records, type-ahead, or full
search for a lookup field. Only the arguments that you set are sent.

```rust
use force::api::graphql::{LookupSearchType, LookupValuesRequest};

let request = LookupValuesRequest::new("Opportunity", "AccountId")
    .search(LookupSearchType::TypeAhead, "Acme");
for target in client.graphql().lookup_values(&request).await? {
    for edge in &target.records.edges {
        println!("{:?} {:?}", edge.node.id, edge.node.display_value);
    }
}
```

## See also

- [ADR-021 — GraphQL API design](../../adr/021-graphql-api-design.md)
- Example: [`crates/force/examples/graphql.rs`](../../../crates/force/examples/graphql.rs)
- Rustdoc: `cargo doc --no-deps --features graphql --open` → `force::api::graphql`
