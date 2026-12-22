//! REST API methods of the API Catalog handler (Spring '27, v69.0+).

use super::ApiCatalogHandler;
use super::rest_types::{
    RestApi, RestApiCollection, RestApiConnection, RestApiConnectionCollection,
    RestApiConnectionId, RestApiConnectionUpdateInput, RestApiId, RestApiOperationCollection,
    RestApiSource, RestApiVersion, RestApiVersionCollection, RestApiVersionId,
};
use crate::error::Result;

const REST_APIS: &str = "api-catalog/rest-apis";

fn api_path(id: &RestApiId) -> Result<String> {
    Ok(format!("{REST_APIS}/{}", id.path_segment()?))
}

fn version_path(id: &RestApiId, version_id: &RestApiVersionId) -> Result<String> {
    Ok(format!(
        "{}/versions/{}",
        api_path(id)?,
        version_id.path_segment()?
    ))
}

fn connection_path(
    id: &RestApiId,
    version_id: &RestApiVersionId,
    connection_id: &RestApiConnectionId,
) -> Result<String> {
    Ok(format!(
        "{}/connections/{}",
        version_path(id, version_id)?,
        connection_id.path_segment()?
    ))
}

/// REST APIs in the catalog (Spring '27). These methods need API version
/// v69.0 or later; the server rejects them on earlier versions.
impl<A: crate::auth::Authenticator> ApiCatalogHandler<A> {
    /// Lists REST APIs from all sources, or from one `source`.
    ///
    /// `GET /api-catalog/rest-apis`
    ///
    /// Salesforce documents a maximum of 100 APIs and no paging, so filter by
    /// source in a large org.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the response cannot be decoded.
    pub async fn list_rest_apis(
        &self,
        source: Option<&RestApiSource>,
    ) -> Result<RestApiCollection> {
        let url = self.inner.resolve_url(REST_APIS).await?;
        let mut request = self.inner.get(&url);
        if let Some(source) = source {
            request = request.query(&[("source", source.as_str())]);
        }
        self.send(request, "List REST APIs failed").await
    }

    /// Gets one REST API.
    ///
    /// `GET /api-catalog/rest-apis/{id}`
    ///
    /// # Errors
    ///
    /// Returns an error if `id` is not valid, the request fails, or the
    /// response cannot be decoded.
    pub async fn get_rest_api(&self, id: &RestApiId) -> Result<RestApi> {
        let url = self.inner.resolve_url(&api_path(id)?).await?;
        self.send(self.inner.get(&url), "Get REST API failed").await
    }

    /// Removes a REST API and all its versions from the catalog.
    ///
    /// `DELETE /api-catalog/rest-apis/{id}`
    ///
    /// The API stays in its source system, except that an External Services
    /// API is also removed from External Services. A MuleSoft API comes back at
    /// the next sync unless you remove its Exchange tags.
    ///
    /// # Errors
    ///
    /// Returns an error if `id` is not valid or the request fails. The server
    /// returns 400 for `Connect` and `NamedQuery` APIs, 404 if the API is
    /// already deleted, and 409 if it is in use.
    pub async fn delete_rest_api(&self, id: &RestApiId) -> Result<()> {
        self.delete_path(&api_path(id)?, "Delete REST API failed")
            .await
    }

    /// Lists the versions of a REST API.
    ///
    /// `GET /api-catalog/rest-apis/{id}/versions`
    ///
    /// # Errors
    ///
    /// Returns an error if `id` is not valid, the request fails, or the
    /// response cannot be decoded.
    pub async fn list_rest_api_versions(&self, id: &RestApiId) -> Result<RestApiVersionCollection> {
        let path = format!("{}/versions", api_path(id)?);
        let url = self.inner.resolve_url(&path).await?;
        self.send(self.inner.get(&url), "List REST API versions failed")
            .await
    }

    /// Gets one version of a REST API.
    ///
    /// `GET /api-catalog/rest-apis/{id}/versions/{version_id}`
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid, the request fails, or the
    /// response cannot be decoded.
    pub async fn get_rest_api_version(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
    ) -> Result<RestApiVersion> {
        let url = self
            .inner
            .resolve_url(&version_path(id, version_id)?)
            .await?;
        self.send(self.inner.get(&url), "Get REST API version failed")
            .await
    }

    /// Removes one version of a REST API from the catalog.
    ///
    /// `DELETE /api-catalog/rest-apis/{id}/versions/{version_id}`
    ///
    /// The limits of [`delete_rest_api`](Self::delete_rest_api) apply.
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid or the request fails.
    pub async fn delete_rest_api_version(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
    ) -> Result<()> {
        self.delete_path(
            &version_path(id, version_id)?,
            "Delete REST API version failed",
        )
        .await
    }

    /// Lists the operations of a REST API version.
    ///
    /// `GET /api-catalog/rest-apis/{id}/versions/{version_id}/operations`
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid, the request fails, or the
    /// response cannot be decoded.
    pub async fn list_rest_api_operations(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
    ) -> Result<RestApiOperationCollection> {
        let path = format!("{}/operations", version_path(id, version_id)?);
        let url = self.inner.resolve_url(&path).await?;
        self.send(self.inner.get(&url), "List REST API operations failed")
            .await
    }

    /// Lists the connections of a REST API version.
    ///
    /// `GET /api-catalog/rest-apis/{id}/versions/{version_id}/connections`
    ///
    /// The list is empty for sources that have no connections.
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid, the request fails, or the
    /// response cannot be decoded.
    pub async fn list_rest_api_connections(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
    ) -> Result<RestApiConnectionCollection> {
        let path = format!("{}/connections", version_path(id, version_id)?);
        let url = self.inner.resolve_url(&path).await?;
        self.send(self.inner.get(&url), "List REST API connections failed")
            .await
    }

    /// Gets one connection of a REST API version.
    ///
    /// `GET /api-catalog/rest-apis/{id}/versions/{version_id}/connections/{connection_id}`
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid, the request fails, or the
    /// response cannot be decoded.
    pub async fn get_rest_api_connection(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
        connection_id: &RestApiConnectionId,
    ) -> Result<RestApiConnection> {
        let path = connection_path(id, version_id, connection_id)?;
        let url = self.inner.resolve_url(&path).await?;
        self.send(self.inner.get(&url), "Get REST API connection failed")
            .await
    }

    /// Changes a MuleSoft connection.
    ///
    /// `PATCH /api-catalog/rest-apis/{id}/versions/{version_id}/connections/{connection_id}`
    ///
    /// A new label or description can send a manually approved connection back
    /// to pending approval.
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid, the request fails, or the
    /// response cannot be decoded. The server returns 400 if the source is not
    /// `Anypoint`.
    pub async fn update_rest_api_connection(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
        connection_id: &RestApiConnectionId,
        input: &RestApiConnectionUpdateInput,
    ) -> Result<RestApiConnection> {
        let path = connection_path(id, version_id, connection_id)?;
        let url = self.inner.resolve_url(&path).await?;
        self.send(
            self.inner.patch(&url).json(input),
            "Update REST API connection failed",
        )
        .await
    }

    /// Deletes a MuleSoft connection.
    ///
    /// `DELETE /api-catalog/rest-apis/{id}/versions/{version_id}/connections/{connection_id}`
    ///
    /// The cleanup of its credentials and permission set is not atomic.
    ///
    /// # Errors
    ///
    /// Returns an error if an ID is not valid or the request fails. The server
    /// returns 400 if the source is not `Anypoint`, 404 if the connection is
    /// already deleted, and 409 for the default connection.
    pub async fn delete_rest_api_connection(
        &self,
        id: &RestApiId,
        version_id: &RestApiVersionId,
        connection_id: &RestApiConnectionId,
    ) -> Result<()> {
        self.delete_path(
            &connection_path(id, version_id, connection_id)?,
            "Delete REST API connection failed",
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::api_catalog::RestApiConnectionStatus;
    use crate::client::{ForceClient, builder};
    use crate::error::ForceError;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::{Value, json};
    use wiremock::matchers::{body_json, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const API: &str = "ANYPOINT:order-management-api";
    const CONNECTION: &str = "0CnB000000000002AAA";

    // The bodies below are the examples from the API Catalog Connect REST API guide.

    fn api_json() -> Value {
        json!({
            "id": API,
            "source": "ANYPOINT",
            "label": "Order Management API",
            "description": "Manages customer orders and fulfillment."
        })
    }

    fn version_json() -> Value {
        json!({
            "id": "v2",
            "restApiId": API,
            "source": "ANYPOINT",
            "label": "Order Management API v2",
            "description": "Current version of the Order Management API.",
            "version": "2.0.0",
            "externalSourceIdentifier": "order-management-api:2.0.0",
            "developerName": "OrderManagementApiV2"
        })
    }

    fn connection_json() -> Value {
        json!({
            "id": CONNECTION,
            "uniqueName": "OrderManagementSandbox",
            "label": "Order Management Sandbox",
            "description": "Connects to the sandbox Order Management API instance.",
            "status": "ACTIVE",
            "isDefault": false,
            "namedCredentialId": "0XA000000000002AAA",
            "namedCredentialName": "OrderManagementSandbox",
            "externalCredentialId": "0XG000000000002AAA",
            "externalCredentialName": "OrderManagementSandboxEC",
            "externalCredentialLabel": "Order Management Sandbox External Credential",
            "permissionSetId": "0PS000000000002AAA",
            "permissionSetName": "OrderManagementSandboxAccess",
            "externalServiceRegistrationId": "0JH000000000002AAA",
            "slaTierId": "sandbox-tier",
            "activatedActions": 0
        })
    }

    fn ids() -> (RestApiId, RestApiVersionId, RestApiConnectionId) {
        (
            RestApiId::new(API),
            RestApiVersionId::new("v2"),
            RestApiConnectionId::new(CONNECTION),
        )
    }

    async fn setup() -> (MockServer, ForceClient<MockAuthenticator>) {
        let server = MockServer::start().await;
        let client = builder()
            .authenticate(MockAuthenticator::new("t", &server.uri()))
            .build()
            .await
            .must();
        (server, client)
    }

    /// Expects one `verb` request to `rest-apis{suffix}`.
    async fn expect(server: &MockServer, verb: &str, suffix: &str, response: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(format!(
                "/services/data/v68.0/api-catalog/rest-apis{suffix}"
            )))
            .respond_with(response)
            .expect(1)
            .mount(server)
            .await;
    }

    fn ok(body: Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(body)
    }

    #[tokio::test]
    async fn test_list_rest_apis_with_and_without_source() {
        let (server, client) = setup().await;
        let base = "/services/data/v68.0/api-catalog/rest-apis";
        Mock::given(method("GET"))
            .and(path(base))
            .and(query_param("source", "APEX_REST"))
            .respond_with(ok(json!({"restApis": []})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(base))
            .and(query_param_is_missing("source"))
            .respond_with(ok(json!({"restApis": [api_json()]})))
            .expect(1)
            .mount(&server)
            .await;
        let catalog = client.api_catalog();

        let all = catalog.list_rest_apis(None).await.must();
        assert_eq!(all.rest_apis[0].id.as_str(), API);
        assert_eq!(all.rest_apis[0].source, RestApiSource::Anypoint);
        let apex = catalog
            .list_rest_apis(Some(&RestApiSource::ApexRest))
            .await
            .must();
        assert_eq!(apex.rest_apis.len(), 0);
    }

    #[tokio::test]
    async fn test_get_and_delete_rest_api() {
        let (server, client) = setup().await;
        let one = format!("/{API}");
        expect(&server, "GET", &one, ok(api_json())).await;
        expect(&server, "DELETE", &one, ResponseTemplate::new(204)).await;
        let (api, ..) = ids();

        let got = client.api_catalog().get_rest_api(&api).await.must();
        assert_eq!(got.label, "Order Management API");
        client.api_catalog().delete_rest_api(&api).await.must();
    }

    #[tokio::test]
    async fn test_versions_and_operations() {
        let (server, client) = setup().await;
        let versions = format!("/{API}/versions");
        let one = format!("{versions}/v2");
        expect(
            &server,
            "GET",
            &versions,
            ok(json!({"restApiVersions": [version_json()]})),
        )
        .await;
        expect(&server, "GET", &one, ok(version_json())).await;
        expect(&server, "DELETE", &one, ResponseTemplate::new(204)).await;
        expect(
            &server,
            "GET",
            &format!("{one}/operations"),
            ok(json!({"apiVersionOperations": [{
                "id": "getOrder", "name": "getOrder", "method": "GET",
                "description": "Gets an order by ID.",
                "resource": "/orders/{orderId}", "isActive": true
            }]})),
        )
        .await;
        let catalog = client.api_catalog();

        let listed = catalog
            .list_rest_api_versions(&RestApiId::new(API))
            .await
            .must();
        // The IDs in a listed version are enough for the next calls.
        let v = &listed.rest_api_versions[0];
        let got = catalog
            .get_rest_api_version(&v.rest_api_id, &v.id)
            .await
            .must();
        assert_eq!(&got, v);
        assert_eq!(got.version.as_deref(), Some("2.0.0"));
        let ops = catalog
            .list_rest_api_operations(&v.rest_api_id, &v.id)
            .await
            .must();
        assert_eq!(ops.api_version_operations[0].resource, "/orders/{orderId}");
        assert!(ops.api_version_operations[0].is_active);
        catalog
            .delete_rest_api_version(&v.rest_api_id, &v.id)
            .await
            .must();
    }

    #[tokio::test]
    async fn test_connections() {
        let (server, client) = setup().await;
        let all = format!("/{API}/versions/v2/connections");
        let one = format!("{all}/{CONNECTION}");
        expect(
            &server,
            "GET",
            &all,
            ok(json!({"connections": [connection_json()]})),
        )
        .await;
        expect(&server, "GET", &one, ok(connection_json())).await;
        expect(&server, "DELETE", &one, ResponseTemplate::new(204)).await;
        Mock::given(method("PATCH"))
            .and(path(format!(
                "/services/data/v68.0/api-catalog/rest-apis{one}"
            )))
            .and(body_json(json!({"label": "New"})))
            .respond_with(ok(connection_json()))
            .expect(1)
            .mount(&server)
            .await;
        let catalog = client.api_catalog();
        let (api, version, connection) = ids();

        let listed = catalog
            .list_rest_api_connections(&api, &version)
            .await
            .must();
        let got = catalog
            .get_rest_api_connection(&api, &version, &connection)
            .await
            .must();
        assert_eq!(listed.connections[0], got);
        assert_eq!(got.status, Some(RestApiConnectionStatus::Active));
        assert_eq!(got.is_default, Some(false));
        assert_eq!(got.sla_tier_id.as_deref(), Some("sandbox-tier"));
        let input = RestApiConnectionUpdateInput {
            label: Some("New".into()),
            ..Default::default()
        };
        catalog
            .update_rest_api_connection(&api, &version, &connection, &input)
            .await
            .must();
        catalog
            .delete_rest_api_connection(&api, &version, &connection)
            .await
            .must();
    }

    #[tokio::test]
    async fn test_delete_in_use_api_returns_the_server_error() {
        let (server, client) = setup().await;
        expect(
            &server,
            "DELETE",
            &format!("/{API}"),
            ResponseTemplate::new(409)
                .set_body_json(json!([{"errorCode": "CONFLICT", "message": "in use"}])),
        )
        .await;
        let err = client
            .api_catalog()
            .delete_rest_api(&RestApiId::new(API))
            .await
            .err()
            .must();
        assert!(err.to_string().contains("in use"), "{err}");
    }

    #[tokio::test]
    async fn test_bad_ids_send_no_request() {
        let (server, client) = setup().await;
        let catalog = client.api_catalog();
        let (api, version, connection) = ids();
        let dots = RestApiVersionId::new("..");
        let results = [
            catalog.delete_rest_api(&RestApiId::new("")).await,
            catalog.delete_rest_api_version(&api, &dots).await,
            catalog
                .delete_rest_api_connection(&api, &version, &RestApiConnectionId::new("."))
                .await,
            catalog
                .delete_rest_api_connection(&api, &dots, &connection)
                .await,
        ];
        for result in results {
            assert!(matches!(result, Err(ForceError::InvalidInput(_))));
        }
        assert_eq!(server.received_requests().await.must().len(), 0);
    }

    #[tokio::test]
    async fn test_slash_in_an_id_cannot_change_the_endpoint() {
        let (server, client) = setup().await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let id = RestApiId::new("../mcp-servers/1mcxx0000000001AAA");
        client.api_catalog().delete_rest_api(&id).await.must();
        let requests = server.received_requests().await.must();
        assert_eq!(
            requests[0].url.path(),
            "/services/data/v68.0/api-catalog/rest-apis/..%2Fmcp-servers%2F1mcxx0000000001AAA"
        );
    }
}
