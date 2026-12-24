#![recursion_limit = "256"]
//! # force
//!
//! Canonical Salesforce Platform API client for Rust.
//!
//! Each Salesforce API surface is a handler on [`client::ForceClient`], compiled
//! only when its Cargo feature is on. `rest` is the default. Start with the
//! [operator's guide](https://github.com/madmax983/force-rs/tree/trunk-dev/docs/guide).

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Allow pedantic/nursery lints that are too strict for this codebase
#![allow(clippy::doc_markdown)]
#![allow(clippy::struct_excessive_bools)]
#![allow(clippy::option_if_let_else)]
#![allow(clippy::derive_partial_eq_without_eq)]
#![allow(clippy::missing_const_for_fn)]
#![allow(clippy::should_implement_trait)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::format_push_string)]
#![allow(clippy::uninlined_format_args)]
#![allow(clippy::must_use_candidate)]
#![allow(clippy::missing_errors_doc)]
#![allow(clippy::missing_fields_in_debug)]
#![allow(clippy::redundant_closure_for_method_calls)]
#![allow(clippy::significant_drop_tightening)]
#![allow(clippy::needless_continue)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::unwrap_or_default)]
#![allow(clippy::useless_format)]
#![allow(dead_code)] // Phase 2 in progress, some placeholder code exists

pub mod api;
pub mod auth;
pub mod client;
pub mod config;
#[cfg(feature = "data_utility")]
pub mod data;
pub mod error;
pub mod http;
#[cfg(feature = "schema")]
pub mod schema;
pub mod session;
#[cfg(test)]
#[cfg(test)]
#[allow(missing_docs)]
pub(crate) mod test_utils;
pub mod types;

pub use api::{
    ChildField, ChildRecords, FieldShape, SObject, Soql, SoqlList, ToSoql, ValueKind, WritableField,
};

/// Derives [`SObject`](trait@SObject): the object name, the SOQL field list
/// and the fields it may write.
/// The attributes are listed on the trait.
#[cfg(feature = "macros")]
pub use force_macros::SObject;

/// Parts of the `soql!` expansion. Not public API.
#[cfg(feature = "macros")]
#[doc(hidden)]
pub mod __private {
    pub use crate::api::soql_bind::{Part, soql};
    pub use force_macros::soql_impl;
}

/// Builds a [`Soql`] query or condition with values bound in safely.
///
/// `{name}` binds a variable, and `name = expr` after the template binds an
/// expression. Each value becomes one SOQL literal, quoted and escaped as its type
/// needs ([`ToSoql`]). After `IN`, `INCLUDES` and `EXCLUDES` the value is a list
/// ([`SoqlList`]).
///
/// ```
/// use force::soql;
///
/// let name = "O'Brien";
/// let industries = ["Energy", "Media"];
/// let query = soql!(
///     "SELECT Id FROM Account
///      WHERE (Name LIKE {pattern} OR AnnualRevenue > {min}) AND Industry IN {industries}",
///     pattern = format!("{name}%"),
///     min = 1_000_000,
/// )?;
/// assert_eq!(
///     query.as_str(),
///     r"SELECT Id FROM Account
///      WHERE (Name LIKE 'O\'Brien%' OR AnnualRevenue > 1000000) AND Industry IN ('Energy', 'Media')"
/// );
/// # Ok::<(), force::error::ForceError>(())
/// ```
///
/// Pass `&query` to any method that takes a query string. For a condition on top of a
/// derived field list, use
/// [`SoqlQueryBuilder::where_soql`](api::SoqlQueryBuilder::where_soql).
///
/// # Compile-time checks
///
/// The template must be a string literal with closed quotes and balanced parentheses.
/// Placeholders go only where SOQL takes a value: after an operator, `LIKE`, `IN`,
/// `LIMIT`, `OFFSET` or the `:` of a date literal, or inside a value list. Object and
/// field names cannot be bound. Write `{{` and `}}` for literal braces.
///
/// The macro does not parse the whole SOQL grammar, and `%` and `_` in a `LIKE` value
/// stay wildcards.
///
/// A list does not fit where one value goes:
///
/// ```compile_fail,E0277
/// let names = vec!["Acme"];
/// force::soql!("SELECT Id FROM Account WHERE Name = {names}");
/// ```
///
/// One value does not fit where a list goes:
///
/// ```compile_fail,E0277
/// let name = "Acme";
/// force::soql!("SELECT Id FROM Account WHERE Name IN {name}");
/// ```
///
/// # Errors
///
/// Returns [`ForceError::InvalidInput`](error::ForceError::InvalidInput) for a value
/// with no SOQL literal: an empty list, or a float that is not finite.
#[cfg(feature = "macros")]
#[macro_export]
macro_rules! soql {
    ($($input:tt)*) => {
        $crate::__private::soql_impl!($crate; $($input)*)
    };
}

/// Re-export of [`jiff`], the date/time library used in this crate's public API
/// (for example token expiry timestamps), so callers don't need to keep a
/// matching `jiff` version in their own manifest.
pub use jiff;

/// Force crate placeholder - foundation being built
#[must_use]
pub const fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version() {
        assert_eq!(version(), "0.6.0");
    }
}
