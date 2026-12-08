//! sObject Tree API (`composite/tree/{sObject}`).
//!
//! Inserts up to 200 records in one atomic call: root records of one type,
//! each with nested children through child relationships (for example
//! `Account` → `Contacts`). Each record carries a `referenceId`; the response
//! maps every reference id to the new record id, or to its errors.
//!
//! Salesforce limits, checked before the request is sent:
//! - 200 records in total, across all trees
//! - 5 levels deep, root included
//! - 5 distinct sObject types
//! - root records must be the type named in the URL
//! - reference ids unique (case-sensitive), starting with a letter or digit,
//!   containing only letters, digits and underscores
//!
//! If any record fails, nothing is inserted. Salesforce answers HTTP 400 with
//! the failing reference ids; [`TreeRequest::execute`] decodes that body into a
//! [`TreeResponse`] with `has_errors == true` instead of a generic HTTP error.

use super::CompositeHandler;
use crate::auth::Authenticator;
use crate::error::{ApiError, ForceError, Result};
use crate::types::{SalesforceId, validator};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// Maximum records in one sObject Tree request, across all trees.
pub const MAX_TREE_RECORDS: usize = 200;
/// Maximum tree depth, root level included.
pub const MAX_TREE_DEPTH: usize = 5;
/// Maximum distinct sObject types in one request.
pub const MAX_TREE_TYPES: usize = 5;

/// Body size cap for a tree error response (it lists at most 200 records).
const ERROR_BODY_LIMIT: usize = 1024 * 1024;

/// One record in an sObject tree, with its nested children.
///
/// Serializes to the Salesforce wire shape:
/// `{"attributes": {"type", "referenceId"}, <fields>, <Relationship>: {"records": [...]}}`.
///
/// # Examples
///
/// ```
/// use force::api::composite::SObjectTree;
///
/// let account = SObjectTree::new("Account", "acct1")
///     .field("Name", "Acme")
///     .child(
///         "Contacts",
///         SObjectTree::new("Contact", "contact1").field("LastName", "Doe"),
///     );
/// assert_eq!(account.record_count(), 2);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct SObjectTree {
    sobject: String,
    reference_id: String,
    fields: Map<String, Value>,
    /// Child relationships in insertion order: (relationship name, records).
    children: Vec<(String, Vec<Self>)>,
}

impl SObjectTree {
    /// Creates a record of type `sobject` identified by `reference_id`.
    #[must_use]
    pub fn new(sobject: impl Into<String>, reference_id: impl Into<String>) -> Self {
        Self {
            sobject: sobject.into(),
            reference_id: reference_id.into(),
            fields: Map::new(),
            children: Vec::new(),
        }
    }

    /// Sets one field value. A later call with the same name replaces it.
    #[must_use]
    pub fn field(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.fields.insert(name.into(), value.into());
        self
    }

    /// Sets every field of a serializable struct or JSON object.
    ///
    /// # Errors
    ///
    /// Returns an error if `value` does not serialize to a JSON object.
    pub fn fields<T: Serialize>(mut self, value: &T) -> Result<Self> {
        match serde_json::to_value(value).map_err(crate::error::SerializationError::from)? {
            Value::Object(map) => {
                self.fields.extend(map);
                Ok(self)
            }
            other => Err(ForceError::InvalidInput(format!(
                "sObject Tree fields must serialize to a JSON object, got {}",
                json_kind(&other)
            ))),
        }
    }

    /// Adds one child record under the child relationship `relationship`
    /// (for example `"Contacts"` on `Account`).
    #[must_use]
    pub fn child(mut self, relationship: impl Into<String>, child: Self) -> Self {
        let relationship = relationship.into();
        if let Some((_, records)) = self
            .children
            .iter_mut()
            .find(|(name, _)| *name == relationship)
        {
            records.push(child);
        } else {
            self.children.push((relationship, vec![child]));
        }
        self
    }

    /// Adds several child records under one child relationship.
    #[must_use]
    pub fn children(
        self,
        relationship: impl Into<String>,
        children: impl IntoIterator<Item = Self>,
    ) -> Self {
        let relationship = relationship.into();
        children
            .into_iter()
            .fold(self, |tree, child| tree.child(relationship.clone(), child))
    }

    /// The record's sObject type.
    #[must_use]
    pub fn sobject(&self) -> &str {
        &self.sobject
    }

    /// The record's reference id.
    #[must_use]
    pub fn reference_id(&self) -> &str {
        &self.reference_id
    }

    /// Number of records in this tree, this record included.
    #[must_use]
    pub fn record_count(&self) -> usize {
        1 + self
            .children
            .iter()
            .flat_map(|(_, records)| records)
            .map(Self::record_count)
            .sum::<usize>()
    }

    /// Depth of this tree: 1 for a record without children.
    #[must_use]
    pub fn depth(&self) -> usize {
        1 + self
            .children
            .iter()
            .flat_map(|(_, records)| records)
            .map(Self::depth)
            .max()
            .unwrap_or(0)
    }

    /// Walks the tree depth-first, checking names, reference ids and limits
    /// that are local to a record. Collects types and reference ids.
    fn check<'a>(
        &'a self,
        depth: usize,
        types: &mut HashSet<String>,
        refs: &mut HashSet<&'a str>,
    ) -> Result<()> {
        if depth > MAX_TREE_DEPTH {
            return Err(ForceError::InvalidInput(format!(
                "sObject Tree is deeper than {MAX_TREE_DEPTH} levels at record '{}'",
                self.reference_id
            )));
        }
        validator::validate_sobject_name(&self.sobject)?;
        validate_reference_id(&self.reference_id)?;
        if !refs.insert(&self.reference_id) {
            return Err(ForceError::InvalidInput(format!(
                "duplicate sObject Tree reference id '{}'",
                self.reference_id
            )));
        }
        types.insert(self.sobject.to_ascii_lowercase());
        for name in self.fields.keys() {
            if name == "attributes" {
                return Err(ForceError::InvalidInput(format!(
                    "record '{}' sets the reserved field name 'attributes'",
                    self.reference_id
                )));
            }
            validator::validate_field_name(name)?;
        }
        for (relationship, records) in &self.children {
            validator::validate_identifier(relationship, "Child relationship name")?;
            if relationship == "attributes" || self.fields.contains_key(relationship) {
                return Err(ForceError::InvalidInput(format!(
                    "record '{}' uses '{relationship}' as both a field and a child relationship",
                    self.reference_id
                )));
            }
            for record in records {
                record.check(depth + 1, types, refs)?;
            }
        }
        Ok(())
    }
}

impl Serialize for SObjectTree {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Attributes<'a> {
            #[serde(rename = "type")]
            sobject: &'a str,
            reference_id: &'a str,
        }

        #[derive(Serialize)]
        struct Records<'a> {
            records: &'a [SObjectTree],
        }

        let mut map =
            serializer.serialize_map(Some(1 + self.fields.len() + self.children.len()))?;
        map.serialize_entry(
            "attributes",
            &Attributes {
                sobject: &self.sobject,
                reference_id: &self.reference_id,
            },
        )?;
        for (name, value) in &self.fields {
            map.serialize_entry(name, value)?;
        }
        for (relationship, records) in &self.children {
            map.serialize_entry(relationship, &Records { records })?;
        }
        map.end()
    }
}

/// Reference ids start with a letter or digit and hold only letters, digits
/// and underscores.
fn validate_reference_id(reference_id: &str) -> Result<()> {
    let mut chars = reference_id.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(ForceError::InvalidInput(format!(
            "invalid sObject Tree reference id '{reference_id}': start with a letter or digit, use only letters, digits and underscores"
        )))
    }
}

const fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Builds and sends one sObject Tree request for root type `sobject`.
///
/// Create it with [`CompositeHandler::tree`].
#[derive(Debug)]
pub struct TreeRequest<A: Authenticator> {
    handler: CompositeHandler<A>,
    sobject: String,
    records: Vec<SObjectTree>,
}

impl<A: Authenticator> TreeRequest<A> {
    pub(crate) fn new(handler: CompositeHandler<A>, sobject: String) -> Self {
        Self {
            handler,
            sobject,
            records: Vec::new(),
        }
    }

    /// Adds one root record (with its children).
    #[must_use]
    pub fn record(mut self, tree: SObjectTree) -> Self {
        self.records.push(tree);
        self
    }

    /// Adds several root records.
    #[must_use]
    pub fn records(mut self, trees: impl IntoIterator<Item = SObjectTree>) -> Self {
        self.records.extend(trees);
        self
    }

    /// Number of records in the request, children included.
    #[must_use]
    pub fn record_count(&self) -> usize {
        self.records.iter().map(SObjectTree::record_count).sum()
    }

    /// Checks the request against the sObject Tree limits without sending it.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] if the request is empty, a root
    /// record is not of the request's type, a name or reference id is invalid
    /// or repeated, or a limit (200 records, 5 levels, 5 types) is exceeded.
    pub fn validate(&self) -> Result<()> {
        validator::validate_sobject_name(&self.sobject)?;
        if self.records.is_empty() {
            return Err(ForceError::InvalidInput(
                "sObject Tree request has no records".to_string(),
            ));
        }
        let total = self.record_count();
        if total > MAX_TREE_RECORDS {
            return Err(ForceError::InvalidInput(format!(
                "sObject Tree request has {total} records; the limit is {MAX_TREE_RECORDS}"
            )));
        }
        let mut types = HashSet::new();
        let mut refs = HashSet::new();
        for root in &self.records {
            if !root.sobject.eq_ignore_ascii_case(&self.sobject) {
                return Err(ForceError::InvalidInput(format!(
                    "root record '{}' is a {}, but the request inserts {}",
                    root.reference_id, root.sobject, self.sobject
                )));
            }
            root.check(1, &mut types, &mut refs)?;
        }
        if types.len() > MAX_TREE_TYPES {
            return Err(ForceError::InvalidInput(format!(
                "sObject Tree request uses {} sObject types; the limit is {MAX_TREE_TYPES}",
                types.len()
            )));
        }
        Ok(())
    }

    /// Validates and sends the request.
    ///
    /// Returns the response for both outcomes Salesforce reports per record:
    /// HTTP 201 (all inserted) and HTTP 400 with per-reference-id errors (none
    /// inserted, `has_errors == true`). Use [`TreeResponse::into_ids`] to turn
    /// a failed tree into an error.
    ///
    /// # Errors
    ///
    /// Returns an error if [`validate`](Self::validate) fails, authentication
    /// or the HTTP call fails, or Salesforce rejects the whole request (for
    /// example a malformed body or unknown sObject).
    pub async fn execute(self) -> Result<TreeResponse> {
        self.validate()?;
        let mut path = String::with_capacity(15 + self.sobject.len());
        path.push_str("composite/tree/");
        path.push_str(&self.sobject);
        let url = self.handler.inner.resolve_url(&path).await?;

        let request = self
            .handler
            .inner
            .post(&url)
            .json(&TreeRequestBody {
                records: &self.records,
            })
            .build()
            .map_err(crate::error::HttpError::from)?;

        let response = self.handler.inner.execute_request(request).await?;
        let status = response.status();
        if status.is_success() {
            let bytes =
                crate::http::error::read_capped_body_bytes(response, ERROR_BODY_LIMIT * 16).await?;
            return serde_json::from_slice::<TreeResponse>(&bytes)
                .map_err(crate::error::SerializationError::from)
                .map_err(Into::into);
        }
        if status == reqwest::StatusCode::BAD_REQUEST {
            let response_url = response.url().to_string();
            let body = crate::http::error::read_capped_body(response, ERROR_BODY_LIMIT).await?;
            if let Ok(tree) = serde_json::from_str::<TreeResponse>(&body) {
                if tree.has_errors {
                    return Ok(tree);
                }
            }
            let payload = if body.trim().is_empty() {
                "sObject Tree request failed".to_string()
            } else {
                body
            };
            return Err(match crate::http::error::parse_api_error(400, &payload) {
                crate::error::HttpError::StatusError {
                    status_code,
                    message,
                } => crate::http::error::status_error_for_url(status_code, message, &response_url)
                    .into(),
                other => other.into(),
            });
        }
        Err(
            crate::http::error::response_to_force_error(response, "sObject Tree request failed")
                .await,
        )
    }
}

#[derive(Serialize)]
struct TreeRequestBody<'a> {
    records: &'a [SObjectTree],
}

/// Response of an sObject Tree request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeResponse {
    /// True if any record failed. Then nothing was inserted.
    pub has_errors: bool,
    /// One entry per record (success), or per failing record (failure).
    pub results: Vec<TreeResult>,
}

/// Outcome for one reference id.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeResult {
    /// The reference id from the request.
    pub reference_id: String,
    /// The new record id, on success.
    #[serde(default)]
    pub id: Option<SalesforceId>,
    /// The record's errors, on failure.
    #[serde(default)]
    pub errors: Vec<ApiError>,
}

impl TreeResponse {
    /// The new record id for `reference_id`, if it was inserted.
    #[must_use]
    pub fn id(&self, reference_id: &str) -> Option<&SalesforceId> {
        self.results
            .iter()
            .find(|r| r.reference_id == reference_id)
            .and_then(|r| r.id.as_ref())
    }

    /// Every error, paired with its reference id.
    pub fn errors(&self) -> impl Iterator<Item = (&str, &ApiError)> {
        self.results.iter().flat_map(|r| {
            r.errors
                .iter()
                .map(move |error| (r.reference_id.as_str(), error))
        })
    }

    /// Maps each reference id to its new record id.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::Api`] with the first record error (its message
    /// prefixed by the reference id) when the request failed.
    pub fn into_ids(self) -> Result<HashMap<String, SalesforceId>> {
        if self.has_errors {
            let error = self.errors().next().map_or_else(
                || ApiError::new("sObject Tree request failed", "UNKNOWN"),
                |(reference_id, error)| ApiError {
                    message: format!("{reference_id}: {}", error.message),
                    ..error.clone()
                },
            );
            return Err(ForceError::Api(error));
        }
        Ok(self
            .results
            .into_iter()
            .filter_map(|r| r.id.map(|id| (r.reference_id, id)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::builder as client_builder;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::must::{Must, MustMsg};
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn client_for(server: &MockServer) -> crate::client::ForceClient<MockAuthenticator> {
        client_builder()
            .authenticate(MockAuthenticator::new("token", &server.uri()))
            .build()
            .await
            .must_msg("failed to build client")
    }

    async fn offline_request(sobject: &str) -> TreeRequest<MockAuthenticator> {
        client_builder()
            .authenticate(MockAuthenticator::new(
                "token",
                "https://test.salesforce.com",
            ))
            .build()
            .await
            .must_msg("failed to build client")
            .composite()
            .tree(sobject)
    }

    fn account_with_contacts() -> SObjectTree {
        SObjectTree::new("Account", "ref1")
            .field("Name", "SampleAccount1")
            .field("NumberOfEmployees", 100)
            .children(
                "Contacts",
                [
                    SObjectTree::new("Contact", "ref2")
                        .field("LastName", "Smith")
                        .field("Title", "President"),
                    SObjectTree::new("Contact", "ref3")
                        .field("LastName", "Evans")
                        .field("Title", "Vice President"),
                ],
            )
    }

    fn chain(depth: usize) -> SObjectTree {
        (1..depth).rev().fold(
            SObjectTree::new("Account", format!("r{depth}")),
            |child, level| {
                SObjectTree::new("Account", format!("r{level}")).child("ChildAccounts", child)
            },
        )
    }

    #[test]
    fn serializes_salesforce_wire_shape() {
        let body = serde_json::to_value(TreeRequestBody {
            records: &[account_with_contacts()],
        })
        .must();
        assert_eq!(
            body,
            json!({
                "records": [{
                    "attributes": {"type": "Account", "referenceId": "ref1"},
                    "Name": "SampleAccount1",
                    "NumberOfEmployees": 100,
                    "Contacts": {"records": [
                        {"attributes": {"type": "Contact", "referenceId": "ref2"},
                         "LastName": "Smith", "Title": "President"},
                        {"attributes": {"type": "Contact", "referenceId": "ref3"},
                         "LastName": "Evans", "Title": "Vice President"}
                    ]}
                }]
            })
        );
    }

    #[test]
    fn child_appends_to_existing_relationship() {
        let tree = SObjectTree::new("Account", "a")
            .child("Contacts", SObjectTree::new("Contact", "c1"))
            .child("Opportunities", SObjectTree::new("Opportunity", "o1"))
            .child("Contacts", SObjectTree::new("Contact", "c2"));
        assert_eq!(tree.children.len(), 2);
        assert_eq!(tree.children[0].1.len(), 2);
        assert_eq!(tree.record_count(), 4);
        assert_eq!(tree.depth(), 2);
    }

    #[test]
    fn fields_from_struct_and_rejects_non_objects() {
        #[derive(Serialize)]
        struct Account {
            #[serde(rename = "Name")]
            name: &'static str,
        }
        let tree = SObjectTree::new("Account", "a")
            .fields(&Account { name: "Acme" })
            .must();
        assert_eq!(tree.fields.get("Name"), Some(&json!("Acme")));
        assert!(SObjectTree::new("Account", "a").fields(&[1, 2]).is_err());
    }

    #[test]
    fn reference_id_rules() {
        for ok in ["ref1", "1ref", "a_b_C"] {
            assert!(validate_reference_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", "_ref", "ref-1", "ref 1", "réf"] {
            assert!(validate_reference_id(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn validate_accepts_happy_path_and_depth_five() {
        let req = offline_request("Account")
            .await
            .record(account_with_contacts());
        assert!(req.validate().is_ok());
        assert_eq!(req.record_count(), 3);
        let deep = offline_request("Account")
            .await
            .record(chain(MAX_TREE_DEPTH));
        assert!(deep.validate().is_ok());
    }

    #[tokio::test]
    async fn validate_rejects_six_levels() {
        let req = offline_request("Account")
            .await
            .record(chain(MAX_TREE_DEPTH + 1));
        let err = req.validate().err().must().to_string();
        assert!(err.contains("deeper than 5"), "{err}");
    }

    #[tokio::test]
    async fn validate_record_limit_boundary() {
        let make = |n: usize| (0..n).map(|i| SObjectTree::new("Account", format!("a{i}")));
        let at_limit = offline_request("Account")
            .await
            .records(make(MAX_TREE_RECORDS));
        assert!(at_limit.validate().is_ok());
        let over = offline_request("Account")
            .await
            .records(make(MAX_TREE_RECORDS + 1));
        let err = over.validate().err().must().to_string();
        assert!(err.contains("201 records"), "{err}");
    }

    #[tokio::test]
    async fn validate_rejects_six_types() {
        let tree = ["Contact", "Opportunity", "Case", "Note", "Task"]
            .iter()
            .enumerate()
            .fold(SObjectTree::new("Account", "root"), |t, (i, ty)| {
                t.child(format!("Rel{i}"), SObjectTree::new(*ty, format!("c{i}")))
            });
        let err = offline_request("Account")
            .await
            .record(tree)
            .validate()
            .err()
            .must()
            .to_string();
        assert!(err.contains("6 sObject types"), "{err}");
    }

    #[tokio::test]
    async fn validate_rejects_bad_requests() {
        let cases = [
            (offline_request("Account").await, "no records"),
            (
                offline_request("Account")
                    .await
                    .record(SObjectTree::new("Contact", "c")),
                "but the request inserts Account",
            ),
            (
                offline_request("Account").await.record(
                    SObjectTree::new("Account", "dup")
                        .child("Contacts", SObjectTree::new("Contact", "dup")),
                ),
                "duplicate",
            ),
            (
                offline_request("Account")
                    .await
                    .record(SObjectTree::new("Account", "a").field("attributes", 1)),
                "reserved",
            ),
            (
                offline_request("Account").await.record(
                    SObjectTree::new("Account", "a")
                        .field("Contacts", 1)
                        .child("Contacts", SObjectTree::new("Contact", "c")),
                ),
                "both a field and a child relationship",
            ),
            (
                offline_request("Account")
                    .await
                    .record(SObjectTree::new("Account", "bad-ref")),
                "invalid sObject Tree reference id",
            ),
        ];
        for (req, expected) in cases {
            let err = req.validate().err().must().to_string();
            assert!(err.contains(expected), "{err} should contain {expected}");
        }
        let bad_type = offline_request("Account; DROP").await;
        assert!(bad_type.validate().is_err());
        let bad_field = offline_request("Account")
            .await
            .record(SObjectTree::new("Account", "a").field("Bad Field", 1));
        assert!(bad_field.validate().is_err());
    }

    #[tokio::test]
    async fn root_type_match_is_case_insensitive() {
        let req = offline_request("account")
            .await
            .record(SObjectTree::new("Account", "a"));
        assert!(req.validate().is_ok());
    }

    #[tokio::test]
    async fn execute_success_maps_reference_ids() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/tree/Account"))
            .and(body_json(
                serde_json::to_value(TreeRequestBody {
                    records: &[account_with_contacts()],
                })
                .must(),
            ))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "hasErrors": false,
                "results": [
                    {"referenceId": "ref1", "id": "001D000000K0fXOIAZ"},
                    {"referenceId": "ref2", "id": "003D000000QV9n2IAD"},
                    {"referenceId": "ref3", "id": "003D000000QV9n3IAD"}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let response = client_for(&server)
            .await
            .composite()
            .tree("Account")
            .record(account_with_contacts())
            .execute()
            .await
            .must();

        assert!(!response.has_errors);
        assert_eq!(response.id("ref2").must().as_str(), "003D000000QV9n2IAD");
        assert!(response.id("missing").is_none());
        assert_eq!(response.errors().count(), 0);
        let ids = response.into_ids().must();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids["ref1"].as_str(), "001D000000K0fXOIAZ");
    }

    #[tokio::test]
    async fn execute_400_tree_errors_decode_to_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/tree/Account"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "hasErrors": true,
                "results": [{
                    "referenceId": "ref2",
                    "errors": [{
                        "statusCode": "INVALID_EMAIL_ADDRESS",
                        "message": "Email: invalid email address: 123",
                        "fields": ["Email"]
                    }]
                }]
            })))
            .mount(&server)
            .await;

        let response = client_for(&server)
            .await
            .composite()
            .tree("Account")
            .record(account_with_contacts())
            .execute()
            .await
            .must();

        assert!(response.has_errors);
        let (reference_id, error) = response.errors().next().must();
        assert_eq!(reference_id, "ref2");
        assert_eq!(error.error_code, "INVALID_EMAIL_ADDRESS");
        assert_eq!(error.fields, vec!["Email".to_string()]);
        match response.into_ids() {
            Err(ForceError::Api(api)) => {
                assert_eq!(api.error_code, "INVALID_EMAIL_ADDRESS");
                assert!(api.message.starts_with("ref2: "), "{}", api.message);
            }
            other => panic!("expected Api error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn execute_400_request_error_is_http_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/tree/Account"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!([{
                "errorCode": "JSON_PARSER_ERROR",
                "message": "Unexpected character"
            }])))
            .mount(&server)
            .await;

        let err = client_for(&server)
            .await
            .composite()
            .tree("Account")
            .record(SObjectTree::new("Account", "a"))
            .execute()
            .await
            .err()
            .must()
            .to_string();
        assert!(err.contains("JSON_PARSER_ERROR"), "{err}");
    }

    #[tokio::test]
    async fn execute_other_status_is_error_and_invalid_request_is_not_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/tree/Account"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!([{
                "errorCode": "NOT_FOUND",
                "message": "The requested resource does not exist"
            }])))
            .expect(1)
            .mount(&server)
            .await;
        let client = client_for(&server).await;

        let err = client
            .composite()
            .tree("Account")
            .record(SObjectTree::new("Account", "a"))
            .execute()
            .await
            .err()
            .must()
            .to_string();
        assert!(err.contains("NOT_FOUND"), "{err}");

        // Rejected locally: the mock's expect(1) fails if this reaches the server.
        assert!(client.composite().tree("Account").execute().await.is_err());
    }

    #[test]
    fn accessors_and_json_kinds() {
        let tree = SObjectTree::new("Account", "a1");
        assert_eq!(tree.sobject(), "Account");
        assert_eq!(tree.reference_id(), "a1");
        assert_eq!(tree.depth(), 1);
        let kinds: Vec<_> = [
            json!(null),
            json!(true),
            json!(1),
            json!("s"),
            json!([]),
            json!({}),
        ]
        .iter()
        .map(json_kind)
        .collect();
        assert_eq!(
            kinds,
            [
                "null",
                "a boolean",
                "a number",
                "a string",
                "an array",
                "an object"
            ]
        );
        let err = SObjectTree::new("Account", "a")
            .fields(&"text")
            .err()
            .must()
            .to_string();
        assert!(err.contains("got a string"), "{err}");
    }

    #[tokio::test]
    async fn validate_rejects_bad_child_names() {
        let bad_relationship = offline_request("Account").await.record(
            SObjectTree::new("Account", "a").child("Bad Rel", SObjectTree::new("Contact", "c")),
        );
        assert!(bad_relationship.validate().is_err());
        let bad_child_type = offline_request("Account").await.record(
            SObjectTree::new("Account", "a").child("Contacts", SObjectTree::new("Bad Type", "c")),
        );
        assert!(bad_child_type.validate().is_err());
        let reserved_relationship = offline_request("Account").await.record(
            SObjectTree::new("Account", "a").child("attributes", SObjectTree::new("Contact", "c")),
        );
        assert!(reserved_relationship.validate().is_err());
    }

    async fn execute_against(body: ResponseTemplate) -> Result<TreeResponse> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/services/data/v68.0/composite/tree/Account"))
            .respond_with(body)
            .mount(&server)
            .await;
        client_for(&server)
            .await
            .composite()
            .tree("Account")
            .records([SObjectTree::new("Account", "a")])
            .execute()
            .await
    }

    #[tokio::test]
    async fn execute_400_empty_body_is_http_error() {
        let err = execute_against(ResponseTemplate::new(400))
            .await
            .err()
            .must()
            .to_string();
        assert!(err.contains("400"), "{err}");
    }

    #[tokio::test]
    async fn execute_400_tree_shape_without_errors_is_http_error() {
        let body =
            ResponseTemplate::new(400).set_body_json(json!({"hasErrors": false, "results": []}));
        assert!(execute_against(body).await.is_err());
    }

    #[tokio::test]
    async fn execute_success_with_malformed_body_is_serialization_error() {
        let body = ResponseTemplate::new(201).set_body_string("not json");
        let err = execute_against(body).await.err().must();
        assert!(matches!(err, ForceError::Serialization(_)), "{err:?}");
    }

    #[test]
    fn into_ids_without_error_detail_still_fails() {
        let response = TreeResponse {
            has_errors: true,
            results: vec![],
        };
        assert!(matches!(response.into_ids(), Err(ForceError::Api(_))));
    }
}
