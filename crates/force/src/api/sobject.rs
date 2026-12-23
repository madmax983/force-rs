//! The [`SObject`] trait: a struct that knows which fields it reads.

use crate::api::soql::SoqlQueryBuilder;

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
/// | `#[force(skip)]` | field | Deserialized, but not selected. |
///
/// The derive refuses names that Salesforce cannot answer to. It cannot check that
/// a field exists in your org. Child subqueries are not supported.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an `SObject`",
    note = "add `#[derive(force::SObject)]` to it (feature `macros`)",
    note = "a parent field is a struct or an `Option` of one; a parent chain cannot loop back, \
            so `Box` is not supported"
)]
pub trait SObject {
    /// The API name of the object, for example `Account`.
    const NAME: &'static str;

    /// Appends each field path to `out`, with `prefix` in front.
    ///
    /// `prefix` is empty, or a relationship path that ends in a dot (`Owner.`).
    fn push_fields(prefix: &str, out: &mut Vec<String>);

    /// The field paths to select, in declaration order.
    #[must_use]
    fn fields() -> Vec<String> {
        let mut fields = Vec::new();
        Self::push_fields("", &mut fields);
        fields
    }

    /// Starts a query that selects [`fields`](SObject::fields) from
    /// [`NAME`](SObject::NAME).
    ///
    /// # Panics
    ///
    /// Panics if a hand-written impl returns an invalid name. The derive checks
    /// names at compile time.
    #[must_use]
    fn select() -> SoqlQueryBuilder {
        SoqlQueryBuilder::new()
            .select(&Self::fields())
            .from(Self::NAME)
    }
}

/// Lets a parent record be optional.
impl<T: SObject> SObject for Option<T> {
    const NAME: &'static str = T::NAME;

    fn push_fields(prefix: &str, out: &mut Vec<String>) {
        T::push_fields(prefix, out);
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
    }

    struct Account;

    impl SObject for Account {
        const NAME: &'static str = "Account";

        fn push_fields(prefix: &str, out: &mut Vec<String>) {
            out.push(format!("{prefix}Id"));
            <Option<User>>::push_fields(&format!("{prefix}Owner."), out);
        }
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
