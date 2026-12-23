# Macros

`#[derive(SObject)]` builds a query's field list from your struct. `soql!` binds values
into SOQL text. Neither calls Salesforce; use the result with any query method.

- **Feature flag:** `macros` (in `full`)
- **Import:** `use force::{SObject, soql};`

## `#[derive(SObject)]`

Without it, you list fields twice: in the struct and in the SOQL string. If the string
misses an `Option` field, that field reads back as `None` with no error.

```rust
use force::SObject;

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct User {
    name: String,
}

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "Account")]
struct Customer {
    id: String,
    annual_revenue: Option<f64>,
    #[serde(rename = "Tier__c")]
    tier: Option<String>,
    #[force(parent)]
    owner: Option<User>,
}

// SELECT Id, AnnualRevenue, Tier__c, Owner.Name FROM Account WHERE Industry = 'Energy' LIMIT 10
let query = Customer::select().where_eq("Industry", "Energy").limit(10).build();
let customers = client.rest().query::<Customer>(&query).await?;
```

Field names come from serde: `rename`, `rename_all = "PascalCase"`, `skip`,
`skip_deserializing` and `flatten`. A field named `attributes` (record metadata) is left
out. The derive adds:

| Attribute | On | Effect |
|---|---|---|
| `#[force(object = "Order__c")]` | struct | Object name. Default: the struct name. |
| `#[force(crate = "path")]` | struct | Path to `force`, if you renamed it. |
| `#[force(parent)]` | field | Selects the parent record's fields. The type is an `SObject` or an `Option` of one. |
| `#[force(skip)]` | field | Deserialized, but not selected. |

It refuses names that Salesforce cannot answer to: `id` without a rename, `tier__c` that
`rename_all` turns into `TierC`, duplicates, and `__c` / `__r` mix-ups.

Not checked: whether a field exists in your org. Not supported: child subqueries.

To write the struct from an org's describe data, use
`force::schema::generate_sobject_struct` (feature `schema`).

## `soql!`

```rust
use force::soql;

let owner = "O'Brien";
let industries = ["Energy", "Media"];
let query = soql!(
    "SELECT Id FROM Account
     WHERE (Owner.Name = {owner} OR AnnualRevenue > {min}) AND Industry IN {industries}",
    min = 1_000_000,
)?;
let rows = client.rest().query::<serde_json::Value>(&query).await?;
```

- `{name}` binds a variable. `name = expr` after the template binds an expression.
- Values are quoted and escaped for you. Do not put quotes around a placeholder.
- Bindable: strings, numbers, `bool`, `SalesforceId`, `jiff` timestamps and dates,
  `Option` (`None` is `null`), and your own types through `ToSoql`.
- After `IN`, `INCLUDES` and `EXCLUDES`, bind a slice, array, `Vec` or set, without
  parentheses.
- Object and field names cannot be bound. Neither can query text.
- `%` and `_` in a `LIKE` value stay wildcards: `pattern = format!("{name}%")`.
- Write `{{` and `}}` for literal braces.

Unclosed quotes, unbalanced parentheses, a misplaced placeholder and a wrong value type
fail to compile. The macro does not parse the rest of the SOQL grammar.

`soql!` returns `Result<Soql>`. It fails for an empty list and for `NaN` or infinite
floats, which SOQL cannot write.

## Together

`where_soql` adds a `soql!` condition to a builder, in parentheses:

```rust
use force::{SObject, soql};

#[derive(serde::Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Opportunity {
    id: String,
    amount: Option<f64>,
}

let min = 50_000;
let query = Opportunity::select()
    .where_eq("StageName", "Prospecting")
    .where_soql(soql!("Amount > {min} OR Probability >= 90")?)
    .build();
```

Runnable: [`examples/typed_query.rs`](../../../crates/force/examples/typed_query.rs).
Design: [ADR-053](../../adr/053-force-macros-crate.md).
