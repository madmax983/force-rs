//! Snapshot orchestration driver.
//!
//! [`SnapshotSink`] ties the pipeline together: it describes a Salesforce object,
//! derives the Iceberg + Arrow schemas, bulk-queries every field, assembles Arrow
//! record batches, encodes them to Parquet, and commits the result through a
//! [`LakeCatalog`].
//!
//! [`SnapshotSink::snapshot_object`] encodes Bulk CSV rows as they arrive;
//! [`SnapshotSink::snapshot_from_records`] takes records the caller already has.
//! Both go through one encoder and one commit.

use std::collections::HashMap;
use std::sync::Arc;

use arrow_schema::SchemaRef;
use force::api::RestOperation;
use force::auth::Authenticator;
use force::client::ForceClient;
use serde_json::Value;

use crate::catalog::{LakeCatalog, SnapshotData};
use crate::config::LakeConfig;
use crate::error::Result;
use crate::parquet_writer::ParquetEncoder;
use crate::record_batch::{build_record_batch, record_from_csv_row};
use crate::schema_map::{MappedSchema, bulk_field_names, map_schema};

/// Encodes records to Parquet as they arrive, `batch_size` at a time.
struct SnapshotEncoder {
    schema: SchemaRef,
    batch_size: usize,
    pending: Vec<Value>,
    parquet: ParquetEncoder,
    record_count: usize,
    batch_count: usize,
}

impl SnapshotEncoder {
    fn new(schema: SchemaRef, batch_size: usize) -> Result<Self> {
        Ok(Self {
            parquet: ParquetEncoder::new(&schema)?,
            schema,
            batch_size,
            pending: Vec::new(),
            record_count: 0,
            batch_count: 0,
        })
    }

    fn push(&mut self, record: Value) -> Result<()> {
        self.pending.push(record);
        if self.pending.len() >= self.batch_size {
            let records = std::mem::take(&mut self.pending);
            self.write(&records)?;
        }
        Ok(())
    }

    fn write(&mut self, records: &[Value]) -> Result<()> {
        self.parquet
            .write(&build_record_batch(&self.schema, records)?)?;
        self.record_count += records.len();
        self.batch_count += 1;
        Ok(())
    }

    /// Returns the file with its record and batch counts.
    fn finish(mut self) -> Result<(Vec<u8>, usize, usize)> {
        // Without records, an empty batch still gives the file its schema.
        if !self.pending.is_empty() || self.batch_count == 0 {
            let records = std::mem::take(&mut self.pending);
            self.write(&records)?;
        }
        Ok((self.parquet.finish()?, self.record_count, self.batch_count))
    }
}

/// Outcome of snapshotting a single Salesforce object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotReport {
    /// The Salesforce object that was snapshotted.
    pub object: String,
    /// The total number of records written.
    pub record_count: usize,
    /// The number of Arrow record batches produced.
    pub batch_count: usize,
    /// The size in bytes of the encoded Parquet payload.
    pub parquet_bytes: usize,
}

/// One-way Salesforce → Iceberg snapshot sink.
///
/// Generic over the authenticator `A` of the underlying [`ForceClient`] and the
/// catalog `C` snapshots are committed through.
#[derive(Debug, Clone)]
pub struct SnapshotSink<A: Authenticator, C: LakeCatalog> {
    client: ForceClient<A>,
    config: LakeConfig,
    catalog: C,
}

impl<A: Authenticator, C: LakeCatalog> SnapshotSink<A, C> {
    /// Creates a new snapshot sink.
    #[must_use]
    pub fn new(client: ForceClient<A>, config: LakeConfig, catalog: C) -> Self {
        Self {
            client,
            config,
            catalog,
        }
    }

    /// The sink's configuration.
    #[must_use]
    pub fn config(&self) -> &LakeConfig {
        &self.config
    }

    /// The catalog snapshots are committed through.
    #[must_use]
    pub fn catalog(&self) -> &C {
        &self.catalog
    }

    /// Snapshots a single Salesforce object end-to-end.
    ///
    /// Describes the object, derives its schema, bulk-queries its fields, and
    /// commits the encoded snapshot through the configured catalog. Rows are
    /// encoded as they arrive, so memory holds one result page and the
    /// compressed file, not every record.
    ///
    /// Bulk API 2.0 cannot read compound (`address`, `location`) or `base64`
    /// fields. Their columns exist in the table and are null; the parts of a
    /// compound field (`BillingCity`) have columns of their own.
    ///
    /// # Errors
    ///
    /// Returns an error if describe, the bulk query, schema derivation, Parquet
    /// encoding, or the catalog commit fails, or if a cell does not match its
    /// field's type. Nothing is committed then.
    pub async fn snapshot_object(&self, sobject: &str) -> Result<SnapshotReport> {
        let describe = self.client.rest().describe(sobject).await?;
        let mapped = map_schema(&describe)?;
        let schema = mapped.arrow();

        let soql = format!(
            "SELECT {} FROM {sobject}",
            bulk_field_names(&describe).join(", ")
        );
        // Every cell is read as text: a JSON `Value` would keep one column per
        // row, and a map of them would guess types (`02139` as 2139).
        let mut rows = self
            .client
            .bulk()
            .query::<HashMap<String, String>>(&soql)
            .await?;
        let mut encoder = SnapshotEncoder::new(Arc::clone(&schema), self.config.batch_size())?;
        while let Some(row) = rows.next().await? {
            encoder.push(record_from_csv_row(&schema, row)?)?;
        }

        self.commit(sobject, &mapped, encoder).await
    }

    /// Pure snapshot core: batches records, encodes Parquet, and commits.
    ///
    /// Takes records in REST JSON form and contains no Salesforce access.
    ///
    /// # Errors
    ///
    /// Returns an error if record-batch assembly, Parquet encoding, or the
    /// catalog `ensure_table` / `commit_snapshot` calls fail.
    pub async fn snapshot_from_records(
        &self,
        sobject: &str,
        mapped: &MappedSchema,
        records: &[Value],
    ) -> Result<SnapshotReport> {
        let mut encoder = SnapshotEncoder::new(mapped.arrow(), self.config.batch_size())?;
        for chunk in records.chunks(self.config.batch_size()) {
            encoder.write(chunk)?;
        }
        self.commit(sobject, mapped, encoder).await
    }

    async fn commit(
        &self,
        sobject: &str,
        mapped: &MappedSchema,
        encoder: SnapshotEncoder,
    ) -> Result<SnapshotReport> {
        let (parquet, record_count, batch_count) = encoder.finish()?;

        self.catalog.ensure_table(sobject, mapped.iceberg()).await?;
        let data = SnapshotData::new(sobject, parquet, record_count);
        self.catalog.commit_snapshot(&data).await?;

        Ok(SnapshotReport {
            object: sobject.to_owned(),
            record_count,
            batch_count,
            parquet_bytes: data.parquet.len(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::MockCatalog;
    use crate::config::LakeConfig;
    use crate::schema_map::map_schema;
    use crate::test_fixtures::{describe_json, field_json};
    use arrow_array::{Array, Decimal128Array, Int32Array, RecordBatch, StringArray};
    use force::auth::ClientCredentials;
    use force::types::SObjectDescribe;
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use serde_json::json;
    use wiremock::matchers::{method, path_regex, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Builds a real ForceClient offline. `build()` performs no network I/O —
    // authentication is lazy — so the pure snapshot core never touches the org.
    async fn offline_sink(
        cfg: LakeConfig,
        catalog: MockCatalog,
    ) -> SnapshotSink<ClientCredentials, MockCatalog> {
        let auth = ClientCredentials::new(
            "id",
            "secret",
            "https://login.salesforce.com/services/oauth2/token",
        );
        let client = force::client::builder()
            .authenticate(auth)
            .build()
            .await
            .expect("client builds offline");
        SnapshotSink::new(client, cfg, catalog)
    }

    fn describe() -> SObjectDescribe {
        serde_json::from_value(describe_json(
            "Opportunity",
            vec![
                field_json("Id", "id", json!({"nillable": false})),
                field_json("Name", "string", json!({"nillable": true})),
                field_json(
                    "Amount",
                    "currency",
                    json!({"nillable": true, "precision": 18, "scale": 2}),
                ),
            ],
        ))
        .expect("describe fixture")
    }

    fn config(batch_size: usize) -> LakeConfig {
        LakeConfig::builder()
            .namespace("analytics")
            .table_bucket_arn("arn:aws:s3tables:us-east-1:1:bucket/lake")
            .warehouse("s3://lake/wh")
            .region("us-east-1")
            .batch_size(batch_size)
            .build()
            .expect("config")
    }

    #[tokio::test]
    async fn snapshots_records_into_batches_and_commits() {
        let mapped = map_schema(&describe()).expect("mapped");
        let catalog = MockCatalog::new();
        let sink = offline_sink(config(2), catalog.clone()).await;
        let records = vec![
            json!({"Id": "001a", "Name": "Acme", "Amount": "100.00"}),
            json!({"Id": "001b", "Name": "Globex", "Amount": null}),
            json!({"Id": "001c", "Name": "Initech", "Amount": "42.50"}),
        ];

        let report = sink
            .snapshot_from_records("Opportunity", &mapped, &records)
            .await
            .expect("snapshot");

        assert_eq!(report.record_count, 3);
        // 3 records, batch size 2 => 2 batches.
        assert_eq!(report.batch_count, 2);
        assert!(report.parquet_bytes > 0);

        let log = catalog.log();
        assert_eq!(log.ensured, vec!["Opportunity".to_owned()]);
        assert_eq!(log.committed.len(), 1);
        assert_eq!(log.committed[0].0, "Opportunity");
        assert_eq!(log.committed[0].1, 3);
    }

    #[tokio::test]
    async fn empty_records_still_commit_schema_only_snapshot() {
        let mapped = map_schema(&describe()).expect("mapped");
        let catalog = MockCatalog::new();
        let sink = offline_sink(config(1000), catalog.clone()).await;

        let report = sink
            .snapshot_from_records("Opportunity", &mapped, &[])
            .await
            .expect("snapshot");

        assert_eq!(report.record_count, 0);
        assert_eq!(report.batch_count, 1);
        assert_eq!(catalog.log().committed.len(), 1);
    }

    // Runs `snapshot_object` against a mock org that answers with the given
    // Bulk CSV pages, and returns the SOQL it sent with the committed rows.
    async fn snapshot_org(
        fields: Vec<Value>,
        pages: &[&str],
        batch_size: usize,
    ) -> (String, Result<SnapshotReport>, Vec<RecordBatch>) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path_regex("/oauth2/token$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "token", "instance_url": server.uri(), "token_type": "Bearer",
                "issued_at": "1704067200000", "signature": "sig"
            })))
            .mount(&server)
            .await;
        Mock::given(path_regex("/sobjects/Account/describe$"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(describe_json("Account", fields)),
            )
            .mount(&server)
            .await;
        let job = json!({
            "id": "750000000000001AAA", "operation": "query", "object": "Account",
            "createdById": "005000000000001AAA", "state": "JobComplete",
            "createdDate": "2026-01-01T00:00:00.000+0000"
        });
        Mock::given(path_regex("/jobs/query(/750000000000001AAA)?$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(job))
            .mount(&server)
            .await;
        for (index, page) in pages.iter().enumerate() {
            let next = if index + 1 == pages.len() {
                "null".to_owned()
            } else {
                format!("page{}", index + 1)
            };
            let results = Mock::given(path_regex("/results$"));
            let results = if index == 0 {
                results.and(query_param_is_missing("locator"))
            } else {
                results.and(query_param("locator", format!("page{index}")))
            };
            results
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("Sforce-Locator", next.as_str())
                        .set_body_string(*page),
                )
                .mount(&server)
                .await;
        }

        let auth = ClientCredentials::new(
            "id",
            "secret",
            format!("{}/services/oauth2/token", server.uri()),
        );
        let client = force::client::builder()
            .authenticate(auth)
            .build()
            .await
            .expect("client builds");
        let catalog = MockCatalog::new();
        let report = SnapshotSink::new(client, config(batch_size), catalog.clone())
            .snapshot_object("Account")
            .await;

        let soql = server
            .received_requests()
            .await
            .expect("requests recorded")
            .iter()
            .filter(|r| r.url.path().ends_with("/jobs/query"))
            .find_map(|r| serde_json::from_slice::<Value>(&r.body).ok())
            .and_then(|body| body["query"].as_str().map(str::to_owned))
            .unwrap_or_default();
        let batches = catalog
            .log()
            .snapshots
            .first()
            .map(|data| {
                ParquetRecordBatchReaderBuilder::try_new(bytes::Bytes::from(data.parquet.clone()))
                    .expect("parquet opens")
                    .build()
                    .expect("reader builds")
                    .map(|batch| batch.expect("batch reads"))
                    .collect()
            })
            .unwrap_or_default();
        (soql, report, batches)
    }

    fn column<'a, T: 'static>(batch: &'a RecordBatch, name: &str) -> &'a T {
        batch
            .column_by_name(name)
            .expect("column exists")
            .as_any()
            .downcast_ref::<T>()
            .expect("column type")
    }

    #[tokio::test]
    async fn snapshot_object_types_bulk_cells_from_describe() {
        let (_, report, batches) = snapshot_org(
            vec![
                field_json("Id", "id", json!({"nillable": false})),
                field_json("Name", "string", json!({"nillable": false})),
                field_json("BillingPostalCode", "string", json!({})),
                field_json("NumberOfEmployees", "int", json!({})),
                field_json(
                    "AnnualRevenue",
                    "currency",
                    json!({"precision": 18, "scale": 2}),
                ),
                field_json("Score__c", "double", json!({})),
                field_json("IsActive__c", "boolean", json!({"nillable": false})),
                field_json("SLA__c", "date", json!({})),
                field_json("CreatedDate", "datetime", json!({"nillable": false})),
                field_json("OpensAt__c", "time", json!({})),
            ],
            &[concat!(
                "\"Id\",\"AnnualRevenue\",\"BillingPostalCode\",\"CreatedDate\",\"IsActive__c\",",
                "\"Name\",\"NumberOfEmployees\",\"OpensAt__c\",\"SLA__c\",\"Score__c\"\n",
                "\"001000000000001AAA\",\"1.39E8\",\"02139\",\"2024-01-15T10:30:00.000+0000\",",
                "\"true\",\"NaN\",\"42\",\"10:30:00.000Z\",\"2024-01-15\",\"2.5\"\n",
                "\"001000000000002AAA\",\"\",\"\",\"2024-01-15T10:30:00.000+0000\",",
                "\"false\",\"1E5\",\"\",\"\",\"\",\"\"\n",
            )],
            1000,
        )
        .await;

        assert_eq!(report.expect("snapshot succeeds").record_count, 2);
        let batch = &batches[0];
        let ids = column::<StringArray>(batch, "Id");
        assert_eq!(ids.value(0), "001000000000001AAA");
        assert_eq!(ids.value(1), "001000000000002AAA");
        // Text that looks like a number stays text.
        let names = column::<StringArray>(batch, "Name");
        assert_eq!((names.value(0), names.value(1)), ("NaN", "1E5"));
        assert_eq!(
            column::<StringArray>(batch, "BillingPostalCode").value(0),
            "02139"
        );
        assert_eq!(
            column::<Int32Array>(batch, "NumberOfEmployees").value(0),
            42
        );
        assert_eq!(
            column::<Decimal128Array>(batch, "AnnualRevenue").value(0),
            13_900_000_000
        );
        // An empty cell is null, whatever the column type.
        for name in [
            "BillingPostalCode",
            "NumberOfEmployees",
            "AnnualRevenue",
            "Score__c",
            "SLA__c",
            "OpensAt__c",
        ] {
            let array = batch.column_by_name(name).expect("column exists");
            assert!(!array.is_null(0) && array.is_null(1), "{name}");
        }
    }

    #[tokio::test]
    async fn snapshot_object_leaves_out_fields_bulk_cannot_read() {
        let (soql, report, batches) = snapshot_org(
            vec![
                field_json("Id", "id", json!({"nillable": false})),
                field_json("BillingStreet", "textarea", json!({})),
                field_json("BillingAddress", "address", json!({})),
                field_json("Spot__c", "location", json!({})),
                field_json("Body", "base64", json!({"nillable": false})),
            ],
            &["\"Id\",\"BillingStreet\"\n\"001000000000001AAA\",\"1 Main St\"\n"],
            1000,
        )
        .await;

        assert_eq!(soql, "SELECT Id, BillingStreet FROM Account");
        assert_eq!(report.expect("snapshot succeeds").record_count, 1);
        // The columns stay in the table: CDC fills the compound ones.
        for name in ["BillingAddress", "Spot__c", "Body"] {
            let array = batches[0].column_by_name(name).expect("column exists");
            assert!(array.is_null(0), "{name}");
        }
    }

    #[tokio::test]
    async fn snapshot_object_reads_every_page_in_batches() {
        let (_, report, batches) = snapshot_org(
            vec![field_json("Id", "id", json!({"nillable": false}))],
            &["Id\na\nb\nc\n", "Id\nd\ne\n"],
            2,
        )
        .await;

        let report = report.expect("snapshot succeeds");
        assert_eq!((report.record_count, report.batch_count), (5, 3));
        let ids: Vec<String> = batches
            .iter()
            .flat_map(|batch| {
                let ids = column::<StringArray>(batch, "Id");
                (0..ids.len()).map(|i| ids.value(i).to_owned())
            })
            .collect();
        assert_eq!(ids, ["a", "b", "c", "d", "e"]);
    }

    #[tokio::test]
    async fn snapshot_object_names_the_column_of_a_bad_cell() {
        let (_, report, batches) = snapshot_org(
            vec![
                field_json("Id", "id", json!({"nillable": false})),
                field_json("Employees", "int", json!({})),
            ],
            &["Id,Employees\na,many\n"],
            1000,
        )
        .await;

        let error = report.expect_err("a bad cell fails").to_string();
        assert!(
            error.contains("Employees") && error.contains("many"),
            "{error}"
        );
        assert!(batches.is_empty(), "nothing is committed");
    }

    #[tokio::test]
    async fn snapshot_object_commits_an_empty_object() {
        let (_, report, _) = snapshot_org(
            vec![field_json("Id", "id", json!({"nillable": false}))],
            &["Id\n"],
            1000,
        )
        .await;
        let report = report.expect("snapshot succeeds");
        assert_eq!((report.record_count, report.batch_count), (0, 1));
    }
}
