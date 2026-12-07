//! One-way Salesforce → S3 Tables / Apache Iceberg analytics sink.
//!
//! Snapshots Salesforce objects into Apache Iceberg tables on Amazon S3 Tables,
//! and (feature `cdc`) keeps them current from Change Data Capture events.
//! Data flows one way, Salesforce → lake; the lake never writes back.
//!
//! # Scope
//!
//! * **Snapshot.** [`SnapshotSink`] takes a full snapshot of an object with
//!   the Bulk API and appends it. iceberg-rust has no row-level deletes.
//! * **CDC** (feature `cdc`). `cdc::CdcSink` lands change events in a change
//!   table and applies each batch with a `MERGE` on Athena (ADR-043).
//!
//! # Pipeline
//!
//! ```text
//! describe → Iceberg schema → Arrow schema → Bulk query → RecordBatch
//!          → Parquet bytes → LakeCatalog::commit_snapshot
//! ```
//!
//! The type mapping is [`force::schema::generate_iceberg_schema`]; this crate
//! adds Arrow, Parquet and the catalog.
//!
//! # Example
//!
//! ```no_run
//! use force_lake::{LakeConfig, MockCatalog, SnapshotSink};
//!
//! # async fn run<A: force::auth::Authenticator>(client: force::client::ForceClient<A>)
//! # -> force_lake::Result<()> {
//! let config = LakeConfig::builder()
//!     .namespace("analytics")
//!     .table_bucket_arn("arn:aws:s3tables:us-east-1:123456789012:bucket/lake")
//!     .warehouse("s3://lake/warehouse")
//!     .region("us-east-1")
//!     .target_objects(["Account", "Opportunity"])
//!     .build()?;
//!
//! let sink = SnapshotSink::new(client, config, MockCatalog::new());
//! let report = sink.snapshot_object("Account").await?;
//! println!("wrote {} records", report.record_count);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::redundant_pub_crate)]
#![allow(clippy::missing_errors_doc)]
#![allow(clippy::missing_const_for_fn)]
#![allow(clippy::module_name_repetitions)]
#![allow(clippy::too_many_lines)]
#![allow(clippy::option_if_let_else)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub(crate) mod catalog;
#[cfg(feature = "cdc")]
pub mod cdc;
pub(crate) mod config;
pub(crate) mod error;
pub(crate) mod parquet_writer;
pub(crate) mod record_batch;
pub(crate) mod schema_map;
pub(crate) mod snapshot;

#[cfg(test)]
pub(crate) mod test_fixtures;

pub use catalog::{LakeCatalog, MockCatalog, MockCatalogLog, S3TablesCatalog, SnapshotData};
pub use config::{LakeConfig, LakeConfigBuilder, PartitionPeriod};
pub use error::{LakeError, Result};
pub use parquet_writer::write_parquet;
pub use record_batch::build_record_batch;
pub use schema_map::{
    MappedSchema, arrow_schema_from_iceberg, iceberg_schema_from_describe, map_schema,
};
pub use snapshot::{SnapshotReport, SnapshotSink};

/// Returns the crate version for smoke tests and runtime diagnostics.
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
