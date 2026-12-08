//! Data archiver for Salesforce.
//!
//! Provides `DataArchiver`, a utility for seamlessly exporting Salesforce data
//! to local disk formats (JSONL, CSV).
//!
//! # Example
//!
//! ```no_run
//! # use force::client::ForceClientBuilder;
//! # use force::data::DataArchiver;
//! # use force::auth::ClientCredentials;
//! # #[tokio::main]
//! # async fn main() -> anyhow::Result<()> {
//! # let auth = ClientCredentials::new("id", "secret", "url");
//! # let client = ForceClientBuilder::new().authenticate(auth).build().await?;
//! let archiver = DataArchiver::new(&client);
//!
//! // Plain export
//! let count = archiver
//!     .export_to_jsonl::<serde_json::Value>("SELECT Id, Name FROM Account", "accounts.jsonl")
//!     .await?;
//! println!("Exported {count} Accounts");
//!
//! // PII-masked export, driven by the Contact describe metadata
//! let count = archiver
//!     .export_masked_to_jsonl("Contact", "SELECT Id, Name, Email FROM Contact", "contacts.jsonl")
//!     .await?;
//! println!("Exported {count} masked Contacts");
//! # Ok(())
//! # }
//! ```

use super::DataMasker;
use crate::api::rest_operation::RestOperation;
use crate::auth::Authenticator;
use crate::client::ForceClient;
use crate::error::{ForceError, Result, SerializationError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::path::Path;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;

/// Utility for exporting query results to disk.
#[derive(Debug)]
pub struct DataArchiver<'a, A: Authenticator> {
    client: &'a ForceClient<A>,
}

impl<'a, A: Authenticator> DataArchiver<'a, A> {
    /// Creates a new data archiver.
    ///
    /// # Arguments
    ///
    /// * `client` - The Force client.
    #[must_use]
    pub fn new(client: &'a ForceClient<A>) -> Self {
        Self { client }
    }

    /// Exports a SOQL query to a JSON Lines (JSONL) file.
    ///
    /// Each returned record will be serialized as a single JSON object per line.
    ///
    /// # Arguments
    ///
    /// * `soql` - The SOQL query string.
    /// * `path` - The file path to write the JSONL output.
    ///
    /// # Returns
    ///
    /// Returns the number of records written.
    pub async fn export_to_jsonl<T>(&self, soql: &str, path: impl AsRef<Path>) -> Result<usize>
    where
        T: DeserializeOwned + Serialize + Unpin,
    {
        let mut stream = self.client.rest().query_stream::<T>(soql);
        let mut file = File::create(path).await?;
        let mut count = 0;
        let mut buf = Vec::new();

        while let Some(record) = stream.next().await? {
            buf.clear();
            serde_json::to_writer(&mut buf, &record)
                .map_err(|e| ForceError::from(SerializationError::from(e)))?;
            buf.push(b'\n');

            file.write_all(&buf).await?;

            count += 1;
        }

        file.flush().await?;
        Ok(count)
    }

    /// Exports a SOQL query to a JSON Lines (JSONL) file, masking sensitive fields.
    ///
    /// This method fetches the `SObjectDescribe` metadata for the given object
    /// and uses `DataMasker` to automatically redact PII (like Emails, SSNs, etc)
    /// before writing each record to the output file.
    ///
    /// # Arguments
    ///
    /// * `sobject_name` - The API name of the SObject being queried (e.g., "Contact").
    /// * `soql` - The SOQL query string.
    /// * `path` - The file path to write the JSONL output.
    ///
    /// # Returns
    ///
    /// Returns the number of records written.
    pub async fn export_masked_to_jsonl(
        &self,
        sobject_name: &str,
        soql: &str,
        path: impl AsRef<Path>,
    ) -> Result<usize> {
        let describe = self.client.rest().describe(sobject_name).await?;
        let masker = DataMasker::new(&describe);

        let mut stream = self
            .client
            .rest()
            .query_stream::<crate::types::DynamicSObject>(soql);

        let mut file = File::create(path).await?;
        let mut count = 0;
        let mut buf = Vec::new();

        while let Some(mut record) = stream.next().await? {
            masker.mask_record(&mut record);

            buf.clear();
            serde_json::to_writer(&mut buf, &record)
                .map_err(|e| ForceError::from(SerializationError::from(e)))?;
            buf.push(b'\n');

            file.write_all(&buf).await?;

            count += 1;
        }

        file.flush().await?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ForceClientBuilder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use std::env;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn test_export_to_jsonl() {
        let mock_server = MockServer::start().await;

        let query_response = json!({
            "totalSize": 2,
            "done": true,
            "records": [
                {
                    "attributes": {"type": "Account", "url": "/services/data/v68.0/sobjects/Account/001xx000000001AAA"},
                    "Id": "001xx000000001AAA",
                    "Name": "Acme"
                },
                {
                    "attributes": {"type": "Account", "url": "/services/data/v68.0/sobjects/Account/001xx000000002AAA"},
                    "Id": "001xx000000002AAA",
                    "Name": "Globex"
                }
            ]
        });

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(query_response))
            .mount(&mock_server)
            .await;

        let auth = MockAuthenticator::new("token", &mock_server.uri());
        let client = ForceClientBuilder::new()
            .authenticate(auth)
            .build()
            .await
            .must();
        let archiver = DataArchiver::new(&client);

        let file_path = env::temp_dir().join(format!("export_{}.jsonl", std::process::id()));

        let soql = "SELECT Id, Name FROM Account";
        let count = archiver
            .export_to_jsonl::<serde_json::Value>(soql, &file_path)
            .await
            .must();

        assert_eq!(count, 2);

        // Verify file contents
        let contents = std::fs::read_to_string(&file_path).must();
        let lines: Vec<&str> = contents.lines().collect();

        assert_eq!(lines.len(), 2);

        let record1: serde_json::Value = serde_json::from_str(lines[0]).must();
        assert_eq!(record1["Name"], "Acme");

        let record2: serde_json::Value = serde_json::from_str(lines[1]).must();
        assert_eq!(record2["Name"], "Globex");

        // Cleanup
        let _ = std::fs::remove_file(file_path);
    }

    #[tokio::test]
    async fn test_export_masked_to_jsonl() {
        let mock_server = MockServer::start().await;

        let describe_json: serde_json::Value = serde_json::from_str(r#"{
            "name": "Contact",
            "label": "Contact",
            "custom": false,
            "queryable": true,
            "activateable": false, "createable": true, "customSetting": false, "deletable": true,
            "deprecatedAndHidden": false, "feedEnabled": true, "hasSubtypes": false,
            "isSubtype": false, "keyPrefix": "003", "labelPlural": "Contacts", "layoutable": true,
            "mergeable": true, "mruEnabled": true, "replicateable": true, "retrieveable": true,
            "searchable": true, "triggerable": true, "undeletable": true, "updateable": true,
            "urls": {}, "childRelationships": [], "recordTypeInfos": [],
            "fields": [
                {
                    "name": "Name", "type": "string", "label": "Name", "createable": true,
                    "autoNumber": false, "calculated": false,
                    "aggregatable": true, "byteLength": 18,
                    "cascadeDelete": false, "caseSensitive": false, "custom": false,
                    "defaultedOnCreate": true, "dependentPicklist": false, "deprecatedAndHidden": false,
                    "digits": 0, "displayLocationInDecimal": false, "encrypted": false, "externalId": false,
                    "filterable": true, "groupable": true, "highScaleNumber": false, "htmlFormatted": false,
                    "idLookup": true, "length": 18, "nameField": false, "namePointing": false, "nillable": false,
                    "permissionable": false, "polymorphicForeignKey": false, "precision": 0, "queryByDistance": false,
                    "restrictedDelete": false, "restrictedPicklist": false, "scale": 0, "soapType": "xsd:string",
                    "sortable": true, "unique": false, "updateable": false, "writeRequiresMasterRead": false,
                    "referenceTo": []
                },
                {
                    "name": "Email", "type": "email", "label": "Email", "createable": true,
                    "autoNumber": false, "calculated": false,
                    "aggregatable": true, "byteLength": 18,
                    "cascadeDelete": false, "caseSensitive": false, "custom": false,
                    "defaultedOnCreate": true, "dependentPicklist": false, "deprecatedAndHidden": false,
                    "digits": 0, "displayLocationInDecimal": false, "encrypted": false, "externalId": false,
                    "filterable": true, "groupable": true, "highScaleNumber": false, "htmlFormatted": false,
                    "idLookup": true, "length": 18, "nameField": false, "namePointing": false, "nillable": false,
                    "permissionable": false, "polymorphicForeignKey": false, "precision": 0, "queryByDistance": false,
                    "restrictedDelete": false, "restrictedPicklist": false, "scale": 0, "soapType": "xsd:string",
                    "sortable": true, "unique": false, "updateable": false, "writeRequiresMasterRead": false,
                    "referenceTo": []
                }
            ]
        }"#).must();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/sobjects/Contact/describe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(describe_json))
            .mount(&mock_server)
            .await;

        let query_response = json!({
            "totalSize": 1,
            "done": true,
            "records": [
                {
                    "attributes": {"type": "Contact", "url": "/services/data/v68.0/sobjects/Contact/003xx000000001AAA"},
                    "Id": "003xx000000001AAA",
                    "Name": "Jane Doe",
                    "Email": "jane.doe@example.com"
                }
            ]
        });

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(query_response))
            .mount(&mock_server)
            .await;

        let auth = MockAuthenticator::new("token", &mock_server.uri());
        let client = ForceClientBuilder::new()
            .authenticate(auth)
            .build()
            .await
            .must();
        let archiver = DataArchiver::new(&client);

        let file_path = env::temp_dir().join(format!("export_masked_{}.jsonl", std::process::id()));

        let soql = "SELECT Id, Name, Email FROM Contact";
        let count = archiver
            .export_masked_to_jsonl("Contact", soql, &file_path)
            .await
            .must();

        assert_eq!(count, 1);

        let contents = std::fs::read_to_string(&file_path).must();
        let lines: Vec<&str> = contents.lines().collect();

        assert_eq!(lines.len(), 1);

        let record: serde_json::Value = serde_json::from_str(lines[0]).must();
        assert_eq!(record["Name"], "Jane Doe");
        assert_eq!(record["Email"], "***@***.***"); // Should be masked!

        let _ = std::fs::remove_file(file_path);
    }

    async fn archiver_client(
        mock_server: &MockServer,
    ) -> crate::client::ForceClient<MockAuthenticator> {
        ForceClientBuilder::new()
            .authenticate(MockAuthenticator::new("token", &mock_server.uri()))
            .build()
            .await
            .must()
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        env::temp_dir().join(format!("{name}_{}.jsonl", std::process::id()))
    }

    #[tokio::test]
    async fn test_export_to_jsonl_empty_result_writes_empty_file() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "totalSize": 0, "done": true, "records": []
            })))
            .mount(&mock_server)
            .await;
        let client = archiver_client(&mock_server).await;
        let file_path = temp_path("export_empty");

        let count = DataArchiver::new(&client)
            .export_to_jsonl::<serde_json::Value>("SELECT Id FROM Account", &file_path)
            .await
            .must();

        assert_eq!(count, 0);
        assert_eq!(std::fs::read_to_string(&file_path).must(), "");
        let _ = std::fs::remove_file(file_path);
    }

    #[tokio::test]
    async fn test_export_to_jsonl_follows_next_records_url() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "totalSize": 3,
                "done": false,
                "nextRecordsUrl": "/services/data/v68.0/query/01gxx-2000",
                "records": [{"Id": "001xx000000001AAA"}, {"Id": "001xx000000002AAA"}]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query/01gxx-2000"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "totalSize": 3,
                "done": true,
                "records": [{"Id": "001xx000000003AAA"}]
            })))
            .expect(1)
            .mount(&mock_server)
            .await;
        let client = archiver_client(&mock_server).await;
        let file_path = temp_path("export_paged");

        let count = DataArchiver::new(&client)
            .export_to_jsonl::<serde_json::Value>("SELECT Id FROM Account", &file_path)
            .await
            .must();

        assert_eq!(count, 3);
        let contents = std::fs::read_to_string(&file_path).must();
        let ids: Vec<String> = contents
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).must()["Id"].to_string())
            .collect();
        assert_eq!(
            ids,
            [
                "\"001xx000000001AAA\"",
                "\"001xx000000002AAA\"",
                "\"001xx000000003AAA\""
            ]
        );
        assert!(
            contents.ends_with('\n'),
            "every record line ends with a newline"
        );
        let _ = std::fs::remove_file(file_path);
    }

    #[tokio::test]
    async fn test_export_to_jsonl_query_error_propagates() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!([{
                "errorCode": "MALFORMED_QUERY",
                "message": "unexpected token"
            }])))
            .mount(&mock_server)
            .await;
        let client = archiver_client(&mock_server).await;
        let file_path = temp_path("export_query_error");

        let result = DataArchiver::new(&client)
            .export_to_jsonl::<serde_json::Value>("SELECT FROM", &file_path)
            .await;

        let Err(err) = result else {
            panic!("expected query error");
        };
        assert!(err.to_string().contains("MALFORMED_QUERY"), "{err}");
        let _ = std::fs::remove_file(file_path);
    }

    #[tokio::test]
    async fn test_export_masked_to_jsonl_describe_error_creates_no_file() {
        let mock_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/sobjects/Nope__c/describe"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!([{
                "errorCode": "NOT_FOUND",
                "message": "The requested resource does not exist"
            }])))
            .mount(&mock_server)
            .await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&mock_server)
            .await;
        let client = archiver_client(&mock_server).await;
        let file_path = temp_path("export_masked_describe_error");
        let _ = std::fs::remove_file(&file_path);

        let result = DataArchiver::new(&client)
            .export_masked_to_jsonl("Nope__c", "SELECT Id FROM Nope__c", &file_path)
            .await;

        let Err(err) = result else {
            panic!("expected describe error");
        };
        assert!(err.to_string().contains("NOT_FOUND"), "{err}");
        assert!(
            !file_path.exists(),
            "describe runs before the file is created"
        );
    }
}
