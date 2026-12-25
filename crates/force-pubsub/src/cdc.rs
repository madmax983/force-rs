//! Change Data Capture event decoding.
//!
//! A change event from `/data/{Object}ChangeEvent` carries a
//! `ChangeEventHeader` plus record fields. On the Pub/Sub API the header lists
//! `changedFields`, `nulledFields` and `diffFields` as bitmaps over the Avro
//! schema's field order, so a consumer needs the event schema to tell which
//! fields an update touched. [`ChangeEvent::decode`] does that.
//!
//! # Bitmap format
//!
//! Each list holds hex strings. The first entry (`0x…`) is a bitmap over the
//! top-level fields of the event schema: bit `i` of the number set means field
//! `i` is in the list. Every other entry is `{parent}-0x…`: a bitmap over the
//! nested fields of the compound field at top-level position `parent`, such as
//! `BillingAddress`. Decoded names are `Field` or `Compound.Nested`.
//!
//! ```
//! use force_pubsub::cdc::decode_field_bitmap;
//! # fn main() -> force_pubsub::Result<()> {
//! let schema = apache_avro::Schema::parse_str(r#"{
//!     "type": "record", "name": "AccountChangeEvent",
//!     "fields": [
//!         {"name": "ChangeEventHeader", "type": "string"},
//!         {"name": "Name", "type": ["null", "string"]},
//!         {"name": "Phone", "type": ["null", "string"]}
//!     ]
//! }"#).map_err(|e| force_pubsub::PubSubError::Avro(e.to_string()))?;
//! // 0x6 = bits 1 and 2.
//! let fields = decode_field_bitmap(&schema, &["0x6".to_owned()])?;
//! assert_eq!(fields, ["Name", "Phone"]);
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;

use apache_avro::Schema;
use apache_avro::schema::{Name, RecordField, ResolvedSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{PubSubError, Result};

/// Name of the header field in every change event.
pub const HEADER_FIELD: &str = "ChangeEventHeader";

/// The `changeType` of a change event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChangeType {
    /// A record was created. The event carries its field values.
    Create,
    /// A record was updated. The event carries the changed fields.
    Update,
    /// A record was deleted. The event carries no field values.
    Delete,
    /// A record was restored from the Recycle Bin. The event carries its
    /// field values.
    Undelete,
    /// Salesforce could not produce the create event; re-read the record.
    GapCreate,
    /// Salesforce could not produce the update event; re-read the record.
    GapUpdate,
    /// Salesforce could not produce the delete event.
    GapDelete,
    /// Salesforce could not produce the undelete event; re-read the record.
    GapUndelete,
    /// A transaction changed more than Salesforce can send as events. The
    /// affected records are unknown; take a new snapshot of the object.
    GapOverflow,
}

impl ChangeType {
    /// True for the `GAP_*` types, which carry no field values.
    #[must_use]
    pub const fn is_gap(self) -> bool {
        matches!(
            self,
            Self::GapCreate
                | Self::GapUpdate
                | Self::GapDelete
                | Self::GapUndelete
                | Self::GapOverflow
        )
    }
}

/// The `ChangeEventHeader` of a change event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeEventHeader {
    /// API name of the changed object, such as `Account`.
    pub entity_name: String,
    /// IDs of the changed records. One event can name several records when one
    /// transaction made the same change to each.
    #[serde(default)]
    pub record_ids: Vec<String>,
    /// What happened to the records.
    pub change_type: ChangeType,
    /// The client and API that made the change, when Salesforce sent it.
    #[serde(default)]
    pub change_origin: Option<String>,
    /// ID of the transaction that made the change.
    #[serde(default)]
    pub transaction_key: Option<String>,
    /// Position of this event in its transaction.
    #[serde(default)]
    pub sequence_number: Option<i64>,
    /// When the transaction committed, in milliseconds since the Unix epoch.
    pub commit_timestamp: i64,
    /// System change number of the transaction.
    #[serde(default)]
    pub commit_number: Option<i64>,
    /// ID of the user who made the change.
    #[serde(default)]
    pub commit_user: Option<String>,
    /// Bitmap entries of the fields the change set to a value.
    #[serde(default)]
    pub changed_fields: Vec<String>,
    /// Bitmap entries of the fields the change set to null.
    #[serde(default)]
    pub nulled_fields: Vec<String>,
    /// Bitmap entries of large text fields sent as a diff.
    #[serde(default)]
    pub diff_fields: Vec<String>,
}

/// A change event with its header parsed and its field bitmaps decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEvent {
    /// The parsed header.
    pub header: ChangeEventHeader,
    /// The record fields of the event, without the header. Compound fields
    /// such as `BillingAddress` stay nested objects.
    pub fields: Map<String, Value>,
    /// Decoded `changedFields`: `Field` or `Compound.Nested` names.
    pub changed_fields: Vec<String>,
    /// Decoded `nulledFields`.
    pub nulled_fields: Vec<String>,
    /// Decoded `diffFields`.
    pub diff_fields: Vec<String>,
}

impl ChangeEvent {
    /// Parses a decoded change event payload and decodes its field bitmaps
    /// against the event's Avro `schema`.
    ///
    /// # Errors
    ///
    /// Returns [`PubSubError::ChangeEvent`] if the payload is not an object,
    /// has no valid `ChangeEventHeader`, or a bitmap does not fit the schema.
    pub fn decode(schema: &Schema, payload: Value) -> Result<Self> {
        let Value::Object(mut fields) = payload else {
            return Err(PubSubError::ChangeEvent(
                "change event payload is not an object".to_owned(),
            ));
        };
        let header = fields.remove(HEADER_FIELD).ok_or_else(|| {
            PubSubError::ChangeEvent(format!("change event has no {HEADER_FIELD}"))
        })?;
        let header: ChangeEventHeader = serde_json::from_value(header)
            .map_err(|e| PubSubError::ChangeEvent(format!("invalid {HEADER_FIELD}: {e}")))?;
        let changed_fields = decode_field_bitmap(schema, &header.changed_fields)?;
        let nulled_fields = decode_field_bitmap(schema, &header.nulled_fields)?;
        let diff_fields = decode_field_bitmap(schema, &header.diff_fields)?;
        Ok(Self {
            header,
            fields,
            changed_fields,
            nulled_fields,
            diff_fields,
        })
    }
}

/// Decodes one `changedFields`, `nulledFields` or `diffFields` list into field
/// names, in schema order: `Field` for a top-level field and
/// `Compound.Nested` for a field inside a compound field.
///
/// An entry that is not a bitmap (a list that already holds names) is
/// returned as it is.
///
/// # Errors
///
/// Returns [`PubSubError::ChangeEvent`] if `schema` is not a record, a bitmap
/// is not hex, or a bit or parent position is outside the schema.
pub fn decode_field_bitmap(schema: &Schema, entries: &[String]) -> Result<Vec<String>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let top = record_fields(schema)?;
    let resolved =
        ResolvedSchema::try_from(schema).map_err(|e| PubSubError::ChangeEvent(e.to_string()))?;
    let names = resolved.get_names();
    let mut out = Vec::new();
    for entry in entries {
        if let Some(hex) = entry.strip_prefix("0x") {
            for index in set_bits(hex)? {
                out.push(field_at(top, index)?.name.clone());
            }
        } else if let Some((parent, hex)) = entry.split_once('-')
            && let Ok(position) = parent.parse::<usize>()
            && let Some(hex) = hex.strip_prefix("0x")
        {
            let parent = field_at(top, position)?;
            let nested = nested_fields(&parent.schema, names).ok_or_else(|| {
                PubSubError::ChangeEvent(format!(
                    "field bitmap entry {entry}: {} is not a compound field",
                    parent.name
                ))
            })?;
            for index in set_bits(hex)? {
                let child = field_at(nested, index)?;
                out.push(format!("{}.{}", parent.name, child.name));
            }
        } else {
            out.push(entry.clone());
        }
    }
    Ok(out)
}

/// Every name that a field bitmap for `schema` can decode to.
pub(crate) fn field_names(schema: &Schema) -> Result<Vec<String>> {
    let resolved =
        ResolvedSchema::try_from(schema).map_err(|e| PubSubError::ChangeEvent(e.to_string()))?;
    let mut out = Vec::new();
    for field in record_fields(schema)? {
        out.push(field.name.clone());
        let nested = nested_fields(&field.schema, resolved.get_names()).unwrap_or_default();
        out.extend(
            nested
                .iter()
                .map(|child| format!("{}.{}", field.name, child.name)),
        );
    }
    Ok(out)
}

fn record_fields(schema: &Schema) -> Result<&[RecordField]> {
    match schema {
        Schema::Record(record) => Ok(&record.fields),
        _ => Err(PubSubError::ChangeEvent(
            "change event schema is not a record".to_owned(),
        )),
    }
}

fn field_at(fields: &[RecordField], index: usize) -> Result<&RecordField> {
    fields.get(index).ok_or_else(|| {
        PubSubError::ChangeEvent(format!(
            "field bitmap names position {index}, but the record has {} fields",
            fields.len()
        ))
    })
}

/// The fields of the record inside an optional compound field, following a
/// named reference when the record was defined earlier in the schema.
fn nested_fields<'s>(
    schema: &'s Schema,
    names: &HashMap<Name, &'s Schema>,
) -> Option<&'s [RecordField]> {
    match schema {
        Schema::Record(record) => Some(&record.fields),
        Schema::Union(union) => union
            .variants()
            .iter()
            .find_map(|variant| nested_fields(variant, names)),
        Schema::Ref { name } => names
            .get(name)
            .or_else(|| {
                names
                    .iter()
                    .find(|(known, _)| known.name == name.name)
                    .map(|(_, schema)| schema)
            })
            .and_then(|schema| nested_fields(schema, names)),
        _ => None,
    }
}

/// Indexes of the set bits of a hex number, lowest first. Bit 0 is the least
/// significant bit of the last hex digit.
fn set_bits(hex: &str) -> Result<Vec<usize>> {
    let mut bits = Vec::new();
    for (digit_index, digit) in hex.chars().rev().enumerate() {
        let value = digit
            .to_digit(16)
            .ok_or_else(|| PubSubError::ChangeEvent(format!("field bitmap 0x{hex} is not hex")))?;
        for bit in 0..4 {
            if value & (1 << bit) != 0 {
                bits.push(digit_index * 4 + bit);
            }
        }
    }
    Ok(bits)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An Account change event schema. `ShippingAddress` refers to the
    /// `Address` record that `BillingAddress` defines.
    fn schema() -> Schema {
        Schema::parse_str(
            r#"{
            "type": "record", "name": "AccountChangeEvent", "namespace": "com.sforce.eventbus",
            "fields": [
                {"name": "ChangeEventHeader", "type": {"type": "record", "name": "ChangeEventHeader",
                    "fields": [{"name": "entityName", "type": "string"}]}},
                {"name": "Name", "type": ["null", "string"], "default": null},
                {"name": "Phone", "type": ["null", "string"], "default": null},
                {"name": "BillingAddress", "type": ["null", {"type": "record", "name": "Address",
                    "fields": [
                        {"name": "Street", "type": ["null", "string"], "default": null},
                        {"name": "City", "type": ["null", "string"], "default": null},
                        {"name": "State", "type": ["null", "string"], "default": null},
                        {"name": "PostalCode", "type": ["null", "string"], "default": null},
                        {"name": "Country", "type": ["null", "string"], "default": null}
                    ]}], "default": null},
                {"name": "ShippingAddress", "type": ["null", "Address"], "default": null},
                {"name": "Industry", "type": ["null", "string"], "default": null}
            ]}"#,
        )
        .unwrap()
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn set_bits_reads_lowest_bit_of_last_digit_first() {
        assert_eq!(set_bits("1").unwrap(), vec![0]);
        assert_eq!(set_bits("6").unwrap(), vec![1, 2]);
        assert_eq!(set_bits("10").unwrap(), vec![4]);
        // The example from the Salesforce docs: 0x650004E0.
        assert_eq!(
            set_bits("650004E0").unwrap(),
            vec![5, 6, 7, 10, 24, 26, 29, 30]
        );
        assert_eq!(set_bits("").unwrap(), Vec::<usize>::new());
    }

    #[test]
    fn set_bits_rejects_non_hex() {
        let err = set_bits("0g").unwrap_err();
        assert!(err.to_string().contains("not hex"), "{err}");
    }

    #[test]
    fn decodes_top_level_bitmap_in_schema_order() {
        // Bits 1 (Name), 2 (Phone), 5 (Industry).
        let fields = decode_field_bitmap(&schema(), &strings(&["0x26"])).unwrap();
        assert_eq!(fields, ["Name", "Phone", "Industry"]);
    }

    #[test]
    fn decodes_nested_bitmaps_including_a_named_reference() {
        let fields = decode_field_bitmap(
            &schema(),
            // BillingAddress (3): Street, City. ShippingAddress (4): Country.
            &strings(&["0x2", "3-0x3", "4-0x10"]),
        )
        .unwrap();
        assert_eq!(
            fields,
            [
                "Name",
                "BillingAddress.Street",
                "BillingAddress.City",
                "ShippingAddress.Country"
            ]
        );
    }

    #[test]
    fn nested_entry_may_come_without_a_top_level_bitmap() {
        let fields = decode_field_bitmap(&schema(), &strings(&["3-0x08"])).unwrap();
        assert_eq!(fields, ["BillingAddress.PostalCode"]);
    }

    #[test]
    fn names_pass_through_unchanged() {
        let fields =
            decode_field_bitmap(&schema(), &strings(&["Name", "LastModifiedDate"])).unwrap();
        assert_eq!(fields, ["Name", "LastModifiedDate"]);
    }

    #[test]
    fn rejects_positions_outside_the_schema() {
        let err = decode_field_bitmap(&schema(), &strings(&["0x80"])).unwrap_err();
        assert!(err.to_string().contains("position 7"), "{err}");
        let err = decode_field_bitmap(&schema(), &strings(&["9-0x1"])).unwrap_err();
        assert!(err.to_string().contains("position 9"), "{err}");
        let err = decode_field_bitmap(&schema(), &strings(&["3-0x40"])).unwrap_err();
        assert!(err.to_string().contains("position 6"), "{err}");
    }

    #[test]
    fn rejects_a_nested_bitmap_on_a_plain_field() {
        let err = decode_field_bitmap(&schema(), &strings(&["1-0x1"])).unwrap_err();
        assert!(err.to_string().contains("Name is not a compound"), "{err}");
    }

    #[test]
    fn rejects_a_non_record_schema() {
        let schema = Schema::parse_str(r#""string""#).unwrap();
        let err = decode_field_bitmap(&schema, &strings(&["0x1"])).unwrap_err();
        assert!(err.to_string().contains("not a record"), "{err}");
        assert_eq!(
            decode_field_bitmap(&schema, &[]).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn decode_splits_header_from_fields() {
        let payload = json!({
            "ChangeEventHeader": {
                "entityName": "Account",
                "recordIds": ["001000000000001AAA"],
                "changeType": "UPDATE",
                "changeOrigin": "com/salesforce/api/rest/68.0",
                "transactionKey": "tx",
                "sequenceNumber": 1,
                "commitTimestamp": 1_712_693_965_000_i64,
                "commitNumber": 42,
                "commitUser": "005000000000001AAA",
                "changedFields": ["0x2", "3-0x1"],
                "nulledFields": ["0x4"],
                "diffFields": []
            },
            "Name": "Acme",
            "Phone": null,
            "BillingAddress": {"Street": "1 Main"}
        });
        let event = ChangeEvent::decode(&schema(), payload).unwrap();
        assert_eq!(event.header.entity_name, "Account");
        assert_eq!(event.header.change_type, ChangeType::Update);
        assert_eq!(event.header.commit_number, Some(42));
        assert_eq!(event.changed_fields, ["Name", "BillingAddress.Street"]);
        assert_eq!(event.nulled_fields, ["Phone"]);
        assert_eq!(event.diff_fields, Vec::<String>::new());
        assert!(!event.fields.contains_key(HEADER_FIELD));
        assert_eq!(event.fields["Name"], "Acme");
    }

    #[test]
    fn decode_rejects_bad_payloads() {
        let err = ChangeEvent::decode(&schema(), json!([1])).unwrap_err();
        assert!(err.to_string().contains("not an object"), "{err}");
        let err = ChangeEvent::decode(&schema(), json!({"Name": "x"})).unwrap_err();
        assert!(err.to_string().contains("no ChangeEventHeader"), "{err}");
        let err = ChangeEvent::decode(
            &schema(),
            json!({"ChangeEventHeader": {"entityName": "Account", "changeType": "NOPE", "commitTimestamp": 1}}),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("invalid ChangeEventHeader"),
            "{err}"
        );
    }

    #[test]
    fn gap_types_parse_and_report_as_gaps() {
        for (text, kind) in [
            ("CREATE", ChangeType::Create),
            ("UPDATE", ChangeType::Update),
            ("DELETE", ChangeType::Delete),
            ("UNDELETE", ChangeType::Undelete),
            ("GAP_CREATE", ChangeType::GapCreate),
            ("GAP_UPDATE", ChangeType::GapUpdate),
            ("GAP_DELETE", ChangeType::GapDelete),
            ("GAP_UNDELETE", ChangeType::GapUndelete),
            ("GAP_OVERFLOW", ChangeType::GapOverflow),
        ] {
            let parsed: ChangeType = serde_json::from_value(json!(text)).unwrap();
            assert_eq!(parsed, kind);
            assert_eq!(parsed.is_gap(), text.starts_with("GAP_"));
        }
    }
}
