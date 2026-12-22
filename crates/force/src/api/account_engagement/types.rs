//! Shared types for the Account Engagement (Pardot) API v5.
#![allow(clippy::doc_markdown)]

use serde::{Deserialize, Serialize};
use std::fmt;

/// A numeric Account Engagement object ID.
///
/// Account Engagement objects have integer IDs, not Salesforce record IDs, so
/// this type keeps the two apart.
///
/// # Examples
///
/// ```
/// use force::api::account_engagement::AccountEngagementId;
///
/// let id = AccountEngagementId::new(42);
/// assert_eq!(id, 42.into());
/// assert_eq!(id.to_string(), "42");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AccountEngagementId(i64);

impl AccountEngagementId {
    /// Wraps an Account Engagement ID.
    #[must_use]
    pub const fn new(id: i64) -> Self {
        Self(id)
    }

    /// The ID as an integer.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl From<i64> for AccountEngagementId {
    fn from(id: i64) -> Self {
        Self(id)
    }
}

impl fmt::Display for AccountEngagementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Paginated collection envelope returned by v5 query endpoints.
///
/// v5 list responses have the shape:
/// ```json
/// { "values": [ … ], "nextPageToken": "…", "nextPageUrl": "…" }
/// ```
///
/// `next_page_token` encapsulates the original filters, `limit`, and `orderBy`.
/// On the follow-up request pass ONLY `fields` + `nextPageToken`. Both
/// `next_page_token` and `next_page_url` are absent on the final page.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryResponse<T> {
    /// The page of records.
    #[serde(default = "Vec::new")]
    pub values: Vec<T>,
    /// Cursor for the next page, or `None` on the last page.
    pub next_page_token: Option<String>,
    /// Convenience URL for the next page (token already appended), or `None`.
    pub next_page_url: Option<String>,
}
