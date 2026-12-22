//! Tooling API `symbols` resource (Beta, v68.0+).
//!
//! Returns metadata for sObjects and Apex types (classes, interfaces, enums,
//! triggers), with their members. The org allows one request at a time. Do not call it in parallel.

use crate::api::rest_operation::RestOperation;
use crate::types::ApiVersion;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Category of types to get.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolCategory {
    /// Standard Apex types (`System`, `Database`, `Messaging`, ...).
    Builtin,
    /// Custom and packaged Apex types.
    Database,
    /// Dynamic Apex types.
    Dynamic,
    /// sObjects: standard and custom objects, custom metadata types, custom
    /// settings, platform events, external objects, and big objects.
    SObject,
}

impl SymbolCategory {
    /// Returns the wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Database => "database",
            Self::Dynamic => "dynamic",
            Self::SObject => "sobject",
        }
    }
}

/// Query for the `symbols` resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolsRequest {
    /// Required category.
    pub category: SymbolCategory,
    /// Namespace filter. `Some("")` means the local org namespace only.
    /// `None` means all namespaces.
    pub namespace: Option<String>,
    /// Type name filter. An exact, case-insensitive match. Custom objects need
    /// the `__c` suffix.
    pub name: Option<String>,
}

impl SymbolsRequest {
    /// Creates a request for all types in `category`.
    #[must_use]
    pub const fn new(category: SymbolCategory) -> Self {
        Self {
            category,
            namespace: None,
            name: None,
        }
    }

    /// Sets the namespace filter. Use `""` for the local namespace.
    #[must_use]
    pub fn namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }

    /// Sets the type name filter.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Returns the query parameters. An empty namespace is kept.
    fn query_params(&self) -> Vec<(&'static str, &str)> {
        let mut params = vec![("category", self.category.as_str())];
        if let Some(ns) = &self.namespace {
            params.push(("namespace", ns.as_str()));
        }
        if let Some(name) = &self.name {
            params.push(("name", name.as_str()));
        }
        params
    }
}

/// (De)serializes an optional API version sent as a JSON number, such as `45.0`.
mod api_version_number {
    use crate::types::ApiVersion;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<ApiVersion>, D::Error> {
        Option::<f64>::deserialize(deserializer)?
            // `{:?}` keeps the `.0` that `ApiVersion` requires.
            .map(|n| format!("v{n:?}").parse().map_err(D::Error::custom))
            .transpose()
    }

    // serde's `with` passes `&Option<T>`.
    #[allow(clippy::ref_option, clippy::trivially_copy_pass_by_ref)]
    pub(super) fn serialize<S: Serializer>(
        version: &Option<ApiVersion>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match version {
            Some(v) => serializer.serialize_some(&f64::from(v.major())),
            None => serializer.serialize_none(),
        }
    }
}

/// Reference to an Apex type, for example `List<String>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ApexTypeRef {
    /// Namespace, or `None`.
    #[serde(default)]
    pub namespace_prefix: Option<String>,
    /// Type name.
    #[serde(default)]
    pub name: String,
    /// Generic type arguments, or `None` if not generic.
    #[serde(default)]
    pub type_parameters: Option<Vec<Self>>,
}

/// Parameter of an annotation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApexAnnotationParameter {
    /// Parameter name.
    #[serde(default)]
    pub name: String,
    /// Parameter type.
    #[serde(default, rename = "type")]
    pub param_type: Option<ApexTypeRef>,
    /// Parameter value.
    #[serde(default)]
    pub value: Option<String>,
}

/// Annotation on a type or member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApexAnnotation {
    /// Annotation name.
    #[serde(default)]
    pub name: String,
    /// Annotation parameters.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub parameters: Vec<ApexAnnotationParameter>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
}

/// Field declared on a type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldSymbol {
    /// Field name.
    #[serde(default)]
    pub name: String,
    /// Field type.
    #[serde(default, rename = "type")]
    pub field_type: Option<ApexTypeRef>,
    /// Modifiers.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub modifiers: Vec<String>,
    /// Annotations.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub annotations: Vec<ApexAnnotation>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
    /// Declaring type. Set only for inherited fields.
    #[serde(default)]
    pub defining_type: Option<ApexTypeRef>,
    /// First installed package version with this field, such as `1.0`. `None`
    /// if it is not in an installed managed package.
    #[serde(default)]
    pub min_version: Option<String>,
    /// Last installed package version with this field. `None` if it is not in
    /// an installed managed package.
    #[serde(default)]
    pub max_version: Option<String>,
    /// First API version with this field, or `None` for no minimum.
    #[serde(default, with = "api_version_number")]
    pub min_api_version: Option<ApiVersion>,
    /// Last API version with this field, or `None` for no maximum.
    #[serde(default, with = "api_version_number")]
    pub max_api_version: Option<ApiVersion>,
}

/// Property accessor (`get` or `set`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApexAccessor {
    /// Modifiers.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub modifiers: Vec<String>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
}

/// Property declared on a type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PropertySymbol {
    /// Property name.
    #[serde(default)]
    pub name: String,
    /// Property type.
    #[serde(default, rename = "type")]
    pub property_type: Option<ApexTypeRef>,
    /// Modifiers.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub modifiers: Vec<String>,
    /// Annotations.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub annotations: Vec<ApexAnnotation>,
    /// Get accessor, if present.
    #[serde(default)]
    pub getter: Option<ApexAccessor>,
    /// Set accessor, if present.
    #[serde(default)]
    pub setter: Option<ApexAccessor>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
    /// Declaring type. Set only for inherited properties.
    #[serde(default)]
    pub defining_type: Option<ApexTypeRef>,
    /// First installed package version with this property, such as `1.0`. `None`
    /// if it is not in an installed managed package.
    #[serde(default)]
    pub min_version: Option<String>,
    /// Last installed package version with this property. `None` if it is not in
    /// an installed managed package.
    #[serde(default)]
    pub max_version: Option<String>,
    /// First API version with this property, or `None` for no minimum.
    #[serde(default, with = "api_version_number")]
    pub min_api_version: Option<ApiVersion>,
    /// Last API version with this property, or `None` for no maximum.
    #[serde(default, with = "api_version_number")]
    pub max_api_version: Option<ApiVersion>,
}

/// Method or constructor parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParameterSymbol {
    /// Parameter name.
    #[serde(default)]
    pub name: String,
    /// Parameter type.
    #[serde(default, rename = "type")]
    pub param_type: Option<ApexTypeRef>,
    /// Annotations.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub annotations: Vec<ApexAnnotation>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
}

/// Method or constructor declared on a type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MethodSymbol {
    /// Method name.
    #[serde(default)]
    pub name: String,
    /// `Some(true)` for a constructor. Otherwise `None`.
    #[serde(default)]
    pub is_constructor: Option<bool>,
    /// Return type. `None` for a constructor.
    #[serde(default)]
    pub return_type: Option<ApexTypeRef>,
    /// Modifiers.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub modifiers: Vec<String>,
    /// Annotations.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub annotations: Vec<ApexAnnotation>,
    /// Parameters.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub parameters: Vec<ParameterSymbol>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
    /// Declaring type. Set only for inherited methods.
    #[serde(default)]
    pub defining_type: Option<ApexTypeRef>,
    /// First installed package version with this method, such as `1.0`. `None`
    /// if it is not in an installed managed package.
    #[serde(default)]
    pub min_version: Option<String>,
    /// Last installed package version with this method. `None` if it is not in
    /// an installed managed package.
    #[serde(default)]
    pub max_version: Option<String>,
    /// First API version with this method, or `None` for no minimum.
    #[serde(default, with = "api_version_number")]
    pub min_api_version: Option<ApiVersion>,
    /// Last API version with this method, or `None` for no maximum.
    #[serde(default, with = "api_version_number")]
    pub max_api_version: Option<ApiVersion>,
}

/// Type stub: class, interface, enum, trigger, or sObject.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApexTypeStub {
    /// Type name.
    #[serde(default)]
    pub name: String,
    /// Namespace, or `None`. `Some("")` for an sObject in the current namespace.
    #[serde(default)]
    pub namespace_prefix: Option<String>,
    /// `CLASS`, `INTERFACE`, `ENUM`, `SOBJECT`, or `TRIGGER`.
    #[serde(default)]
    pub kind: String,
    /// Modifiers.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub modifiers: Vec<String>,
    /// Annotations.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub annotations: Vec<ApexAnnotation>,
    /// Superclass, or `None`.
    #[serde(default)]
    pub super_class: Option<ApexTypeRef>,
    /// Implemented interfaces.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub interfaces: Vec<ApexTypeRef>,
    /// Generic type parameters that the type declares, such as `K` and `V` for
    /// `Map`. `None` if not generic.
    #[serde(default)]
    pub type_parameters: Option<Vec<ApexTypeRef>>,
    /// Fields.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub fields: Vec<FieldSymbol>,
    /// Properties.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub properties: Vec<PropertySymbol>,
    /// Methods and constructors.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub methods: Vec<MethodSymbol>,
    /// Nested types.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub inner_types: Vec<Self>,
    /// Trigger operations, for example `BEFORE UPDATE`. `None` for non-triggers.
    #[serde(default)]
    pub trigger_operations: Option<Vec<String>>,
    /// Documentation.
    #[serde(default)]
    pub documentation: Option<String>,
    /// Trigger sObject. `None` for non-triggers.
    #[serde(default)]
    pub trigger_object_type: Option<ApexTypeRef>,
    /// Compile error text, or `None`.
    #[serde(default)]
    pub compile_error: Option<String>,
    /// First installed package version with this type, such as `1.0`. `None`
    /// if it is not in an installed managed package.
    #[serde(default)]
    pub min_version: Option<String>,
    /// Last installed package version with this type. `None` if it is not in
    /// an installed managed package.
    #[serde(default)]
    pub max_version: Option<String>,
    /// First API version with this type, or `None` for no minimum.
    #[serde(default, with = "api_version_number")]
    pub min_api_version: Option<ApiVersion>,
    /// Last API version with this type, or `None` for no maximum.
    #[serde(default, with = "api_version_number")]
    pub max_api_version: Option<ApiVersion>,
    /// Fields that this crate does not model.
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

/// Response of the `symbols` resource.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymbolsResult {
    /// Type stubs.
    #[serde(default, deserialize_with = "crate::types::common::null_as_default")]
    pub type_stubs: Vec<ApexTypeStub>,
}

impl<A: crate::auth::Authenticator> super::ToolingHandler<A> {
    /// Gets sObject and Apex type metadata (Beta).
    ///
    /// `GET /tooling/symbols/`. Needs API v68.0+, Author Apex, and View Setup.
    /// The org allows one request at a time. A parallel request fails.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the response cannot be decoded.
    pub async fn symbols(&self, request: &SymbolsRequest) -> crate::error::Result<SymbolsResult> {
        let url = self.session().resolve_url("tooling/symbols/").await?;
        let http_request = self
            .session()
            .get(&url)
            .query(&request.query_params())
            .build()
            .map_err(crate::error::HttpError::from)?;
        self.session()
            .send_request_and_decode(http_request, "Symbols request failed")
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::builder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::Must;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn apex_pages_body() -> serde_json::Value {
        json!({"typeStubs": [{
            "name": "ApexPages",
            "namespacePrefix": "System",
            "kind": "CLASS",
            "modifiers": ["global"],
            "annotations": [],
            "superClass": null,
            "interfaces": [],
            "fields": [],
            "properties": [],
            "methods": [{
                "name": "addMessage",
                "isConstructor": null,
                "returnType": {"namespacePrefix": null, "name": "void", "typeParameters": null},
                "modifiers": ["global", "static"],
                "annotations": [],
                "parameters": [{
                    "name": "message",
                    "type": {"namespacePrefix": "ApexPages", "name": "Message", "typeParameters": null},
                    "annotations": [],
                    "documentation": ""
                }],
                "documentation": "Add a message to the current page context."
            }],
            "innerTypes": [],
            "triggerOperations": null,
            "documentation": null,
            "triggerObjectType": null,
            "compileError": null
        }]})
    }

    #[test]
    fn test_category_wire_values() {
        assert_eq!(SymbolCategory::Builtin.as_str(), "builtin");
        assert_eq!(SymbolCategory::Database.as_str(), "database");
        assert_eq!(SymbolCategory::Dynamic.as_str(), "dynamic");
        assert_eq!(SymbolCategory::SObject.as_str(), "sobject");
    }

    fn sobject_body() -> serde_json::Value {
        let ty =
            |name: &str| json!({"namespacePrefix": null, "name": name, "typeParameters": null});
        json!({"typeStubs": [{
            "name": "Account",
            "namespacePrefix": "",
            "kind": "SOBJECT",
            "modifiers": ["global"],
            "annotations": [],
            "superClass": null,
            "interfaces": [],
            "typeParameters": null,
            "fields": [{
                "name": "Tier",
                "type": ty("String"),
                "modifiers": [],
                "annotations": [],
                "documentation": "Account tier",
                "definingType": null,
                "minVersion": null,
                "maxVersion": null,
                "minApiVersion": 45.0,
                "maxApiVersion": 60.0
            }, {
                "name": "pkg__Score__c",
                "type": ty("Decimal"),
                "modifiers": [],
                "annotations": [],
                "documentation": "",
                "definingType": null,
                "minVersion": "1.0",
                "maxVersion": "1.1",
                "minApiVersion": null,
                "maxApiVersion": null
            }],
            "properties": [],
            "methods": [],
            "innerTypes": [],
            "triggerOperations": null,
            "documentation": "",
            "triggerObjectType": null,
            "compileError": null,
            "minVersion": null,
            "maxVersion": null,
            "minApiVersion": 20.0,
            "maxApiVersion": null
        }]})
    }

    #[tokio::test]
    async fn test_symbols_sobject_category_decodes_version_ranges() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/tooling/symbols/"))
            .and(query_param("category", "sobject"))
            .and(query_param("name", "Account"))
            .respond_with(ResponseTemplate::new(200).set_body_json(sobject_body()))
            .expect(1)
            .mount(&server)
            .await;
        let client = builder()
            .authenticate(MockAuthenticator::new("t", &server.uri()))
            .build()
            .await
            .must();

        let req = SymbolsRequest::new(SymbolCategory::SObject).name("Account");
        let out = client.tooling().symbols(&req).await.must();
        let stub = &out.type_stubs[0];
        assert_eq!(stub.kind, "SOBJECT");
        assert_eq!(stub.namespace_prefix.as_deref(), Some(""));
        assert_eq!(stub.min_api_version, Some(ApiVersion::new(20)));
        assert_eq!(stub.max_api_version, None);
        assert!(stub.extra.is_empty(), "unmodeled: {:?}", stub.extra);

        let standard = &stub.fields[0];
        assert_eq!(standard.min_api_version, Some(ApiVersion::new(45)));
        assert_eq!(standard.max_api_version, Some(ApiVersion::V60));
        assert_eq!(standard.min_version, None);

        let packaged = &stub.fields[1];
        assert_eq!(packaged.min_version.as_deref(), Some("1.0"));
        assert_eq!(packaged.max_version.as_deref(), Some("1.1"));
        assert_eq!(packaged.min_api_version, None);
    }

    #[test]
    fn test_versions_decode_on_stub_property_and_method() {
        let versions = json!({
            "name": "x", "minVersion": "1.0", "maxVersion": "2.3",
            "minApiVersion": 45.0, "maxApiVersion": 60
        });
        let expected = (
            Some("1.0"),
            Some("2.3"),
            Some(ApiVersion::new(45)),
            Some(ApiVersion::V60),
        );
        macro_rules! check {
            ($ty:ty) => {
                let v: $ty = serde_json::from_value(versions.clone()).must();
                assert_eq!(
                    (
                        v.min_version.as_deref(),
                        v.max_version.as_deref(),
                        v.min_api_version,
                        v.max_api_version
                    ),
                    expected
                );
            };
        }
        check!(ApexTypeStub);
        check!(FieldSymbol);
        check!(PropertySymbol);
        check!(MethodSymbol);
    }

    #[test]
    fn test_v68_response_without_version_keys_decodes() {
        let m: MethodSymbol = serde_json::from_value(json!({"name": "m"})).must();
        assert_eq!(m.min_version, None);
        assert_eq!(m.max_api_version, None);
    }

    #[test]
    fn test_invalid_api_version_numbers_are_rejected() {
        for bad in [
            json!(45.5),
            json!(45.04),
            json!(0),
            json!(-1),
            json!(70000),
            json!("45.0"),
        ] {
            let r =
                serde_json::from_value::<FieldSymbol>(json!({"name": "f", "minApiVersion": bad}));
            assert!(r.is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn test_sobject_stub_round_trips() {
        let body = sobject_body();
        let parsed: SymbolsResult = serde_json::from_value(body.clone()).must();
        assert_eq!(serde_json::to_value(&parsed).must(), body);
    }

    #[test]
    fn test_decode_declared_type_parameters() {
        let stub: ApexTypeStub = serde_json::from_value(json!({
            "name": "Map", "kind": "CLASS",
            "typeParameters": [{"name": "K"}, {"name": "V"}]
        }))
        .must();
        let names: Vec<_> = stub
            .type_parameters
            .must()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, ["K", "V"]);
    }

    #[test]
    fn test_query_params_keep_empty_namespace() {
        let req = SymbolsRequest::new(SymbolCategory::Database).namespace("");
        assert_eq!(
            req.query_params(),
            vec![("category", "database"), ("namespace", "")]
        );
    }

    #[test]
    fn test_null_arrays_and_unknown_keys_decode() {
        let stub: ApexTypeStub = serde_json::from_value(json!({
            "name": "T", "kind": "CLASS", "modifiers": null, "methods": null,
            "fields": null, "newBeta": {"x": 1}
        }))
        .must();
        assert!(stub.modifiers.is_empty() && stub.methods.is_empty());
        assert_eq!(stub.extra["newBeta"]["x"], 1);
    }

    #[test]
    fn test_decode_generic_type_ref() {
        let r: ApexTypeRef = serde_json::from_value(json!({
            "namespacePrefix": "System", "name": "List",
            "typeParameters": [{"namespacePrefix": null, "name": "Account", "typeParameters": null}]
        }))
        .must();
        let params = r.type_parameters.must();
        assert_eq!(params[0].name, "Account");
    }

    #[tokio::test]
    async fn test_symbols_sends_filters_and_decodes() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/tooling/symbols/"))
            .and(query_param("category", "builtin"))
            .and(query_param("namespace", "System"))
            .and(query_param("name", "ApexPages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(apex_pages_body()))
            .expect(1)
            .mount(&server)
            .await;
        let client = builder()
            .authenticate(MockAuthenticator::new("t", &server.uri()))
            .build()
            .await
            .must();

        let req = SymbolsRequest::new(SymbolCategory::Builtin)
            .namespace("System")
            .name("ApexPages");
        let out = client.tooling().symbols(&req).await.must();
        let stub = &out.type_stubs[0];
        assert_eq!(stub.kind, "CLASS");
        assert_eq!(stub.methods[0].name, "addMessage");
        assert_eq!(
            stub.methods[0].parameters[0]
                .param_type
                .as_ref()
                .map(|t| t.name.as_str()),
            Some("Message")
        );
    }

    #[tokio::test]
    async fn test_symbols_sends_empty_namespace_and_maps_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/tooling/symbols/"))
            .and(query_param("category", "database"))
            .and(query_param("namespace", ""))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"typeStubs": []})))
            .expect(1)
            .mount(&server)
            .await;
        let client = builder()
            .authenticate(MockAuthenticator::new("t", &server.uri()))
            .build()
            .await
            .must();
        let req = SymbolsRequest::new(SymbolCategory::Database).namespace("");
        client.tooling().symbols(&req).await.must();

        // A second request while one runs fails on the server side.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/tooling/symbols/"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!([
                {"errorCode": "REQUEST_LIMIT_EXCEEDED", "message": "one request per org"}
            ])))
            .mount(&server)
            .await;
        let client = builder()
            .authenticate(MockAuthenticator::new("t", &server.uri()))
            .build()
            .await
            .must();
        assert!(client.tooling().symbols(&req).await.is_err());
    }

    #[tokio::test]
    async fn test_symbols_omits_unset_filters() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/tooling/symbols/"))
            .and(query_param("category", "dynamic"))
            .and(query_param_is_missing("namespace"))
            .and(query_param_is_missing("name"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"typeStubs": []})))
            .expect(1)
            .mount(&server)
            .await;
        let client = builder()
            .authenticate(MockAuthenticator::new("t", &server.uri()))
            .build()
            .await
            .must();

        let out = client
            .tooling()
            .symbols(&SymbolsRequest::new(SymbolCategory::Dynamic))
            .await
            .must();
        assert_eq!(out.type_stubs.len(), 0);
    }
}
