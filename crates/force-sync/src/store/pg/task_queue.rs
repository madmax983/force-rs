//! Task queue helpers for the `PostgreSQL` sync store.

use crate::identity::{JournalId, TaskId};
use std::convert::TryFrom;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use tokio_postgres::GenericClient;

use crate::error::ForceSyncError;

use super::PgStore;
use super::time::PgTimestamp;

/// A leased task returned from the task queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasedTask {
    /// The leased task ID.
    pub task_id: TaskId,
    /// The worker that owns the lease.
    pub lease_owner: String,
    /// When the lease expires.
    pub lease_until: Timestamp,
}

struct LeaseDeadline {
    lease_until: Timestamp,
}

fn compute_lease_deadline(lease_for: Duration) -> Result<LeaseDeadline, ForceSyncError> {
    let secs =
        i64::try_from(lease_for.as_secs()).map_err(|_| ForceSyncError::InvalidLeaseDuration)?;
    let nanos = i64::from(lease_for.subsec_nanos());

    let nanos = i32::try_from(nanos).map_err(|_| ForceSyncError::InvalidLeaseDuration)?;
    let duration = SignedDuration::new(secs, nanos);

    let lease_until = Timestamp::now()
        .checked_add(duration)
        .map_err(|_| ForceSyncError::InvalidLeaseDuration)?;

    Ok(LeaseDeadline { lease_until })
}

async fn enqueue_apply_task_query<C>(
    client: &C,
    journal_id: JournalId,
    priority: i32,
) -> Result<TaskId, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let journal_key = journal_id.to_string();
    let row = client
        .query_one(
            "insert into sync_task (status, task_kind, target_key, priority, payload)
             values ('ready', 'apply', $1::text, $2, jsonb_build_object('journal_id', $1))
             returning task_id",
            &[&journal_key, &priority],
        )
        .await?;

    Ok(row.get(0))
}

async fn lease_ready_tasks_query<C>(
    client: &C,
    worker_id: &str,
    limit: i64,
    lease_until: &LeaseDeadline,
) -> Result<Vec<LeasedTask>, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    let rows = client
        .query(
            "with claimed as (
                select task_id
                from sync_task
                where status = 'ready'
                  and next_attempt_at <= now()
                  and (lease_until is null or lease_until <= now())
                order by priority desc, next_attempt_at asc, task_id asc
                for update skip locked
                limit $2
            )
            update sync_task
            set status = 'leased',
                lease_owner = $1,
                lease_until = $3::timestamptz,
                attempt_count = attempt_count + 1,
                updated_at = now()
            from claimed
            where sync_task.task_id = claimed.task_id
            returning sync_task.task_id",
            &[&worker_id, &limit, &PgTimestamp(lease_until.lease_until)],
        )
        .await?;

    Ok(rows
        .into_iter()
        .map(|row| LeasedTask {
            task_id: row.get(0),
            lease_owner: worker_id.to_owned(),
            lease_until: lease_until.lease_until,
        })
        .collect())
}

async fn update_task_status_unguarded<C>(
    client: &C,
    task_id: TaskId,
    status: &str,
    last_error: Option<&str>,
    next_attempt_at: Option<Timestamp>,
) -> Result<u64, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    Ok(client
        .execute(
            "update sync_task
                 set status = $2,
                     last_error = $3,
                     next_attempt_at = coalesce($4::timestamptz, next_attempt_at),
                     lease_owner = null,
                     lease_until = null,
                     updated_at = now()
                 where task_id = $1",
            &[
                &task_id,
                &status,
                &last_error,
                &next_attempt_at.map(PgTimestamp),
            ],
        )
        .await?)
}

async fn update_task_status_guarded<C>(
    client: &C,
    task_id: TaskId,
    status: &str,
    last_error: Option<&str>,
    next_attempt_at: Option<Timestamp>,
    worker_id: &str,
) -> Result<u64, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    Ok(client
        .execute(
            "update sync_task
                 set status = $2,
                     last_error = $3,
                     next_attempt_at = coalesce($4::timestamptz, next_attempt_at),
                     lease_owner = null,
                     lease_until = null,
                     updated_at = now()
                 where task_id = $1
                   and status = 'leased'
                   and lease_owner = $5",
            &[
                &task_id,
                &status,
                &last_error,
                &next_attempt_at.map(PgTimestamp),
                &worker_id,
            ],
        )
        .await?)
}

async fn update_task_status<C>(
    client: &C,
    task_id: TaskId,
    status: &str,
    last_error: Option<&str>,
    next_attempt_at: Option<Timestamp>,
    expected_lease_owner: Option<&str>,
) -> Result<u64, ForceSyncError>
where
    C: GenericClient + Sync + ?Sized,
{
    match expected_lease_owner {
        Some(worker_id) => {
            update_task_status_guarded(
                client,
                task_id,
                status,
                last_error,
                next_attempt_at,
                worker_id,
            )
            .await
        }
        None => {
            update_task_status_unguarded(client, task_id, status, last_error, next_attempt_at).await
        }
    }
}

impl PgStore {
    /// Enqueues an apply task for a journal row.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn enqueue_apply_task(
        &self,
        journal_id: JournalId,
        priority: i32,
    ) -> Result<TaskId, ForceSyncError> {
        let client = self.pool().get().await?;
        enqueue_apply_task_query(&**client, journal_id, priority).await
    }

    /// Leases ready tasks for a worker.
    ///
    /// # Errors
    ///
    /// Returns an error if the lease duration is invalid or the database write fails.
    pub async fn lease_ready_tasks(
        &self,
        worker_id: &str,
        limit: i64,
        lease_for: Duration,
    ) -> Result<Vec<LeasedTask>, ForceSyncError> {
        let lease_deadline = compute_lease_deadline(lease_for)?;
        let client = self.pool().get().await?;
        lease_ready_tasks_query(&**client, worker_id, limit, &lease_deadline).await
    }

    /// Leases ready tasks, and reclaims expired leases that `worker_id` holds.
    ///
    /// [`Self::lease_ready_tasks`] never returns a `leased` row, so a worker
    /// that crashes before it settles its batch strands those tasks. This
    /// lease also takes back each `leased` row of `worker_id` whose lease has
    /// expired. It never takes a row that another owner holds.
    ///
    /// # Errors
    ///
    /// Returns an error if the lease duration is invalid or the database write fails.
    pub async fn lease_ready_or_expired_tasks(
        &self,
        worker_id: &str,
        limit: i64,
        lease_for: Duration,
    ) -> Result<Vec<LeasedTask>, ForceSyncError> {
        let lease_until = compute_lease_deadline(lease_for)?.lease_until;
        let client = self.pool().get().await?;
        let rows = client
            .query(
                "with claimed as (
                    select task_id
                    from sync_task
                    where (status = 'ready'
                           and next_attempt_at <= now()
                           and (lease_until is null or lease_until <= now()))
                       or (status = 'leased'
                           and lease_owner = $1
                           and lease_until <= now())
                    order by priority desc, next_attempt_at asc, task_id asc
                    for update skip locked
                    limit $2
                )
                update sync_task
                set status = 'leased',
                    lease_owner = $1,
                    lease_until = $3::timestamptz,
                    attempt_count = attempt_count + 1,
                    updated_at = now()
                from claimed
                where sync_task.task_id = claimed.task_id
                returning sync_task.task_id",
                &[&worker_id, &limit, &PgTimestamp(lease_until)],
            )
            .await?;

        Ok(rows
            .into_iter()
            .map(|row| LeasedTask {
                task_id: row.get(0),
                lease_owner: worker_id.to_owned(),
                lease_until,
            })
            .collect())
    }

    /// Acknowledges a completed task administratively, without lease-owner checks.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn ack_task(&self, task_id: TaskId) -> Result<u64, ForceSyncError> {
        let client = self.pool().get().await?;
        update_task_status(&**client, task_id, "done", None, None, None).await
    }

    /// Acknowledges a completed task for the current lease owner.
    ///
    /// Returns `0` if the task is no longer leased by `worker_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn ack_task_for_worker(
        &self,
        worker_id: &str,
        task_id: TaskId,
    ) -> Result<u64, ForceSyncError> {
        let client = self.pool().get().await?;
        update_task_status(&**client, task_id, "done", None, None, Some(worker_id)).await
    }

    /// Marks a task for retry at a future time administratively, without lease-owner checks.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn retry_task(
        &self,
        task_id: TaskId,
        next_attempt_at: Timestamp,
        error: impl AsRef<str>,
    ) -> Result<u64, ForceSyncError> {
        let error = error.as_ref().to_owned();
        let client = self.pool().get().await?;
        update_task_status(
            &**client,
            task_id,
            "ready",
            Some(&error),
            Some(next_attempt_at),
            None,
        )
        .await
    }

    /// Marks a task for retry for the current lease owner.
    ///
    /// Returns `0` if the task is no longer leased by `worker_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn retry_task_for_worker(
        &self,
        worker_id: &str,
        task_id: TaskId,
        next_attempt_at: Timestamp,
        error: impl AsRef<str>,
    ) -> Result<u64, ForceSyncError> {
        let error = error.as_ref().to_owned();
        let client = self.pool().get().await?;
        update_task_status(
            &**client,
            task_id,
            "ready",
            Some(&error),
            Some(next_attempt_at),
            Some(worker_id),
        )
        .await
    }

    /// Marks a task as failed administratively, without lease-owner checks.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn fail_task(
        &self,
        task_id: TaskId,
        error: impl AsRef<str>,
    ) -> Result<u64, ForceSyncError> {
        let error = error.as_ref().to_owned();
        let client = self.pool().get().await?;
        update_task_status(&**client, task_id, "failed", Some(&error), None, None).await
    }

    /// Marks a task as failed for the current lease owner.
    ///
    /// Returns `0` if the task is no longer leased by `worker_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn fail_task_for_worker(
        &self,
        worker_id: &str,
        task_id: TaskId,
        error: impl AsRef<str>,
    ) -> Result<u64, ForceSyncError> {
        let error = error.as_ref().to_owned();
        let client = self.pool().get().await?;
        update_task_status(
            &**client,
            task_id,
            "failed",
            Some(&error),
            None,
            Some(worker_id),
        )
        .await
    }

    /// Returns the sync key of each apply task in `task_ids`.
    ///
    /// The key is `(tenant, object_name, external_id)` from the journal row.
    /// A task with no journal row is returned with no key. Rows come back in
    /// ascending task ID order.
    ///
    /// # Errors
    ///
    /// Returns an error if the database read fails.
    pub async fn apply_task_keys(
        &self,
        task_ids: &[TaskId],
    ) -> Result<Vec<(TaskId, Option<(String, String, String)>)>, ForceSyncError> {
        let client = self.pool().get().await?;
        let rows = client
            .query(
                "select t.task_id, j.tenant, j.object_name, j.external_id
                 from sync_task t
                 left join sync_journal j
                   on (t.payload->>'journal_id')::bigint = j.journal_id
                 where t.task_id = any($1)
                 order by t.task_id asc",
                &[&task_ids],
            )
            .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                let tenant: Option<String> = row.get(1);
                let object_name: Option<String> = row.get(2);
                let external_id: Option<String> = row.get(3);
                let key = match (tenant, object_name, external_id) {
                    (Some(tenant), Some(object_name), Some(external_id)) => {
                        Some((tenant, object_name, external_id))
                    }
                    _ => None,
                };
                (row.get(0), key)
            })
            .collect())
    }

    /// Enqueues an apply task inside an existing transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn enqueue_apply_task_in_tx<C>(
        client: &C,
        journal_id: JournalId,
        priority: i32,
    ) -> Result<TaskId, ForceSyncError>
    where
        C: GenericClient + Sync + ?Sized,
    {
        enqueue_apply_task_query(client, journal_id, priority).await
    }

    /// Leases ready tasks inside an existing transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if the lease duration is invalid or the database write fails.
    pub async fn lease_ready_tasks_in_tx<C>(
        client: &C,
        worker_id: &str,
        limit: i64,
        lease_for: Duration,
    ) -> Result<Vec<LeasedTask>, ForceSyncError>
    where
        C: GenericClient + Sync + ?Sized,
    {
        let lease_deadline = compute_lease_deadline(lease_for)?;
        lease_ready_tasks_query(client, worker_id, limit, &lease_deadline).await
    }

    /// Acknowledges a completed task inside an existing transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn ack_task_in_tx<C>(client: &C, task_id: TaskId) -> Result<u64, ForceSyncError>
    where
        C: GenericClient + Sync + ?Sized,
    {
        update_task_status(client, task_id, "done", None, None, None).await
    }

    /// Marks a task for retry inside an existing transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn retry_task_in_tx<C>(
        client: &C,
        task_id: TaskId,
        next_attempt_at: Timestamp,
        error: impl AsRef<str>,
    ) -> Result<u64, ForceSyncError>
    where
        C: GenericClient + Sync + ?Sized,
    {
        let error = error.as_ref().to_owned();
        update_task_status(
            client,
            task_id,
            "ready",
            Some(&error),
            Some(next_attempt_at),
            None,
        )
        .await
    }

    /// Marks a task as failed inside an existing transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if the database write fails.
    pub async fn fail_task_in_tx<C>(
        client: &C,
        task_id: TaskId,
        error: impl AsRef<str>,
    ) -> Result<u64, ForceSyncError>
    where
        C: GenericClient + Sync + ?Sized,
    {
        let error = error.as_ref().to_owned();
        update_task_status(client, task_id, "failed", Some(&error), None, None).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::Timestamp;

    use super::compute_lease_deadline;

    #[test]
    fn lease_deadline_keeps_datetime_type() {
        let before = Timestamp::now();
        let deadline = compute_lease_deadline(Duration::from_secs(5))
            .unwrap_or_else(|error| panic!("unexpected lease deadline error: {error}"));
        let after = Timestamp::now();

        let _: jiff::Timestamp = deadline.lease_until;
        assert!(deadline.lease_until >= before);
        assert!(deadline.lease_until <= after + jiff::SignedDuration::from_secs(5));
    }
}
