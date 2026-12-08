# Invocable Actions

List, describe and invoke standard actions (such as `chatterPost`) and custom actions:
autolaunched flows, invocable Apex, quick actions, email alerts and the other types
your org lists.

- **Feature flag:** `invocable_actions`
- **Handler accessor:** `client.actions()` → `ActionsHandler`
- **Base path:** `/services/data/vXX.X/actions`

## Invoke a flow

```rust
use serde_json::json;

let results = client
    .actions()
    .invoke_custom("flow", "Welcome_Flow", &[
        json!({"AccountId": "001000000000001AAA"}),
        json!({"AccountId": "001000000000002AAA"}),
    ])
    .await?;
for result in &results {
    if result.is_success {
        println!("{:?}", result.output_values);
    } else {
        println!("{:?}", result.errors);
    }
}
```

One call takes many inputs and returns one `ActionResult` per input, in order. Each
input succeeds or fails on its own: a failed input is `Ok` with `is_success == false`.

| Method | HTTP | Purpose |
|---|---|---|
| `list_standard()` | `GET /actions/standard` | Standard actions |
| `list_custom_types()` | `GET /actions/custom` | Custom action types and their URLs (`flow`, `apex`, ...) |
| `list_custom(type)` | `GET /actions/custom/{type}` | Custom actions of one type |
| `describe_standard(name)` / `describe_custom(type, name)` | `GET .../{name}` | Inputs and outputs, with types and `required` |
| `invoke_standard(name, &inputs)` / `invoke_custom(type, name, &inputs)` | `POST .../{name}` | Run the action once per input |

Inputs are any `Serialize` values. Names may hold letters, digits, `_` and single dots
(`Account.Log_Call`); the handler sends no request for any other name or for an empty
input list.

## See also

- [ADR-045 — Agentforce follow-ups](../../adr/045-agentforce-follow-ups.md)
- Rustdoc: `cargo doc --no-deps --features invocable_actions --open` → `force::api::actions`
