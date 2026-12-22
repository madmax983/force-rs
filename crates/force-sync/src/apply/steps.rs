//! Apply steps shared by the explicit runtime and the durable runtime.
//!
//! An apply task runs in three phases:
//!
//! 1. **Prepare** reads the journal row and the sync link, runs the planner,
//!    and returns an [`ApplyPlan`]. Its only write is a claim on the parents
//!    that a Composite Graph plan upserts, which finalize releases.
//! 2. **Execute** performs the one Salesforce call that a
//!    [`ApplyPlan::Remote`] plan names, and returns a [`RemoteOutcome`].
//! 3. **Finalize** writes the sync link and acknowledges, retries, or fails
//!    the task.
//!
//! The explicit runtime runs the three phases in one call. The durable
//! runtime runs each phase as a separate workflow activity, so a crash after
//! the Salesforce call does not repeat the call on recovery. Both types are
//! serializable for that reason.

use crate::identity::JournalId;
use std::collections::BTreeMap;

use force::api::composite::{Graph, GraphResult, GraphSubResponse};
use force::types::SalesforceId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    config::ObjectSync,
    error::ForceSyncError,
    model::{ChangeEnvelope, ChangeOperation, SourceSystem},
    plan::{ApplyLane, PlanDecision},
    store::pg::SyncLink,
};

/// Failure reason when an apply task has no journal row.
pub(crate) const MISSING_JOURNAL_ROW: &str = "missing apply task journal row";

/// Defer reason when another task's graph apply holds the record.
pub(crate) const CLAIMED_BY_GRAPH: &str = "record is claimed by a Composite Graph apply";

/// Defer reason when an apply task of a graph parent is leased.
pub(crate) const PARENT_APPLY_IN_FLIGHT: &str = "a parent's own apply is in flight";

/// Failure reason when a delete has no known Salesforce ID.
pub(crate) const MISSING_DELETE_ID: &str = "missing Salesforce ID for delete";

/// The decision that the prepare phase records for one apply task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ApplyPlan {
    /// The task cannot be applied. Fail it with this reason.
    Fail {
        /// The reason stored in `sync_task.last_error`.
        reason: String,
    },
    /// The planner found conflicts. Record them and fail the task.
    Conflict {
        /// The conflicting field names.
        fields: Vec<String>,
    },
    /// No write is required. Acknowledge the task.
    Noop,
    /// Another task's Composite Graph apply holds the record, or one of the
    /// task's own graph parents is being applied. Retry the task later.
    Defer {
        /// The reason stored in `sync_task.last_error`.
        reason: String,
    },
    /// The change came from Salesforce. Project the link locally.
    ProjectLocal {
        /// The merged record state to store, or `None` for a delete.
        ///
        /// A plan recorded before this field existed reads as `None`.
        #[serde(default)]
        payload: Option<Value>,
    },
    /// Write the change to Salesforce.
    Remote(RemoteCall),
}

/// What prepare learned about one parent that a Postgres change references.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParentLink {
    /// The parent's sync link holds this Salesforce ID.
    Linked(String),
    /// The parent has no Salesforce ID yet but has a Postgres change. Write
    /// it in the same Composite Graph request as the child.
    Pending(GraphParent),
    /// The parent cannot be resolved. Fail the child with this reason.
    Unresolved(String),
}

/// Parent resolutions, keyed by child field and parent external ID.
pub(crate) type ParentLinks = BTreeMap<(String, String), ParentLink>;

/// One record upserted by external ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GraphNode {
    /// The Salesforce object name.
    pub(crate) object_name: String,
    /// The external ID field on the object.
    pub(crate) external_id_field: String,
    /// The external ID value.
    pub(crate) external_id: String,
    /// The merged payload, which becomes the stored record state.
    pub(crate) payload: Value,
    /// Parent reference fields to overwrite with Salesforce IDs on the wire.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) references: BTreeMap<String, String>,
}

/// A parent written in the same graph as its child.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GraphParent {
    /// The parent record.
    pub(crate) node: GraphNode,
    /// The child fields that reference this parent.
    pub(crate) fields: Vec<String>,
    /// The stored cursor of the parent's journal row.
    pub(crate) source_cursor: String,
    /// The hash of the parent's journal payload.
    pub(crate) payload_hash: Vec<u8>,
    /// Every Postgres journal row the graph folds into this parent's payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) folded_journal_ids: Vec<JournalId>,
}

/// The one Salesforce call that a remote plan makes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub(crate) enum RemoteCall {
    /// Upsert one record through the REST external-ID endpoint.
    RestUpsert {
        /// The Salesforce object name.
        object_name: String,
        /// The external ID field on the object.
        external_id_field: String,
        /// The external ID value.
        external_id: String,
        /// The merged payload to write.
        payload: Value,
        /// Parent reference fields to overwrite with Salesforce IDs on the wire.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        references: BTreeMap<String, String>,
    },
    /// Upsert one record through Bulk API 2.0.
    BulkUpsert {
        /// The Salesforce object name.
        object_name: String,
        /// The external ID field on the object.
        external_id_field: String,
        /// The merged payload to write.
        payload: Value,
        /// The Salesforce ID that the sync link already holds.
        salesforce_id: String,
        /// Parent reference fields to overwrite with Salesforce IDs on the wire.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        references: BTreeMap<String, String>,
    },
    /// Upsert a record and the parents it references, which have no
    /// Salesforce ID yet, in one Composite Graph request.
    ///
    /// The graph is atomic: Salesforce writes every node or none.
    GraphUpsert {
        /// The parents, written first.
        parents: Vec<GraphParent>,
        /// The record of the apply task.
        child: GraphNode,
    },
    /// Delete one record by its Salesforce ID.
    Delete {
        /// The Salesforce object name.
        object_name: String,
        /// The Salesforce ID to delete.
        salesforce_id: String,
    },
}

impl RemoteCall {
    /// The merged record state that an upsert writes.
    pub(crate) const fn payload(&self) -> Option<&Value> {
        match self {
            Self::RestUpsert { payload, .. } | Self::BulkUpsert { payload, .. } => Some(payload),
            Self::GraphUpsert { child, .. } => Some(&child.payload),
            Self::Delete { .. } => None,
        }
    }

    /// Whether the call removes the record.
    pub(crate) const fn is_delete(&self) -> bool {
        matches!(self, Self::Delete { .. })
    }

    /// The Salesforce ID that the call names before it runs, if any.
    pub(crate) fn known_salesforce_id(&self) -> Option<&str> {
        match self {
            Self::RestUpsert { .. } | Self::GraphUpsert { .. } => None,
            Self::BulkUpsert { salesforce_id, .. } | Self::Delete { salesforce_id, .. } => {
                Some(salesforce_id)
            }
        }
    }
}

/// The result of one Salesforce call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum RemoteOutcome {
    /// Salesforce accepted the write.
    Applied {
        /// The Salesforce ID that the call returned, if any.
        salesforce_id: Option<String>,
        /// For a graph, the Salesforce ID of each parent, in call order.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        parent_salesforce_ids: Vec<Option<String>>,
    },
    /// Salesforce rejected the write. A retry cannot succeed.
    Rejected {
        /// The error message stored on the task.
        message: String,
    },
    /// The call failed with a transient error. A retry can succeed.
    Retry {
        /// The error message stored on the task.
        message: String,
    },
}

/// What the finalize phase settles: a local plan, or a remote call and its
/// outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "settled", rename_all = "snake_case")]
pub(crate) enum ApplyResolution {
    /// A plan that makes no Salesforce call.
    Local {
        /// The plan. It is never [`ApplyPlan::Remote`].
        plan: ApplyPlan,
    },
    /// A Salesforce call and its outcome.
    Remote {
        /// The call that ran.
        call: RemoteCall,
        /// The outcome of the call.
        outcome: RemoteOutcome,
    },
}

/// Turns a planner decision into the plan for one apply task.
///
/// This function is pure. It reads only its arguments.
///
/// # Errors
///
/// Returns [`ForceSyncError::MissingConfiguration`] when a Salesforce write
/// needs an external ID field that the object does not configure. Returns
/// [`ForceSyncError::InvalidStoredValue`] when a delete names a stored
/// Salesforce ID that is not valid.
///
/// A Postgres upsert whose payload references a parent (see
/// [`ObjectSync::parent`]) needs that parent in `parents`. A linked parent's
/// Salesforce ID goes on the wire. A pending parent turns the write into a
/// [`RemoteCall::GraphUpsert`], whatever lane the planner chose.
pub(crate) fn plan_apply(
    decision: PlanDecision,
    envelope: &ChangeEnvelope,
    existing_link: Option<&SyncLink>,
    object: &ObjectSync,
    parents: &ParentLinks,
) -> Result<ApplyPlan, ForceSyncError> {
    match decision.lane {
        ApplyLane::Conflict => {
            return Ok(ApplyPlan::Conflict {
                fields: decision.conflicts,
            });
        }
        ApplyLane::Noop => return Ok(ApplyPlan::Noop),
        ApplyLane::Rest | ApplyLane::Bulk | ApplyLane::CompositeGraph => {}
    }

    if envelope.source() == SourceSystem::Salesforce {
        let payload = match envelope.operation() {
            ChangeOperation::Upsert => decision.payload,
            ChangeOperation::Delete => None,
        };
        return Ok(ApplyPlan::ProjectLocal { payload });
    }

    let object_name = envelope.sync_key().object_name().to_owned();
    if envelope.operation() == ChangeOperation::Delete {
        let Some(salesforce_id) = existing_link.and_then(|link| link.salesforce_id.as_deref())
        else {
            return Ok(ApplyPlan::Fail {
                reason: MISSING_DELETE_ID.to_owned(),
            });
        };
        let salesforce_id = parse_salesforce_id("salesforce_id", salesforce_id)?;
        return Ok(ApplyPlan::Remote(RemoteCall::Delete {
            object_name,
            salesforce_id: salesforce_id.as_str().to_owned(),
        }));
    }

    let external_id_field = object
        .external_id_field()
        .ok_or(ForceSyncError::MissingConfiguration {
            field: "external_id_field",
        })?
        .to_owned();
    let payload = decision
        .payload
        .unwrap_or_else(|| envelope.payload().clone());

    let (references, graph_parents) = match resolve_references(&payload, object, parents) {
        Ok(resolved) => resolved,
        Err(reason) => return Ok(ApplyPlan::Fail { reason }),
    };
    if !graph_parents.is_empty() {
        return Ok(ApplyPlan::Remote(RemoteCall::GraphUpsert {
            parents: graph_parents,
            child: GraphNode {
                object_name,
                external_id_field,
                external_id: envelope.sync_key().external_id().to_owned(),
                payload,
                references,
            },
        }));
    }

    // The bulk lane needs a valid Salesforce ID to project the link, because
    // a bulk job returns no per-record ID. Without one, the REST lane runs.
    let bulk_salesforce_id = (decision.lane == ApplyLane::Bulk)
        .then(|| existing_link.and_then(|link| link.salesforce_id.as_deref()))
        .flatten()
        .and_then(|id| SalesforceId::new(id.to_owned()).ok());

    Ok(ApplyPlan::Remote(match bulk_salesforce_id {
        Some(salesforce_id) => RemoteCall::BulkUpsert {
            object_name,
            external_id_field,
            payload,
            salesforce_id: salesforce_id.as_str().to_owned(),
            references,
        },
        None => RemoteCall::RestUpsert {
            object_name,
            external_id_field,
            external_id: envelope.sync_key().external_id().to_owned(),
            payload,
            references,
        },
    }))
}

/// Splits the parents that `payload` references into linked Salesforce IDs
/// and parents to write in the same graph. Returns the failure reason when
/// a reference cannot be resolved.
fn resolve_references(
    payload: &Value,
    object: &ObjectSync,
    parents: &ParentLinks,
) -> Result<(BTreeMap<String, String>, Vec<GraphParent>), String> {
    let mut references = BTreeMap::new();
    let mut graph_parents: Vec<GraphParent> = Vec::new();
    for reference in object.parents() {
        let field = reference.field();
        let external_id = match payload.get(field) {
            None | Some(Value::Null) => continue,
            Some(Value::String(external_id)) => external_id,
            Some(_) => {
                return Err(format!(
                    "parent reference {field} must hold the {} external ID as a string",
                    reference.parent_object()
                ));
            }
        };
        match parents.get(&(field.to_owned(), external_id.clone())) {
            Some(ParentLink::Linked(salesforce_id)) => {
                references.insert(field.to_owned(), salesforce_id.clone());
            }
            Some(ParentLink::Pending(parent)) => {
                if let Some(same) = graph_parents.iter_mut().find(|known| {
                    known.node.object_name == parent.node.object_name
                        && known.node.external_id == parent.node.external_id
                }) {
                    same.fields.push(field.to_owned());
                } else {
                    let mut parent = parent.clone();
                    parent.fields = vec![field.to_owned()];
                    graph_parents.push(parent);
                }
            }
            Some(ParentLink::Unresolved(reason)) => return Err(reason.clone()),
            None => {
                return Err(format!(
                    "parent {} {external_id} referenced by {field} was not resolved",
                    reference.parent_object()
                ));
            }
        }
    }
    Ok((references, graph_parents))
}

/// The payload to send: `payload` with each reference field set to its
/// Salesforce ID.
pub(crate) fn wire_payload(payload: &Value, references: &BTreeMap<String, String>) -> Value {
    let mut wire = payload.clone();
    if let Value::Object(fields) = &mut wire {
        for (field, salesforce_id) in references {
            fields.insert(field.clone(), Value::String(salesforce_id.clone()));
        }
    }
    wire
}

/// The graph ID of a [`RemoteCall::GraphUpsert`] request.
pub(crate) const GRAPH_ID: &str = "force_sync";

/// The reference ID of the child node.
const CHILD_REFERENCE: &str = "child";

fn parent_reference(index: usize) -> String {
    format!("parent{index}")
}

/// Builds the Composite Graph of a [`RemoteCall::GraphUpsert`]: each parent
/// upsert, then the child upsert with its parent fields set to
/// `@{parentN.id}`.
///
/// # Errors
///
/// Returns the `force` validation error of a node, such as an invalid
/// object or field name.
pub(crate) fn build_graph(
    parents: &[GraphParent],
    child: &GraphNode,
) -> Result<Graph, force::error::ForceError> {
    let mut graph = Graph::new(GRAPH_ID);
    let mut child_payload = wire_payload(&child.payload, &child.references);
    for (index, parent) in parents.iter().enumerate() {
        let reference = parent_reference(index);
        graph = graph.upsert(
            &parent.node.object_name,
            &parent.node.external_id_field,
            &parent.node.external_id,
            wire_payload(&parent.node.payload, &parent.node.references),
            &reference,
        )?;
        if let Value::Object(fields) = &mut child_payload {
            for field in &parent.fields {
                fields.insert(field.clone(), Value::String(format!("@{{{reference}.id}}")));
            }
        }
    }
    graph.upsert(
        &child.object_name,
        &child.external_id_field,
        &child.external_id,
        child_payload,
        CHILD_REFERENCE,
    )
}

/// Error codes that a later retry of the same graph can get past.
const RETRYABLE_NODE_ERRORS: &[&str] = &[
    "UNABLE_TO_LOCK_ROW",
    "REQUEST_LIMIT_EXCEEDED",
    "SERVER_UNAVAILABLE",
];

/// The error code that Salesforce gives each node rolled back because
/// another node failed.
const PROCESSING_HALTED: &str = "PROCESSING_HALTED";

/// Reads the outcome of a [`RemoteCall::GraphUpsert`] from its graph result.
///
/// A failed graph wrote nothing. The outcome names each node that failed,
/// as `Object external-id: CODE: message`, and skips the nodes that were
/// only rolled back. It is a retry when every failure is transient.
pub(crate) fn graph_outcome(
    result: &GraphResult,
    parents: &[GraphParent],
    child: &GraphNode,
) -> RemoteOutcome {
    let responses = result
        .graph_response
        .as_ref()
        .map_or(&result.composite_response, |error| {
            &error.composite_response
        });
    let node = |reference: &str| responses.iter().find(|r| r.reference_id == reference);

    if result.is_successful {
        let id_of = |reference: &str| {
            node(reference)
                .and_then(|response| response.body.as_ref()?.get("id")?.as_str())
                .map(str::to_owned)
        };
        return RemoteOutcome::Applied {
            salesforce_id: id_of(CHILD_REFERENCE),
            parent_salesforce_ids: (0..parents.len())
                .map(|index| id_of(&parent_reference(index)))
                .collect(),
        };
    }

    let mut failures = Vec::new();
    let mut retryable = true;
    for response in responses
        .iter()
        .filter(|response| response.http_status_code >= 400)
    {
        let errors = node_errors(response);
        if !errors.is_empty() && errors.iter().all(|(code, _)| code == PROCESSING_HALTED) {
            continue;
        }
        let label = node_label(&response.reference_id, parents, child);
        let status = response.http_status_code;
        retryable &= status == 429
            || status >= 500
            || (!errors.is_empty()
                && errors
                    .iter()
                    .all(|(code, _)| RETRYABLE_NODE_ERRORS.contains(&code.as_str())));
        let detail = if errors.is_empty() {
            format!("HTTP {status}")
        } else {
            errors
                .iter()
                .map(|(code, message)| format!("{code}: {message}"))
                .collect::<Vec<_>>()
                .join("; ")
        };
        failures.push(format!("{label}: {detail}"));
    }

    if failures.is_empty() {
        return RemoteOutcome::Rejected {
            message: format!(
                "Composite Graph {} failed without a node error",
                result.graph_id
            ),
        };
    }
    let message = format!("Composite Graph rolled back: {}", failures.join("; "));
    if retryable {
        RemoteOutcome::Retry { message }
    } else {
        RemoteOutcome::Rejected { message }
    }
}

fn node_label(reference: &str, parents: &[GraphParent], child: &GraphNode) -> String {
    let parent = reference
        .strip_prefix("parent")
        .and_then(|index| index.parse::<usize>().ok())
        .and_then(|index| parents.get(index));
    match (reference, parent) {
        (CHILD_REFERENCE, _) => format!("{} {}", child.object_name, child.external_id),
        (_, Some(parent)) => format!(
            "parent {} {}",
            parent.node.object_name, parent.node.external_id
        ),
        _ => reference.to_owned(),
    }
}

fn node_errors(response: &GraphSubResponse) -> Vec<(String, String)> {
    let Some(Value::Array(errors)) = &response.body else {
        return Vec::new();
    };
    errors
        .iter()
        .map(|error| {
            let text = |key: &str| {
                error
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            (text("errorCode"), text("message"))
        })
        .collect()
}

/// Parses a stored Salesforce ID, naming `field` in the error.
pub(crate) fn parse_salesforce_id(
    field: &'static str,
    value: &str,
) -> Result<SalesforceId, ForceSyncError> {
    SalesforceId::new(value.to_owned()).map_err(|error| ForceSyncError::InvalidStoredValue {
        field,
        value: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::json;

    use super::*;
    use crate::identity::SyncKey;

    const SF_ID: &str = "001000000000001AAA";

    fn envelope(source: SourceSystem, operation: ChangeOperation) -> ChangeEnvelope {
        ChangeEnvelope::new(
            SyncKey::new("tenant", "Account", "ext-1")
                .unwrap_or_else(|error| panic!("unexpected sync key error: {error}")),
            source,
            operation,
            Timestamp::now(),
            json!({"Name": "Acme"}),
        )
    }

    fn decision(lane: ApplyLane) -> PlanDecision {
        PlanDecision {
            lane,
            payload: Some(json!({"Name": "Merged"})),
            conflicts: Vec::new(),
        }
    }

    fn link(salesforce_id: Option<&str>) -> SyncLink {
        SyncLink {
            tenant: "tenant".to_owned(),
            object_name: "Account".to_owned(),
            external_id: "ext-1".to_owned(),
            salesforce_id: salesforce_id.map(str::to_owned),
            postgres_id: None,
            last_source: None,
            last_source_cursor: None,
            last_payload_hash: None,
            tombstone: false,
        }
    }

    fn object() -> ObjectSync {
        ObjectSync::new("Account").external_id("ExternalId__c")
    }

    fn plan(
        lane: ApplyLane,
        source: SourceSystem,
        operation: ChangeOperation,
        existing: Option<&SyncLink>,
    ) -> ApplyPlan {
        plan_apply(
            decision(lane),
            &envelope(source, operation),
            existing,
            &object(),
            &ParentLinks::new(),
        )
        .unwrap_or_else(|error| panic!("unexpected plan error: {error}"))
    }

    #[test]
    fn conflict_lane_carries_the_conflicting_fields() {
        let decision = PlanDecision {
            lane: ApplyLane::Conflict,
            payload: None,
            conflicts: vec!["Name".to_owned(), "Phone".to_owned()],
        };
        let plan = plan_apply(
            decision,
            &envelope(SourceSystem::Postgres, ChangeOperation::Upsert),
            None,
            &object(),
            &ParentLinks::new(),
        )
        .unwrap_or_else(|error| panic!("unexpected plan error: {error}"));
        assert_eq!(
            plan,
            ApplyPlan::Conflict {
                fields: vec!["Name".to_owned(), "Phone".to_owned()]
            }
        );
    }

    #[test]
    fn noop_lane_is_noop_for_either_source() {
        for source in [SourceSystem::Postgres, SourceSystem::Salesforce] {
            assert_eq!(
                plan(ApplyLane::Noop, source, ChangeOperation::Upsert, None),
                ApplyPlan::Noop
            );
        }
    }

    #[test]
    fn composite_graph_lane_without_pending_parents_writes_through_rest() {
        assert!(matches!(
            plan(
                ApplyLane::CompositeGraph,
                SourceSystem::Postgres,
                ChangeOperation::Upsert,
                None
            ),
            ApplyPlan::Remote(RemoteCall::RestUpsert { .. })
        ));
    }

    const OPP_ID: &str = "006000000000001AAA";

    fn line_item() -> ObjectSync {
        ObjectSync::new("OpportunityLineItem")
            .external_id("ExternalId__c")
            .parent("OpportunityId", "Opportunity")
            .parent("Primary__c", "Opportunity")
    }

    fn line_item_envelope(payload: Value) -> ChangeEnvelope {
        ChangeEnvelope::new(
            SyncKey::new("tenant", "OpportunityLineItem", "oli-1")
                .unwrap_or_else(|error| panic!("unexpected sync key error: {error}")),
            SourceSystem::Postgres,
            ChangeOperation::Upsert,
            Timestamp::now(),
            payload,
        )
    }

    fn pending_opportunity() -> GraphParent {
        GraphParent {
            node: GraphNode {
                object_name: "Opportunity".to_owned(),
                external_id_field: "ExternalId__c".to_owned(),
                external_id: "opp-1".to_owned(),
                payload: json!({"Name": "Deal", "AccountId": "acct-1"}),
                references: BTreeMap::from([("AccountId".to_owned(), SF_ID.to_owned())]),
            },
            fields: Vec::new(),
            folded_journal_ids: Vec::new(),
            source_cursor: "postgres-lsn:1".to_owned(),
            payload_hash: vec![7; 32],
        }
    }

    fn plan_line_item(lane: ApplyLane, payload: Value, parents: &ParentLinks) -> ApplyPlan {
        plan_apply(
            PlanDecision {
                lane,
                payload: Some(payload.clone()),
                conflicts: Vec::new(),
            },
            &line_item_envelope(payload),
            Some(&link(Some("00k000000000001AAA"))),
            &line_item(),
            parents,
        )
        .unwrap_or_else(|error| panic!("unexpected plan error: {error}"))
    }

    fn parent_links(link: ParentLink) -> ParentLinks {
        ParentLinks::from([(("OpportunityId".to_owned(), "opp-1".to_owned()), link)])
    }

    #[test]
    fn a_linked_parent_goes_on_the_wire_as_its_salesforce_id() {
        let payload = json!({"Quantity": 2, "OpportunityId": "opp-1"});
        let parents = parent_links(ParentLink::Linked(OPP_ID.to_owned()));

        let ApplyPlan::Remote(RemoteCall::RestUpsert {
            payload: planned,
            references,
            ..
        }) = plan_line_item(ApplyLane::Rest, payload.clone(), &parents)
        else {
            panic!("expected a REST upsert");
        };
        assert_eq!(planned, payload, "the stored state keeps the external ID");
        assert_eq!(
            references,
            BTreeMap::from([("OpportunityId".to_owned(), OPP_ID.to_owned())])
        );
        assert_eq!(
            wire_payload(&planned, &references),
            json!({"Quantity": 2, "OpportunityId": OPP_ID})
        );

        let ApplyPlan::Remote(RemoteCall::BulkUpsert { references, .. }) =
            plan_line_item(ApplyLane::Bulk, payload, &parents)
        else {
            panic!("expected a bulk upsert");
        };
        assert_eq!(references.len(), 1);
    }

    #[test]
    fn a_pending_parent_turns_any_write_lane_into_one_graph() {
        let payload = json!({"Quantity": 2, "OpportunityId": "opp-1", "Primary__c": "opp-1"});
        let mut parents = parent_links(ParentLink::Pending(pending_opportunity()));
        parents.insert(
            ("Primary__c".to_owned(), "opp-1".to_owned()),
            ParentLink::Pending(pending_opportunity()),
        );

        for lane in [ApplyLane::Rest, ApplyLane::Bulk, ApplyLane::CompositeGraph] {
            let ApplyPlan::Remote(RemoteCall::GraphUpsert {
                parents: graph_parents,
                child,
            }) = plan_line_item(lane, payload.clone(), &parents)
            else {
                panic!("expected a graph upsert on {lane:?}");
            };
            assert_eq!(graph_parents.len(), 1, "one node per parent record");
            assert_eq!(graph_parents[0].fields, ["OpportunityId", "Primary__c"]);
            assert_eq!(child.object_name, "OpportunityLineItem");
            assert_eq!(child.external_id, "oli-1");
            assert_eq!(child.payload, payload);
            assert!(child.references.is_empty());
        }
    }

    #[test]
    fn an_unresolvable_parent_fails_the_child_with_the_reason() {
        let payload = json!({"OpportunityId": "opp-1"});
        let parents = parent_links(ParentLink::Unresolved("parent is deleted".to_owned()));
        assert_eq!(
            plan_line_item(ApplyLane::Rest, payload.clone(), &parents),
            ApplyPlan::Fail {
                reason: "parent is deleted".to_owned()
            }
        );

        assert_eq!(
            plan_line_item(ApplyLane::Rest, payload, &ParentLinks::new()),
            ApplyPlan::Fail {
                reason: "parent Opportunity opp-1 referenced by OpportunityId was not resolved"
                    .to_owned()
            }
        );

        assert_eq!(
            plan_line_item(
                ApplyLane::Rest,
                json!({"OpportunityId": 42}),
                &ParentLinks::new()
            ),
            ApplyPlan::Fail {
                reason: "parent reference OpportunityId must hold the Opportunity external ID \
                         as a string"
                    .to_owned()
            }
        );
    }

    #[test]
    fn a_null_or_missing_parent_reference_needs_no_parent() {
        let plan = plan_line_item(
            ApplyLane::Rest,
            json!({"OpportunityId": null}),
            &ParentLinks::new(),
        );
        let ApplyPlan::Remote(RemoteCall::RestUpsert { references, .. }) = plan else {
            panic!("expected a REST upsert: {plan:?}");
        };
        assert!(references.is_empty());
    }

    fn graph_call() -> (Vec<GraphParent>, GraphNode) {
        let mut parent = pending_opportunity();
        parent.fields = vec!["OpportunityId".to_owned()];
        let child = GraphNode {
            object_name: "OpportunityLineItem".to_owned(),
            external_id_field: "ExternalId__c".to_owned(),
            external_id: "oli 1".to_owned(),
            payload: json!({"Quantity": 2, "OpportunityId": "opp-1", "PricebookEntryId": "pbe-1"}),
            references: BTreeMap::from([(
                "PricebookEntryId".to_owned(),
                "01u000000000001AAA".to_owned(),
            )]),
        };
        (vec![parent], child)
    }

    #[test]
    fn the_graph_writes_parents_first_and_points_the_child_at_them() {
        let (parents, child) = graph_call();
        let graph = build_graph(&parents, &child)
            .unwrap_or_else(|error| panic!("unexpected graph error: {error}"));

        assert_eq!(graph.graph_id, GRAPH_ID);
        let nodes: Vec<_> = graph
            .composite_request
            .iter()
            .map(|node| {
                (
                    node.method.as_str(),
                    node.url.as_str(),
                    node.reference_id.as_str(),
                    node.body.clone(),
                )
            })
            .collect();
        assert_eq!(
            nodes,
            [
                (
                    "PATCH",
                    "sobjects/Opportunity/ExternalId__c/opp-1",
                    "parent0",
                    Some(json!({"Name": "Deal", "AccountId": SF_ID}))
                ),
                (
                    "PATCH",
                    "sobjects/OpportunityLineItem/ExternalId__c/oli%201",
                    "child",
                    Some(json!({
                        "Quantity": 2,
                        "OpportunityId": "@{parent0.id}",
                        "PricebookEntryId": "01u000000000001AAA"
                    }))
                ),
            ]
        );
    }

    #[test]
    fn an_invalid_node_fails_to_build() {
        let (parents, mut child) = graph_call();
        child.object_name = "Not An Object".to_owned();
        assert!(build_graph(&parents, &child).is_err());
    }

    fn graph_result(successful: bool, nodes: &Value) -> GraphResult {
        serde_json::from_value(json!({
            "graphId": GRAPH_ID,
            "isSuccessful": successful,
            "graphResponse": {"compositeResponse": nodes}
        }))
        .unwrap_or_else(|error| panic!("unexpected graph result: {error}"))
    }

    #[test]
    fn a_successful_graph_reports_every_salesforce_id() {
        let (parents, child) = graph_call();
        let result = graph_result(
            true,
            &json!([
                {"referenceId": "parent0", "httpStatusCode": 201,
                 "body": {"id": OPP_ID, "created": true, "success": true}},
                {"referenceId": "child", "httpStatusCode": 201,
                 "body": {"id": "00k000000000001AAA", "created": true, "success": true}}
            ]),
        );
        assert_eq!(
            graph_outcome(&result, &parents, &child),
            RemoteOutcome::Applied {
                salesforce_id: Some("00k000000000001AAA".to_owned()),
                parent_salesforce_ids: vec![Some(OPP_ID.to_owned())],
            }
        );
    }

    #[test]
    fn a_failed_graph_names_the_failed_node_and_skips_halted_ones() {
        let (parents, child) = graph_call();
        let halted = json!([{"errorCode": "PROCESSING_HALTED", "message": "rolled back"}]);

        let child_failed = graph_result(
            false,
            &json!([
                {"referenceId": "parent0", "httpStatusCode": 400, "body": halted},
                {"referenceId": "child", "httpStatusCode": 400, "body": [
                    {"errorCode": "FIELD_CUSTOM_VALIDATION_EXCEPTION", "message": "Quantity too big"}
                ]}
            ]),
        );
        assert_eq!(
            graph_outcome(&child_failed, &parents, &child),
            RemoteOutcome::Rejected {
                message: "Composite Graph rolled back: OpportunityLineItem oli 1: \
                          FIELD_CUSTOM_VALIDATION_EXCEPTION: Quantity too big"
                    .to_owned()
            }
        );

        let parent_failed = graph_result(
            false,
            &json!([
                {"referenceId": "parent0", "httpStatusCode": 400, "body": [
                    {"errorCode": "REQUIRED_FIELD_MISSING", "message": "StageName"}
                ]},
                {"referenceId": "child", "httpStatusCode": 400, "body": halted}
            ]),
        );
        assert_eq!(
            graph_outcome(&parent_failed, &parents, &child),
            RemoteOutcome::Rejected {
                message: "Composite Graph rolled back: parent Opportunity opp-1: \
                          REQUIRED_FIELD_MISSING: StageName"
                    .to_owned()
            }
        );
    }

    #[test]
    fn a_graph_that_failed_on_a_lock_or_server_error_is_retried() {
        let (parents, child) = graph_call();
        let locked = graph_result(
            false,
            &json!([{"referenceId": "parent0", "httpStatusCode": 400, "body": [
                {"errorCode": "UNABLE_TO_LOCK_ROW", "message": "busy"}
            ]}]),
        );
        assert!(matches!(
            graph_outcome(&locked, &parents, &child),
            RemoteOutcome::Retry { .. }
        ));

        let server = graph_result(
            false,
            &json!([{"referenceId": "child", "httpStatusCode": 503, "body": null}]),
        );
        assert_eq!(
            graph_outcome(&server, &parents, &child),
            RemoteOutcome::Retry {
                message: "Composite Graph rolled back: OpportunityLineItem oli 1: HTTP 503"
                    .to_owned()
            }
        );
    }

    #[test]
    fn a_failed_graph_without_a_node_error_is_rejected() {
        let (parents, child) = graph_call();
        let result = graph_result(false, &json!([]));
        assert_eq!(
            graph_outcome(&result, &parents, &child),
            RemoteOutcome::Rejected {
                message: "Composite Graph force_sync failed without a node error".to_owned()
            }
        );

        let unknown = graph_result(
            false,
            &json!([{"referenceId": "other", "httpStatusCode": 400, "body": [
                {"errorCode": "INVALID_FIELD", "message": "x"}
            ]}]),
        );
        assert!(matches!(
            graph_outcome(&unknown, &parents, &child),
            RemoteOutcome::Rejected { message } if message.contains("other: INVALID_FIELD")
        ));
    }

    #[test]
    fn a_graph_call_round_trips_and_reports_the_child_payload() {
        let (parents, child) = graph_call();
        let call = RemoteCall::GraphUpsert {
            parents,
            child: child.clone(),
        };
        assert_eq!(call.payload(), Some(&child.payload));
        assert_eq!(call.known_salesforce_id(), None);
        assert!(!call.is_delete());

        let json = serde_json::to_value(&call)
            .unwrap_or_else(|error| panic!("unexpected serialize error: {error}"));
        assert_eq!(json["call"], "graph_upsert");
        let back: RemoteCall = serde_json::from_value(json)
            .unwrap_or_else(|error| panic!("unexpected deserialize error: {error}"));
        assert_eq!(back, call);
    }

    #[test]
    fn calls_and_outcomes_recorded_before_parent_references_still_read() {
        let call: RemoteCall = serde_json::from_value(json!({
            "call": "rest_upsert",
            "object_name": "Account",
            "external_id_field": "ExternalId__c",
            "external_id": "ext-1",
            "payload": {"Name": "Acme"}
        }))
        .unwrap_or_else(|error| panic!("old call: {error}"));
        assert!(matches!(
            call,
            RemoteCall::RestUpsert { references, .. } if references.is_empty()
        ));

        let outcome: RemoteOutcome =
            serde_json::from_value(json!({"result": "applied", "salesforce_id": SF_ID}))
                .unwrap_or_else(|error| panic!("old outcome: {error}"));
        assert_eq!(
            outcome,
            RemoteOutcome::Applied {
                salesforce_id: Some(SF_ID.to_owned()),
                parent_salesforce_ids: Vec::new(),
            }
        );
    }

    #[test]
    fn salesforce_origin_projects_locally_on_write_lanes() {
        for lane in [ApplyLane::Rest, ApplyLane::Bulk] {
            assert_eq!(
                plan(
                    lane,
                    SourceSystem::Salesforce,
                    ChangeOperation::Upsert,
                    None
                ),
                ApplyPlan::ProjectLocal {
                    payload: Some(json!({"Name": "Merged"}))
                }
            );
        }
    }

    #[test]
    fn a_local_projection_carries_the_merged_state_except_for_a_delete() {
        let merged = json!({"Name": "Acme", "Phone": "555-0100"});
        let decision = |payload: Option<Value>| PlanDecision {
            lane: ApplyLane::Rest,
            payload,
            conflicts: Vec::new(),
        };
        let upsert = envelope(SourceSystem::Salesforce, ChangeOperation::Upsert);
        let delete = envelope(SourceSystem::Salesforce, ChangeOperation::Delete);
        let object = object();

        let planned = plan_apply(
            decision(Some(merged.clone())),
            &upsert,
            None,
            &object,
            &ParentLinks::new(),
        );
        assert!(
            matches!(&planned, Ok(ApplyPlan::ProjectLocal { payload: Some(p) }) if *p == merged),
            "{planned:?}"
        );
        let planned = plan_apply(
            decision(Some(merged)),
            &delete,
            None,
            &object,
            &ParentLinks::new(),
        );
        assert!(
            matches!(planned, Ok(ApplyPlan::ProjectLocal { payload: None })),
            "{planned:?}"
        );
    }

    #[test]
    fn a_plan_recorded_without_a_payload_still_reads() {
        let plan: ApplyPlan = serde_json::from_value(json!({"kind": "project_local"}))
            .unwrap_or_else(|error| panic!("old plan: {error}"));
        assert_eq!(plan, ApplyPlan::ProjectLocal { payload: None });
    }

    #[test]
    fn rest_upsert_uses_the_merged_payload_and_external_id() {
        assert_eq!(
            plan(
                ApplyLane::Rest,
                SourceSystem::Postgres,
                ChangeOperation::Upsert,
                None
            ),
            ApplyPlan::Remote(RemoteCall::RestUpsert {
                object_name: "Account".to_owned(),
                external_id_field: "ExternalId__c".to_owned(),
                external_id: "ext-1".to_owned(),
                payload: json!({"Name": "Merged"}),
                references: BTreeMap::new(),
            })
        );
    }

    #[test]
    fn upsert_without_merged_payload_uses_the_envelope_payload() {
        let decision = PlanDecision {
            lane: ApplyLane::Rest,
            payload: None,
            conflicts: Vec::new(),
        };
        let plan = plan_apply(
            decision,
            &envelope(SourceSystem::Postgres, ChangeOperation::Upsert),
            None,
            &object(),
            &ParentLinks::new(),
        )
        .unwrap_or_else(|error| panic!("unexpected plan error: {error}"));
        let ApplyPlan::Remote(RemoteCall::RestUpsert { payload, .. }) = plan else {
            panic!("expected a REST upsert, got {plan:?}");
        };
        assert_eq!(payload, json!({"Name": "Acme"}));
    }

    #[test]
    fn upsert_without_external_id_field_is_a_configuration_error() {
        let result = plan_apply(
            decision(ApplyLane::Rest),
            &envelope(SourceSystem::Postgres, ChangeOperation::Upsert),
            None,
            &ObjectSync::new("Account"),
            &ParentLinks::new(),
        );
        assert!(matches!(
            result,
            Err(ForceSyncError::MissingConfiguration {
                field: "external_id_field"
            })
        ));
    }

    #[test]
    fn bulk_upsert_needs_a_valid_linked_salesforce_id() {
        let linked = link(Some(SF_ID));
        assert_eq!(
            plan(
                ApplyLane::Bulk,
                SourceSystem::Postgres,
                ChangeOperation::Upsert,
                Some(&linked)
            ),
            ApplyPlan::Remote(RemoteCall::BulkUpsert {
                object_name: "Account".to_owned(),
                external_id_field: "ExternalId__c".to_owned(),
                payload: json!({"Name": "Merged"}),
                salesforce_id: SF_ID.to_owned(),
                references: BTreeMap::new(),
            })
        );
    }

    #[test]
    fn bulk_upsert_falls_back_to_rest_without_a_usable_id() {
        let unlinked = link(None);
        let invalid = link(Some("not-an-id"));
        for existing in [None, Some(&unlinked), Some(&invalid)] {
            let plan = plan(
                ApplyLane::Bulk,
                SourceSystem::Postgres,
                ChangeOperation::Upsert,
                existing,
            );
            assert!(
                matches!(plan, ApplyPlan::Remote(RemoteCall::RestUpsert { .. })),
                "expected REST fallback, got {plan:?}"
            );
        }
    }

    #[test]
    fn delete_uses_the_linked_salesforce_id_on_either_lane() {
        let linked = link(Some(SF_ID));
        for lane in [ApplyLane::Rest, ApplyLane::Bulk] {
            assert_eq!(
                plan(
                    lane,
                    SourceSystem::Postgres,
                    ChangeOperation::Delete,
                    Some(&linked)
                ),
                ApplyPlan::Remote(RemoteCall::Delete {
                    object_name: "Account".to_owned(),
                    salesforce_id: SF_ID.to_owned(),
                })
            );
        }
    }

    #[test]
    fn delete_without_linked_id_fails_the_task() {
        let unlinked = link(None);
        for existing in [None, Some(&unlinked)] {
            assert_eq!(
                plan(
                    ApplyLane::Rest,
                    SourceSystem::Postgres,
                    ChangeOperation::Delete,
                    existing
                ),
                ApplyPlan::Fail {
                    reason: MISSING_DELETE_ID.to_owned()
                }
            );
        }
    }

    #[test]
    fn delete_with_invalid_linked_id_is_a_stored_value_error() {
        let invalid = link(Some("bogus"));
        let result = plan_apply(
            decision(ApplyLane::Rest),
            &envelope(SourceSystem::Postgres, ChangeOperation::Delete),
            Some(&invalid),
            &object(),
            &ParentLinks::new(),
        );
        assert!(matches!(
            result,
            Err(ForceSyncError::InvalidStoredValue {
                field: "salesforce_id",
                ..
            })
        ));
    }

    #[test]
    fn remote_call_helpers_report_delete_and_known_id() {
        let rest = RemoteCall::RestUpsert {
            object_name: "Account".to_owned(),
            external_id_field: "ExternalId__c".to_owned(),
            external_id: "ext-1".to_owned(),
            payload: json!({}),
            references: BTreeMap::new(),
        };
        let delete = RemoteCall::Delete {
            object_name: "Account".to_owned(),
            salesforce_id: SF_ID.to_owned(),
        };
        assert!(!rest.is_delete());
        assert_eq!(rest.known_salesforce_id(), None);
        assert!(delete.is_delete());
        assert_eq!(delete.known_salesforce_id(), Some(SF_ID));
    }

    #[test]
    fn plans_and_resolutions_round_trip_through_json() {
        let resolutions = [
            ApplyResolution::Local {
                plan: ApplyPlan::Fail {
                    reason: "x".to_owned(),
                },
            },
            ApplyResolution::Local {
                plan: ApplyPlan::Conflict {
                    fields: vec!["Name".to_owned()],
                },
            },
            ApplyResolution::Local {
                plan: ApplyPlan::Noop,
            },
            ApplyResolution::Local {
                plan: ApplyPlan::ProjectLocal {
                    payload: Some(json!({"Name": "Acme"})),
                },
            },
            ApplyResolution::Remote {
                call: RemoteCall::BulkUpsert {
                    object_name: "Account".to_owned(),
                    external_id_field: "ExternalId__c".to_owned(),
                    payload: json!({"Name": "Acme"}),
                    salesforce_id: SF_ID.to_owned(),
                    references: BTreeMap::new(),
                },
                outcome: RemoteOutcome::Applied {
                    salesforce_id: Some(SF_ID.to_owned()),
                    parent_salesforce_ids: Vec::new(),
                },
            },
            ApplyResolution::Remote {
                call: RemoteCall::Delete {
                    object_name: "Account".to_owned(),
                    salesforce_id: SF_ID.to_owned(),
                },
                outcome: RemoteOutcome::Rejected {
                    message: "no".to_owned(),
                },
            },
        ];
        for resolution in resolutions {
            let json = serde_json::to_value(&resolution)
                .unwrap_or_else(|error| panic!("serialize failed: {error}"));
            let back: ApplyResolution = serde_json::from_value(json)
                .unwrap_or_else(|error| panic!("deserialize failed: {error}"));
            assert_eq!(back, resolution);
        }
    }
}
