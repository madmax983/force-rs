//! Canonical identity types for synced records.

use std::error::Error;
use std::fmt;

use bytes::BytesMut;
use serde::{Deserialize, Serialize};
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type};

use crate::error::ForceSyncError;

/// Defines a row ID that Postgres and JSON see as a plain `bigint`.
macro_rules! row_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(i64);

        impl $name {
            /// Wraps a row ID read from the database.
            #[must_use]
            pub const fn new(id: i64) -> Self {
                Self(id)
            }

            /// The ID as an integer.
            #[must_use]
            pub const fn get(self) -> i64 {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl ToSql for $name {
            fn to_sql(
                &self,
                ty: &Type,
                out: &mut BytesMut,
            ) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
                self.0.to_sql(ty, out)
            }

            fn accepts(ty: &Type) -> bool {
                <i64 as ToSql>::accepts(ty)
            }

            tokio_postgres::types::to_sql_checked!();
        }

        impl<'a> FromSql<'a> for $name {
            fn from_sql(
                ty: &Type,
                raw: &'a [u8],
            ) -> Result<Self, Box<dyn Error + Sync + Send>> {
                i64::from_sql(ty, raw).map(Self)
            }

            fn accepts(ty: &Type) -> bool {
                <i64 as FromSql>::accepts(ty)
            }
        }
    };
}

row_id! {
    /// ID of a `sync_task` row, the unit that is leased and acknowledged.
    ///
    /// A [`JournalId`] is not accepted in its place:
    ///
    /// ```compile_fail,E0308
    /// # async fn example(store: force_sync::PgStore, journal_id: force_sync::JournalId) {
    /// let _ = store.ack_task(journal_id).await;
    /// # }
    /// ```
    TaskId
}

row_id! {
    /// ID of a `sync_journal` row, one recorded change.
    JournalId
}

/// Canonical identity for a synced record.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyncKey {
    tenant: String,
    object_name: String,
    external_id: String,
}

impl SyncKey {
    /// Creates a canonical identity from non-empty tenant, object, and external ID parts.
    ///
    /// # Errors
    ///
    /// Returns an error when any part is empty.
    pub fn new(
        tenant: impl Into<String>,
        object_name: impl Into<String>,
        external_id: impl Into<String>,
    ) -> Result<Self, ForceSyncError> {
        let tenant = tenant.into();
        let object_name = object_name.into();
        let external_id = external_id.into();

        if tenant.is_empty() {
            return Err(ForceSyncError::EmptySyncKeyPart { part: "tenant" });
        }

        if object_name.is_empty() {
            return Err(ForceSyncError::EmptySyncKeyPart {
                part: "object_name",
            });
        }

        if external_id.is_empty() {
            return Err(ForceSyncError::EmptySyncKeyPart {
                part: "external_id",
            });
        }

        Ok(Self {
            tenant,
            object_name,
            external_id,
        })
    }

    /// Returns the tenant identifier.
    #[must_use]
    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// Returns the synced object name.
    #[must_use]
    pub fn object_name(&self) -> &str {
        &self.object_name
    }

    /// Returns the canonical external ID.
    #[must_use]
    pub fn external_id(&self) -> &str {
        &self.external_id
    }
}

#[cfg(test)]
mod tests {
    use super::{JournalId, SyncKey, TaskId};
    use bytes::BytesMut;
    use tokio_postgres::types::{FromSql, ToSql, Type};

    #[test]
    fn row_ids_serialize_as_plain_integers() {
        let Ok(json) = serde_json::to_string(&TaskId::new(42)) else {
            panic!("task ID should serialize");
        };
        assert_eq!(json, "42");
        let Ok(id) = serde_json::from_str::<TaskId>("42") else {
            panic!("task ID should deserialize");
        };
        assert_eq!(id, TaskId::new(42));
        assert_eq!(JournalId::new(7).to_string(), "7");
    }

    #[test]
    fn row_ids_use_the_bigint_wire_format() {
        assert!(<JournalId as ToSql>::accepts(&Type::INT8));
        assert!(!<JournalId as ToSql>::accepts(&Type::TEXT));
        assert!(<JournalId as FromSql>::accepts(&Type::INT8));
        let mut buf = BytesMut::new();
        assert!(JournalId::new(7).to_sql(&Type::INT8, &mut buf).is_ok());
        assert_eq!(&buf[..], &7_i64.to_be_bytes());
        let Ok(read) = JournalId::from_sql(&Type::INT8, &buf) else {
            panic!("journal ID should decode");
        };
        assert_eq!(read.get(), 7);
    }

    #[test]
    fn sync_key_requires_non_empty_parts() {
        let Err(err) = SyncKey::new("", "Account", "abc") else {
            panic!("empty tenant should fail");
        };

        assert!(err.to_string().contains("tenant"));
    }

    #[test]
    fn sync_key_rejects_each_empty_part_by_name() {
        for (parts, expected) in [
            (("t", "", "abc"), "object_name"),
            (("t", "Account", ""), "external_id"),
        ] {
            let Err(err) = SyncKey::new(parts.0, parts.1, parts.2) else {
                panic!("{expected} should be required");
            };
            assert!(err.to_string().contains(expected), "{err}");
        }
    }

    #[test]
    fn sync_key_accessors_return_each_part() {
        let Ok(key) = SyncKey::new("tenant-1", "Account", "EXT-42") else {
            panic!("valid parts");
        };
        assert_eq!(key.tenant(), "tenant-1");
        assert_eq!(key.object_name(), "Account");
        assert_eq!(key.external_id(), "EXT-42");
    }
}
