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
