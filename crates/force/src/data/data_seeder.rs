//! Data seeder for rapid testing and development.
//!
//! This module provides `DataSeeder`, a utility that combines the schema discovery
//! powers of `DataFaker` with the efficiency of `BatchBuilder` to generate and
//! insert hundreds of valid, mock records into Salesforce in a few seconds.
//!
//! # Example
//!
//! ```no_run
//! # use force::client::ForceClientBuilder;
//! # use force::data::DataSeeder;
//! # use force::auth::ClientCredentials;
//! # #[tokio::main]
//! # async fn main() -> anyhow::Result<()> {
//! # let auth = ClientCredentials::new("id", "secret", "url");
//! # let client = ForceClientBuilder::new().authenticate(auth).build().await?;
//! let seeder = DataSeeder::new(&client).halt_on_error(true);
//!
//! // Generate and insert 500 mock Accounts via the Composite Batch API.
//! let inserted = seeder.seed("Account", 500).await?;
//! println!("Seeded {inserted} Accounts");
//! # Ok(())
//! # }
//! ```

use crate::api::rest_operation::RestOperation;
use crate::auth::Authenticator;
use crate::client::ForceClient;
use crate::error::Result;

use super::data_faker::generate_mock_record;

/// Utility for generating and inserting mock records from schema metadata.
#[derive(Debug)]
pub struct DataSeeder<'a, A: Authenticator> {
    client: &'a ForceClient<A>,
    halt_on_error: bool,
}

impl<'a, A: Authenticator> DataSeeder<'a, A> {
    /// Creates a new data seeder.
    ///
    /// # Arguments
    ///
    /// * `client` - The Force client.
    #[must_use]
    pub fn new(client: &'a ForceClient<A>) -> Self {
        Self {
            client,
            halt_on_error: false,
        }
    }

    /// Sets whether to stop processing if a batch operation fails.
    ///
    /// Default is false.
    #[must_use]
    pub fn halt_on_error(mut self, halt: bool) -> Self {
        self.halt_on_error = halt;
        self
    }

    /// Generates and inserts a specified number of fake records for an SObject.
    ///
    /// This method fetches the object's describe information, generates mock
    /// data using `DataFaker`, and inserts them using the Composite Batch API.
    ///
    /// # Arguments
    ///
    /// * `sobject` - The name of the SObject (e.g., "Account").
    /// * `count` - The number of records to generate and insert.
    ///
    /// # Errors
    ///
    /// Returns an error if the describe call fails or if executing the batch fails.
    pub async fn seed(&self, sobject: &str, count: usize) -> Result<usize> {
        if count == 0 {
            return Ok(0);
        }

        let describe = self.client.rest().describe(sobject).await?;

        let mut success_count = 0;
        let mut current_batch = self
            .client
            .composite()
            .batch()
            .halt_on_error(self.halt_on_error);

        for i in 0..count {
            let record = generate_mock_record(&describe);
            let value = serde_json::to_value(&record.fields).map_err(|e| {
                crate::error::ForceError::InvalidInput(format!(
                    "Failed to serialize mock record: {e}"
                ))
            })?;

            current_batch = current_batch.post(sobject, value)?;

            if current_batch.is_full() || i == count - 1 {
                let response = current_batch.execute().await?;
                for result in response.results {
                    if result.status_code >= 200 && result.status_code < 300 {
                        success_count += 1;
                    } else if self.halt_on_error {
                        return Err(crate::error::ForceError::InvalidInput(
                            "Seed operation failed".into(),
                        ));
                    }
                }

                // Reset the batch for the next chunk
                current_batch = self
                    .client
                    .composite()
                    .batch()
                    .halt_on_error(self.halt_on_error);
            }
        }

        Ok(success_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::builder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn create_mock_server() -> MockServer {
        MockServer::start().await
    }

    async fn create_test_client(mock_server: &MockServer) -> ForceClient<MockAuthenticator> {
        let auth = MockAuthenticator::new("test_token", &mock_server.uri());
        builder().authenticate(auth).build().await.must()
    }

    fn account_describe() -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(r#"{
            "name": "Account",
            "label": "Account",
            "custom": false,
            "queryable": true,
            "activateable": false, "createable": true, "customSetting": false, "deletable": true,
            "deprecatedAndHidden": false, "feedEnabled": true, "hasSubtypes": false,
            "isSubtype": false, "keyPrefix": "001", "labelPlural": "Accounts", "layoutable": true,
            "mergeable": true, "mruEnabled": true, "replicateable": true, "retrieveable": true,
            "searchable": true, "triggerable": true, "undeletable": true, "updateable": true,
            "urls": {}, "childRelationships": [], "recordTypeInfos": [],
            "fields": [
                {
                    "name": "Name", "type": "string", "label": "Account Name", "createable": true,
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
        }"#).must()
    }

    #[tokio::test]
    async fn test_data_seeder_success() {
        let mock_server = create_mock_server().await;
        let client = create_test_client(&mock_server).await;

        let describe_json = account_describe();

        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/sobjects/Account/describe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(describe_json))
            .mount(&mock_server)
            .await;

        // Mock the composite batch response
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/batch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "hasErrors": false,
                "results": [
                    { "statusCode": 201, "result": { "id": "001000000000001AAA", "success": true, "errors": [] } },
                    { "statusCode": 201, "result": { "id": "001000000000002AAA", "success": true, "errors": [] } }
                ]
            })))
            .mount(&mock_server)
            .await;

        let seeder = DataSeeder::new(&client);
        let success_count = seeder.seed("Account", 2).await.must();

        assert_eq!(success_count, 2);
    }

    async fn mount_describe(mock_server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/sobjects/Account/describe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(account_describe()))
            .mount(mock_server)
            .await;
    }

    fn batch_response(status_codes: &[u16]) -> serde_json::Value {
        let results: Vec<_> = status_codes
            .iter()
            .map(|code| json!({ "statusCode": code, "result": null }))
            .collect();
        json!({ "hasErrors": status_codes.iter().any(|c| *c >= 300), "results": results })
    }

    #[tokio::test]
    async fn test_data_seeder_zero_count_sends_nothing() {
        let mock_server = create_mock_server().await;
        let client = create_test_client(&mock_server).await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&mock_server)
            .await;

        assert_eq!(DataSeeder::new(&client).seed("Account", 0).await.must(), 0);
    }

    #[tokio::test]
    async fn test_data_seeder_counts_only_2xx_results() {
        let mock_server = create_mock_server().await;
        let client = create_test_client(&mock_server).await;
        mount_describe(&mock_server).await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/batch"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(batch_response(&[199, 200, 201, 299, 300, 400])),
            )
            .expect(1)
            .mount(&mock_server)
            .await;

        let seeded = DataSeeder::new(&client).seed("Account", 6).await.must();
        assert_eq!(seeded, 3, "200, 201 and 299 count; 199, 300 and 400 do not");
    }

    #[tokio::test]
    async fn test_data_seeder_halt_on_error_returns_error() {
        let mock_server = create_mock_server().await;
        let client = create_test_client(&mock_server).await;
        mount_describe(&mock_server).await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/batch"))
            .and(wiremock::matchers::body_partial_json(
                json!({ "haltOnError": true }),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(batch_response(&[201, 400])))
            .expect(1)
            .mount(&mock_server)
            .await;

        let result = DataSeeder::new(&client)
            .halt_on_error(true)
            .seed("Account", 2)
            .await;
        assert!(
            matches!(&result, Err(crate::error::ForceError::InvalidInput(msg)) if msg == "Seed operation failed"),
            "got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_data_seeder_splits_into_full_batches() {
        let mock_server = create_mock_server().await;
        let client = create_test_client(&mock_server).await;
        mount_describe(&mock_server).await;
        // 26 records: one full batch of 25, then a batch of 1.
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/batch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(batch_response(&[201])))
            .expect(2)
            .mount(&mock_server)
            .await;

        let seeded = DataSeeder::new(&client).seed("Account", 26).await.must();
        assert_eq!(
            seeded, 2,
            "one success per batch response, summed across batches"
        );

        let requests = mock_server.received_requests().await.unwrap_or_default();
        let sizes: Vec<usize> = requests
            .iter()
            .filter(|r| r.method.as_str() == "POST")
            .map(|r| {
                serde_json::from_slice::<serde_json::Value>(&r.body).must()["batchRequests"]
                    .as_array()
                    .map_or(0, Vec::len)
            })
            .collect();
        assert_eq!(sizes, [25, 1]);
    }

    #[tokio::test]
    async fn test_data_seeder_describe_failure_propagates() {
        let mock_server = create_mock_server().await;
        let client = create_test_client(&mock_server).await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/sobjects/Account/describe"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!([{
                "errorCode": "NOT_FOUND",
                "message": "The requested resource does not exist"
            }])))
            .mount(&mock_server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&mock_server)
            .await;

        let result = DataSeeder::new(&client).seed("Account", 3).await;
        let Err(err) = result else {
            panic!("expected describe error");
        };
        assert!(err.to_string().contains("NOT_FOUND"), "{err}");
    }
}
