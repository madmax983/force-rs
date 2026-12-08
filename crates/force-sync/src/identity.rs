//! Canonical identity types for synced records.

use crate::error::ForceSyncError;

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
    use super::SyncKey;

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
