//! Types for the REST API half of the API Catalog (`/api-catalog/rest-apis`).

use crate::error::{ForceError, Result};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Keeps the URL-unreserved characters and the `:` in IDs like `ANYPOINT:orders`.
const ID_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b':');

/// Encodes an opaque ID as exactly one URL path segment.
fn path_segment(id: &str, what: &str) -> Result<String> {
    // URL parsers resolve dot segments even when they are percent-encoded, so
    // encoding alone cannot make these safe.
    if matches!(id, "" | "." | "..") {
        return Err(ForceError::InvalidInput(format!("invalid {what}: {id:?}")));
    }
    Ok(utf8_percent_encode(id, ID_ENCODE_SET).to_string())
}

macro_rules! catalog_id {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wraps an ID that the server returned.
            #[must_use]
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// Returns the ID as the server sent it.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub(super) fn path_segment(&self) -> Result<String> {
                path_segment(&self.0, $what)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

catalog_id!(
    /// ID of a REST API, for example `ANYPOINT:order-management-api`.
    ///
    /// Opaque, and not interchangeable with IDs from `/api-catalog/apis`.
    RestApiId,
    "REST API ID"
);
catalog_id!(
    /// ID of one version of a REST API.
    RestApiVersionId,
    "REST API version ID"
);
catalog_id!(
    /// ID of a connection of a REST API version.
    RestApiConnectionId,
    "REST API connection ID"
);

/// Where a cataloged REST API comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RestApiSource {
    /// MuleSoft Anypoint.
    Anypoint,
    /// Salesforce Connect APIs. Cannot be deleted.
    Connect,
    /// Heroku.
    Heroku,
    /// Apex REST classes.
    ApexRest,
    /// Aura-enabled Apex methods.
    AuraEnabled,
    /// External Services.
    ExternalService,
    /// Commerce.
    Commerce,
    /// Named Query API. Can be deleted only in Setup.
    NamedQuery,
    /// A source that this crate does not know, with its wire name.
    #[serde(untagged)]
    Other(String),
}

impl RestApiSource {
    /// Returns the wire value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Anypoint => "ANYPOINT",
            Self::Connect => "CONNECT",
            Self::Heroku => "HEROKU",
            Self::ApexRest => "APEX_REST",
            Self::AuraEnabled => "AURA_ENABLED",
            Self::ExternalService => "EXTERNAL_SERVICE",
            Self::Commerce => "COMMERCE",
            Self::NamedQuery => "NAMED_QUERY",
            Self::Other(name) => name,
        }
    }
}

/// A REST API in the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApi {
    /// API ID.
    pub id: RestApiId,
    /// Source of the API.
    pub source: RestApiSource,
    /// Display name.
    pub label: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
}

/// List of REST APIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiCollection {
    /// REST APIs.
    #[serde(default)]
    pub rest_apis: Vec<RestApi>,
}

/// One version of a REST API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiVersion {
    /// Version ID. Use this in requests, not `version`.
    pub id: RestApiVersionId,
    /// ID of the parent API.
    pub rest_api_id: RestApiId,
    /// Source of the API.
    pub source: RestApiSource,
    /// Display name.
    pub label: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Version number, for example `2.0.0`.
    #[serde(default)]
    pub version: Option<String>,
    /// ID of the version in its source system.
    #[serde(default)]
    pub external_source_identifier: Option<String>,
    /// Developer name.
    #[serde(default)]
    pub developer_name: Option<String>,
}

/// List of REST API versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiVersionCollection {
    /// Versions.
    #[serde(default)]
    pub rest_api_versions: Vec<RestApiVersion>,
}

/// An operation of a REST API version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiOperation {
    /// Operation ID.
    #[serde(default)]
    pub id: Option<String>,
    /// Operation name.
    pub name: String,
    /// HTTP method.
    pub method: String,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Path of the operation, for example `/orders/{orderId}`.
    pub resource: String,
    /// True if the operation is an invocable action.
    pub is_active: bool,
}

/// List of operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiOperationCollection {
    /// Operations.
    #[serde(default)]
    pub api_version_operations: Vec<RestApiOperation>,
}

/// Status of a REST API connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RestApiConnectionStatus {
    /// Ready to use.
    Active,
    /// Setup is not finished.
    Incomplete,
    /// The configuration is not valid.
    Invalid,
    /// Turned off.
    Inactive,
    /// The source has no connection status.
    NotApplicable,
    /// Custom configuration.
    Custom,
    /// Disconnected.
    Disconnected,
    /// A value that this crate does not know.
    #[serde(other)]
    Unknown,
}

/// A connection of a REST API version. Never contains secrets.
///
/// The server omits fields that have no value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiConnection {
    /// Connection ID.
    pub id: RestApiConnectionId,
    /// Developer name.
    #[serde(default)]
    pub unique_name: Option<String>,
    /// Label.
    #[serde(default)]
    pub label: Option<String>,
    /// Description.
    #[serde(default)]
    pub description: Option<String>,
    /// Status.
    #[serde(default)]
    pub status: Option<RestApiConnectionStatus>,
    /// True for the default connection, which cannot be deleted.
    #[serde(default)]
    pub is_default: Option<bool>,
    /// Named credential ID.
    #[serde(default)]
    pub named_credential_id: Option<String>,
    /// Named credential name.
    #[serde(default)]
    pub named_credential_name: Option<String>,
    /// External credential ID.
    #[serde(default)]
    pub external_credential_id: Option<String>,
    /// External credential name.
    #[serde(default)]
    pub external_credential_name: Option<String>,
    /// External credential label.
    #[serde(default)]
    pub external_credential_label: Option<String>,
    /// ID of the permission set that users need to run the API's actions.
    #[serde(default)]
    pub permission_set_id: Option<String>,
    /// Permission set name.
    #[serde(default)]
    pub permission_set_name: Option<String>,
    /// External service registration ID.
    #[serde(default)]
    pub external_service_registration_id: Option<String>,
    /// SLA tier ID.
    #[serde(default)]
    pub sla_tier_id: Option<String>,
    /// Number of activated actions that use the connection.
    #[serde(default)]
    pub activated_actions: Option<u32>,
}

/// List of connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestApiConnectionCollection {
    /// Connections.
    #[serde(default)]
    pub connections: Vec<RestApiConnection>,
}

/// Input to change a MuleSoft connection.
///
/// Unset and blank fields keep their value; the API cannot clear a field.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestApiConnectionUpdateInput {
    /// Label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// SLA tier ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sla_tier_id: Option<String>,
    /// Name of an existing external credential. A connection that Salesforce
    /// manages stops being managed when you set this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_credential_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;
    use proptest::prelude::*;
    use serde_json::json;

    #[test]
    fn test_source_wire_names_round_trip() {
        for (source, wire) in [
            (RestApiSource::Anypoint, "ANYPOINT"),
            (RestApiSource::Connect, "CONNECT"),
            (RestApiSource::Heroku, "HEROKU"),
            (RestApiSource::ApexRest, "APEX_REST"),
            (RestApiSource::AuraEnabled, "AURA_ENABLED"),
            (RestApiSource::ExternalService, "EXTERNAL_SERVICE"),
            (RestApiSource::Commerce, "COMMERCE"),
            (RestApiSource::NamedQuery, "NAMED_QUERY"),
            (RestApiSource::Other("NEW_ONE".into()), "NEW_ONE"),
        ] {
            assert_eq!(source.as_str(), wire);
            assert_eq!(serde_json::to_value(&source).must(), json!(wire));
            let decoded: RestApiSource = serde_json::from_value(json!(wire)).must();
            assert_eq!(decoded, source);
        }
    }

    #[test]
    fn test_sparse_connection_and_unknown_status_decode() {
        let c: RestApiConnection =
            serde_json::from_value(json!({"id": "0Cn1", "status": "PENDING_NEW"})).must();
        assert_eq!(c.status, Some(RestApiConnectionStatus::Unknown));
        assert_eq!(c.is_default, None);
        assert_eq!(c.activated_actions, None);
    }

    #[test]
    fn test_update_input_sends_only_set_fields() {
        let input = RestApiConnectionUpdateInput {
            sla_tier_id: Some("gold".into()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&input).must(),
            json!({"slaTierId": "gold"})
        );
    }

    #[test]
    fn test_id_segment_keeps_colon_and_rejects_dot_segments() {
        let id = RestApiId::new("ANYPOINT:order-management-api");
        assert_eq!(id.path_segment().must(), "ANYPOINT:order-management-api");
        assert_eq!(id.to_string(), id.as_str());
        for bad in ["", ".", ".."] {
            assert!(RestApiId::new(bad).path_segment().is_err(), "{bad:?}");
        }
        assert_eq!(
            RestApiVersionId::new("../x?y#z%2e").path_segment().must(),
            "..%2Fx%3Fy%23z%252e"
        );
    }

    proptest! {
        /// Any accepted ID stays one path segment and survives URL parsing.
        #[test]
        fn prop_id_is_one_lossless_segment(raw in "\\PC{0,24}|[./%?#\\\\:a]{0,6}") {
            if let Ok(segment) = RestApiId::new(raw.clone()).path_segment() {
                let url = url::Url::parse(&format!("https://h/a/{segment}/z")).must();
                let parts: Vec<_> = url.path().split('/').collect();
                prop_assert_eq!(parts.len(), 4);
                let decoded = percent_encoding::percent_decode_str(parts[2])
                    .decode_utf8()
                    .must();
                prop_assert_eq!(decoded.as_ref(), raw.as_str());
                prop_assert!(url.query().is_none() && url.fragment().is_none());
            } else {
                prop_assert!(matches!(raw.as_str(), "" | "." | ".."));
            }
        }
    }
}
