//! Salesforce SObject types and traits.
//!
//! This module provides types for working with Salesforce SObjects (Standard Objects),
//! including dynamic field access and typed SObject representations.

use crate::types::{ApiVersionSetting, SalesforceId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Standard attributes present on all SObjects.
///
/// These fields are automatically included by Salesforce in query results
/// and provide metadata about the record.
///
/// # Examples
///
/// ```
/// use force::types::Attributes;
///
/// let attrs = Attributes {
///     type_: "Account".to_string(),
///     url: "/services/data/v68.0/sobjects/Account/001000000000001AAA".to_string(),
/// };
/// assert_eq!(attrs.type_, "Account");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attributes {
    /// The SObject type name (e.g., "Account", "Contact").
    #[serde(rename = "type")]
    pub type_: String,

    /// The resource URL for this record.
    pub url: String,
}

impl Attributes {
    /// Creates new attributes for the given SObject type and ID.
    ///
    /// The URL format follows Salesforce's REST API convention.
    #[must_use]
    pub fn new(
        type_name: impl Into<String>,
        id: &SalesforceId,
        api_version: impl Into<ApiVersionSetting>,
    ) -> Self {
        let type_ = type_name.into();
        let url = format!(
            "/services/data/{}/sobjects/{}/{}",
            api_version.into(),
            type_,
            id.as_str()
        );
        Self { type_, url }
    }

    /// Returns the `SObject` type name.
    #[must_use]
    pub fn object_type(&self) -> &str {
        &self.type_
    }
}

/// A dynamic SObject that can hold any Salesforce record.
///
/// This type uses a JSON map internally to store fields dynamically,
/// allowing you to work with any SObject type without compile-time knowledge
/// of its structure.
///
/// # Examples
///
/// ```
/// use force::types::{ApiVersion, Attributes, DynamicSObject, SalesforceId};
/// use serde_json::json;
///
/// let id = SalesforceId::new("001000000000001AAA").unwrap();
/// let attrs = Attributes::new("Account", &id, ApiVersion::V68);
///
/// let mut account = DynamicSObject::new(attrs);
/// account.set_field("Name", "Acme Corp");
/// account.set_field("Industry", "Technology");
///
/// assert_eq!(account.get_field("Name").and_then(|v| v.as_str()), Some("Acme Corp"));
/// ```
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DynamicSObject {
    /// Standard SObject attributes.
    pub attributes: Attributes,

    /// Dynamic fields stored as a JSON map.
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// Hand-written to avoid `#[serde(flatten)]`, which buffers every field of
/// every record through serde's `Content` tree before converting to `Value`.
impl<'de> Deserialize<'de> for DynamicSObject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SObjectVisitor;

        impl<'de> serde::de::Visitor<'de> for SObjectVisitor {
            type Value = DynamicSObject;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Salesforce SObject record")
            }

            fn visit_map<A>(self, mut map: A) -> Result<DynamicSObject, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut attributes: Option<Attributes> = None;
                let mut fields = Map::new();
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    if key == "attributes" {
                        if attributes.is_some() {
                            return Err(serde::de::Error::duplicate_field("attributes"));
                        }
                        attributes = Some(map.next_value()?);
                    } else {
                        fields.insert(key.into_owned(), map.next_value::<Value>()?);
                    }
                }
                let attributes =
                    attributes.ok_or_else(|| serde::de::Error::missing_field("attributes"))?;
                Ok(DynamicSObject { attributes, fields })
            }
        }

        deserializer.deserialize_map(SObjectVisitor)
    }
}

impl DynamicSObject {
    /// Creates a new dynamic SObject with the given attributes.
    #[must_use]
    pub fn new(attributes: Attributes) -> Self {
        Self {
            attributes,
            fields: Map::new(),
        }
    }

    /// Creates a new dynamic SObject from a JSON value.
    ///
    /// # Errors
    ///
    /// Returns an error if the value is not a valid SObject (missing attributes).
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        serde_json::from_value(value)
    }

    /// Gets a field value by name.
    #[must_use]
    pub fn get_field(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }

    /// Gets a field value as a specific type.
    ///
    /// Performance: Deserializes directly from the borrowed `&Value` using
    /// `T::deserialize(value)` to avoid an expensive `.clone()` on the JSON value.
    ///
    /// # Errors
    ///
    /// Returns an error if the field cannot be deserialized to type T.
    pub fn get_field_as<T: for<'de> Deserialize<'de>>(
        &self,
        name: &str,
    ) -> Result<Option<T>, serde_json::Error> {
        match self.fields.get(name) {
            Some(value) => T::deserialize(value).map(Some),
            None => Ok(None),
        }
    }

    /// Sets a field value.
    pub fn set_field(&mut self, name: impl Into<String>, value: impl Serialize) {
        if let Ok(json_value) = serde_json::to_value(value) {
            self.fields.insert(name.into(), json_value);
        }
    }

    /// Removes a field by name.
    ///
    /// Returns the removed value, if it existed.
    pub fn remove_field(&mut self, name: &str) -> Option<Value> {
        self.fields.remove(name)
    }

    /// Returns true if the SObject has a field with the given name.
    #[must_use]
    pub fn has_field(&self, name: &str) -> bool {
        self.fields.contains_key(name)
    }

    /// Returns the `SObject` type name.
    #[must_use]
    pub fn object_type(&self) -> &str {
        &self.attributes.type_
    }

    /// Returns an iterator over field names.
    pub fn field_names(&self) -> impl Iterator<Item = &String> {
        self.fields.keys()
    }

    /// Returns the number of fields (excluding attributes).
    #[must_use]
    pub fn field_count(&self) -> usize {
        self.fields.len()
    }

    /// Converts the `SObject` to a JSON value.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails (unlikely for standard field types).
    pub fn to_value(&self) -> Result<Value, serde_json::Error> {
        serde_json::to_value(self)
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::test_utils::must::Must;
    use crate::types::ApiVersion;
    use serde_json::json;

    #[test]
    fn dynamic_sobject_deserialize_keeps_extra_fields_and_nested_values() {
        let json = r#"{"attributes":{"type":"Account","url":"/u"},"Name":"A","N":1,"Owner":{"Name":"B"},"X":null}"#;
        let rec: DynamicSObject = serde_json::from_str(json).must();
        assert_eq!(rec.attributes.type_, "Account");
        assert_eq!(rec.fields.len(), 4);
        assert_eq!(rec.fields["Owner"]["Name"], "B");
        assert!(rec.fields["X"].is_null());
        // key order independence
        let rec2: DynamicSObject =
            serde_json::from_str(r#"{"Name":"A","attributes":{"type":"T","url":"/u"}}"#).must();
        assert_eq!(rec2.fields["Name"], "A");
    }

    #[test]
    fn dynamic_sobject_deserialize_rejects_non_object_with_expectation() {
        let err = serde_json::from_str::<DynamicSObject>("3").err().must();
        assert!(err.to_string().contains("a Salesforce SObject record"));
        let err = serde_json::from_str::<DynamicSObject>(r#"{"Name":"A"}"#)
            .err()
            .must();
        assert!(err.to_string().contains("attributes"));
        let err = serde_json::from_str::<DynamicSObject>(
            r#"{"attributes":{"type":"T","url":"/u"},"attributes":{"type":"T","url":"/u"}}"#,
        )
        .err()
        .must();
        assert!(err.to_string().contains("duplicate field"));
    }

    #[test]
    fn dynamic_sobject_deserialize_requires_single_attributes() {
        assert!(serde_json::from_str::<DynamicSObject>(r#"{"Name":"A"}"#).is_err());
        assert!(
            serde_json::from_str::<DynamicSObject>(
                r#"{"attributes":{"type":"T","url":"/u"},"attributes":{"type":"T","url":"/u"}}"#
            )
            .is_err()
        );
    }
    // RED PHASE - Write failing tests first

    #[test]
    fn test_attributes_new() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);

        assert_eq!(attrs.type_, "Account");
        assert_eq!(
            attrs.url,
            "/services/data/v68.0/sobjects/Account/001000000000001AAA"
        );
    }

    #[test]
    fn test_attributes_object_type() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Contact", &id, ApiVersion::V68);

        assert_eq!(attrs.object_type(), "Contact");
    }

    #[test]
    fn test_attributes_serialize() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);

        let json = serde_json::to_string(&attrs).must();
        assert!(json.contains("\"type\":\"Account\""));
        assert!(json.contains("\"url\":"));
    }

    #[test]
    fn test_attributes_deserialize() {
        let json = r#"{
            "type": "Account",
            "url": "/services/data/v68.0/sobjects/Account/001000000000001AAA"
        }"#;

        let attrs: Attributes = serde_json::from_str(json).must();
        assert_eq!(attrs.type_, "Account");
    }

    #[test]
    fn test_dynamic_sobject_new() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let sobject = DynamicSObject::new(attrs);

        assert_eq!(sobject.object_type(), "Account");
        assert_eq!(sobject.field_count(), 0);
    }

    #[test]
    fn test_dynamic_sobject_set_and_get_field() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        sobject.set_field("Name", "Acme Corp");
        sobject.set_field("Industry", "Technology");

        assert_eq!(
            sobject.get_field("Name").and_then(|v| v.as_str()),
            Some("Acme Corp")
        );
        assert_eq!(
            sobject.get_field("Industry").and_then(|v| v.as_str()),
            Some("Technology")
        );
    }

    #[test]
    fn test_dynamic_sobject_get_field_as() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        sobject.set_field("AnnualRevenue", 1_000_000);

        let revenue: Option<i64> = sobject.get_field_as("AnnualRevenue").must();
        assert_eq!(revenue, Some(1_000_000));
    }

    #[test]
    fn test_dynamic_sobject_get_field_as_type_mismatch() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        sobject.set_field("Name", "Acme Corp");

        // Try to get string field as integer
        let result: Result<Option<i64>, _> = sobject.get_field_as("Name");
        let Err(err) = result else {
            panic!("Expected an error");
        };
        assert!(err.to_string().contains(""));
    }

    #[test]
    fn test_dynamic_sobject_has_field() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        sobject.set_field("Name", "Acme Corp");

        assert!(sobject.has_field("Name"));
        assert!(!sobject.has_field("Industry"));
    }

    #[test]
    fn test_dynamic_sobject_remove_field() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        sobject.set_field("Name", "Acme Corp");
        assert!(sobject.has_field("Name"));

        let removed = sobject.remove_field("Name");
        assert!(removed.is_some());
        assert!(!sobject.has_field("Name"));
    }

    #[test]
    fn test_dynamic_sobject_field_names() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        sobject.set_field("Name", "Acme Corp");
        sobject.set_field("Industry", "Technology");

        let names: Vec<&String> = sobject.field_names().collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&&"Name".to_string()));
        assert!(names.contains(&&"Industry".to_string()));
    }

    #[test]
    fn test_dynamic_sobject_field_count() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        assert_eq!(sobject.field_count(), 0);

        sobject.set_field("Name", "Acme Corp");
        assert_eq!(sobject.field_count(), 1);

        sobject.set_field("Industry", "Technology");
        assert_eq!(sobject.field_count(), 2);
    }

    #[test]
    fn test_dynamic_sobject_serialize() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);
        sobject.set_field("Name", "Acme Corp");

        let json = serde_json::to_string(&sobject).must();
        assert!(json.contains("\"attributes\""));
        assert!(json.contains("\"Name\":\"Acme Corp\""));
    }

    #[test]
    fn test_dynamic_sobject_deserialize() {
        let json = json!({
            "attributes": {
                "type": "Account",
                "url": "/services/data/v68.0/sobjects/Account/001000000000001AAA"
            },
            "Name": "Acme Corp",
            "Industry": "Technology"
        });

        let sobject: DynamicSObject = serde_json::from_value(json).must();
        assert_eq!(sobject.object_type(), "Account");
        assert_eq!(
            sobject.get_field("Name").and_then(|v| v.as_str()),
            Some("Acme Corp")
        );
    }

    #[test]
    fn test_dynamic_sobject_from_value() {
        let json = json!({
            "attributes": {
                "type": "Contact",
                "url": "/services/data/v68.0/sobjects/Contact/003000000000001AAA"
            },
            "FirstName": "John",
            "LastName": "Doe"
        });

        let sobject = DynamicSObject::from_value(json).must();
        assert_eq!(sobject.object_type(), "Contact");
        assert_eq!(sobject.field_count(), 2);
    }

    #[test]
    fn test_dynamic_sobject_to_value() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);
        sobject.set_field("Name", "Acme Corp");

        let value = sobject.to_value().must();
        assert!(value.is_object());
        assert!(value.get("attributes").is_some());
        assert!(value.get("Name").is_some());
    }

    #[test]
    fn test_manual_construction_basic() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut account = DynamicSObject::new(attrs);
        account.set_field("Name", "Acme Corp");

        assert_eq!(account.object_type(), "Account");
        assert_eq!(
            account.get_field("Name").and_then(|v| v.as_str()),
            Some("Acme Corp")
        );
    }

    #[test]
    fn test_manual_construction_multiple_fields() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut account = DynamicSObject::new(attrs);
        account.set_field("Name", "Acme Corp");
        account.set_field("Industry", "Technology");
        account.set_field("AnnualRevenue", 1_000_000);

        assert_eq!(account.field_count(), 3);
    }

    #[test]
    fn test_manual_construction_empty() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let account = DynamicSObject::new(attrs);

        assert_eq!(account.field_count(), 0);
        assert_eq!(account.object_type(), "Account");
    }

    #[test]
    fn test_dynamic_sobject_from_value_missing_attributes() {
        // from_value should fail when attributes are missing
        let json = json!({
            "Name": "Acme Corp",
            "Industry": "Technology"
        });
        let result = DynamicSObject::from_value(json);
        assert!(result.is_err(), "Expected error for missing attributes");
    }

    #[test]
    fn test_dynamic_sobject_remove_field_nonexistent() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut sobject = DynamicSObject::new(attrs);

        // Removing a field that doesn't exist should return None
        let removed = sobject.remove_field("NonexistentField");
        assert!(removed.is_none());
    }

    #[test]
    fn test_dynamic_sobject_get_field_nonexistent() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let sobject = DynamicSObject::new(attrs);

        assert!(sobject.get_field("NonexistentField").is_none());
        let result: Result<Option<String>, _> = sobject.get_field_as("NonexistentField");
        assert_eq!(result.must(), None);
    }

    #[test]
    fn test_roundtrip_serialization() {
        let id = SalesforceId::new("001000000000001AAA").must();
        let attrs = Attributes::new("Account", &id, ApiVersion::V68);
        let mut original = DynamicSObject::new(attrs);
        original.set_field("Name", "Acme Corp");
        original.set_field("Industry", "Technology");

        let json = serde_json::to_string(&original).must();
        let deserialized: DynamicSObject = serde_json::from_str(&json).must();

        assert_eq!(original, deserialized);
    }
}
