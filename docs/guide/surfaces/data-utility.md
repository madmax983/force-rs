# Data Utility

Test-data helpers built on describe metadata: generate mock records, seed them into an
org, mask PII, validate records before sending, profile field fill rates, and export
query results to JSONL.
They are free functions and structs in `force::data`, not a `client.xxx()` handler;
each takes a `&SObjectDescribe` or a `&ForceClient`.

- **Feature flag:** `data_utility` (depends on `composite`)
- **Accessor:** `force::data::{generate_mock_record, DataSeeder, DataMasker, DataValidator, DataProfiler, DataArchiver}`
- **Status:** Preview — the API may still change before stabilization.

```toml
force = { version = "...", features = ["data_utility"] }
```

## Methods

### `generate_mock_record` / `generate_mock_query` — mock data from a describe

Builds a `DynamicSObject` with a valid value for each `createable` field. Skips
`autoNumber` and `calculated` fields and picks a real picklist value where one exists.

```rust
// Fetch the metadata for an Account
let describe = client.rest().describe("Account").await?;

// Generate a fake record that conforms to the schema
let fake_account = force::data::generate_mock_record(&describe);
```

### `DataSeeder` — generate + insert via Composite Batch

Generates records and inserts them with Composite Batch in chunks of 25 (the batch
limit), one round-trip per chunk. `seed()` returns only the count of successful
inserts. A failed record is dropped silently, unless `halt_on_error(true)`, which
fails the whole call with one generic error and no per-record detail (open gap, see
[the vantage spec](../../vantage/data-seeder.md)).

```rust
let seeder = force::data::DataSeeder::new(&client).halt_on_error(true);

// Generate and insert mock records for a custom object with no createable
// Reference fields, via the Composite Batch API, 25 at a time.
let inserted = seeder.seed("Mock_Fixture__c", 100).await?;
println!("Seeded {inserted} Mock_Fixture__c records");
```

> **Caveat:** `generate_mock_record` fills every createable `Reference` field with a
> placeholder string, not a valid Salesforce Id, and Salesforce rejects it. Most
> standard objects have one (for example `OwnerId`), so a plain `seed()` on them fails
> today. It works only for objects with no createable Reference fields, or after you
> drop or fill those fields yourself.

### `DataMasker` — redact PII before it leaves an org

Redacts a field if it is `encrypted`, its `FieldType` is `Email` or `Phone`, or its API
name contains `ssn`, `password`, `creditcard` or `secret` (case-insensitive). It checks
names and types, not content: a `TaxIdentifier__c` field holding an SSN is **not**
masked. If you rely on this for compliance, rename or retype such fields, or mask them
yourself.

```rust
let describe = client.rest().describe("Contact").await?;
let masker = force::data::DataMasker::new(&describe);

masker.mask_record(&mut contact); // contact: DynamicSObject
println!("{:?}", contact.get_field_as::<String>("Email")); // Some("***@***.***")
```

### `DataValidator` — client-side validation before you send a record

Checks required, length and type constraints from the describe, so a bad record fails
locally instead of spending an API call.

```rust
let describe = client.rest().describe("Contact").await?;
let validator = force::data::DataValidator::new(&describe);

if let Err(errors) = validator.validate(&contact) {
    for err in errors {
        println!("Validation Error: {err}");
    }
}
```

### `DataProfiler` — field fill rates and cardinality

Per field: populated and null counts, fill rate (0.0 to 1.0), distinct count, and
min/max string length. Two modes, same `ObjectProfile` result:

- `profile(&records)` counts in memory. Missing keys, `null` and `""` count as null.
- `profile_org(&client)` runs aggregate SOQL (`COUNT(field)`, 50 fields per query by
  default), so no rows are pulled. `count_distinct(true)` adds `COUNT_DISTINCT` on
  `groupable` fields. No string lengths in this mode, and fields that are not
  `aggregatable` (long text areas) land in `ObjectProfile::skipped`.

```rust
let describe = client.rest().describe("Account").await?;
let profiler = force::data::DataProfiler::new(&describe);

// Org-wide, last 90 days, with distinct counts
let profile = profiler
    .count_distinct(true)
    .where_clause("CreatedDate = LAST_N_DAYS:90")
    .profile_org(&client)
    .await?;

println!("{profile}"); // table: populated, nulls, fill %, distinct, length
for field in profile.sparse_fields(0.05) {
    println!("{} is {:.1}% filled", field.name, field.fill_rate * 100.0);
}
```

> **Caveat:** `where_clause` is inserted into the SOQL as is. Never build it from
> untrusted input. An aggregate query over millions of rows can time out; narrow it with
> `where_clause` or lower `fields_per_query`.

### `DataArchiver` — export query results to local JSONL

Streams a SOQL query to a JSONL file. `export_masked_to_jsonl` also masks each record
with `DataMasker`, fetching the describe for you.

```rust
let archiver = force::data::DataArchiver::new(&client);

// Plain export
let count = archiver
    .export_to_jsonl::<serde_json::Value>("SELECT Id, Name FROM Account", "accounts.jsonl")
    .await?;

// PII-masked export, driven by the Contact describe metadata
let count = archiver
    .export_masked_to_jsonl("Contact", "SELECT Id, Name, Email FROM Contact", "contacts.jsonl")
    .await?;
```

## See also

- Rustdoc: `cargo doc --no-deps --features data_utility --open` → `force::data`
- [Composite](composite.md) — the Batch API `DataSeeder` builds on
