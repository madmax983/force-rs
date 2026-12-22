# ADR-053: A `force-macros` crate for `#[derive(SObject)]` and `soql!`

**Status:** Accepted
**Date:** 2026-12-22
**Deciders:** Mark

## Context

[ADR-007](007-rest-api-design.md) chose plain serde structs for typed queries and left an
SObject derive as optional future work. Two problems remained:

- A typed query lists its fields twice, in the struct and in the SOQL string. When the
  string misses an `Option` field, serde reads `None` and nothing reports it.
- `SoqlQueryBuilder` compares strings only and joins with `AND`. `OR`, numbers, dates and
  comparisons need `where_condition_unchecked` or `format!`, which do not escape.

## Decision

Add a proc-macro crate, `force-macros`, re-exported by `force` behind the feature
`macros` (in `full`, not a default). Users never name the crate.

**`#[derive(SObject)]`** implements a new trait, `force::SObject`: the object name, the
field paths, and `select()`, which returns a `SoqlQueryBuilder`.

- It reads field names from the serde attributes. A second set of names could disagree
  with the deserializer, which is the bug it exists to remove.
- It refuses names that Salesforce would answer under another spelling, because serde
  would read them as missing.
- Parent records nest through `#[force(parent)]`. `SObject` is not implemented for `Box`,
  so a parent chain that loops back does not compile instead of recursing forever.
- The traits have no feature gate, so a hand-written impl needs no macro.

**`soql!`** checks a template and binds values, and returns `Result<Soql>`.

- `Soql` is a newtype only the macro can make: template text plus one literal per value.
  `SoqlQueryBuilder::where_soql` takes it, so the safe path does not go through a raw
  string.
- The token before a placeholder decides what it takes: one value (`ToSoql`), a list after
  `IN` / `INCLUDES` / `EXCLUDES` (`SoqlList`), or nothing. Wrong types do not compile.
- An empty list is a runtime error. `IN ()` is not valid SOQL, and `IN (null)` matches
  records with an empty field.
- It checks quotes, parentheses and placeholder positions, not the SOQL grammar.
  Salesforce extends the grammar every release, and a strict parser would refuse valid
  queries.

`force::soql!` is a small `macro_rules!` that passes `$crate` to the proc macro, so it
works when `force` is renamed. The derive has `#[force(crate = "...")]` for that.

`force::schema::generate_sobject_struct` writes a struct with the derive from describe
data. `generate_rust_struct` keeps its output.

## Alternatives

- **Attribute macro that also writes the serde renames.** Rejected: `rename_all =
  "PascalCase"` covers standard fields, and rewriting the struct hides what serde sees.
- **Check fields against the org at compile time.** Rejected: builds would need
  credentials or a checked-in describe file. Generate the struct from the describe
  instead.
- **Internal macros for handlers and newtypes.** Not needed: two `macro_rules!` macros
  already cover the repeated code.

## Consequences

- One more crate to publish, before `force`. The release task publishes `force-macros`
  first, and its dry run now packages all crates in one `cargo publish` call, because
  `force` cannot resolve an unpublished `force-macros` alone.
- `syn`, `quote` and `proc-macro2` were already in the build through `serde_derive`.
- `force::SObject` (trait) and `force::api::soap::SObject` (struct) share a name. Alias
  one when a module needs both.
- Child subqueries stay unsupported here and in the builder
  ([spec](../vantage/soql-query-builder.md)).
