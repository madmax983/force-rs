# force-macros

Procedural macros for the [`force`](https://crates.io/crates/force) Salesforce client.
Do not depend on this crate directly. Turn on the `macros` feature of `force`:

```toml
[dependencies]
force = { version = "0.6", features = ["macros"] }
```

- `#[derive(force::SObject)]` builds the SOQL field list and the create and update bodies from a
  struct.
- `force::soql!` binds escaped values into a SOQL string.

Guide: [Macros](https://github.com/madmax983/force-rs/blob/trunk-dev/docs/guide/surfaces/macros.md).
Design: [ADR-053](https://github.com/madmax983/force-rs/blob/trunk-dev/docs/adr/053-force-macros-crate.md).
