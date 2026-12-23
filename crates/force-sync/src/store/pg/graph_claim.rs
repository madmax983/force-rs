//! Claims on the parent records that a Composite Graph apply writes.
//!
//! A graph apply upserts a child together with parents that have their own
//! apply tasks. The child holds only its own record's concurrency key, so a
//! parent's apply could otherwise run between the graph's prepare and its
//! finalize and be overwritten by an older parent payload. A claim closes
//! that window:
//!
//! - A child claims its pending parents only while none of their apply tasks
//!   is leased.
//! - While the claiming task is leased, an apply task of a claimed record
//!   defers.
//! - Claiming and the claim check take an advisory lock on the record key,
//!   so a task leased while a claim is being written sees that claim.
//! - Finalizing the claiming task releases its claims. A claim whose task is
//!   no longer leased holds nothing, so a crashed claimer blocks no one.

use crate::error::ForceSyncError;
use crate::identity::{JournalId, TaskId};

use super::PgStore;

impl PgStore {
    /// Claims `records` of `tenant` for the graph apply of `claimer_task_id`.
    ///
    /// Each record is an `(object_name, external_id)` pair. Returns `false`
    /// and claims nothing when an apply task of one of the records is leased,
    /// or when another leased task holds a claim on one of them.
    ///
    /// # Errors
    ///
    /// Returns an error if the database transaction fails.
    pub(crate) async fn claim_graph_records(
        &self,
        claimer_task_id: TaskId,
        tenant: &str,
        records: &[(String, String)],
    ) -> Result<bool, ForceSyncError> {
        let mut records = records.to_vec();
        // A stable lock order keeps two claimers from deadlocking.
        records.sort();
        records.dedup();

        let mut client = self.pool().get().await?;
        let transaction = client.transaction().await?;
        for (object_name, external_id) in &records {
            // Serialize with `graph_claim_blocks` on the record key. A task
            // leased after this point checks for claims only once this
            // transaction ends, so it sees the claim and defers. A task that
            // checked first is leased already and fails the check below.
            transaction
                .execute(
                    "select pg_advisory_xact_lock(hashtextextended($1 || chr(31) || $2 || chr(31) || $3, 0))",
                    &[&tenant, object_name, external_id],
                )
                .await?;
            // Lock the record's open apply tasks, so a lease cannot start
            // between this check and the commit of the claim.
            let open = transaction
                .query(
                    "select t.status
                     from sync_task t
                     join sync_journal j
                       on j.journal_id = (t.payload->>'journal_id')::bigint
                     where j.tenant = $1 and j.object_name = $2 and j.external_id = $3
                       and t.status in ('ready', 'leased')
                       and t.task_id <> $4
                     order by t.task_id
                     for update of t",
                    &[&tenant, object_name, external_id, &claimer_task_id],
                )
                .await?;
            if open.iter().any(|row| row.get::<_, &str>(0) == "leased") {
                transaction.rollback().await?;
                return Ok(false);
            }
            let claimed = transaction
                .query_opt(
                    "insert into sync_graph_claim
                         (tenant, object_name, external_id, claimer_task_id)
                     values ($1, $2, $3, $4)
                     on conflict (tenant, object_name, external_id) do update
                         set claimer_task_id = excluded.claimer_task_id,
                             created_at = now()
                         where sync_graph_claim.claimer_task_id = excluded.claimer_task_id
                            or not exists (
                                select 1 from sync_task t
                                where t.task_id = sync_graph_claim.claimer_task_id
                                  and t.status = 'leased'
                            )
                     returning claimer_task_id",
                    &[&tenant, object_name, external_id, &claimer_task_id],
                )
                .await?;
            if claimed.is_none() {
                transaction.rollback().await?;
                return Ok(false);
            }
        }
        transaction.commit().await?;
        Ok(true)
    }

    /// Returns whether another leased task holds a graph claim on a record.
    ///
    /// # Errors
    ///
    /// Returns an error if the database read fails.
    pub(crate) async fn graph_claim_blocks(
        &self,
        task_id: TaskId,
        tenant: &str,
        object_name: &str,
        external_id: &str,
    ) -> Result<bool, ForceSyncError> {
        let mut client = self.pool().get().await?;
        let transaction = client.transaction().await?;
        // Waits for a claim on this record that is being written, so the
        // check below sees it once it commits.
        transaction
            .execute(
                "select pg_advisory_xact_lock_shared(hashtextextended($1 || chr(31) || $2 || chr(31) || $3, 0))",
                &[&tenant, &object_name, &external_id],
            )
            .await?;
        let row = transaction
            .query_one(
                "select exists (
                     select 1
                     from sync_graph_claim c
                     join sync_task t on t.task_id = c.claimer_task_id
                     where c.tenant = $1 and c.object_name = $2 and c.external_id = $3
                       and c.claimer_task_id <> $4
                       and t.status = 'leased'
                 )",
                &[&tenant, &object_name, &external_id, &task_id],
            )
            .await?;
        transaction.commit().await?;
        Ok(row.get(0))
    }

    /// Releases every graph claim that `claimer_task_id` holds.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub(crate) async fn release_graph_claims(
        &self,
        claimer_task_id: TaskId,
    ) -> Result<u64, ForceSyncError> {
        Ok(self
            .pool()
            .get()
            .await?
            .execute(
                "delete from sync_graph_claim where claimer_task_id = $1",
                &[&claimer_task_id],
            )
            .await?)
    }

    /// Records the Postgres journal rows that a graph wrote for a parent.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub(crate) async fn record_graph_folded(
        &self,
        journal_ids: &[JournalId],
    ) -> Result<(), ForceSyncError> {
        if journal_ids.is_empty() {
            return Ok(());
        }
        self.pool()
            .get()
            .await?
            .execute(
                "insert into sync_graph_folded (journal_id)
                 select unnest($1::bigint[])
                 on conflict (journal_id) do nothing",
                &[&journal_ids],
            )
            .await?;
        Ok(())
    }

    /// Whether a graph already wrote this Postgres journal row.
    ///
    /// # Errors
    ///
    /// Returns an error if the database read fails.
    pub(crate) async fn graph_folded(&self, journal_id: JournalId) -> Result<bool, ForceSyncError> {
        let row = self
            .pool()
            .get()
            .await?
            .query_opt(
                "select 1 from sync_graph_folded where journal_id = $1",
                &[&journal_id],
            )
            .await?;
        Ok(row.is_some())
    }
}
