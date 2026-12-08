//! Shared describe fixtures for the schema generator tests.

use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};

/// A queryable, createable, updateable, nillable field with no relationship.
pub fn field(name: &str, type_: FieldType) -> FieldDescribe {
    FieldDescribe {
        aggregatable: true,
        auto_number: false,
        byte_length: 0,
        calculated: false,
        calculated_formula: None,
        cascade_delete: false,
        case_sensitive: false,
        compound_field_name: None,
        controller_name: None,
        createable: true,
        custom: name.ends_with("__c"),
        default_value: None,
        default_value_formula: None,
        defaulted_on_create: false,
        dependent_picklist: false,
        deprecated_and_hidden: false,
        digits: 0,
        display_location_in_decimal: false,
        encrypted: false,
        external_id: false,
        extra_type_info: None,
        filterable: true,
        filtered_lookup_info: None,
        formula_treat_blanks_as: None,
        groupable: true,
        high_scale_number: false,
        html_formatted: false,
        id_lookup: name == "Id",
        inline_help_text: None,
        label: name.to_string(),
        length: 255,
        mask: None,
        mask_type: None,
        name: name.to_string(),
        name_field: name == "Name",
        name_pointing: false,
        nillable: true,
        permissionable: false,
        picklist_values: None,
        polymorphic_foreign_key: false,
        precision: 0,
        query_by_distance: false,
        reference_target_field: None,
        reference_to: vec![],
        relationship_name: None,
        relationship_order: None,
        restricted_delete: false,
        restricted_picklist: false,
        scale: 0,
        search_prefixes_supported: None,
        soap_type: "xsd:string".to_string(),
        sortable: true,
        type_,
        unique: false,
        updateable: true,
        write_requires_master_read: false,
    }
}

/// The `Id` field as Salesforce describes it: required, read-only.
pub fn id_field() -> FieldDescribe {
    FieldDescribe {
        createable: false,
        updateable: false,
        nillable: false,
        ..field("Id", FieldType::Id)
    }
}

/// A lookup from `name` to `target`.
pub fn reference(name: &str, target: &str) -> FieldDescribe {
    FieldDescribe {
        reference_to: vec![target.to_string()],
        relationship_name: Some(name.trim_end_matches("Id").to_string()),
        ..field(name, FieldType::Reference)
    }
}

/// An object describe with the given fields.
pub fn describe(name: &str, fields: Vec<FieldDescribe>) -> SObjectDescribe {
    SObjectDescribe {
        activateable: false,
        createable: true,
        custom: name.ends_with("__c"),
        custom_setting: false,
        deletable: true,
        deprecated_and_hidden: false,
        feed_enabled: false,
        has_subtypes: false,
        is_subtype: false,
        key_prefix: None,
        label: name.to_string(),
        label_plural: format!("{name}s"),
        layoutable: true,
        mergeable: false,
        mru_enabled: false,
        name: name.to_string(),
        queryable: true,
        replicateable: true,
        retrieveable: true,
        searchable: true,
        triggerable: true,
        undeletable: true,
        updateable: true,
        urls: std::collections::HashMap::new(),
        child_relationships: vec![],
        record_type_infos: vec![],
        fields,
    }
}
