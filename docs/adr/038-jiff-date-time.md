# ADR-038: jiff for date and time, replacing chrono

## Status

Accepted

## Context

RustSec published [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543)
("chrono is unmaintained", all versions affected, no safe upgrade) and
[RUSTSEC-2026-0555](https://rustsec.org/advisories/RUSTSEC-2026-0555) (chrono-tz).
The advisory recommends `jiff` or `time`. The nightly `cargo deny` job failed
on it, because `force`, `force-lake`, `force-marketingcloud` and `force-sync`
all depended on chrono directly.

chrono also appeared in the public API:

- `force::auth::AccessToken::{issued_at, expires_at}` returned `DateTime<Utc>`,
  and `is_expired_with_buffer` took a `chrono::Duration`.
- `force::api::soap::SoapHandler::get_server_timestamp` returned `DateTime<Utc>`.
- `force_marketingcloud::AccessToken::hard_expires_at` returned `DateTime<Utc>`.
- force-sync's `ChangeEnvelope::{new, observed_at}`, `LeasedTask::lease_until`
  and the `PgStore::retry_task*` methods took or returned `DateTime<Utc>`.

## Decision

Use [`jiff`](https://crates.io/crates/jiff) 1.x for every date/time value in our
own crates.

| chrono | jiff |
|---|---|
| `DateTime<Utc>` | `jiff::Timestamp` |
| `chrono::Duration` | `jiff::SignedDuration` |
| `NaiveDate` / `NaiveTime` | `jiff::civil::Date` / `jiff::civil::Time` |
| `checked_add_signed` (`Option`) | `checked_add` (`Result`) |

- `force`, `force-marketingcloud` and `force-sync` re-export `jiff`
  (`force::jiff`, ...), so callers need not pin a matching version themselves.
- Salesforce datetimes (`2024-01-15T10:30:00.000+0000`, no colon in the offset)
  parse directly with `str::parse::<Timestamp>()`. chrono needed a second
  `parse_from_str` pass for that shape.
- Time arithmetic uses the checked forms. `AccessToken::is_expired_with_buffer`
  saturates on an out-of-range buffer and does not panic.
- **Postgres.** `postgres-types` supports jiff 0.1/0.2 but not 1.x. force-sync
  binds and reads `timestamptz` through a crate-private `PgTimestamp` newtype
  whose `ToSql`/`FromSql` encode the binary wire format directly: a big-endian
  `i64` of microseconds since 2000-01-01, with checked arithmetic. The wire
  format and microsecond precision are unchanged, and sub-microsecond values
  truncate toward the Postgres epoch, as `postgres-types` does.
  tokio-postgres no longer enables `with-chrono-0_4`.
  - A first version delegated to `std::time::SystemTime`, which
    `postgres-types` supports natively. `SystemTime`'s range is
    platform-specific, and on Windows `postgres-types` panics while decoding
    Postgres `infinity` into one, so the bridge owns the encoding instead.

```mermaid
graph LR
    SF["Salesforce JSON/XML<br/>2024-01-15T10:30:00.000+0000"] -->|"parse::&lt;Timestamp&gt;()"| TS[jiff::Timestamp]
    TS -->|"PgTimestamp (i64 µs since 2000-01-01)"| PG[(Postgres timestamptz)]
    PG -->|"PgTimestamp (i64 µs since 2000-01-01)"| TS
    TS -->|"as_microsecond()"| ARROW[Arrow Timestamp µs]
```

## Consequences

- **Breaking** for the public signatures listed above. Migration is mechanical:
  `DateTime<Utc>` → `jiff::Timestamp`, `chrono::Duration::seconds(n)` →
  `jiff::SignedDuration::from_secs(n)`.
- `force`, `force-marketingcloud`, `force-pubsub` and `force-sync` (default
  features) no longer pull in chrono at all.
- chrono stays in the tree through third-party crates we cannot replace:
  arrow / parquet / iceberg / reqsign (`force-lake`) and autumn-harvest, croner,
  diesel, chrono-tz (`force-sync` `durable`). RUSTSEC-2026-0543/0555 are
  therefore ignored in `.cargo/audit.toml`. cargo-deny only reports unmaintained
  crates that are direct workspace dependencies, so `deny.toml` does not list
  them. Remove the ignores once those upstreams move off chrono.
