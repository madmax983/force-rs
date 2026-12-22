//! Field fill-rate and cardinality profiling.
//!
//! `DataProfiler` measures how complete an object's data is, field by field, from its
//! describe metadata. Two modes, same [`ObjectProfile`] output:
//!
//! - [`DataProfiler::profile`] works in memory on records you already hold. It reports
//!   fill rate, null count, distinct count and min/max string length for every field.
//!   Use it for a query result, an export or a batch before you load it.
//! - [`DataProfiler::profile_org`] runs aggregate SOQL (`COUNT(field)`, optionally
//!   `COUNT_DISTINCT(field)`) so the org does the counting and no rows are pulled. Use it
//!   for org health checks on large objects. It cannot measure string lengths, and it
//!   skips fields the describe marks as not `aggregatable` (long text areas, for
//!   example); those are listed in [`ObjectProfile::skipped`].
//!
//! # Example
//!
//! ```no_run
//! # use force::api::RestOperation;
//! # use force::client::ForceClientBuilder;
//! # use force::data::DataProfiler;
//! # use force::auth::ClientCredentials;
//! # use force::types::DynamicSObject;
//! # #[tokio::main]
//! # async fn main() -> anyhow::Result<()> {
//! # let auth = ClientCredentials::new("id", "secret", "url");
//! # let client = ForceClientBuilder::new().authenticate(auth).build().await?;
//! let describe = client.rest().describe("Account").await?;
//! let profiler = DataProfiler::new(&describe);
//!
//! // In memory: records you already fetched.
//! let page = client
//!     .rest()
//!     .query::<DynamicSObject>("SELECT Id, Name, Website FROM Account LIMIT 500")
//!     .await?;
//! let sample = profiler.profile(&page.records);
//! println!("{sample}");
//!
//! // Server side: aggregate SOQL over every row, with distinct counts.
//! let full = profiler.count_distinct(true).profile_org(&client).await?;
//! for field in full.sparse_fields(0.05) {
//!     println!("{} is {:.1}% filled", field.name, field.fill_rate * 100.0);
//! }
//! # Ok(())
//! # }
//! ```

use crate::api::rest_operation::RestOperation;
use crate::auth::Authenticator;
use crate::client::ForceClient;
use crate::error::Result;
use crate::types::DynamicSObject;
use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};
use serde_json::Value;
use std::collections::HashSet;
use std::fmt::{Display, Formatter};

/// Default number of fields per aggregate query in [`DataProfiler::profile_org`].
///
/// Keeps each SOQL statement well under the 100,000-character limit even for long
/// custom field names, and keeps any single aggregate query cheap enough not to time
/// out on large objects.
pub const DEFAULT_FIELDS_PER_QUERY: usize = 50;

/// Completeness and cardinality of one field.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldProfile {
    /// Field API name.
    pub name: String,
    /// Field type from the describe.
    pub field_type: FieldType,
    /// Records where the field holds a value.
    pub populated: u64,
    /// Records where the field is null, missing or an empty string.
    pub nulls: u64,
    /// `populated / total`, from 0.0 to 1.0. 0.0 when there are no records.
    pub fill_rate: f64,
    /// Distinct non-null values. `None` when not computed: in
    /// [`DataProfiler::profile_org`] without
    /// [`count_distinct`](DataProfiler::count_distinct), or for a field the describe
    /// marks as not `groupable`.
    pub distinct: Option<u64>,
    /// Shortest string value, in characters. `None` when no string value was seen,
    /// and always `None` from [`DataProfiler::profile_org`].
    pub min_length: Option<usize>,
    /// Longest string value, in characters. Same rules as `min_length`.
    pub max_length: Option<usize>,
}

impl FieldProfile {
    /// `true` when every non-null value is distinct (a candidate key), and there is at
    /// least one value. `false` when distinct values were not computed.
    #[must_use]
    pub fn is_unique(&self) -> bool {
        self.populated > 0 && self.distinct == Some(self.populated)
    }
}

/// Profile of one object: a row count plus a [`FieldProfile`] per field.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectProfile {
    /// SObject API name.
    pub sobject: String,
    /// Records profiled.
    pub total_records: u64,
    /// One entry per profiled field, in describe order.
    pub fields: Vec<FieldProfile>,
    /// Fields that could not be profiled ([`DataProfiler::profile_org`] only: fields
    /// that are not `aggregatable`).
    pub skipped: Vec<String>,
}

impl ObjectProfile {
    /// Looks up a field's profile by API name (case-insensitive).
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldProfile> {
        self.fields
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(name))
    }

    /// Fields whose fill rate is strictly below `threshold` (0.0 to 1.0), least filled
    /// first. Empty when there are no records.
    #[must_use]
    pub fn sparse_fields(&self, threshold: f64) -> Vec<&FieldProfile> {
        if self.total_records == 0 {
            return Vec::new();
        }
        let mut sparse: Vec<&FieldProfile> = self
            .fields
            .iter()
            .filter(|f| f.fill_rate < threshold)
            .collect();
        sparse.sort_by(|a, b| a.fill_rate.total_cmp(&b.fill_rate));
        sparse
    }

    /// Fields with no value in any record. Empty when there are no records.
    #[must_use]
    pub fn empty_fields(&self) -> Vec<&FieldProfile> {
        if self.total_records == 0 {
            return Vec::new();
        }
        self.fields.iter().filter(|f| f.populated == 0).collect()
    }
}

impl Display for ObjectProfile {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{}: {} records", self.sobject, self.total_records)?;
        writeln!(
            f,
            "{:<40} {:>10} {:>10} {:>8} {:>10} {:>11}",
            "Field", "Populated", "Nulls", "Fill", "Distinct", "Length"
        )?;
        for field in &self.fields {
            let distinct = field
                .distinct
                .map_or_else(|| "-".to_string(), |d| d.to_string());
            let length = match (field.min_length, field.max_length) {
                (Some(min), Some(max)) => format!("{min}..{max}"),
                _ => "-".to_string(),
            };
            writeln!(
                f,
                "{:<40} {:>10} {:>10} {:>7.1}% {:>10} {:>11}",
                field.name,
                field.populated,
                field.nulls,
                field.fill_rate * 100.0,
                distinct,
                length
            )?;
        }
        if !self.skipped.is_empty() {
            writeln!(f, "Skipped (not aggregatable): {}", self.skipped.join(", "))?;
        }
        Ok(())
    }
}

/// Profiles an object's fields, in memory or with aggregate SOQL.
///
/// See the [module docs](self) for when to use which mode.
#[derive(Debug, Clone)]
pub struct DataProfiler<'a> {
    describe: &'a SObjectDescribe,
    fields_per_query: usize,
    count_distinct: bool,
    where_clause: Option<String>,
}

impl<'a> DataProfiler<'a> {
    /// Creates a profiler for the object described by `describe`.
    #[must_use]
    pub const fn new(describe: &'a SObjectDescribe) -> Self {
        Self {
            describe,
            fields_per_query: DEFAULT_FIELDS_PER_QUERY,
            count_distinct: false,
            where_clause: None,
        }
    }

    /// [`profile_org`](Self::profile_org): fields per aggregate query (default
    /// [`DEFAULT_FIELDS_PER_QUERY`]; 0 is treated as 1). More fields means fewer API
    /// calls but heavier queries.
    #[must_use]
    pub const fn fields_per_query(mut self, n: usize) -> Self {
        self.fields_per_query = if n == 0 { 1 } else { n };
        self
    }

    /// [`profile_org`](Self::profile_org): also run `COUNT_DISTINCT` on `groupable`
    /// fields (default off; it is slower on large objects).
    #[must_use]
    pub const fn count_distinct(mut self, on: bool) -> Self {
        self.count_distinct = on;
        self
    }

    /// [`profile_org`](Self::profile_org): profile only rows matching this SOQL
    /// condition, written without the `WHERE` keyword, for example
    /// `"CreatedDate = LAST_N_DAYS:30"`.
    ///
    /// The condition is inserted into the query as is. Never build it from untrusted
    /// input.
    #[must_use]
    pub fn where_clause(mut self, condition: impl Into<String>) -> Self {
        let condition = condition.into();
        let trimmed = condition.trim();
        self.where_clause = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    /// Profiles `records` in memory against every field in the describe.
    ///
    /// Fields are matched by exact API name, as the REST API returns them. A missing
    /// key, JSON `null` or an empty string counts as null (Salesforce stores blank text
    /// as null). Distinct counts compare JSON values exactly, so `"a"` and `"A"` are
    /// different. Lengths are measured on string values only.
    #[must_use]
    pub fn profile(&self, records: &[DynamicSObject]) -> ObjectProfile {
        let total = records.len() as u64;
        let fields = self
            .describe
            .fields
            .iter()
            .map(|field| profile_field(field, records, total))
            .collect();

        ObjectProfile {
            sobject: self.describe.name.clone(),
            total_records: total,
            fields,
            skipped: Vec::new(),
        }
    }

    /// Profiles the whole object in the org with aggregate SOQL, without pulling rows.
    ///
    /// Sends one `SELECT COUNT(Id) cnt, COUNT(f) c0, ... FROM Object` query per
    /// [`fields_per_query`](Self::fields_per_query) chunk of `aggregatable` fields,
    /// plus `COUNT_DISTINCT` on `groupable` fields when
    /// [`count_distinct`](Self::count_distinct) is on. String lengths are not
    /// available in this mode.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails, for example when an aggregate query times out
    /// on a very large object (narrow it with [`where_clause`](Self::where_clause) or
    /// lower [`fields_per_query`](Self::fields_per_query)).
    pub async fn profile_org<A: Authenticator>(
        &self,
        client: &ForceClient<A>,
    ) -> Result<ObjectProfile> {
        let (aggregatable, skipped): (Vec<&FieldDescribe>, Vec<&FieldDescribe>) =
            self.describe.fields.iter().partition(|f| f.aggregatable);

        let mut total: Option<u64> = None;
        let mut counts: Vec<(u64, Option<u64>)> = Vec::with_capacity(aggregatable.len());

        let chunks: Vec<&[&FieldDescribe]> = if aggregatable.is_empty() {
            vec![&[]]
        } else {
            aggregatable.chunks(self.fields_per_query).collect()
        };

        for chunk in chunks {
            let soql = self.aggregate_soql(chunk);
            let result = client.rest().query::<Value>(&soql).await?;
            let row = result.records.first().unwrap_or(&Value::Null);

            if total.is_none() {
                total = Some(read_count(row, "cnt"));
            }
            for (i, field) in chunk.iter().enumerate() {
                let populated = read_count(row, &format!("c{i}"));
                let distinct = (self.count_distinct && field.groupable)
                    .then(|| read_count(row, &format!("d{i}")));
                counts.push((populated, distinct));
            }
        }

        let total = total.unwrap_or(0);
        let fields = aggregatable
            .iter()
            .zip(counts)
            .map(|(field, (populated, distinct))| {
                let populated = populated.min(total);
                FieldProfile {
                    name: field.name.clone(),
                    field_type: field.type_.clone(),
                    populated,
                    nulls: total - populated,
                    fill_rate: ratio(populated, total),
                    distinct,
                    min_length: None,
                    max_length: None,
                }
            })
            .collect();

        Ok(ObjectProfile {
            sobject: self.describe.name.clone(),
            total_records: total,
            fields,
            skipped: skipped.iter().map(|f| f.name.clone()).collect(),
        })
    }

    /// Builds the aggregate SOQL for one chunk of fields.
    fn aggregate_soql(&self, fields: &[&FieldDescribe]) -> String {
        let mut select = vec!["COUNT(Id) cnt".to_string()];
        for (i, field) in fields.iter().enumerate() {
            select.push(format!("COUNT({}) c{i}", field.name));
            if self.count_distinct && field.groupable {
                select.push(format!("COUNT_DISTINCT({}) d{i}", field.name));
            }
        }
        let mut soql = format!("SELECT {} FROM {}", select.join(", "), self.describe.name);
        if let Some(condition) = &self.where_clause {
            soql.push_str(" WHERE ");
            soql.push_str(condition);
        }
        soql
    }
}

fn profile_field(field: &FieldDescribe, records: &[DynamicSObject], total: u64) -> FieldProfile {
    let mut populated = 0_u64;
    let mut seen: HashSet<String> = HashSet::new();
    let mut min_length: Option<usize> = None;
    let mut max_length: Option<usize> = None;

    for record in records {
        let Some(value) = record.fields.get(&field.name) else {
            continue;
        };
        if is_blank(value) {
            continue;
        }
        populated += 1;
        if let Value::String(s) = value {
            let len = s.chars().count();
            min_length = Some(min_length.map_or(len, |m| m.min(len)));
            max_length = Some(max_length.map_or(len, |m| m.max(len)));
            seen.insert(format!("s:{s}"));
        } else {
            seen.insert(value.to_string());
        }
    }

    FieldProfile {
        name: field.name.clone(),
        field_type: field.type_.clone(),
        populated,
        nulls: total - populated,
        fill_rate: ratio(populated, total),
        distinct: Some(seen.len() as u64),
        min_length,
        max_length,
    }
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

/// Reads an aggregate count. Salesforce returns integers; a missing or non-numeric
/// alias reads as 0.
fn read_count(row: &Value, alias: &str) -> u64 {
    row.get(alias).and_then(Value::as_u64).unwrap_or(0)
}

#[allow(clippy::cast_precision_loss)] // record counts stay far below 2^52
fn ratio(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ForceClientBuilder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::mock_describe::{MockFieldDescribeBuilder, MockSObjectDescribeBuilder};
    use crate::test_utils::must::Must;
    use crate::types::{Attributes, SalesforceId};
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn account_describe() -> SObjectDescribe {
        let mut description = MockFieldDescribeBuilder::new("Description", FieldType::Textarea)
            .length(32_000)
            .build();
        description.aggregatable = false;
        description.groupable = false;
        let mut amount =
            MockFieldDescribeBuilder::new("AnnualRevenue", FieldType::Currency).build();
        amount.groupable = false;

        MockSObjectDescribeBuilder::new("Account")
            .field(MockFieldDescribeBuilder::new("Id", FieldType::Id).build())
            .field(MockFieldDescribeBuilder::new("Name", FieldType::String).build())
            .field(MockFieldDescribeBuilder::new("Website", FieldType::Url).build())
            .field(amount)
            .field(description)
            .build()
    }

    fn record(fields: &Value) -> DynamicSObject {
        let id = SalesforceId::new("001000000000001AAA").must();
        let mut rec = DynamicSObject::new(Attributes::new(
            "Account",
            &id,
            crate::types::ApiVersion::V68,
        ));
        if let Value::Object(map) = fields {
            rec.fields = map.clone();
        }
        rec
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    // ---- in-memory -------------------------------------------------------

    #[test]
    fn profile_counts_fill_nulls_distinct_and_lengths() {
        let describe = account_describe();
        let records = vec![
            record(
                &json!({"Id": "001A", "Name": "Acme", "Website": "acme.com", "AnnualRevenue": 10}),
            ),
            record(&json!({"Id": "001B", "Name": "Globex", "Website": null, "AnnualRevenue": 10})),
            record(&json!({"Id": "001C", "Name": "Acme", "Website": ""})),
            record(&json!({"Id": "001D", "Name": "Initech"})),
        ];

        let profile = DataProfiler::new(&describe).profile(&records);

        assert_eq!(profile.sobject, "Account");
        assert_eq!(profile.total_records, 4);
        assert_eq!(profile.fields.len(), 5);
        assert_eq!(profile.skipped, Vec::<String>::new());

        let name = profile.field("Name").must();
        assert_eq!(name.populated, 4);
        assert_eq!(name.nulls, 0);
        assert!(approx(name.fill_rate, 1.0));
        assert_eq!(name.distinct, Some(3));
        assert_eq!(name.min_length, Some(4));
        assert_eq!(name.max_length, Some(7));
        assert!(!name.is_unique());

        let website = profile.field("website").must();
        assert_eq!(website.populated, 1);
        assert_eq!(website.nulls, 3);
        assert!(approx(website.fill_rate, 0.25));
        assert_eq!(website.distinct, Some(1));

        let revenue = profile.field("AnnualRevenue").must();
        assert_eq!(revenue.populated, 2);
        assert_eq!(revenue.distinct, Some(1));
        assert_eq!(revenue.min_length, None);

        let id = profile.field("Id").must();
        assert!(id.is_unique());

        let description = profile.field("Description").must();
        assert_eq!(description.populated, 0);
        assert_eq!(description.distinct, Some(0));
        assert_eq!(description.max_length, None);
    }

    #[test]
    fn profile_counts_multibyte_lengths_in_chars() {
        let describe = account_describe();
        let records = vec![record(&json!({"Name": "Zürich"}))];
        let name = DataProfiler::new(&describe).profile(&records).fields[1].clone();
        assert_eq!(name.min_length, Some(6));
        assert_eq!(name.max_length, Some(6));
    }

    #[test]
    fn profile_does_not_conflate_string_and_number_values() {
        let describe = account_describe();
        let records = vec![record(&json!({"Name": "1"})), record(&json!({"Name": 1}))];
        let profile = DataProfiler::new(&describe).profile(&records);
        assert_eq!(profile.field("Name").must().distinct, Some(2));
    }

    #[test]
    fn profile_of_no_records_is_all_zero() {
        let describe = account_describe();
        let profile = DataProfiler::new(&describe).profile(&[]);
        assert_eq!(profile.total_records, 0);
        for field in &profile.fields {
            assert_eq!(field.populated, 0);
            assert_eq!(field.nulls, 0);
            assert!(approx(field.fill_rate, 0.0));
        }
        assert_eq!(profile.sparse_fields(0.5).len(), 0);
        assert_eq!(profile.empty_fields().len(), 0);
    }

    #[test]
    fn sparse_and_empty_fields_sort_and_filter() {
        let describe = account_describe();
        let records = vec![
            record(&json!({"Id": "a", "Name": "x", "Website": "w"})),
            record(&json!({"Id": "b", "Name": "y"})),
            record(&json!({"Id": "c", "Name": "z"})),
            record(&json!({"Id": "d", "Name": "q", "AnnualRevenue": 5, "Website": "v"})),
        ];
        let profile = DataProfiler::new(&describe).profile(&records);

        let sparse: Vec<&str> = profile
            .sparse_fields(0.6)
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(sparse, vec!["Description", "AnnualRevenue", "Website"]);

        let empty: Vec<&str> = profile
            .empty_fields()
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(empty, vec!["Description"]);

        // Threshold is strict.
        assert_eq!(profile.sparse_fields(0.25).len(), 1);
    }

    #[test]
    fn display_renders_table_and_skipped() {
        let profile = ObjectProfile {
            sobject: "Account".into(),
            total_records: 4,
            fields: vec![FieldProfile {
                name: "Name".into(),
                field_type: FieldType::String,
                populated: 3,
                nulls: 1,
                fill_rate: 0.75,
                distinct: Some(2),
                min_length: Some(1),
                max_length: Some(9),
            }],
            skipped: vec!["Description".into()],
        };
        let out = profile.to_string();
        assert!(out.starts_with("Account: 4 records\n"));
        assert!(out.contains("Name"));
        assert!(out.contains("75.0%"));
        assert!(out.contains("1..9"));
        assert!(out.contains("Skipped (not aggregatable): Description"));

        let mut bare = profile;
        bare.skipped.clear();
        bare.fields[0].distinct = None;
        bare.fields[0].min_length = None;
        let out = bare.to_string();
        assert!(!out.contains("Skipped"));
        assert!(!out.contains("1..9"));
    }

    // ---- SOQL building ---------------------------------------------------

    #[test]
    fn aggregate_soql_with_distinct_and_where() {
        let describe = account_describe();
        let fields: Vec<&FieldDescribe> = describe.fields.iter().take(2).collect();

        let plain = DataProfiler::new(&describe).aggregate_soql(&fields);
        assert_eq!(
            plain,
            "SELECT COUNT(Id) cnt, COUNT(Id) c0, COUNT(Name) c1 FROM Account"
        );

        let full = DataProfiler::new(&describe)
            .count_distinct(true)
            .where_clause("  IsDeleted = false ")
            .aggregate_soql(&fields);
        assert_eq!(
            full,
            "SELECT COUNT(Id) cnt, COUNT(Id) c0, COUNT_DISTINCT(Id) d0, \
             COUNT(Name) c1, COUNT_DISTINCT(Name) d1 FROM Account WHERE IsDeleted = false"
        );

        let blank_where = DataProfiler::new(&describe)
            .where_clause("   ")
            .aggregate_soql(&[]);
        assert_eq!(blank_where, "SELECT COUNT(Id) cnt FROM Account");
    }

    #[test]
    fn fields_per_query_zero_means_one() {
        let describe = account_describe();
        assert_eq!(
            DataProfiler::new(&describe)
                .fields_per_query(0)
                .fields_per_query,
            1
        );
    }

    // ---- server side -----------------------------------------------------

    async fn client_for(server: &MockServer) -> ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("token", &server.uri());
        ForceClientBuilder::new()
            .authenticate(auth)
            .build()
            .await
            .must()
    }

    fn aggregate_body(row: &Value) -> Value {
        let mut row = row.clone();
        row["attributes"] = json!({"type": "AggregateResult"});
        json!({"totalSize": 1, "done": true, "records": [row]})
    }

    #[tokio::test]
    async fn profile_org_chunks_queries_and_skips_non_aggregatable() {
        let server = MockServer::start().await;
        let client = client_for(&server).await;
        let describe = account_describe();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(query_param(
                "q",
                "SELECT COUNT(Id) cnt, COUNT(Id) c0, COUNT(Name) c1 FROM Account",
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(aggregate_body(&json!({"cnt": 200, "c0": 200, "c1": 190}))),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(query_param(
                "q",
                "SELECT COUNT(Id) cnt, COUNT(Website) c0, COUNT(AnnualRevenue) c1 FROM Account",
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(aggregate_body(&json!({"cnt": 200, "c0": 50, "c1": 0}))),
            )
            .expect(1)
            .mount(&server)
            .await;

        let profile = DataProfiler::new(&describe)
            .fields_per_query(2)
            .profile_org(&client)
            .await
            .must();

        assert_eq!(profile.total_records, 200);
        assert_eq!(profile.skipped, vec!["Description".to_string()]);
        let names: Vec<&str> = profile.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["Id", "Name", "Website", "AnnualRevenue"]);

        let name = profile.field("Name").must();
        assert_eq!(name.populated, 190);
        assert_eq!(name.nulls, 10);
        assert!(approx(name.fill_rate, 0.95));
        assert_eq!(name.distinct, None);
        assert_eq!(name.max_length, None);

        let website = profile.field("Website").must();
        assert!(approx(website.fill_rate, 0.25));
        assert_eq!(profile.empty_fields()[0].name, "AnnualRevenue");
    }

    #[tokio::test]
    async fn profile_org_counts_distinct_on_groupable_fields_only() {
        let server = MockServer::start().await;
        let client = client_for(&server).await;
        let describe = account_describe();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(query_param(
                "q",
                "SELECT COUNT(Id) cnt, COUNT(Id) c0, COUNT_DISTINCT(Id) d0, \
                 COUNT(Name) c1, COUNT_DISTINCT(Name) d1, \
                 COUNT(Website) c2, COUNT_DISTINCT(Website) d2, \
                 COUNT(AnnualRevenue) c3 FROM Account WHERE Industry = 'Tech'",
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(aggregate_body(&json!({
                    "cnt": 10, "c0": 10, "d0": 10, "c1": 10, "d1": 7,
                    "c2": 4, "d2": 4, "c3": 3
                }))),
            )
            .expect(1)
            .mount(&server)
            .await;

        let profile = DataProfiler::new(&describe)
            .count_distinct(true)
            .where_clause("Industry = 'Tech'")
            .profile_org(&client)
            .await
            .must();

        assert!(profile.field("Id").must().is_unique());
        assert_eq!(profile.field("Name").must().distinct, Some(7));
        assert!(profile.field("Website").must().is_unique());
        assert_eq!(profile.field("AnnualRevenue").must().distinct, None);
    }

    #[tokio::test]
    async fn profile_org_with_no_aggregatable_fields_still_counts_rows() {
        let server = MockServer::start().await;
        let client = client_for(&server).await;
        let mut only_text = MockFieldDescribeBuilder::new("Body", FieldType::Textarea).build();
        only_text.aggregatable = false;
        let describe = MockSObjectDescribeBuilder::new("Note__c")
            .field(only_text)
            .build();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .and(query_param("q", "SELECT COUNT(Id) cnt FROM Note__c"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(aggregate_body(&json!({"cnt": 3}))),
            )
            .expect(1)
            .mount(&server)
            .await;

        let profile = DataProfiler::new(&describe)
            .profile_org(&client)
            .await
            .must();
        assert_eq!(profile.total_records, 3);
        assert_eq!(profile.fields.len(), 0);
        assert_eq!(profile.skipped, vec!["Body".to_string()]);
    }

    #[tokio::test]
    async fn profile_org_handles_an_empty_result() {
        let server = MockServer::start().await;
        let client = client_for(&server).await;
        let describe = MockSObjectDescribeBuilder::new("Account")
            .field(MockFieldDescribeBuilder::new("Name", FieldType::String).build())
            .build();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"totalSize": 0, "done": true, "records": []})),
            )
            .mount(&server)
            .await;

        let profile = DataProfiler::new(&describe)
            .profile_org(&client)
            .await
            .must();
        assert_eq!(profile.total_records, 0);
        assert_eq!(profile.fields[0].populated, 0);
        assert!(approx(profile.fields[0].fill_rate, 0.0));
    }

    #[tokio::test]
    async fn profile_org_propagates_query_errors() {
        let server = MockServer::start().await;
        let client = client_for(&server).await;
        let describe = account_describe();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!([
                {"errorCode": "MALFORMED_QUERY", "message": "bad"}
            ])))
            .mount(&server)
            .await;

        assert!(
            DataProfiler::new(&describe)
                .profile_org(&client)
                .await
                .is_err()
        );
    }
}
