//! Salesforce API handlers.
//!
//! This module provides access to various Salesforce APIs through feature-gated
//! submodules.

#[cfg(feature = "rest")]
pub mod rest;

#[cfg(feature = "files")]
pub mod files;

#[cfg(feature = "bulk")]
pub mod bulk;

#[cfg(feature = "composite")]
pub mod composite;

#[cfg(feature = "rest")]
pub mod check;

#[cfg(any(feature = "bulk", feature = "composite"))]
pub mod save;

#[cfg(feature = "tooling")]
pub mod tooling;

#[cfg(feature = "ui")]
pub mod ui;

#[cfg(feature = "graphql")]
pub mod graphql;

#[cfg(feature = "data_cloud")]
pub mod data_cloud;

#[cfg(feature = "apex_rest")]
pub mod apex_rest;

#[cfg(feature = "cpq")]
pub mod cpq;

#[cfg(feature = "consent")]
pub mod consent;

#[cfg(feature = "models")]
pub mod models;

#[cfg(feature = "agent_api")]
pub mod agent_api;

#[cfg(feature = "account_engagement")]
pub mod account_engagement;

#[cfg(feature = "analytics")]
pub mod analytics;

#[cfg(feature = "soap")]
pub mod soap;

#[cfg(feature = "invocable_actions")]
pub mod actions;
#[cfg(feature = "agent_testing")]
pub mod agent_testing;
#[cfg(feature = "api_catalog")]
pub mod api_catalog;
#[cfg(feature = "prompt_templates")]
pub mod prompt_templates;
#[cfg(feature = "streaming")]
pub mod streaming;

#[cfg(feature = "metadata")]
pub mod metadata;

#[cfg(any(feature = "bulk", feature = "composite"))]
pub(crate) mod decimal;
pub(crate) mod query_stream;
pub(crate) mod rest_operation;
pub(crate) mod sobject;
pub(crate) mod soql;
pub(crate) mod soql_bind;

pub use rest_operation::RestOperation;
pub use sobject::{ChildField, ChildRecords, FieldShape, SObject, ValueKind, WritableField};
pub use soql::{
    ComparisonOperator, FormulaLiteral, FormulaOperator, SoqlQueryBuilder, escape_soql,
};
pub use soql_bind::{Soql, SoqlList, ToSoql};

pub(crate) mod builder_unwrap;
pub(crate) mod path_utils;

#[cfg(any(feature = "composite", feature = "composite_graph"))]
pub(crate) mod url_encoded_writer;
