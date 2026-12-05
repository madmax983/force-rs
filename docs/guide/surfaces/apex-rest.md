# Apex REST API

Call any `@RestResource` Apex class at `/services/apexrest/{path}`. Pass the path after
`/apexrest/` and the body and response types; the URL has no API version.

- **Feature flag:** `apex_rest`
- **Accessor:** `client.apex_rest()` → `ApexRestHandler`

```toml
force = { version = "...", features = ["apex_rest"] }
```

## Methods

`get`, `get_with_params`, `post`, `post_raw`, `patch`, `put`, `delete`. Responses are
any `DeserializeOwned`; `delete` returns `()`.

```rust
// POST /services/apexrest/MyNamespace/MyEndpoint
let result: MyResponse = client.apex_rest()
    .post("MyNamespace/MyEndpoint", &request_body)
    .await?;

// GET with query params
let records: Vec<MyRecord> = client.apex_rest()
    .get_with_params("MyService/records", &[("limit", "10")])
    .await?;

// Dynamic response shape
let value = client.apex_rest().post_raw("MyService/action", &body).await?;
```

## See also

- [ADR-023 — Apex REST + CPQ design](../../adr/023-apex-rest-cpq-design.md)
- Rustdoc: `cargo doc --no-deps --features apex_rest --open` → `force::api::apex_rest`
