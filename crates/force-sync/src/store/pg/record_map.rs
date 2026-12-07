//! Salesforce record ID map for sparse CDC events.
//!
//! A Salesforce update or delete change event names its changed fields only.
//! It usually carries no external ID, so capture resolves the record key from
//! the record ID in the event header.

use tokio_postgres::GenericClient;

use serde_json::Value;

use crate::{error::ForceSyncError, model::ChangeOperation};

use super::PgStore;

impl PgStore {
    /// Stores the merged state of a record after an applied change.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub(crate) async fn put_record_state(
        &self,
        tenant: &str,
        object_name: &str,
        external_id: &str,
        payload: &Value,
    ) -> Result<(), ForceSyncError> {
        let payload = payload.to_string();
        self.pool()
            .get()
            .await?
            .execute(
                "insert into sync_record_state (tenant, object_name, external_id, payload)
                 values ($1, $2, $3, $4::text::jsonb)
                 on conflict (tenant, object_name, external_id) do update
                     set payload = excluded.payload,
                         updated_at = now()",
                &[&tenant, &object_name, &external_id, &payload],
            )
            .await?;
        Ok(())
    }
}

/// The latest Postgres change of one record, from the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JournalChange {
    /// Whether the change upserts or deletes the record.
    pub(crate) operation: ChangeOperation,
    /// The journal payload.
    pub(crate) payload: Value,
    /// The stored source cursor, such as `postgres-lsn:...`.
    pub(crate) source_cursor: String,
    /// The stored hash of the journal payload.
    pub(crate) payload_hash: Vec<u8>,
}

impl PgStore {
    /// Reads the merged state of a record, if one is stored.
    ///
    /// # Errors
    ///
    /// Returns an error if the database read fails or the payload is not JSON.
    pub(crate) async fn get_record_state(
        &self,
        tenant: &str,
        object_name: &str,
        external_id: &str,
    ) -> Result<Option<Value>, ForceSyncError> {
        let row = self
            .pool()
            .get()
            .await?
            .query_opt(
                "select payload::text from sync_record_state
                 where tenant = $1 and object_name = $2 and external_id = $3",
                &[&tenant, &object_name, &external_id],
            )
            .await?;
        row.map(|row| serde_json::from_str(row.get::<_, &str>(0)))
            .transpose()
            .map_err(ForceSyncError::from)
    }

    /// Finds the journal row of a record's Postgres change by its cursor.
    ///
    /// # Errors
    ///
    /// Returns an error if the database read fails.
    pub(crate) async fn postgres_journal_id(
        &self,
        tenant: &str,
        object_name: &str,
        external_id: &str,
        source_cursor: &str,
    ) -> Result<Option<i64>, ForceSyncError> {
        let row = self
            .pool()
            .get()
            .await?
            .query_opt(
                "select journal_id from sync_journal
                 where tenant = $1 and object_name = $2 and external_id = $3
                   and source = 'postgres' and source_cursor = $4",
                &[&tenant, &object_name, &external_id, &source_cursor],
            )
            .await?;
        Ok(row.map(|row| row.get(0)))
    }

    /// Reads the Postgres changes journaled for a record after `after_cursor`.
    ///
    /// `after_cursor` is the stored Postgres cursor of the last change the
    /// record's sync link applied. With no cursor, every Postgres change is
    /// returned. Rows come back oldest first.
    ///
    /// # Errors
    ///
    /// Returns an error if the database read fails or a stored value is
    /// invalid.
    pub(crate) async fn pending_postgres_changes(
        &self,
        tenant: &str,
        object_name: &str,
        external_id: &str,
        after_cursor: Option<&str>,
    ) -> Result<Vec<JournalChange>, ForceSyncError> {
        let rows = self
            .pool()
            .get()
            .await?
            .query(
                "select operation, payload::text, source_cursor, payload_hash
                 from sync_journal
                 where tenant = $1 and object_name = $2 and external_id = $3
                   and source = 'postgres'
                   and journal_id > coalesce((
                       select applied.journal_id
                       from sync_journal applied
                       where applied.tenant = $1
                         and applied.object_name = $2
                         and applied.external_id = $3
                         and applied.source = 'postgres'
                         and applied.source_cursor = $4
                   ), 0)
                 order by journal_id asc",
                &[&tenant, &object_name, &external_id, &after_cursor],
            )
            .await?;
        rows.iter().map(journal_change).collect()
    }
}

fn journal_change(row: &tokio_postgres::Row) -> Result<JournalChange, ForceSyncError> {
    let operation = match row.get::<_, &str>(0) {
        "upsert" => ChangeOperation::Upsert,
        "delete" => ChangeOperation::Delete,
        other => {
            return Err(ForceSyncError::InvalidStoredValue {
                field: "operation",
                value: other.to_owned(),
            });
        }
    };
    Ok(JournalChange {
        operation,
        payload: serde_json::from_str(row.get::<_, &str>(1))?,
        source_cursor: row.get(2),
        payload_hash: row.get(3),
    })
}

/// Remembers which external ID keys a Salesforce record.
///
/// # Errors
///
/// Returns an error if the database write fails.
pub(crate) async fn remember_salesforce_record_in_tx<C>(
    client: &C,
    tenant: &str,
    object_name: &str,
    salesforce_id: &str,
    external_id: &str,
) -> Result<(), ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    client
        .execute(
            "insert into sync_salesforce_record (tenant, object_name, salesforce_id, external_id)
             values ($1, $2, $3, $4)
             on conflict (tenant, object_name, salesforce_id) do update
                 set external_id = excluded.external_id,
                     updated_at = now()
                 where sync_salesforce_record.external_id is distinct from excluded.external_id",
            &[&tenant, &object_name, &salesforce_id, &external_id],
        )
        .await?;
    Ok(())
}

/// Finds the external ID of a Salesforce record.
///
/// A record that an earlier change event named is in the record map. A record
/// created from Postgres is known only by its sync link. The map wins when
/// both know the record.
///
/// # Errors
///
/// Returns an error if the database query fails.
pub(crate) async fn external_id_for_salesforce_record_in_tx<C>(
    client: &C,
    tenant: &str,
    object_name: &str,
    salesforce_id: &str,
) -> Result<Option<String>, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let row = client
        .query_opt(
            "select external_id from (
                 select external_id, 0 as source_rank, now() as updated_at
                 from sync_salesforce_record
                 where tenant = $1 and object_name = $2 and salesforce_id = $3
                 union all
                 select external_id, 1 as source_rank, updated_at
                 from sync_link
                 where tenant = $1 and object_name = $2 and salesforce_id = $3
             ) as known
             order by source_rank, updated_at desc
             limit 1",
            &[&tenant, &object_name, &salesforce_id],
        )
        .await?;
    Ok(row.map(|row| row.get(0)))
}
