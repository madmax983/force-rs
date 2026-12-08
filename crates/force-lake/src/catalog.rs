//! Catalog abstraction for committing Salesforce snapshots as Iceberg tables.
//!
//! [`LakeCatalog`] is the seam between the pure snapshot pipeline (describe →
//! schema → record batches → Parquet) and a physical Iceberg catalog. Two
//! implementations are provided:
//!
//! * [`MockCatalog`] — an in-memory double that records every call, used by the
//!   snapshot orchestration tests.
//! * [`S3TablesCatalog`] — a real catalog binding backed by the dedicated
//!   `iceberg-catalog-s3tables` crate (SigV4-signed Amazon S3 Tables REST).
//!
//! # S3 Tables and the append commit
//!
//! [`S3TablesCatalog::from_config`] builds the real
//! [`iceberg_catalog_s3tables::S3TablesCatalog`] from a [`LakeConfig`]
//! (table-bucket ARN + single-level namespace), and [`S3TablesCatalog`] drives it
//! through iceberg-rust's generic [`iceberg::Catalog`] trait so the rest of the
//! pipeline stays catalog-agnostic. [`S3TablesCatalog::ensure_table`] creates the
//! (single-level) namespace and table, and [`S3TablesCatalog::commit_snapshot`]
//! stages the Parquet payload to the table's data location via
//! [`iceberg::io::FileIO`], then builds the Iceberg [`iceberg::spec::DataFile`]
//! manifest entry and issues a `fast_append` metadata commit through the catalog.
//!
//! Enabling the real S3 Tables catalog required bumping the workspace MSRV to
//! rustc 1.92 (see ADR-030).
//!
//! Snapshots are **append / full-partition overwrite** only: iceberg-rust 0.9 has
//! no row-level (positional / equality) delete support here, so per-row deletes
//! are out of scope and deletes are modelled as full-partition rewrites.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use iceberg::spec::{
    DataContentType, DataFileBuilder, DataFileFormat, Schema as IcebergSchema, Struct,
};
use iceberg::transaction::{ApplyTransactionAction, Transaction};
use iceberg::{Catalog, CatalogBuilder, NamespaceIdent, TableCreation, TableIdent};
use iceberg_catalog_s3tables::{S3TABLES_CATALOG_PROP_TABLE_BUCKET_ARN, S3TablesCatalogBuilder};

use crate::config::LakeConfig;
use crate::error::{LakeError, Result};

/// A staged snapshot payload ready to be committed to a table.
#[derive(Debug, Clone)]
pub struct SnapshotData {
    /// The target table name (single object per table).
    pub table: String,
    /// The encoded Parquet bytes for this snapshot.
    pub parquet: Vec<u8>,
    /// The number of records represented by [`Self::parquet`].
    pub record_count: usize,
    /// Properties stored in the Iceberg snapshot summary of this commit. The
    /// CDC sink keeps its checkpoint here, so the data and the checkpoint
    /// commit together.
    pub properties: BTreeMap<String, String>,
}

impl SnapshotData {
    /// Creates a new staged snapshot payload.
    #[must_use]
    pub fn new(table: impl Into<String>, parquet: Vec<u8>, record_count: usize) -> Self {
        Self {
            table: table.into(),
            parquet,
            record_count,
            properties: BTreeMap::new(),
        }
    }

    /// Adds a snapshot summary property to the commit.
    #[must_use]
    pub fn with_property(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.properties.insert(key.into(), value.into());
        self
    }
}

/// A catalog capable of provisioning tables and committing snapshots.
#[async_trait]
pub trait LakeCatalog: Send + Sync {
    /// Ensures the target table exists with the given Iceberg schema.
    ///
    /// Implementations should be idempotent: creating the table when absent and
    /// otherwise treating an existing table as success.
    ///
    /// # Errors
    ///
    /// Returns an error if the namespace or table cannot be provisioned.
    async fn ensure_table(&self, table: &str, schema: &IcebergSchema) -> Result<()>;

    /// Commits a staged snapshot to the target table.
    ///
    /// The v0.1 semantics are append / full-partition overwrite; row-level
    /// deletes are out of scope (see the crate documentation).
    ///
    /// # Errors
    ///
    /// Returns an error if the snapshot cannot be staged or committed.
    async fn commit_snapshot(&self, data: &SnapshotData) -> Result<()>;

    /// The properties that the last [`SnapshotData::with_property`] commit
    /// stored. `None` when the table does not exist or has no snapshot yet.
    ///
    /// The S3 Tables catalog also stores them as table properties, which
    /// survive maintenance snapshots such as compaction, and reads back the
    /// table properties whose keys start with `force-lake.`. Without any, it
    /// falls back to the current snapshot's summary.
    ///
    /// # Errors
    ///
    /// Returns an error if the table cannot be read.
    async fn snapshot_properties(&self, table: &str) -> Result<Option<BTreeMap<String, String>>>;
}

/// Key prefix of the commit properties read back from table properties.
const STORED_PROPERTY_PREFIX: &str = "force-lake.";

/// Records of the calls made against a [`MockCatalog`].
#[derive(Debug, Default, Clone)]
pub struct MockCatalogLog {
    /// Tables passed to `ensure_table`, in call order.
    pub ensured: Vec<String>,
    /// `(table, record_count, parquet_len)` for each `commit_snapshot` call.
    pub committed: Vec<(String, usize, usize)>,
    /// Every committed payload, in call order.
    pub snapshots: Vec<SnapshotData>,
}

/// In-memory [`LakeCatalog`] test double that records every interaction.
#[derive(Debug, Default, Clone)]
pub struct MockCatalog {
    log: Arc<Mutex<MockCatalogLog>>,
    fail_commits: Arc<std::sync::atomic::AtomicBool>,
}

impl MockCatalog {
    /// Creates an empty mock catalog.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a snapshot of the recorded call log.
    ///
    /// # Panics
    ///
    /// Panics only if the internal lock has been poisoned by a prior panic.
    #[must_use]
    pub fn log(&self) -> MockCatalogLog {
        self.log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Makes every later `commit_snapshot` fail (or succeed again), to test
    /// what a caller does when a commit is lost.
    pub fn set_fail_commits(&self, fail: bool) {
        self.fail_commits
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait]
impl LakeCatalog for MockCatalog {
    async fn ensure_table(&self, table: &str, _schema: &IcebergSchema) -> Result<()> {
        {
            let mut log = self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            log.ensured.push(table.to_owned());
        }
        Ok(())
    }

    async fn commit_snapshot(&self, data: &SnapshotData) -> Result<()> {
        if self.fail_commits.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(LakeError::config("mock catalog commit failure"));
        }
        {
            let mut log = self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            log.committed
                .push((data.table.clone(), data.record_count, data.parquet.len()));
            log.snapshots.push(data.clone());
        }
        Ok(())
    }

    async fn snapshot_properties(&self, table: &str) -> Result<Option<BTreeMap<String, String>>> {
        let log = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(log
            .snapshots
            .iter()
            .rev()
            .find(|data| data.table == table)
            .map(|data| data.properties.clone()))
    }
}

/// Real Iceberg catalog binding for Amazon S3 Tables.
///
/// Backed by the dedicated `iceberg-catalog-s3tables` crate and driven through
/// the generic [`iceberg::Catalog`] trait. Build one from a [`LakeConfig`] with
/// [`S3TablesCatalog::from_config`], or wrap an arbitrary catalog with
/// [`S3TablesCatalog::new`]. All tables live in a single-level namespace,
/// matching the S3 Tables constraint.
#[derive(Clone)]
pub struct S3TablesCatalog {
    catalog: Arc<dyn Catalog>,
    namespace: NamespaceIdent,
}

impl std::fmt::Debug for S3TablesCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3TablesCatalog")
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

impl S3TablesCatalog {
    /// Creates a catalog binding for a single-level `namespace`.
    ///
    /// # Errors
    ///
    /// Returns [`LakeError::Config`] if `namespace` is empty or multi-level.
    pub fn new(catalog: Arc<dyn Catalog>, namespace: &str) -> Result<Self> {
        if namespace.is_empty() {
            return Err(LakeError::config("namespace must not be empty"));
        }
        if namespace.contains('.') {
            return Err(LakeError::config(
                "S3 Tables namespaces are single-level and must not contain '.'",
            ));
        }
        Ok(Self {
            catalog,
            namespace: NamespaceIdent::new(namespace.to_owned()),
        })
    }

    /// Builds a live Amazon S3 Tables catalog binding from a [`LakeConfig`].
    ///
    /// Constructs the real [`iceberg_catalog_s3tables::S3TablesCatalog`] from the
    /// configured table-bucket ARN and single-level namespace. AWS credentials
    /// and region are resolved from the ambient environment by the AWS SDK.
    ///
    /// # Errors
    ///
    /// Returns [`LakeError::Config`] if the namespace is empty or multi-level, or
    /// [`LakeError::Iceberg`] if the S3 Tables catalog cannot be initialised.
    pub async fn from_config(config: &LakeConfig) -> Result<Self> {
        let props = HashMap::from([(
            S3TABLES_CATALOG_PROP_TABLE_BUCKET_ARN.to_owned(),
            config.table_bucket_arn().to_owned(),
        )]);
        let catalog = S3TablesCatalogBuilder::default()
            .load("s3tables", props)
            .await?;
        Self::new(Arc::new(catalog), config.namespace())
    }

    fn table_ident(&self, table: &str) -> TableIdent {
        TableIdent::new(self.namespace.clone(), table.to_owned())
    }
}

#[async_trait]
impl LakeCatalog for S3TablesCatalog {
    async fn ensure_table(&self, table: &str, schema: &IcebergSchema) -> Result<()> {
        if !self.catalog.namespace_exists(&self.namespace).await? {
            self.catalog
                .create_namespace(&self.namespace, HashMap::new())
                .await?;
        }

        let ident = self.table_ident(table);
        if self.catalog.table_exists(&ident).await? {
            return Ok(());
        }

        let creation = TableCreation::builder()
            .name(table.to_owned())
            .schema(schema.clone())
            .build();
        self.catalog.create_table(&self.namespace, creation).await?;
        Ok(())
    }

    async fn commit_snapshot(&self, data: &SnapshotData) -> Result<()> {
        let ident = self.table_ident(&data.table);
        let table = self.catalog.load_table(&ident).await?;

        // Physical staging: write the Parquet payload into the table's data
        // directory via the table's configured FileIO. This is real I/O.
        let location = table.metadata().location();
        let data_path = format!("{location}/data/{}.parquet", data_file_name(data));
        let output = table.file_io().new_output(&data_path)?;
        output
            .write(bytes::Bytes::from(data.parquet.clone()))
            .await?;

        // Build the Iceberg DataFile manifest entry for the staged Parquet file.
        // The table is unpartitioned at v0.1, so the partition tuple is empty;
        // record count and file size are the metrics S3 Tables requires. Richer
        // per-column stats (bounds / null counts) are left empty for now.
        let record_count = u64::try_from(data.record_count).unwrap_or(u64::MAX);
        let file_size = u64::try_from(data.parquet.len()).unwrap_or(u64::MAX);
        let data_file = DataFileBuilder::default()
            .content(DataContentType::Data)
            .file_path(data_path)
            .file_format(DataFileFormat::Parquet)
            .partition(Struct::empty())
            .partition_spec_id(table.metadata().default_partition_spec_id())
            .record_count(record_count)
            .file_size_in_bytes(file_size)
            .build()
            .map_err(|e| {
                iceberg::Error::new(
                    iceberg::ErrorKind::DataInvalid,
                    format!("failed to build Iceberg data file: {e}"),
                )
            })?;

        // Append-only commit: fast_append writes a new manifest + snapshot
        // referencing the staged data file, then commits the metadata update
        // through the S3 Tables catalog. No existing data files are rewritten.
        let tx = Transaction::new(&table);
        let action = tx
            .fast_append()
            .set_snapshot_properties(
                data.properties
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
            .add_data_files(vec![data_file]);
        let mut tx = action.apply(tx)?;
        // Also store the properties on the table, in the same commit. A
        // snapshot summary belongs to one commit only, and S3 Tables
        // compaction commits snapshots without them; table properties
        // survive maintenance.
        if !data.properties.is_empty() {
            let update = data
                .properties
                .iter()
                .fold(tx.update_table_properties(), |update, (key, value)| {
                    update.set(key.clone(), value.clone())
                });
            tx = update.apply(tx)?;
        }
        tx.commit(self.catalog.as_ref()).await?;
        Ok(())
    }

    async fn snapshot_properties(&self, table: &str) -> Result<Option<BTreeMap<String, String>>> {
        let ident = self.table_ident(table);
        if !self.catalog.namespace_exists(&self.namespace).await?
            || !self.catalog.table_exists(&ident).await?
        {
            return Ok(None);
        }
        let table = self.catalog.load_table(&ident).await?;
        let metadata = table.metadata();
        let stored: BTreeMap<String, String> = metadata
            .properties()
            .iter()
            .filter(|(key, _)| key.starts_with(STORED_PROPERTY_PREFIX))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !stored.is_empty() {
            return Ok(Some(stored));
        }
        Ok(metadata.current_snapshot().map(|snapshot| {
            snapshot
                .summary()
                .additional_properties
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        }))
    }
}

/// Derives a unique-per-commit Parquet file name for the staged snapshot without
/// pulling in a UUID dependency. Combines the current wall-clock time (nanos)
/// with the record count and payload length to avoid collisions across commits.
fn data_file_name(data: &SnapshotData) -> String {
    let nanos = jiff::Timestamp::now().as_nanosecond();
    format!("{nanos}-{}-{}", data.record_count, data.parquet.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_map::iceberg_schema_from_describe;
    use crate::test_fixtures::{describe_json, field_json};
    use serde_json::json;

    fn schema() -> IcebergSchema {
        let describe = serde_json::from_value(describe_json(
            "Account",
            vec![field_json("Id", "id", json!({"nillable": false}))],
        ))
        .expect("describe");
        iceberg_schema_from_describe(&describe).expect("iceberg schema")
    }

    #[test]
    fn data_file_name_combines_time_count_and_size() {
        let before = jiff::Timestamp::now().as_nanosecond();
        let name = data_file_name(&SnapshotData::new("Account", vec![0; 7], 3));
        let after = jiff::Timestamp::now().as_nanosecond();

        let (nanos, rest) = name.split_once('-').expect("nanos prefix");
        assert_eq!(rest, "3-7");
        let nanos: i128 = nanos.parse().expect("numeric nanos");
        assert!(
            (before..=after).contains(&nanos),
            "{nanos} not in [{before}, {after}]"
        );
    }

    #[tokio::test]
    async fn mock_records_ensure_and_commit() {
        let catalog = MockCatalog::new();
        catalog
            .ensure_table("Account", &schema())
            .await
            .expect("ensure");
        catalog
            .commit_snapshot(&SnapshotData::new("Account", vec![1, 2, 3], 2))
            .await
            .expect("commit");

        let log = catalog.log();
        assert_eq!(log.ensured, vec!["Account".to_owned()]);
        assert_eq!(log.committed, vec![("Account".to_owned(), 2, 3)]);
    }

    /// The real commit path against iceberg-rust's in-memory catalog: create
    /// the table, append Parquet with summary properties, read them back.
    #[tokio::test]
    async fn s3tables_binding_commits_and_reads_snapshot_properties() {
        use iceberg::memory::{MEMORY_CATALOG_WAREHOUSE, MemoryCatalogBuilder};

        let memory = MemoryCatalogBuilder::default()
            .load(
                "memory",
                HashMap::from([(
                    MEMORY_CATALOG_WAREHOUSE.to_owned(),
                    "memory://warehouse".to_owned(),
                )]),
            )
            .await
            .expect("memory catalog");
        let catalog = S3TablesCatalog::new(Arc::new(memory), "analytics").expect("binding");
        assert_eq!(
            catalog.snapshot_properties("Account").await.expect("read"),
            None
        );

        let schema = schema();
        catalog
            .ensure_table("Account", &schema)
            .await
            .expect("create");
        catalog
            .ensure_table("Account", &schema)
            .await
            .expect("idempotent");
        assert_eq!(
            catalog.snapshot_properties("Account").await.expect("read"),
            None,
            "no snapshot yet"
        );

        let arrow = crate::schema_map::arrow_schema_from_iceberg(&schema).expect("arrow");
        let batch = crate::record_batch::build_record_batch(&arrow, &[json!({"Id": "001A"})])
            .expect("batch");
        let parquet = crate::parquet_writer::write_parquet(&arrow, &[batch]).expect("parquet");
        let data = SnapshotData::new("Account", parquet, 1)
            .with_property("force-lake.cdc.batch", "3")
            .with_property("force-lake.cdc.replay-id", "00ff");
        catalog.commit_snapshot(&data).await.expect("commit");

        let props = catalog
            .snapshot_properties("Account")
            .await
            .expect("read")
            .expect("snapshot");
        assert_eq!(
            props.get("force-lake.cdc.batch").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            props.get("force-lake.cdc.replay-id").map(String::as_str),
            Some("00ff")
        );
    }

    #[tokio::test]
    async fn mock_reads_the_latest_properties_and_can_fail_commits() {
        let catalog = MockCatalog::new();
        assert_eq!(catalog.snapshot_properties("T").await.expect("read"), None);
        catalog
            .commit_snapshot(&SnapshotData::new("T", vec![], 0).with_property("k", "1"))
            .await
            .expect("commit");
        catalog
            .commit_snapshot(&SnapshotData::new("U", vec![], 0).with_property("k", "x"))
            .await
            .expect("commit");
        catalog
            .commit_snapshot(&SnapshotData::new("T", vec![], 0).with_property("k", "2"))
            .await
            .expect("commit");
        let props = catalog
            .snapshot_properties("T")
            .await
            .expect("read")
            .expect("some");
        assert_eq!(props["k"], "2");

        catalog.set_fail_commits(true);
        assert!(
            catalog
                .commit_snapshot(&SnapshotData::new("T", vec![], 0))
                .await
                .is_err()
        );
        catalog.set_fail_commits(false);
        assert_eq!(catalog.log().snapshots.len(), 3);
    }

    #[test]
    fn rejects_multilevel_namespace() {
        // Construction is validated without needing a live catalog; use the mock
        // as the backing catalog purely to satisfy the type.
        let backing: Arc<dyn Catalog> = Arc::new(NoopCatalog);
        let err = S3TablesCatalog::new(backing, "a.b").unwrap_err();
        assert!(matches!(err, LakeError::Config(_)));
    }

    // Minimal Catalog stub so S3TablesCatalog construction can be type-checked in
    // tests without a live AWS backend. Methods are unreachable in these tests.
    #[derive(Debug)]
    struct NoopCatalog;

    #[async_trait]
    impl Catalog for NoopCatalog {
        async fn list_namespaces(
            &self,
            _parent: Option<&NamespaceIdent>,
        ) -> iceberg::Result<Vec<NamespaceIdent>> {
            Ok(vec![])
        }
        async fn create_namespace(
            &self,
            _namespace: &NamespaceIdent,
            _properties: HashMap<String, String>,
        ) -> iceberg::Result<iceberg::Namespace> {
            Err(iceberg::Error::new(
                iceberg::ErrorKind::FeatureUnsupported,
                "noop",
            ))
        }
        async fn get_namespace(
            &self,
            _namespace: &NamespaceIdent,
        ) -> iceberg::Result<iceberg::Namespace> {
            Err(iceberg::Error::new(
                iceberg::ErrorKind::FeatureUnsupported,
                "noop",
            ))
        }
        async fn namespace_exists(&self, _namespace: &NamespaceIdent) -> iceberg::Result<bool> {
            Ok(false)
        }
        async fn update_namespace(
            &self,
            _namespace: &NamespaceIdent,
            _properties: HashMap<String, String>,
        ) -> iceberg::Result<()> {
            Ok(())
        }
        async fn drop_namespace(&self, _namespace: &NamespaceIdent) -> iceberg::Result<()> {
            Ok(())
        }
        async fn list_tables(
            &self,
            _namespace: &NamespaceIdent,
        ) -> iceberg::Result<Vec<TableIdent>> {
            Ok(vec![])
        }
        async fn create_table(
            &self,
            _namespace: &NamespaceIdent,
            _creation: TableCreation,
        ) -> iceberg::Result<iceberg::table::Table> {
            Err(iceberg::Error::new(
                iceberg::ErrorKind::FeatureUnsupported,
                "noop",
            ))
        }
        async fn load_table(&self, _table: &TableIdent) -> iceberg::Result<iceberg::table::Table> {
            Err(iceberg::Error::new(
                iceberg::ErrorKind::FeatureUnsupported,
                "noop",
            ))
        }
        async fn drop_table(&self, _table: &TableIdent) -> iceberg::Result<()> {
            Ok(())
        }
        async fn table_exists(&self, _table: &TableIdent) -> iceberg::Result<bool> {
            Ok(false)
        }
        async fn rename_table(&self, _src: &TableIdent, _dest: &TableIdent) -> iceberg::Result<()> {
            Ok(())
        }
        async fn register_table(
            &self,
            _table: &TableIdent,
            _metadata_location: String,
        ) -> iceberg::Result<iceberg::table::Table> {
            Err(iceberg::Error::new(
                iceberg::ErrorKind::FeatureUnsupported,
                "noop",
            ))
        }
        async fn update_table(
            &self,
            _commit: iceberg::TableCommit,
        ) -> iceberg::Result<iceberg::table::Table> {
            Err(iceberg::Error::new(
                iceberg::ErrorKind::FeatureUnsupported,
                "noop",
            ))
        }
    }
}
