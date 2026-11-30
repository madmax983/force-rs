//! `PostgreSQL` `timestamptz` bridge for [`jiff::Timestamp`].
//!
//! `postgres-types` has no `jiff` 1.x integration, so timestamps cross the
//! driver boundary as [`SystemTime`], which it supports natively for
//! `timestamp` and `timestamptz`. Postgres stores microseconds, so
//! sub-microsecond precision is truncated on write, as before.

use std::error::Error;
use std::time::SystemTime;

use bytes::BytesMut;
use jiff::Timestamp;
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};

type BoxError = Box<dyn Error + Sync + Send>;

/// A [`Timestamp`] that binds to and reads from `timestamptz` columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PgTimestamp(pub(crate) Timestamp);

impl From<Timestamp> for PgTimestamp {
    fn from(value: Timestamp) -> Self {
        Self(value)
    }
}

impl From<PgTimestamp> for Timestamp {
    fn from(value: PgTimestamp) -> Self {
        value.0
    }
}

impl ToSql for PgTimestamp {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, BoxError> {
        SystemTime::try_from(self.0)?.to_sql(ty, out)
    }

    fn accepts(ty: &Type) -> bool {
        <SystemTime as ToSql>::accepts(ty)
    }

    to_sql_checked!();
}

impl<'a> FromSql<'a> for PgTimestamp {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, BoxError> {
        let system_time = SystemTime::from_sql(ty, raw)?;
        Ok(Self(Timestamp::try_from(system_time)?))
    }

    fn accepts(ty: &Type) -> bool {
        <SystemTime as FromSql>::accepts(ty)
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
        let raw = i64::MAX.to_be_bytes();
        assert!(PgTimestamp::from_sql(&Type::TIMESTAMPTZ, &raw).is_err());
    }
}
