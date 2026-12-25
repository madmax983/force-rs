# Composite API

Several REST operations in one round-trip over `/services/data/vXX.0/composite/`.
`batch` runs up to 25 independent subrequests; `tree` inserts up to 200 nested parent and
child records atomically; the graph API runs up to 500 dependent nodes with rollback.

- **Feature flag:** `composite` (graph is behind `composite_graph`)
- **Accessor:** `client.composite()` → `CompositeHandler`

```toml
force = { version = "...", features = ["composite"] }
```

## Batch

`batch()` returns a builder. Each `get` / `post` / `patch` / `delete` returns
`Result<Self>` (they validate inputs), so chain with `?`. `execute()` sends the
bundle; inspect `has_errors` and per-subrequest `results`.

```rust
let response = client.composite()
    .batch()
    .get("Account", "001000000000001AAA")?
    .post("Contact", json!({ "LastName": "Doe" }))?
    .execute()
    .await?;

if response.has_errors { /* inspect */ }
for sub in &response.results {
    println!("{}: {:?}", sub.status_code, sub.result);
}
```

Builder also offers `.halt_on_error(bool)`, `.query(SoqlQueryBuilder)`,
`.add_request(...)`, and `.len()` / `.is_empty()` / `.is_full()` (25-subrequest cap).

## sObject Tree

`tree(sobject)` inserts root records of that type with nested children through child
relationships, in one atomic call to `composite/tree/{sobject}`. Every record has a
reference id; the response maps each one to its new id.

```rust
use force::api::composite::SObjectTree;

let account = SObjectTree::new("Account", "acct1")
    .field("Name", "Acme")
    .children("Contacts", [
        SObjectTree::new("Contact", "c1").field("LastName", "Doe"),
        SObjectTree::new("Contact", "c2").field("LastName", "Roe"),
    ]);

let response = client.composite().tree("Account").record(account).execute().await?;
if response.has_errors {
    // Nothing was inserted. Each error names its record.
    for (reference_id, error) in response.errors() {
        eprintln!("{reference_id}: {error}");
    }
} else {
    println!("contact: {}", response.id("c1").unwrap());
}
// Or fail with the first record error: response.into_ids()? -> HashMap<String, SalesforceId>
```

Limits are checked before sending (`validate()`), so a bad tree costs no API call:
200 records in total, 5 levels deep, 5 sObject types, roots of the request's type, and
unique reference ids of letters, digits and underscores. `fields(&impl Serialize)` sets
fields from a struct. Design: [ADR-050](../../adr/050-sobject-tree-api.md).

For structs that derive `SObject`, `client.insert_nested(&accounts)` builds the trees, splits
them into requests and resends the good records if one is refused. See
[Macros](macros.md#insert-records-with-their-children).

## Graph & mass ops

> **Graph nodes must be sObject record operations.** The Composite Graph API
> only supports `sobjects/{type}[/{id}]` nodes (via `Graph::get`/`post`/`patch`/`delete`);
> the SOQL `/query` resource is **not** a valid graph node and the org rejects it
> with `OPERATION_NOT_ALLOWED`. `Graph::query` exists only for API completeness.

```rust
// Dependent request graph (feature: composite_graph)
let graph = client.composite().graph();

// SoqlMassOp: query records, then update them all via chunked composite batches
use force::api::composite::SoqlMassOp;
use force::api::SoqlQueryBuilder;
let query = SoqlQueryBuilder::new()
    .select(&["Id"])
    .from("Account")
    .where_eq("Industry", "Tech");
let stats = SoqlMassOp::new(&client, query)
    .halt_on_error(false)
    .update_all(json!({ "Description": "bulk-updated" }))
    .await?;
```

## See also

- Auth setup: [Choosing an auth flow](../02-choosing-an-auth-flow.md)
- Retries & errors: [Operations](../03-operations.md)
- Integration test (batch usage): [`tests/composite_batch.rs`](../../../crates/force/tests/composite_batch.rs)
- Example: [`soql_mass_op.rs`](../../../crates/force/examples/soql_mass_op.rs)
- Rustdoc: `cargo doc --no-deps --features composite --open` → `force::api::composite`
