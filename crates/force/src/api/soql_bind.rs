//! Values bound into SOQL text, and the [`Soql`] string they produce.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::fmt::{self, Write as _};
use std::ops::Deref;

use crate::api::soql::escape_soql_cow;
use crate::error::{ForceError, Result};
use crate::types::SalesforceId;

/// SOQL text made by `force::soql!` (feature `macros`).
///
/// Its text is a string literal from your source code plus bound values, each
/// written as one SOQL literal. It derefs to `str`, so `&soql` goes anywhere a query
/// string does.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Soql(String);

impl Soql {
    /// The query text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Takes the query text.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Deref for Soql {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Soql {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Soql {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Soql> for String {
    fn from(soql: Soql) -> Self {
        soql.0
    }
}

/// A value that `soql!` can bind.
///
/// | Rust | SOQL |
/// |---|---|
/// | `str`, `String`, `Cow<str>`, [`SalesforceId`] | `'escaped text'` |
/// | integers, finite floats | `42`, `1.5` |
/// | `bool` | `true`, `false` |
/// | [`jiff::Timestamp`] | `2026-12-22T19:00:00.000Z` (cut to milliseconds) |
/// | [`jiff::civil::Date`] | `2026-12-22` |
/// | `Option<T>` | the value, or `null` |
///
/// Implement it for your own types by calling an impl above, for example
/// `self.as_str().write_soql(out)` on a picklist enum. An impl that pushes raw text
/// loses the injection safety of [`Soql`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be bound as one SOQL value",
    note = "a list binds only straight after IN, INCLUDES or EXCLUDES, with no parentheses: \
            `Industry IN {{list}}`"
)]
pub trait ToSoql {
    /// Appends the value to `out` as one SOQL literal.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] if SOQL has no literal for the value,
    /// such as `f64::NAN`.
    fn write_soql(&self, out: &mut String) -> Result<()>;
}

/// A list that `soql!` can bind after `IN`, `INCLUDES` or `EXCLUDES`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be bound as a SOQL list",
    note = "IN, INCLUDES and EXCLUDES take a slice, array, `Vec` or set. For one value use `=`, \
            or put it in parentheses: `IN ({{value}})`"
)]
pub trait SoqlList {
    /// Appends the list to `out` as `(a, b)`.
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] if the list is empty, because SOQL has
    /// no empty list, or if an item has no SOQL literal.
    fn write_soql_list(&self, out: &mut String) -> Result<()>;
}

impl<T: ToSoql + ?Sized> ToSoql for &T {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        (**self).write_soql(out)
    }
}

impl<T: ToSoql> ToSoql for Option<T> {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        if let Some(value) = self {
            return value.write_soql(out);
        }
        out.push_str("null");
        Ok(())
    }
}

impl ToSoql for str {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        out.push('\'');
        out.push_str(&escape_soql_cow(self));
        out.push('\'');
        Ok(())
    }
}

impl ToSoql for String {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        self.as_str().write_soql(out)
    }
}

impl ToSoql for Cow<'_, str> {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        self.as_ref().write_soql(out)
    }
}

impl ToSoql for SalesforceId {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        self.as_str().write_soql(out)
    }
}

/// Values whose `Display` text is already a SOQL literal.
macro_rules! display_to_soql {
    ($($ty:ty),+) => {$(
        impl ToSoql for $ty {
            fn write_soql(&self, out: &mut String) -> Result<()> {
                write(out, format_args!("{self}"))
            }
        }
    )+};
}

display_to_soql!(
    bool,
    i8,
    i16,
    i32,
    i64,
    isize,
    u8,
    u16,
    u32,
    u64,
    usize,
    jiff::civil::Date
);

macro_rules! float_to_soql {
    ($($ty:ty),+) => {$(
        impl ToSoql for $ty {
            fn write_soql(&self, out: &mut String) -> Result<()> {
                if self.is_finite() {
                    write(out, format_args!("{self}"))
                } else {
                    Err(ForceError::InvalidInput(format!(
                        "SOQL has no literal for the number {self}"
                    )))
                }
            }
        }
    )+};
}

float_to_soql!(f32, f64);

impl ToSoql for jiff::Timestamp {
    fn write_soql(&self, out: &mut String) -> Result<()> {
        write(out, format_args!("{self:.3}"))
    }
}

fn write(out: &mut String, args: fmt::Arguments<'_>) -> Result<()> {
    out.write_fmt(args)
        .map_err(|e| ForceError::InvalidInput(format!("Formatting failed: {e}")))
}

fn write_items<T: ToSoql>(items: impl IntoIterator<Item = T>, out: &mut String) -> Result<()> {
    let mut separator = "(";
    for item in items {
        out.push_str(separator);
        item.write_soql(out)?;
        separator = ", ";
    }
    if separator == "(" {
        return Err(ForceError::InvalidInput(
            "SOQL has no empty list: skip the query, or leave out the IN condition".to_string(),
        ));
    }
    out.push(')');
    Ok(())
}

impl<L: SoqlList + ?Sized> SoqlList for &L {
    fn write_soql_list(&self, out: &mut String) -> Result<()> {
        (**self).write_soql_list(out)
    }
}

impl<T: ToSoql> SoqlList for [T] {
    fn write_soql_list(&self, out: &mut String) -> Result<()> {
        write_items(self, out)
    }
}

impl<T: ToSoql, const N: usize> SoqlList for [T; N] {
    fn write_soql_list(&self, out: &mut String) -> Result<()> {
        write_items(self, out)
    }
}

impl<T: ToSoql> SoqlList for Vec<T> {
    fn write_soql_list(&self, out: &mut String) -> Result<()> {
        write_items(self, out)
    }
}

impl<T: ToSoql> SoqlList for BTreeSet<T> {
    fn write_soql_list(&self, out: &mut String) -> Result<()> {
        write_items(self, out)
    }
}

impl<T: ToSoql, S> SoqlList for HashSet<T, S> {
    fn write_soql_list(&self, out: &mut String) -> Result<()> {
        write_items(self, out)
    }
}

/// One piece of a `soql!` template. Used only by the macro's output.
#[cfg(feature = "macros")]
pub enum Part<'a> {
    /// Template text.
    Text(&'a str),
    /// A placeholder for one value.
    Value(&'a dyn ToSoql),
    /// A placeholder for a list.
    List(&'a dyn SoqlList),
}

/// Joins `soql!` pieces. Used only by the macro's output.
#[cfg(feature = "macros")]
pub fn soql(capacity: usize, parts: &[Part<'_>]) -> Result<Soql> {
    let mut out = String::with_capacity(capacity);
    for part in parts {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::Value(value) => value.write_soql(&mut out)?,
            Part::List(list) => list.write_soql_list(&mut out)?,
        }
    }
    Ok(Soql(out))
}
