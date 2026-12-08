//! Marketing Cloud SOAP API request and result types.

use super::xml::Node;
use std::collections::BTreeMap;

/// A field value on a [`SoapObject`]: text or a nested object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoapValue {
    /// A text value (numbers, dates and booleans are text on the wire).
    Text(String),
    /// A nested object, such as a `Client`, a `Properties` list or an `Attributes` entry.
    Object(SoapObject),
}

/// An untyped Marketing Cloud SOAP object, such as a `Subscriber`,
/// `DataExtensionObject` or `TriggeredSend`.
///
/// Fields keep document order and may repeat (`Attributes`, `Property`), so
/// they are a list of name/value pairs rather than a map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SoapObject {
    /// The `xsi:type`, such as `Subscriber`. Required for top-level objects sent
    /// to `create`, `update`, `delete` and `perform`.
    pub object_type: Option<String>,
    /// Field name/value pairs, in order.
    pub fields: Vec<(String, SoapValue)>,
}

impl SoapObject {
    /// A new object of the given `xsi:type`.
    #[must_use]
    pub fn new(object_type: impl Into<String>) -> Self {
        Self {
            object_type: Some(object_type.into()),
            fields: Vec::new(),
        }
    }

    /// A nested object with no `xsi:type`.
    #[must_use]
    pub fn nested() -> Self {
        Self::default()
    }

    /// Adds a text field.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.fields
            .push((name.into(), SoapValue::Text(value.into())));
        self
    }

    /// Adds a nested object field.
    #[must_use]
    pub fn with_object(mut self, name: impl Into<String>, value: Self) -> Self {
        self.fields.push((name.into(), SoapValue::Object(value)));
        self
    }

    /// A `DataExtensionObject` row for `create`, `update`, `upsert` or `delete`.
    ///
    /// Writes `CustomerKey` and one `Properties/Property` (`Name`, `Value`) per
    /// entry. For `delete`, pass the primary-key columns:
    /// [`SoapHandler::delete`](super::SoapHandler::delete) sends them as
    /// `Keys/Key`, the shape Marketing Cloud matches rows by.
    #[must_use]
    pub fn data_extension_row<K, V>(
        customer_key: impl Into<String>,
        columns: impl IntoIterator<Item = (K, V)>,
    ) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        let properties = columns
            .into_iter()
            .fold(Self::nested(), |properties, (name, value)| {
                properties.with_object(
                    "Property",
                    Self::nested().with("Name", name).with("Value", value),
                )
            });
        Self::new("DataExtensionObject")
            .with("CustomerKey", customer_key)
            .with_object("Properties", properties)
    }

    /// This object as `delete` sends it: a `DataExtensionObject` with
    /// `Properties/Property` and no `Keys` becomes `Keys/Key`. Other objects
    /// are unchanged.
    pub(crate) fn for_delete(&self) -> Self {
        let is_row = self.object_type.as_deref() == Some("DataExtensionObject");
        let has_keys = self.fields.iter().any(|(name, _)| name == "Keys");
        if !is_row || has_keys {
            return self.clone();
        }
        let fields = self
            .fields
            .iter()
            .map(|(name, value)| match value {
                SoapValue::Object(properties) if name == "Properties" => {
                    let keys = properties
                        .fields
                        .iter()
                        .map(|(field, value)| {
                            let field = if field == "Property" {
                                "Key"
                            } else {
                                field.as_str()
                            };
                            (field.to_owned(), value.clone())
                        })
                        .collect();
                    (
                        "Keys".to_owned(),
                        SoapValue::Object(Self {
                            object_type: properties.object_type.clone(),
                            fields: keys,
                        }),
                    )
                }
                _ => (name.clone(), value.clone()),
            })
            .collect();
        Self {
            object_type: self.object_type.clone(),
            fields,
        }
    }

    /// The first text field with this name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields.iter().find_map(|(field, value)| match value {
            SoapValue::Text(text) if field == name => Some(text.as_str()),
            _ => None,
        })
    }

    /// The first nested object with this name.
    #[must_use]
    pub fn object(&self, name: &str) -> Option<&Self> {
        self.fields.iter().find_map(|(field, value)| match value {
            SoapValue::Object(object) if field == name => Some(object),
            _ => None,
        })
    }

    /// Every nested object with this name, such as each `Attributes` entry.
    pub fn objects<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Self> {
        self.fields
            .iter()
            .filter_map(move |(field, value)| match value {
                SoapValue::Object(object) if field == name => Some(object),
                _ => None,
            })
    }

    /// The `Properties/Property` name/value pairs of a `DataExtensionObject`
    /// result, as a map.
    #[must_use]
    pub fn properties(&self) -> BTreeMap<String, String> {
        self.object("Properties")
            .map(|properties| {
                properties
                    .objects("Property")
                    .filter_map(|p| {
                        Some((
                            p.get("Name")?.to_string(),
                            p.get("Value").unwrap_or("").to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Builds an object from a parsed element: leaf children become text,
    /// children with children (or an `xsi:type`) become nested objects.
    ///
    /// Leaf text is kept as sent, whitespace included, so a retrieved value
    /// survives an update round trip.
    pub(crate) fn from_node(node: &Node) -> Self {
        let fields = node
            .children
            .iter()
            .map(|child| {
                let value = if child.children.is_empty() && child.xsi_type.is_none() {
                    SoapValue::Text(child.text.clone())
                } else {
                    SoapValue::Object(Self::from_node(child))
                };
                (child.name.clone(), value)
            })
            .collect();
        Self {
            object_type: node.xsi_type.clone(),
            fields,
        }
    }
}

/// The operator of a [`Filter::Simple`] part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimpleOperator {
    /// `equals`
    Equals,
    /// `notEquals`
    NotEquals,
    /// `greaterThan`
    GreaterThan,
    /// `greaterThanOrEqual`
    GreaterThanOrEqual,
    /// `lessThan`
    LessThan,
    /// `lessThanOrEqual`
    LessThanOrEqual,
    /// `isNull` (no value)
    IsNull,
    /// `isNotNull` (no value)
    IsNotNull,
    /// `between` (two values)
    Between,
    /// `IN` (one or more values)
    In,
    /// `like` (not supported on data extensions)
    Like,
}

impl SimpleOperator {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Equals => "equals",
            Self::NotEquals => "notEquals",
            Self::GreaterThan => "greaterThan",
            Self::GreaterThanOrEqual => "greaterThanOrEqual",
            Self::LessThan => "lessThan",
            Self::LessThanOrEqual => "lessThanOrEqual",
            Self::IsNull => "isNull",
            Self::IsNotNull => "isNotNull",
            Self::Between => "between",
            Self::In => "IN",
            Self::Like => "like",
        }
    }
}

/// The operator joining a [`Filter::Complex`] part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOperator {
    /// Both sides match.
    And,
    /// Either side matches.
    Or,
}

impl LogicalOperator {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::And => "AND",
            Self::Or => "OR",
        }
    }
}

/// A retrieve filter: a `SimpleFilterPart` or a `ComplexFilterPart`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    /// One property compared with zero or more values.
    Simple {
        /// The property name.
        property: String,
        /// The comparison.
        operator: SimpleOperator,
        /// The values (none for `isNull`/`isNotNull`, two for `between`).
        values: Vec<String>,
    },
    /// Two filters joined by `AND` or `OR`.
    Complex {
        /// The left operand.
        left: Box<Self>,
        /// The join.
        operator: LogicalOperator,
        /// The right operand.
        right: Box<Self>,
    },
}

impl Filter {
    /// A simple filter part.
    #[must_use]
    pub fn simple<I, V>(property: impl Into<String>, operator: SimpleOperator, values: I) -> Self
    where
        I: IntoIterator<Item = V>,
        V: Into<String>,
    {
        Self::Simple {
            property: property.into(),
            operator,
            values: values.into_iter().map(Into::into).collect(),
        }
    }

    /// `property equals value`.
    #[must_use]
    pub fn equals(property: impl Into<String>, value: impl Into<String>) -> Self {
        Self::simple(property, SimpleOperator::Equals, [value.into()])
    }

    /// `self AND other`.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        self.join(LogicalOperator::And, other)
    }

    /// `self OR other`.
    #[must_use]
    pub fn or(self, other: Self) -> Self {
        self.join(LogicalOperator::Or, other)
    }

    fn join(self, operator: LogicalOperator, other: Self) -> Self {
        Self::Complex {
            left: Box::new(self),
            operator,
            right: Box::new(other),
        }
    }
}

/// A `RetrieveRequest`: which object type, which properties, and an optional filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrieveRequest {
    /// The object type, such as `Subscriber`, or `DataExtensionObject[Key]`
    /// for the rows of a data extension.
    pub object_type: String,
    /// The properties to return. Must not be empty.
    pub properties: Vec<String>,
    /// An optional filter.
    pub filter: Option<Filter>,
    /// Retrieve across every business unit the user can see (`QueryAllAccounts`).
    pub query_all_accounts: bool,
    /// Business units (MIDs) to retrieve from (`ClientIDs`).
    pub client_ids: Vec<String>,
}

impl RetrieveRequest {
    /// A request for these properties of `object_type`.
    #[must_use]
    pub fn new<I, P>(object_type: impl Into<String>, properties: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        Self {
            object_type: object_type.into(),
            properties: properties.into_iter().map(Into::into).collect(),
            filter: None,
            query_all_accounts: false,
            client_ids: Vec::new(),
        }
    }

    /// Rows of the data extension with this external key
    /// (`DataExtensionObject[key]`).
    #[must_use]
    pub fn data_extension<I, P>(customer_key: &str, columns: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        Self::new(format!("DataExtensionObject[{customer_key}]"), columns)
    }

    /// Sets the filter.
    #[must_use]
    pub fn filter(mut self, filter: Filter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Retrieves across all business units.
    #[must_use]
    pub const fn query_all_accounts(mut self) -> Self {
        self.query_all_accounts = true;
        self
    }

    /// Adds a business unit (MID) to `ClientIDs`.
    #[must_use]
    pub fn client_id(mut self, mid: impl Into<String>) -> Self {
        self.client_ids.push(mid.into());
        self
    }
}

/// One page of retrieve results (up to 2,500 objects).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievePage {
    /// `OK` or `MoreDataAvailable`.
    pub overall_status: String,
    /// The request ID; pass it to `retrieve_more` for the next page.
    pub request_id: Option<String>,
    /// The objects on this page.
    pub results: Vec<SoapObject>,
}

impl RetrievePage {
    /// Whether another page is waiting (`MoreDataAvailable`).
    #[must_use]
    pub fn more_data_available(&self) -> bool {
        self.overall_status == "MoreDataAvailable"
    }
}

/// The outcome for one object of a create, update, delete or perform call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectResult {
    /// `OK` or `Error`.
    pub status_code: String,
    /// Marketing Cloud's message.
    pub status_message: Option<String>,
    /// The position of the object in the request.
    pub ordinal_id: Option<u32>,
    /// A numeric error code, when the object failed.
    pub error_code: Option<i64>,
    /// The new numeric ID, for a create.
    pub new_id: Option<i64>,
    /// The new object ID (GUID), for a create.
    pub new_object_id: Option<String>,
    /// The object as echoed back, when present.
    pub object: Option<SoapObject>,
}

impl ObjectResult {
    /// Whether this object succeeded.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.status_code == "OK"
    }
}

/// The response of a create, update, upsert, delete or perform call.
///
/// One object can fail while others succeed: check each [`ObjectResult`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveResponse {
    /// `OK`, `Has Errors` or `Error`.
    pub overall_status: String,
    /// The request ID.
    pub request_id: Option<String>,
    /// One result per object, in the order returned.
    pub results: Vec<ObjectResult>,
}

impl SaveResponse {
    /// Whether every object succeeded.
    #[must_use]
    pub fn all_ok(&self) -> bool {
        self.results.iter().all(ObjectResult::is_ok)
    }
}

/// One property of a described object type.
#[allow(clippy::struct_excessive_bools)] // mirrors the four flags on the wire
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyDefinition {
    /// The property name.
    pub name: String,
    /// The data type, such as `String` or `Int32`.
    pub data_type: Option<String>,
    /// Whether the property can be retrieved.
    pub is_retrievable: bool,
    /// Whether the property can be updated.
    pub is_updatable: bool,
    /// Whether the property can be created.
    pub is_creatable: bool,
    /// Whether the property is required.
    pub is_required: bool,
}

/// The definition of an object type, from `describe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDefinition {
    /// The object type.
    pub object_type: String,
    /// Whether the type can be retrieved.
    pub is_retrievable: bool,
    /// Its properties.
    pub properties: Vec<PropertyDefinition>,
}

impl ObjectDefinition {
    /// The names of the retrievable properties, for a [`RetrieveRequest`].
    #[must_use]
    pub fn retrievable_properties(&self) -> Vec<String> {
        self.properties
            .iter()
            .filter(|p| p.is_retrievable)
            .map(|p| p.name.clone())
            .collect()
    }
}

/// The `SaveAction` of an update, used by `upsert` (`UpdateAdd`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveAction {
    UpdateAdd,
}

impl SaveAction {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::UpdateAdd => "UpdateAdd",
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn data_extension_row_and_properties_round_trip() {
        let row = SoapObject::data_extension_row("Members", [("Email", "a@b.c"), ("Points", "7")]);
        assert_eq!(row.object_type.as_deref(), Some("DataExtensionObject"));
        assert_eq!(row.get("CustomerKey"), Some("Members"));
        let props = row.properties();
        assert_eq!(props.get("Email").map(String::as_str), Some("a@b.c"));
        assert_eq!(props.len(), 2);
        assert_eq!(row.objects("Properties").count(), 1);
        assert_eq!(row.get("Properties"), None, "an object is not text");
        assert_eq!(SoapObject::new("X").properties().len(), 0);
    }

    #[test]
    fn filters_and_operators() {
        let filter = Filter::equals("Status", "Active").or(Filter::simple(
            "Created",
            SimpleOperator::Between,
            ["2026-01-01", "2026-02-01"],
        ));
        let Filter::Complex {
            operator, right, ..
        } = &filter
        else {
            panic!("complex expected");
        };
        assert_eq!(operator.as_str(), "OR");
        assert!(matches!(**right, Filter::Simple { ref values, .. } if values.len() == 2));
        assert_eq!(LogicalOperator::And.as_str(), "AND");
        let names: Vec<_> = [
            SimpleOperator::Equals,
            SimpleOperator::NotEquals,
            SimpleOperator::GreaterThan,
            SimpleOperator::GreaterThanOrEqual,
            SimpleOperator::LessThan,
            SimpleOperator::LessThanOrEqual,
            SimpleOperator::IsNull,
            SimpleOperator::IsNotNull,
            SimpleOperator::Between,
            SimpleOperator::In,
            SimpleOperator::Like,
        ]
        .iter()
        .map(|o| o.as_str())
        .collect();
        assert_eq!(
            names.join(","),
            "equals,notEquals,greaterThan,greaterThanOrEqual,lessThan,lessThanOrEqual,isNull,isNotNull,between,IN,like"
        );
    }

    #[test]
    fn request_builders_and_result_helpers() {
        let request = RetrieveRequest::data_extension("Members", ["Email"])
            .filter(Filter::equals("Email", "a@b.c"))
            .query_all_accounts()
            .client_id("123");
        assert_eq!(request.object_type, "DataExtensionObject[Members]");
        assert!(request.query_all_accounts);
        assert_eq!(request.client_ids, ["123"]);
        let page = RetrievePage {
            overall_status: "MoreDataAvailable".into(),
            request_id: None,
            results: vec![],
        };
        assert!(page.more_data_available());
        let definition = ObjectDefinition {
            object_type: "Subscriber".into(),
            is_retrievable: true,
            properties: vec![
                PropertyDefinition {
                    name: "EmailAddress".into(),
                    data_type: Some("String".into()),
                    is_retrievable: true,
                    is_updatable: true,
                    is_creatable: true,
                    is_required: true,
                },
                PropertyDefinition {
                    name: "Hidden".into(),
                    data_type: None,
                    is_retrievable: false,
                    is_updatable: false,
                    is_creatable: false,
                    is_required: false,
                },
            ],
        };
        assert_eq!(definition.retrievable_properties(), ["EmailAddress"]);
        assert_eq!(SaveAction::UpdateAdd.as_str(), "UpdateAdd");
    }
}
