//! Reads the object's describe and the current values of its records.

use std::collections::{HashMap, HashSet};

use futures::future::try_join_all;

use super::decide::key_form;
use crate::api::bulk::poll::wait_until_complete;
use crate::api::bulk::{BulkHandler, BulkPollPolicy, BulkQueryRequest};
use crate::api::escape_soql;
use crate::auth::Authenticator;
use crate::error::{ForceError, HttpError, Result};
use crate::types::SalesforceId;
use crate::types::describe::{FieldDescribe, SObjectDescribe};

/// SOQL takes 100,000 characters. This leaves room for the rest of the query.
const MAX_KEY_LIST: usize = 80_000;

/// How many query jobs run at the same time.
const PARALLEL_JOBS: usize = 4;

/// A record as the org has it now.
#[derive(Debug, Clone)]
pub(super) struct Record {
    pub(super) id: SalesforceId,
    /// Fields that are not blank.
    pub(super) values: HashMap<String, String>,
}

/// Records by their key, in the form that [`key_form`] gives.
pub(super) type Current = HashMap<String, Vec<Record>>;

pub(super) async fn describe<A: Authenticator>(
    handler: &BulkHandler<A>,
    object: &str,
) -> Result<SObjectDescribe> {
    let url = handler
        .inner
        .resolve_url(&format!("sobjects/{object}/describe"))
        .await?;
    let request = handler.inner.get(&url).build().map_err(HttpError::from)?;
    handler
        .inner
        .send_request_and_decode(request, "Describe failed")
        .await
}

/// Reads `columns` of every record whose `key` is in `keys`.
pub(super) async fn read<A: Authenticator>(
    handler: &BulkHandler<A>,
    object: &str,
    key: &FieldDescribe,
    keys: impl Iterator<Item = &str>,
    columns: &[&FieldDescribe],
    policy: BulkPollPolicy,
) -> Result<Current> {
    let mut select = vec!["Id"];
    if key.name != "Id" {
        select.push(&key.name);
    }
    select.extend(columns.iter().map(|field| field.name.as_str()));
    let queries: Vec<String> = key_lists(key, keys)
        .into_iter()
        .map(|list| {
            format!(
                "SELECT {} FROM {object} WHERE {} IN ({list})",
                select.join(", "),
                key.name
            )
        })
        .collect();

    let mut current = Current::new();
    for group in queries.chunks(PARALLEL_JOBS) {
        let jobs = group.iter().map(|soql| run(handler, soql, policy));
        for mut row in try_join_all(jobs).await?.into_iter().flatten() {
            row.retain(|_, cell| !cell.is_empty());
            let id = row.get("Id").cloned().unwrap_or_default();
            let form = row.get(&key.name).and_then(|cell| key_form(key, cell));
            let Some(form) = form else {
                return Err(ForceError::InvalidInput(format!(
                    "Salesforce returned a {object} without a usable `{}`",
                    key.name
                )));
            };
            current.entry(form).or_default().push(Record {
                id: SalesforceId::new(id)?.to_18(),
                values: row,
            });
        }
    }
    Ok(current)
}

async fn run<A: Authenticator>(
    handler: &BulkHandler<A>,
    soql: &str,
    policy: BulkPollPolicy,
) -> Result<Vec<HashMap<String, String>>> {
    let job = handler.start_query_job(BulkQueryRequest::new(soql)).await?;
    wait_until_complete(policy, || handler.get_query_job(&job.id)).await?;
    let mut stream = handler
        .query_results::<HashMap<String, String>>(&job.id)
        .await?;
    let mut rows = Vec::new();
    while let Some(row) = stream.next().await? {
        rows.push(row);
    }
    Ok(rows)
}

/// The keys as SOQL literals, in lists short enough for one query each.
fn key_lists<'k>(key: &FieldDescribe, keys: impl Iterator<Item = &'k str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut lists: Vec<String> = Vec::new();
    for text in keys.filter(|key| seen.insert(*key)) {
        let literal = if super::cell::is_number(&key.type_) {
            text.to_string()
        } else {
            format!("'{}'", escape_soql(text))
        };
        match lists.last_mut() {
            Some(list) if list.len() + literal.len() < MAX_KEY_LIST => {
                list.push(',');
                list.push_str(&literal);
            }
            _ => lists.push(literal),
        }
    }
    lists
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::mock_describe::MockFieldDescribeBuilder;
    use crate::types::describe::FieldType;

    #[test]
    fn key_lists_are_escaped_unique_and_split() {
        let text = MockFieldDescribeBuilder::new("Key__c", FieldType::String).build();
        let list = key_lists(&text, ["o'brien", "b", "b"].into_iter());
        assert_eq!(list, [r"'o\'brien','b'"]);

        let number = MockFieldDescribeBuilder::new("Key__c", FieldType::Double).build();
        assert_eq!(key_lists(&number, ["1", "2.5"].into_iter()), ["1,2.5"]);

        let keys: Vec<String> = (0..10_000).map(|n| format!("KEY-{n:06}")).collect();
        let lists = key_lists(&text, keys.iter().map(String::as_str));
        assert_eq!(lists.len(), 2);
        assert!(lists.iter().all(|list| list.len() <= MAX_KEY_LIST));
        let count: usize = lists.iter().map(|list| list.split(',').count()).sum();
        assert_eq!(count, keys.len());
        assert_eq!(key_lists(&text, std::iter::empty()), [""; 0]);
    }
}
