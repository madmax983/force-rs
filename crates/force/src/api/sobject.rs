//! The [`SObject`] trait: a struct that knows which fields it reads and writes.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::api::soql::SoqlQueryBuilder;
use crate::error::{ForceError, Result, SerializationError};
use crate::types::QueryResult;

/// A struct that maps to a Salesforce object.
///
/// [`select`](SObject::select) starts a query for exactly the fields the struct
/// deserializes. A hand-written field list can miss one, and an `Option` field that
/// the query does not select reads back as `None` with no error.
///
/// Derive it with `#[derive(force::SObject)]` (feature `macros`):
///
/// ```
/// # #[cfg(feature = "macros")] {
/// use force::SObject;
/// use serde::Deserialize;
///
/// #[derive(Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct User {
///     name: String,
/// }
///
/// #[derive(Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// #[force(object = "Account")]
/// struct Customer {
///     id: String,
///     annual_revenue: Option<f64>,
///     #[serde(rename = "Tier__c")]
///     tier: Option<String>,
///     #[force(parent)]
///     owner: Option<User>,
/// }
///
/// assert_eq!(
///     Customer::select().limit(10).build(),
///     "SELECT Id, AnnualRevenue, Tier__c, Owner.Name FROM Account LIMIT 10"
/// );
/// # }
/// ```
///
/// # Child records
///
/// `#[force(children)]` adds a subquery. The field is a [`QueryResult`], or an
/// `Option` of one, because Salesforce sends `null` for a record with no children:
///
/// ```
/// # #[cfg(feature = "macros")] {
/// use force::SObject;
/// use force::types::QueryResult;
/// use serde::Deserialize;
///
/// #[derive(Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct Contact {
///     last_name: String,
/// }
///
/// #[derive(Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct Account {
///     id: String,
///     #[force(children)]
///     contacts: Option<QueryResult<Contact>>,
/// }
///
/// assert_eq!(
///     Account::select().build(),
///     "SELECT Id, (SELECT LastName FROM Contacts) FROM Account"
/// );
/// // To filter or limit the children, give the subquery yourself:
/// assert_eq!(
///     Account::select()
///         .select_children("Contacts", Contact::select().limit(5))
///         .build(),
///     "SELECT Id, (SELECT LastName FROM Contacts LIMIT 5) FROM Account"
/// );
/// # }
/// ```
///
/// Child records that lead back to the same struct do not compile, because the
/// query would never end. Use a smaller struct for the inner level:
///
/// ```compile_fail
/// use force::SObject;
/// use force::types::QueryResult;
///
/// #[derive(serde::Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct Account {
///     id: String,
///     #[force(children)]
///     child_accounts: Option<QueryResult<Account>>,
/// }
/// Account::select();
/// ```
///
/// Nor does a parent that selects children, which SOQL cannot do:
///
/// ```compile_fail
/// use force::SObject;
/// use force::types::QueryResult;
///
/// #[derive(serde::Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct Case {
///     id: String,
/// }
/// #[derive(serde::Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct Account {
///     #[force(children)]
///     cases: Option<QueryResult<Case>>,
/// }
/// #[derive(serde::Deserialize, SObject)]
/// #[serde(rename_all = "PascalCase")]
/// struct Contact {
///     #[force(parent)]
///     account: Option<Account>,
/// }
/// Contact::select();
/// ```
///
/// # Writes
///
/// [`to_insert`](SObject::to_insert), [`to_update`](SObject::to_update) and
/// [`to_upsert`](SObject::to_upsert) build a request body from a struct that is also
/// `Serialize`. Use them instead of plain
/// serde, which turns every `None` into `null` and so blanks the field in Salesforce.
///
/// # Attributes
///
/// Field names come from serde: `rename`, `rename_all = "PascalCase"`, `skip`,
/// `skip_deserializing` and `flatten`. A field called `attributes` is left out,
/// because it is record metadata. On top of those:
///
/// | Attribute | On | Effect |
/// |---|---|---|
/// | `#[force(object = "Order__c")]` | struct | Object name. Default: the struct name. |
/// | `#[force(crate = "path")]` | struct | Path to `force`, if you renamed it. |
/// | `#[force(parent)]` | field | Selects the fields of a parent record (`Owner.Name`). The field type is an `SObject`, or an `Option` of one. |
/// | `#[force(children)]` | field | Selects child records (`(SELECT .. FROM Contacts)`). The field type is a [`QueryResult`], or an `Option` of one. |
/// | `#[force(read_only)]` | field | Selected, but never written. For formulas, roll-ups and auto-numbers. |
/// | `#[force(create_only)]` | field | Written by `to_insert` and `to_upsert`, not by `to_update`. For a master-detail parent that cannot change. |
/// | `#[force(skip)]` | field | Deserialized, but not selected or written. |
///
/// The derive refuses names that Salesforce cannot answer to. It cannot check that
/// a field exists in your org, or that you may write it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an `SObject`",
    note = "add `#[derive(force::SObject)]` to it (feature `macros`)",
    note = "a parent field is a struct or an `Option` of one; a parent chain cannot loop back, \
            so `Box` is not supported"
)]
pub trait SObject {
    /// The API name of the object, for example `Account`.
    const NAME: &'static str;

    /// How many levels of child records [`select`](SObject::select) asks for.
    const CHILD_LEVELS: usize = 0;

    /// Appends each field path to `out`, with `prefix` in front.
    ///
    /// `prefix` is empty, or a relationship path that ends in a dot (`Owner.`).
    fn push_fields(prefix: &str, out: &mut Vec<String>);

    /// Appends the relationship name and query of each child subquery to `out`.
    fn push_children(out: &mut Vec<(String, SoqlQueryBuilder)>) {
        let _ = out;
    }

    /// Appends each field that a create or update may send to `out`.
    fn push_writable(out: &mut Vec<WritableField>);

    /// The key that serde writes for the `Id` field, or `None` without one.
    ///
    /// The derive sets it. A hand-written impl needs it only if serde writes `Id`
    /// under another name.
    #[must_use]
    fn id_key() -> Option<&'static str> {
        None
    }

    /// The field paths to select, in declaration order.
    #[must_use]
    fn fields() -> Vec<String> {
        let mut fields = Vec::new();
        Self::push_fields("", &mut fields);
        fields
    }

    /// Starts a query that selects [`fields`](SObject::fields) and child records
    /// from [`NAME`](SObject::NAME).
    ///
    /// # Panics
    ///
    /// Panics if a hand-written impl returns an invalid name. The derive checks
    /// names at compile time.
    #[must_use]
    fn select() -> SoqlQueryBuilder {
        let query = SoqlQueryBuilder::new()
            .select(&Self::fields())
            .from(Self::NAME);
        let mut children = Vec::new();
        Self::push_children(&mut children);
        children
            .into_iter()
            .fold(query, |query, (relationship, child)| {
                query.select_children(&relationship, child)
            })
    }

    /// The JSON body to create this record with.
    ///
    /// It leaves out what [`to_update`](SObject::to_update) leaves out, but keeps
    /// `create_only` fields.
    ///
    /// # Errors
    ///
    /// Returns an error if the struct does not serialize to a JSON object.
    fn to_insert(&self) -> Result<Value>
    where
        Self: Serialize + Sized,
    {
        write_body(self, &writable::<Self>(|_| true))
    }

    /// The JSON body to upsert this record with: [`to_insert`](SObject::to_insert)
    /// without the external ID field.
    ///
    /// The external ID goes in the URL, and Salesforce refuses it in the body.
    ///
    /// # Errors
    ///
    /// Returns an error if the struct does not serialize to a JSON object.
    fn to_upsert(&self, external_id_field: &str) -> Result<Value>
    where
        Self: Serialize + Sized,
    {
        let fields = writable::<Self>(|field| !field.name.eq_ignore_ascii_case(external_id_field));
        write_body(self, &fields)
    }

    /// The JSON body to update this record with.
    ///
    /// It leaves out `None`, parent and child records, `read_only` and `create_only`
    /// fields, and the fields that Salesforce sets on every object: `Id`, `IsDeleted`,
    /// `SystemModstamp` and the created, last modified, last activity, last viewed and
    /// last referenced fields.
    ///
    /// JSON has no `NaN` or infinity, so a float with that value counts as `None`.
    ///
    /// Every other field is sent, changed or not. To send less, use a smaller struct
    /// or set the rest to `None`.
    ///
    /// ```
    /// # #[cfg(feature = "macros")] {
    /// use force::SObject;
    /// use serde::Serialize;
    /// use serde_json::json;
    ///
    /// #[derive(Serialize, SObject)]
    /// #[serde(rename_all = "PascalCase")]
    /// struct Account {
    ///     id: String,
    ///     name: String,
    ///     rating: Option<String>,
    ///     industry: Option<String>,
    /// }
    ///
    /// let account = Account {
    ///     id: "001000000000001AAA".into(),
    ///     name: "Acme".into(),
    ///     rating: None,
    ///     industry: None,
    /// };
    /// assert_eq!(account.to_update()?, json!({ "Name": "Acme" }));
    ///
    /// // Blanking a field is a separate call:
    /// assert_eq!(
    ///     account.to_update_clearing(&["Rating"])?,
    ///     json!({ "Name": "Acme", "Rating": null })
    /// );
    /// # }
    /// # Ok::<(), force::error::ForceError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the struct does not serialize to a JSON object.
    fn to_update(&self) -> Result<Value>
    where
        Self: Serialize + Sized,
    {
        self.to_update_clearing(&[])
    }

    /// [`to_update`](SObject::to_update), and blanks the fields in `clear` by sending
    /// them as `null`, whatever value the struct holds.
    ///
    /// # Errors
    ///
    /// Returns an error if a name in `clear` is not a Salesforce field that this struct
    /// can update, or if the struct does not serialize to a JSON object.
    fn to_update_clearing(&self, clear: &[&str]) -> Result<Value>
    where
        Self: Serialize + Sized,
    {
        let fields = writable::<Self>(|field| !field.create_only);
        let mut body = write_body(self, &fields)?;
        for name in clear {
            if !fields.iter().any(|field| field.name == *name) {
                return Err(ForceError::InvalidInput(format!(
                    "`{name}` is not a field that this {} struct can update",
                    Self::NAME
                )));
            }
            body[*name] = Value::Null;
        }
        Ok(body)
    }
}

fn writable<T: SObject>(keep: impl Fn(&WritableField) -> bool) -> Vec<WritableField> {
    let mut fields = Vec::new();
    T::push_writable(&mut fields);
    fields.retain(keep);
    fields
}

/// Serializes `record` and keeps the `fields` that have a value.
fn write_body<T: SObject + Serialize>(record: &T, fields: &[WritableField]) -> Result<Value> {
    let Value::Object(mut values) =
        serde_json::to_value(record).map_err(SerializationError::from)?
    else {
        return Err(ForceError::InvalidInput(format!(
            "a {} must serialize to a JSON object",
            T::NAME
        )));
    };
    let mut body = Map::new();
    for field in fields {
        if let Some(value) = values.remove(field.key)
            && !value.is_null()
        {
            body.insert(field.name.to_string(), value);
        }
    }
    Ok(Value::Object(body))
}

/// Lets a parent record be optional.
impl<T: SObject> SObject for Option<T> {
    const NAME: &'static str = T::NAME;
    const CHILD_LEVELS: usize = T::CHILD_LEVELS;

    fn push_fields(prefix: &str, out: &mut Vec<String>) {
        T::push_fields(prefix, out);
    }

    fn push_children(out: &mut Vec<(String, SoqlQueryBuilder)>) {
        T::push_children(out);
    }

    fn push_writable(out: &mut Vec<WritableField>) {
        T::push_writable(out);
    }
}

/// The type of a `#[force(children)]` field: a [`QueryResult`] of an [`SObject`],
/// or an `Option` of one.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot hold child records",
    note = "use `Option<QueryResult<T>>`, where `T` is an `SObject`"
)]
pub trait ChildRecords {
    /// How many levels of child records this adds.
    const LEVELS: usize;

    /// The subquery for one level, without its relationship name.
    fn select() -> SoqlQueryBuilder;
}

impl<T: SObject> ChildRecords for QueryResult<T> {
    const LEVELS: usize = T::CHILD_LEVELS + 1;

    fn select() -> SoqlQueryBuilder {
        T::select()
    }
}

impl<C: ChildRecords> ChildRecords for Option<C> {
    const LEVELS: usize = C::LEVELS;

    fn select() -> SoqlQueryBuilder {
        C::select()
    }
}

/// A field that a create or update may send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WritableField {
    name: &'static str,
    key: &'static str,
    create_only: bool,
}

impl WritableField {
    /// A field called `name` in Salesforce, which serde writes as `key`.
    #[must_use]
    pub const fn new(name: &'static str, key: &'static str) -> Self {
        Self {
            name,
            key,
            create_only: false,
        }
    }

    /// The Salesforce name.
    #[cfg(feature = "bulk")]
    pub(crate) const fn name(&self) -> &'static str {
        self.name
    }

    /// Whether an update must leave the field out.
    #[cfg(feature = "bulk")]
    pub(crate) const fn is_create_only(&self) -> bool {
        self.create_only
    }

    /// The key that serde writes.
    #[cfg(feature = "bulk")]
    pub(crate) const fn key(&self) -> &'static str {
        self.key
    }

    /// The same, for a field that cannot change after the record is created.
    #[must_use]
    pub const fn create_only(name: &'static str, key: &'static str) -> Self {
        Self {
            create_only: true,
            ..Self::new(name, key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct User;

    impl SObject for User {
        const NAME: &'static str = "User";

        fn push_fields(prefix: &str, out: &mut Vec<String>) {
            out.push(format!("{prefix}Name"));
        }

        fn push_writable(_: &mut Vec<WritableField>) {}
    }

    struct Account;

    impl SObject for Account {
        const NAME: &'static str = "Account";

        fn push_fields(prefix: &str, out: &mut Vec<String>) {
            out.push(format!("{prefix}Id"));
            <Option<User>>::push_fields(&format!("{prefix}Owner."), out);
        }

        fn push_writable(_: &mut Vec<WritableField>) {}
    }

    #[test]
    fn select_uses_the_name_and_nested_fields() {
        assert_eq!(<Option<User>>::NAME, "User");
        assert_eq!(Account::fields(), ["Id", "Owner.Name"]);
        assert_eq!(
            Account::select().build(),
            "SELECT Id, Owner.Name FROM Account"
        );
    }
}
