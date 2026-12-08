//! The `MERGE` that applies one change batch to the snapshot table.
//!
//! iceberg-rust 0.9 cannot write row-level deletes, so the sink lands each
//! batch in the change table and hands this statement to a SQL engine that
//! can. [`AthenaMergeRunner`](super::AthenaMergeRunner) runs it on Amazon
//! Athena; any engine with Trino-style `MERGE` on Iceberg works through
//! [`MergeRunner`].

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::table::{BATCH_COLUMN, FIELDS_COLUMN, OP_COLUMN};
use crate::error::{LakeError, Result};

/// Where the tables live, as the SQL engine names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeTarget {
    /// Catalog, such as `s3tablescatalog/my-bucket` on Athena.
    pub catalog: String,
    /// Database: the S3 Tables namespace.
    pub database: String,
}

/// Runs one SQL statement to completion.
#[async_trait]
pub trait MergeRunner: Send + Sync {
    /// Runs `sql` and waits until it finishes.
    ///
    /// # Errors
    ///
    /// Returns [`LakeError::Merge`] if the statement fails, or an error from
    /// the engine's client.
    async fn run(&self, sql: &str) -> Result<()>;
}

/// The `MERGE` of change batch `batch` into `base_table`.
///
/// A delete row deletes the record. An upsert row updates each column named
/// in its `_sf_fields` and keeps the others, or inserts the record when the
/// snapshot table lacks it. Running the same batch twice gives the same
/// table, so a batch whose `MERGE` was lost can run again.
#[must_use]
pub fn merge_sql(
    target: &MergeTarget,
    base_table: &str,
    changes_table: &str,
    columns: &[String],
    batch: i64,
) -> String {
    let qualified = |table: &str| {
        format!(
            "{}.{}.{}",
            ident(&target.catalog),
            ident(&target.database),
            ident(table)
        )
    };
    let id = ident("Id");
    let op = ident(OP_COLUMN);
    let fields = ident(FIELDS_COLUMN);

    let updates: Vec<String> = columns
        .iter()
        .filter(|column| column.as_str() != "Id")
        .map(|column| {
            let col = ident(column);
            format!(
                "{col} = CASE WHEN strpos(s.{fields}, {}) > 0 THEN s.{col} ELSE t.{col} END",
                literal(&format!(",{column},"))
            )
        })
        .collect();
    let insert_columns: Vec<String> = columns.iter().map(|c| ident(c)).collect();
    let insert_values: Vec<String> = columns.iter().map(|c| format!("s.{}", ident(c))).collect();

    let mut sql = format!(
        "MERGE INTO {} AS t\nUSING (SELECT * FROM {} WHERE {} = {batch}) AS s\nON t.{id} = s.{id}\n\
         WHEN MATCHED AND s.{op} = 'D' THEN DELETE\n",
        qualified(base_table),
        qualified(changes_table),
        ident(BATCH_COLUMN),
    );
    if !updates.is_empty() {
        sql.push_str("WHEN MATCHED THEN UPDATE SET ");
        sql.push_str(&updates.join(", "));
        sql.push('\n');
    }
    let _ = write!(
        sql,
        "WHEN NOT MATCHED AND s.{op} = 'U' THEN INSERT ({}) VALUES ({})",
        insert_columns.join(", "),
        insert_values.join(", ")
    );
    sql
}

/// A double-quoted SQL identifier.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A single-quoted SQL string literal.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// A [`MergeRunner`] that records each statement, for tests.
#[derive(Debug, Clone, Default)]
pub struct MockMergeRunner {
    statements: Arc<Mutex<Vec<String>>>,
    fail: Arc<std::sync::atomic::AtomicBool>,
}

impl MockMergeRunner {
    /// A runner that accepts every statement.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The statements run so far, in order (failed ones included).
    #[must_use]
    pub fn statements(&self) -> Vec<String> {
        self.statements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Makes later statements fail (or succeed again).
    pub fn set_fail(&self, fail: bool) {
        self.fail.store(fail, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl MergeRunner for MockMergeRunner {
    async fn run(&self, sql: &str) -> Result<()> {
        self.statements
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(sql.to_owned());
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(LakeError::merge("mock merge failure"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> MergeTarget {
        MergeTarget {
            catalog: "s3tablescatalog/lake".to_owned(),
            database: "analytics".to_owned(),
        }
    }

    fn cols(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn merge_sql_updates_only_set_columns_and_inserts_new_rows() {
        let sql = merge_sql(
            &target(),
            "Account",
            "Account_changes",
            &cols(&["Id", "Name", "Phone"]),
            4,
        );
        assert_eq!(
            sql,
            "MERGE INTO \"s3tablescatalog/lake\".\"analytics\".\"Account\" AS t\n\
             USING (SELECT * FROM \"s3tablescatalog/lake\".\"analytics\".\"Account_changes\" WHERE \"_sf_batch\" = 4) AS s\n\
             ON t.\"Id\" = s.\"Id\"\n\
             WHEN MATCHED AND s.\"_sf_op\" = 'D' THEN DELETE\n\
             WHEN MATCHED THEN UPDATE SET \
             \"Name\" = CASE WHEN strpos(s.\"_sf_fields\", ',Name,') > 0 THEN s.\"Name\" ELSE t.\"Name\" END, \
             \"Phone\" = CASE WHEN strpos(s.\"_sf_fields\", ',Phone,') > 0 THEN s.\"Phone\" ELSE t.\"Phone\" END\n\
             WHEN NOT MATCHED AND s.\"_sf_op\" = 'U' THEN INSERT (\"Id\", \"Name\", \"Phone\") \
             VALUES (s.\"Id\", s.\"Name\", s.\"Phone\")"
        );
    }

    #[test]
    fn merge_sql_without_non_key_columns_has_no_update_clause() {
        let sql = merge_sql(&target(), "T", "T_changes", &cols(&["Id"]), 1);
        assert!(!sql.contains("UPDATE SET"), "{sql}");
        assert!(sql.ends_with("INSERT (\"Id\") VALUES (s.\"Id\")"), "{sql}");
    }

    #[test]
    fn identifiers_and_literals_are_escaped() {
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(literal("it's"), "'it''s'");
    }

    #[tokio::test]
    async fn mock_runner_records_and_can_fail() {
        let runner = MockMergeRunner::new();
        runner.run("A").await.unwrap();
        runner.set_fail(true);
        let err = runner.run("B").await.unwrap_err();
        assert!(matches!(err, LakeError::Merge(_)));
        assert_eq!(runner.statements(), ["A", "B"]);
    }
}
