//! Creates records together with their child records, through the sObject Tree API.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use serde::Serialize;
use serde_json::{Map, Value};

use super::links::{Links, Wanted};
use super::outcome::may_have_run;
use super::{RowOutcome, SaveReport};
use crate::api::SObject;
use crate::api::composite::{
    CompositeHandler, MAX_TREE_DEPTH, MAX_TREE_RECORDS, MAX_TREE_TYPES, SObjectTree, TreeResponse,
};
use crate::api::rest::RestHandler;
use crate::api::sobject::{ChildField, WritableField, take_fields, to_object, writable};
use crate::auth::Authenticator;
use crate::error::{ApiError, Result};

/// See [`ForceClient::insert_nested`](crate::client::ForceClient::insert_nested).
pub async fn insert_nested<'r, T, A>(
    handler: CompositeHandler<A>,
    rest: &RestHandler<A>,
    records: &'r [T],
) -> Result<SaveReport<'r, T>>
where
    T: SObject + Serialize + Sync,
    A: Authenticator,
{
    const {
        assert!(
            T::CHILD_LEVELS < MAX_TREE_DEPTH,
            "Salesforce can create at most 5 levels of records at once"
        );
    }
    let level = Level::of::<T>();
    let mut outcomes = vec![RowOutcome::NotProcessed("not sent".to_string()); records.len()];
    let mut bodies = Vec::with_capacity(records.len());
    let mut wanted = Wanted::default();
    for record in records {
        let record = to_object(record, T::NAME)?;
        level.links(&record, &mut wanted);
        bodies.push(record);
    }
    let links = wanted.find(rest).await?;
    let mut ready = Vec::new();
    for (index, record) in bodies.into_iter().enumerate() {
        match Root::new(index, &level, &links, record) {
            Ok(root) => ready.push(root),
            Err(why) => outcomes[index] = RowOutcome::NotProcessed(why),
        }
    }

    let mut children = vec![Vec::new(); records.len()];
    let mut stopped: Option<String> = None;
    let mut queue: VecDeque<_> = requests(ready).into();
    while let Some(mut request) = queue.pop_front() {
        let result = match &stopped {
            Some(why) => Err(RowOutcome::NotProcessed(format!(
                "an earlier request did not complete: {why}"
            ))),
            None => send(&handler, T::NAME, &request).await,
        };
        match result {
            Ok(response) if response.has_errors => {
                let errors = refused(&request, &response);
                if errors.is_empty() {
                    let why = "Salesforce refused the request without naming a record";
                    stopped = Some(why.to_string());
                    for root in request {
                        outcomes[root.index] = RowOutcome::NotProcessed(why.to_string());
                    }
                    continue;
                }
                // Salesforce creates all of a request or nothing, so take the refused
                // records out and send the others again.
                request.retain(|root| !errors.contains_key(&root.index));
                if !request.is_empty() {
                    queue.push_front(request);
                }
                for (index, error) in errors {
                    outcomes[index] = RowOutcome::Failed(error);
                }
            }
            Ok(response) => {
                let mut ids: HashMap<_, _> = response
                    .results
                    .into_iter()
                    .filter_map(|result| Some((result.reference_id, result.id?.to_18())))
                    .collect();
                for root in request {
                    outcomes[root.index] = ids.remove(root.tree.reference_id()).map_or_else(
                        || RowOutcome::Unknown("Salesforce did not return its ID".into()),
                        RowOutcome::Created,
                    );
                    children[root.index] = root
                        .children
                        .into_iter()
                        .filter_map(|(reference, path)| Some((path, ids.remove(&reference)?)))
                        .collect();
                }
            }
            Err(outcome) => {
                if stopped.is_none() {
                    stopped = outcome.problem();
                }
                for root in request {
                    outcomes[root.index] = outcome.clone();
                }
            }
        }
    }
    Ok(SaveReport::new(records, outcomes).with_children(children))
}

async fn send<A: Authenticator>(
    handler: &CompositeHandler<A>,
    object: &str,
    roots: &[Root],
) -> std::result::Result<TreeResponse, RowOutcome> {
    handler
        .tree(object)
        .records(roots.iter().map(|root| root.tree.clone()))
        .execute()
        .await
        .map_err(|error| {
            if may_have_run(&error) {
                RowOutcome::Unknown(error.to_string())
            } else {
                RowOutcome::NotProcessed(error.to_string())
            }
        })
}

/// The first error of each root that has one, by the root's index. The message names
/// the child record it is about.
fn refused(roots: &[Root], response: &TreeResponse) -> BTreeMap<usize, ApiError> {
    let mut places = HashMap::new();
    for root in roots {
        places.insert(root.tree.reference_id(), (root.index, ""));
        for (reference, path) in &root.children {
            places.insert(reference, (root.index, path));
        }
    }
    let mut errors = BTreeMap::new();
    for (reference, error) in response.errors() {
        let Some((index, path)) = places.get(reference) else {
            continue;
        };
        errors.entry(*index).or_insert_with(|| {
            let mut error = error.clone();
            if !path.is_empty() {
                error.message = format!("{path}: {}", error.message);
            }
            error
        });
    }
    errors
}

/// Fills each request with as many roots as Salesforce takes.
fn requests(roots: Vec<Root>) -> Vec<Vec<Root>> {
    let mut requests: Vec<Vec<Root>> = Vec::new();
    let mut count = 0;
    let mut types = BTreeSet::new();
    for root in roots {
        let size = root.children.len() + 1;
        let together: BTreeSet<_> = types.union(&root.types).copied().collect();
        match requests.last_mut() {
            Some(request)
                if count + size <= MAX_TREE_RECORDS && together.len() <= MAX_TREE_TYPES =>
            {
                count += size;
                types = together;
                request.push(root);
            }
            _ => {
                count = size;
                types.clone_from(&root.types);
                requests.push(vec![root]);
            }
        }
    }
    requests
}

/// One level of a struct with child records.
struct Level {
    object: &'static str,
    fields: Vec<WritableField>,
    children: Vec<(ChildField, Self)>,
}

impl Level {
    fn of<T: SObject>() -> Self {
        let mut children = Vec::new();
        T::push_child_fields(&mut children);
        Self::new(T::NAME, writable::<T>(|_| true), children)
    }

    /// This ends, because `CHILD_LEVELS` does not compile for a struct that contains
    /// itself.
    fn new(object: &'static str, fields: Vec<WritableField>, children: Vec<ChildField>) -> Self {
        let children = children.into_iter().map(|child| {
            let (mut fields, mut children) = (Vec::new(), Vec::new());
            (child.writable)(&mut fields);
            (child.children)(&mut children);
            (child, Self::new(child.object, fields, children))
        });
        Self {
            object,
            fields,
            children: children.collect(),
        }
    }

    /// Collects the parents that `record` and everything below it name by external ID.
    fn links(&self, record: &Map<String, Value>, wanted: &mut Wanted) {
        wanted.add(self.object, &self.fields, record);
        for (field, below) in &self.children {
            let list = record.get(field.key).and_then(|list| list.get("records"));
            for child in list.and_then(Value::as_array).into_iter().flatten() {
                if let Value::Object(child) = child {
                    below.links(child, wanted);
                }
            }
        }
    }
}

/// A record with everything below it.
struct Root {
    /// The position in the input.
    index: usize,
    tree: SObjectTree,
    /// The reference ID and the path of each record below it.
    children: Vec<(String, String)>,
    types: BTreeSet<&'static str>,
}

impl Root {
    /// # Errors
    ///
    /// Returns why Salesforce cannot create the record in one request.
    fn new(
        index: usize,
        level: &Level,
        links: &Links,
        record: Map<String, Value>,
    ) -> std::result::Result<Self, String> {
        let tree = SObjectTree::new(level.object, format!("r{index}"));
        let mut root = Self {
            index,
            tree: tree.clone(),
            children: Vec::new(),
            types: BTreeSet::from([level.object]),
        };
        root.tree = root.fill(tree, level, links, record, "")?;
        let count = root.children.len() + 1;
        if count > MAX_TREE_RECORDS {
            return Err(format!(
                "the record and its children are {count} records; Salesforce creates at most \
                 {MAX_TREE_RECORDS} together"
            ));
        }
        if root.types.len() > MAX_TREE_TYPES {
            return Err(format!(
                "the record and its children are of {} types; Salesforce creates at most \
                 {MAX_TREE_TYPES} together",
                root.types.len()
            ));
        }
        Ok(root)
    }

    fn fill(
        &mut self,
        tree: SObjectTree,
        level: &Level,
        links: &Links,
        mut record: Map<String, Value>,
        path: &str,
    ) -> std::result::Result<SObjectTree, String> {
        let mut filled = tree;
        for field in level.fields.iter().filter(|field| field.link().is_some()) {
            let value = record.remove(field.key()).unwrap_or_default();
            if !value.is_null() {
                let parent = links.id(level.object, field, &value);
                let (name, id) = parent.map_err(|why| format!("{path}{why}"))?;
                filled = filled.field(name, id);
            }
        }
        for (name, value) in take_fields(&mut record, &level.fields) {
            filled = filled.field(name, value);
        }
        for (field, below) in &level.children {
            let relationship = field.relationship;
            let list = record.remove(field.key).unwrap_or_default();
            for (position, child) in child_records(list, relationship)?.into_iter().enumerate() {
                let Value::Object(child) = child else {
                    return Err(format!("`{relationship}` holds something not a record"));
                };
                let path = format!("{path}{relationship}[{position}]");
                let reference = format!("r{}n{}", self.index, self.children.len());
                self.children.push((reference.clone(), path.clone()));
                self.types.insert(below.object);
                let tree = SObjectTree::new(below.object, reference);
                let tree = self.fill(tree, below, links, child, &format!("{path}."))?;
                filled = filled.child(relationship, tree);
            }
        }
        Ok(filled)
    }
}

/// The records in a serialized [`QueryResult`](crate::types::QueryResult).
fn child_records(list: Value, relationship: &str) -> std::result::Result<Vec<Value>, String> {
    match list {
        Value::Null => Ok(Vec::new()),
        Value::Object(mut page) => {
            if page.get("done") == Some(&Value::Bool(false)) {
                return Err(format!(
                    "`{relationship}` is one page of a larger result; load the rest first"
                ));
            }
            match page.remove("records") {
                Some(Value::Array(records)) => Ok(records),
                _ => Err(format!("`{relationship}` has no list of records")),
            }
        }
        _ => Err(format!("`{relationship}` is not a query result")),
    }
}
