# ADR-054: Safe writes and child records in `#[derive(SObject)]`

**Status:** Accepted
**Date:** 2026-12-23
**Deciders:** Mark

## Context

[ADR-053](053-force-macros-crate.md) made a struct build its own `SELECT` list. Three gaps
remained:

- **Writing a struct back loses data.** serde turns each `None` into `null`, and
  Salesforce blanks a field that is sent as `null`. The body also carries `Id`, formulas
  and the nested parent, which Salesforce refuses or reads as something else.
- **Child records had no builder support.** `SoqlQueryBuilder` refused
  `(SELECT LastName FROM Contacts)`, so the derive could not select them either.
- **Bulk queries lost parents.** Bulk API 2.0 returns `Owner.Name` as a CSV column. The
  `csv` crate does not nest, so `#[force(parent)] owner: Option<User>` read back as
  `None` with no error.

## Decision

**Writes.** `SObject::to_insert`, `to_update` and `to_upsert` build a JSON body from a
`Serialize` struct.

- The derive lists the fields that may be written, and only those are sent. Parents,
  children, `#[force(read_only)]` fields and the system fields (`Id`, `CreatedDate`, ...)
  are not on the list. `#[force(create_only)]` fields are left out of an update.
- `None` means "do not change". Blanking a field is an explicit
  `to_update_clearing(&["Rating"])`, which fails for a name the struct cannot update.
- The body comes from the struct's own `Serialize`, so `with` and
  `skip_serializing_if` still apply. The derive maps each serde key back to the
  Salesforce name, because `rename_all(serialize = "camelCase")` is common in structs
  that also feed a web API.
- The result is a plain `serde_json::Value`, so the REST, Tooling and Composite methods
  take it without new overloads. A wrapper type with `clear` and `omit` methods was tried
  first: `update("Account", &id, &account.to_update()?)` did not compile with it.

**Children.** `SoqlQueryBuilder::select_children(relationship, query)` adds a subquery.
`#[force(children)]` calls it for a `QueryResult<T>` field.

- The subquery is a full builder, so it takes its own `WHERE`, `ORDER BY` and `LIMIT`.
  Calling it again for the same relationship replaces the derived subquery.
- A child struct can have children. The depth is a constant, `SObject::CHILD_LEVELS`.
  More than four levels, a parent that selects children, and children that lead back to
  the same struct do not compile.

**Bulk parents.** A row reader over the `csv` crate reads `Owner.Name` into a nested
`Owner`.

- The struct's own field list decides: a field named `Owner.Name` stays flat, and a field
  named `Owner` nests.
- A parent whose columns are all empty is `None`, which is how REST reports it.
- The `csv` crate still reads files with no dotted column and structs with no parent, so
  they behave as before.

## Alternatives

- **`#[serde(skip_serializing_if = "Option::is_none")]` on each field.** Easy to forget,
  and it does not handle `Id`, parents or read-only fields.
- **Send only what changed since the read.** It needs a copy of the original record.
  A smaller struct gives the same result.
- **`Option<Option<T>>` for explicit nulls.** Every read would have to unwrap twice.
- **Refuse a parent struct in Bulk queries.** `T: Deserialize` does not say whether the
  type has a parent.

## Consequences

- A hand-written `SObject` impl must also write `push_writable`. The trait is not
  released yet.
- An update sends every field that is not `None`, changed or not.
- System fields are never written, even in an org with "Set Audit Fields upon Record
  Creation". Use a JSON body for that.
- serde buffers the fields of a `#[serde(flatten)]` struct before it knows their types. The
  reader guesses, for example that `0041` is a number, and reads the row again with a
  corrected guess when serde refuses one. Such rows are slower to read.
- In such a struct, an empty parent is read as null first, then as a record with empty
  values if the struct requires it.
- A flattened map that takes any value, such as `HashMap<String, Value>`, now gets a nested
  `Owner` entry next to `Owner.Name`. A map of strings keeps only the columns.
- Bulk ingest still takes plain serde structs. An empty CSV value does not blank a
  field there.
- Bulk API 2.0 does not run child subqueries. Salesforce refuses the job.
