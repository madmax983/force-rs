//! `PostgreSQL` `timestamptz` bridge for [`jiff::Timestamp`].
//!
//! `postgres-types` has no `jiff` 1.x integration, so this module encodes the
//! binary `timestamp`/`timestamptz` wire format itself: a big-endian `i64` of
//! microseconds since 2000-01-01T00:00:00Z. Sub-microsecond precision is
//! truncated toward the Postgres epoch on write, matching `postgres-types`.
//!
//! The encoding is done here rather than through `std::time::SystemTime`
//! because `SystemTime`'s range is platform-specific: on Windows,
//! `postgres-types` panics while decoding Postgres `infinity` into a
//! `SystemTime`. All arithmetic below is checked, so out-of-range values
//! surface as errors on every platform.

use std::error::Error;

use bytes::{BufMut, BytesMut};
use jiff::Timestamp;
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};

type BoxError = Box<dyn Error + Sync + Send>;

/// 2000-01-01T00:00:00Z (the Postgres epoch) in nanoseconds since the Unix epoch.
const PG_EPOCH_UNIX_NANOS: i128 = 946_684_800 * 1_000_000_000;

/// 2000-01-01T00:00:00Z (the Postgres epoch) in microseconds since the Unix epoch.
const PG_EPOCH_UNIX_MICROS: i64 = 946_684_800 * 1_000_000;

fn accepts_timestamp(ty: &Type) -> bool {
    *ty == Type::TIMESTAMP || *ty == Type::TIMESTAMPTZ
}

/// Microseconds since the Postgres epoch, truncated toward it.
fn to_pg_micros(value: Timestamp) -> Result<i64, BoxError> {
    let micros = (value.as_nanosecond() - PG_EPOCH_UNIX_NANOS) / 1_000;
    i64::try_from(micros)
        .map_err(|_| format!("timestamp {value} is out of range for Postgres").into())
}

/// Decodes microseconds since the Postgres epoch.
fn from_pg_micros(micros: i64) -> Result<Timestamp, BoxError> {
    let unix_micros = micros
        .checked_add(PG_EPOCH_UNIX_MICROS)
        .ok_or_else(|| format!("Postgres timestamp {micros} is out of range"))?;
    Ok(Timestamp::from_microsecond(unix_micros)?)
}

/// A [`Timestamp`] that binds to and reads from `timestamptz` columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PgTimestamp(pub(crate) Timestamp);

impl From<PgTimestamp> for Timestamp {
    fn from(value: PgTimestamp) -> Self {
        value.0
    }
}

impl ToSql for PgTimestamp {
    fn to_sql(&self, _ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        out.put_i64(to_pg_micros(self.0)?);
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        accepts_timestamp(ty)
    }

    to_sql_checked!();
}

impl<'a> FromSql<'a> for PgTimestamp {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        let bytes: [u8; 8] = raw
            .try_into()
            .map_err(|_| format!("invalid timestamp length {}, expected 8", raw.len()))?;
        Ok(Self(from_pg_micros(i64::from_be_bytes(bytes))?))
    }

    fn accepts(ty: &Type) -> bool {
        accepts_timestamp(ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(value: Timestamp) -> Timestamp {
        let mut buf = BytesMut::new();
        let is_null = PgTimestamp(value)
            .to_sql(&Type::TIMESTAMPTZ, &mut buf)
            .map_err(|err| err.to_string());
        assert!(matches!(is_null, Ok(IsNull::No)));
        match PgTimestamp::from_sql(&Type::TIMESTAMPTZ, &buf) {
            Ok(decoded) => decoded.into(),
            Err(err) => panic!("decode failed: {err}"),
        }
    }

    #[test]
    fn accepts_timestamp_types_only() {
        assert!(<PgTimestamp as ToSql>::accepts(&Type::TIMESTAMPTZ));
        assert!(<PgTimestamp as FromSql>::accepts(&Type::TIMESTAMP));
        assert!(!<PgTimestamp as ToSql>::accepts(&Type::TEXT));
        assert!(!<PgTimestamp as FromSql>::accepts(&Type::INT8));
    }

    #[test]
    fn round_trips_at_microsecond_precision() {
        let value = Timestamp::new(1_704_067_200, 123_456_000).unwrap_or(Timestamp::UNIX_EPOCH);
        assert_eq!(round_trip(value), value);
    }

    #[test]
    fn truncates_sub_microsecond_precision() {
        let value = Timestamp::new(1_704_067_200, 123_456_789).unwrap_or(Timestamp::UNIX_EPOCH);
        let expected = Timestamp::new(1_704_067_200, 123_456_000).unwrap_or(Timestamp::UNIX_EPOCH);
        assert_eq!(round_trip(value), expected);
    }

    #[test]
    fn round_trips_pre_epoch_and_pre_postgres_epoch() {
        for seconds in [-1, -86_400, 0, 946_684_800 - 1] {
            let value = Timestamp::from_second(seconds).unwrap_or(Timestamp::UNIX_EPOCH);
            assert_eq!(round_trip(value), value, "seconds={seconds}");
        }
    }

    #[test]
    fn rejects_out_of_range_postgres_values() {
        // Postgres `infinity` is i64::MAX microseconds past 2000-01-01, which is
        // outside jiff's supported range and must surface as an error, not a panic.
        for micros in [i64::MAX, i64::MIN] {
            let raw = micros.to_be_bytes();
            assert!(
                PgTimestamp::from_sql(&Type::TIMESTAMPTZ, &raw).is_err(),
                "micros={micros}"
            );
        }
    }

    #[test]
    fn rejects_wrong_length_payloads() {
        assert!(PgTimestamp::from_sql(&Type::TIMESTAMPTZ, &[0; 4]).is_err());
        assert!(PgTimestamp::from_sql(&Type::TIMESTAMPTZ, &[0; 9]).is_err());
    }

    #[test]
    fn encodes_postgres_epoch_as_zero() {
        let epoch = Timestamp::from_second(946_684_800).unwrap_or(Timestamp::UNIX_EPOCH);
        let mut buf = BytesMut::new();
        assert!(matches!(
            PgTimestamp(epoch).to_sql(&Type::TIMESTAMPTZ, &mut buf),
            Ok(IsNull::No)
        ));
        assert_eq!(&buf[..], &0_i64.to_be_bytes());
    }

    #[test]
    fn matches_postgres_types_wire_format_for_unix_epoch() {
        // 1970-01-01 is 946_684_800 s before the Postgres epoch.
        let mut buf = BytesMut::new();
        assert!(
            PgTimestamp(Timestamp::UNIX_EPOCH)
                .to_sql(&Type::TIMESTAMP, &mut buf)
                .is_ok()
        );
        assert_eq!(&buf[..], &(-PG_EPOCH_UNIX_MICROS).to_be_bytes());
    }

    #[test]
    fn truncates_pre_postgres_epoch_toward_postgres_epoch() {
        // 1 ns before 2000-01-01 truncates to the Postgres epoch itself.
        let value = Timestamp::new(946_684_799, 999_999_999).unwrap_or(Timestamp::UNIX_EPOCH);
        let expected = Timestamp::from_second(946_684_800).unwrap_or(Timestamp::UNIX_EPOCH);
        assert_eq!(round_trip(value), expected);
    }

    #[test]
    fn round_trips_jiff_extremes_to_microsecond_precision() {
        for value in [Timestamp::MIN, Timestamp::MAX] {
            let expected = Timestamp::from_microsecond(value.as_microsecond())
                .unwrap_or(Timestamp::UNIX_EPOCH);
            assert_eq!(round_trip(value), expected, "value={value}");
        }
    }
}
