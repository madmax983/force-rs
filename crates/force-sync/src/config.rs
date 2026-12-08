//! Object-level sync configuration types.

use std::collections::BTreeMap;

/// Declares which system owns a field or field group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Salesforce is authoritative.
    Salesforce,
    /// Postgres is authoritative.
    Postgres,
    /// Either side may update the field and conflicts must be resolved elsewhere.
    Shared,
}

/// Conflict resolution policy for an object sync definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Use explicit field ownership rules.
    FieldOwnership,
    /// Record the conflict for later manual resolution.
    #[default]
    ManualReview,
}

/// Transport cutovers for the planner lanes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneThresholds {
    rest_max_batch_size: usize,
    bulk_min_batch_size: usize,
}

impl LaneThresholds {
    /// Returns the maximum batch size before the planner should avoid REST.
    #[must_use]
    pub const fn rest_max_batch_size(&self) -> usize {
        self.rest_max_batch_size
    }

    /// Returns the minimum batch size that should prefer bulk transport.
    #[must_use]
    pub const fn bulk_min_batch_size(&self) -> usize {
        self.bulk_min_batch_size
    }
}

impl Default for LaneThresholds {
    fn default() -> Self {
        Self {
            rest_max_batch_size: 25,
            bulk_min_batch_size: 500,
        }
    }
}

/// A lookup field whose Postgres value is the parent record's external ID.
///
/// A Postgres change holds the parent's sync key external ID in this field,
/// not a Salesforce ID. Apply swaps in the parent's Salesforce ID from its
/// sync link. When the parent has no Salesforce ID yet but has a pending
/// Postgres change, apply writes parent and child together in one Composite
/// Graph request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentReference {
    field: String,
    parent_object: String,
}

impl ParentReference {
    /// The lookup field on the child object, such as `OpportunityId`.
    #[must_use]
    pub fn field(&self) -> &str {
        &self.field
    }

    /// The parent object name, such as `Opportunity`.
    #[must_use]
    pub fn parent_object(&self) -> &str {
        &self.parent_object
    }
}

/// Object-level sync configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectSync {
    object_name: String,
    external_id_field: Option<String>,
    conflict_policy: ConflictPolicy,
    lane_thresholds: LaneThresholds,
    field_ownership: BTreeMap<String, Owner>,
    parents: Vec<ParentReference>,
}

impl ObjectSync {
    /// Creates a new object sync definition.
    #[must_use]
    pub fn new(object_name: impl Into<String>) -> Self {
        Self {
            object_name: object_name.into(),
            external_id_field: None,
            conflict_policy: ConflictPolicy::default(),
            lane_thresholds: LaneThresholds::default(),
            field_ownership: BTreeMap::new(),
            parents: Vec::new(),
        }
    }

    /// Sets the Salesforce external ID field used for canonical identity.
    #[must_use]
    pub fn external_id(mut self, external_id_field: impl Into<String>) -> Self {
        self.external_id_field = Some(external_id_field.into());
        self
    }

    /// Marks a field as owned by one side or shared.
    #[must_use]
    pub fn field_owner(mut self, field_name: impl Into<String>, owner: Owner) -> Self {
        self.field_ownership.insert(field_name.into(), owner);
        self
    }

    /// Declares `field` a lookup to `parent_object`, keyed by the parent's
    /// external ID in Postgres changes. See [`ParentReference`].
    ///
    /// The parent object must also be synced, with an external ID field.
    #[must_use]
    pub fn parent(mut self, field: impl Into<String>, parent_object: impl Into<String>) -> Self {
        let field = field.into();
        self.parents.retain(|parent| parent.field != field);
        self.parents.push(ParentReference {
            field,
            parent_object: parent_object.into(),
        });
        self
    }

    /// Returns the declared parent references.
    #[must_use]
    pub fn parents(&self) -> &[ParentReference] {
        &self.parents
    }

    /// Returns the synced Salesforce object name.
    #[must_use]
    pub fn object_name(&self) -> &str {
        &self.object_name
    }

    /// Returns the configured external ID field, if one is set.
    #[must_use]
    pub fn external_id_field(&self) -> Option<&str> {
        self.external_id_field.as_deref()
    }

    /// Returns the conflict policy for the object.
    #[must_use]
    pub const fn conflict_policy(&self) -> &ConflictPolicy {
        &self.conflict_policy
    }

    /// Returns the planner thresholds for the object.
    #[must_use]
    pub const fn lane_thresholds(&self) -> &LaneThresholds {
        &self.lane_thresholds
    }

    /// Returns the ownership rule for a field, if one is configured.
    #[must_use]
    pub fn field_owner_for(&self, field_name: &str) -> Option<Owner> {
        self.field_ownership.get(field_name).copied()
    }

    /// Returns the configured field ownership rules.
    #[must_use]
    pub const fn field_ownership(&self) -> &BTreeMap<String, Owner> {
        &self.field_ownership
    }
}

#[cfg(test)]
mod tests {
    use super::{LaneThresholds, ObjectSync, Owner};

    #[test]
    fn object_sync_external_id_builder_stores_config() {
        let config = ObjectSync::new("Account").external_id("External_Id__c");

        assert_eq!(config.object_name(), "Account");
        assert_eq!(config.external_id_field(), Some("External_Id__c"));
    }

    #[test]
    fn object_sync_parent_builder_stores_references_once_per_field() {
        let config = ObjectSync::new("OpportunityLineItem")
            .parent("OpportunityId", "Account")
            .parent("PricebookEntryId", "PricebookEntry")
            .parent("OpportunityId", "Opportunity");

        let parents: Vec<_> = config
            .parents()
            .iter()
            .map(|parent| (parent.field(), parent.parent_object()))
            .collect();
        assert_eq!(
            parents,
            [
                ("PricebookEntryId", "PricebookEntry"),
                ("OpportunityId", "Opportunity")
            ]
        );
    }

    #[test]
    fn object_sync_field_owner_builder_stores_rules() {
        let config = ObjectSync::new("Account").field_owner("Name", Owner::Postgres);

        assert_eq!(config.field_owner_for("Name"), Some(Owner::Postgres));
        assert_eq!(config.field_ownership().len(), 1);
    }

    #[test]
    fn lane_thresholds_defaults() {
        let thresholds = LaneThresholds::default();
        assert_eq!(thresholds.rest_max_batch_size(), 25);
        assert_eq!(thresholds.bulk_min_batch_size(), 500);
    }
}
