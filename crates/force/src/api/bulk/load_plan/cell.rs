//! Reads values as a field's described type, in the one form that two equal
//! values share: `1.50` and `1.5E0`, or a 15 and an 18-character ID.

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use serde_json::Value;

use super::RowProblem;
use crate::types::SalesforceId;
use crate::types::describe::{FieldDescribe, FieldType};

/// What Bulk API CSV reads as "set this field to null".
pub(super) const NULL_CELL: &str = "#N/A";

/// More than any Salesforce number needs, so `1E999999` cannot fill memory.
const MAX_EXPONENT: u32 = 100;

/// The CSV text to send for `value`, or `None` for null and blank values.
///
/// # Errors
///
/// Returns an error if the value is not of the field's type.
pub(super) fn to_cell(field: &FieldDescribe, value: &Value) -> Result<Option<String>, RowProblem> {
    let wrong = || RowProblem::WrongValue {
        field: field.name.clone(),
        expected: expected(&field.type_),
    };
    let text = match value {
        Value::Null => return Ok(None),
        Value::String(text) => text.clone(),
        Value::Bool(flag) if field.type_ == FieldType::Boolean => flag.to_string(),
        Value::Number(number) if is_number(&field.type_) || is_text(&field.type_) => {
            number.to_string()
        }
        _ => return Err(wrong()),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let canonical = canonical(&field.type_, &text).ok_or_else(wrong)?;
    Ok(Some(if is_text(&field.type_) {
        text
    } else {
        canonical
    }))
}

/// Whether two cells hold the same value. `None` and an empty cell are both null.
pub(super) fn same(field: &FieldDescribe, a: Option<&str>, b: Option<&str>) -> bool {
    let read = |cell: Option<&str>| {
        cell.filter(|text| !text.trim().is_empty())
            // A value from the org that does not parse is compared as it is.
            .map(|text| canonical(&field.type_, text).unwrap_or_else(|| text.to_string()))
    };
    read(a) == read(b)
}

/// Checks a cell that will be sent. A value that the record already has can break
/// these rules, for example when it was removed from the picklist.
///
/// # Errors
///
/// Returns why Salesforce would refuse the cell or misread it.
pub(super) fn check_cell(field: &FieldDescribe, cell: Option<&str>) -> Result<(), RowProblem> {
    let Some(text) = cell else {
        return if field.nillable {
            Ok(())
        } else {
            Err(RowProblem::CannotClear(field.name.clone()))
        };
    };
    if !is_text(&field.type_) {
        return Ok(());
    }
    // Check the text that Salesforce stores.
    let Some(text) = canonical(&field.type_, text) else {
        return Ok(());
    };
    if text == NULL_CELL {
        return Err(RowProblem::ReservedText(field.name.clone()));
    }
    let length = text.chars().count();
    if let Ok(max) = usize::try_from(field.length)
        && max > 0
        && length > max
    {
        return Err(RowProblem::TooLong {
            field: field.name.clone(),
            length,
            max,
        });
    }
    if field.restricted_picklist
        && let Some(allowed) = &field.picklist_values
    {
        let multiple = field.type_ == FieldType::Multipicklist;
        let chosen = text.split(|c| multiple && c == ';');
        for value in chosen.map(str::trim).filter(|value| !value.is_empty()) {
            if !allowed
                .iter()
                .any(|entry| entry.active && entry.value.eq_ignore_ascii_case(value))
            {
                return Err(RowProblem::NotInPicklist {
                    field: field.name.clone(),
                    value: value.to_string(),
                });
            }
        }
    }
    Ok(())
}

/// `text` in the form that all equal values of `type_` share, or `None` if it is
/// not a value of that type.
pub(super) fn canonical(type_: &FieldType, text: &str) -> Option<String> {
    let trimmed = text.trim();
    match type_ {
        FieldType::Boolean => ["true", "false"]
            .into_iter()
            .find(|flag| trimmed.eq_ignore_ascii_case(flag))
            .map(str::to_string),
        FieldType::Int => canonical_number(trimmed).filter(|number| !number.contains('.')),
        FieldType::Double | FieldType::Currency | FieldType::Percent => canonical_number(trimmed),
        FieldType::Id | FieldType::Reference => SalesforceId::new(trimmed)
            .ok()
            .map(|id| id.to_18().as_str().to_string()),
        // `Date` would also parse the date part of a datetime.
        FieldType::Date if trimmed.len() == 10 => {
            trimmed.parse::<Date>().ok().map(|date| date.to_string())
        }
        FieldType::Date => None,
        // Salesforce keeps whole seconds.
        FieldType::Datetime => trimmed
            .parse::<Timestamp>()
            .ok()
            .map(|at| at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()),
        FieldType::Time => trimmed
            .trim_end_matches('Z')
            .parse::<Time>()
            .ok()
            .map(|time| time.strftime("%H:%M:%S%.3fZ").to_string()),
        FieldType::Multipicklist => {
            let mut values: Vec<&str> = trimmed
                .split(';')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect();
            values.sort_unstable();
            values.dedup();
            Some(values.join(";"))
        }
        // Salesforce trims text and stores `\n` line ends.
        _ => Some(trimmed.replace("\r\n", "\n")),
    }
}

/// Plain decimal digits, without an exponent, leading zeros or trailing zeros.
fn canonical_number(text: &str) -> Option<String> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.bytes().all(|b| b == b'0') {
        return Some("0".to_string());
    }
    if exponent.unsigned_abs() > MAX_EXPONENT {
        return None;
    }

    let mut point = i32::try_from(whole.len()).ok()? + exponent;
    while point <= 0 {
        digits.insert(0, '0');
        point += 1;
    }
    let point = usize::try_from(point).ok()?;
    while digits.len() < point {
        digits.push('0');
    }
    let (whole, fraction) = digits.split_at(point);
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    let sign = if negative { "-" } else { "" };
    let whole = if whole.is_empty() { "0" } else { whole };
    Some(if fraction.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    })
}

pub(super) const fn is_number(type_: &FieldType) -> bool {
    matches!(
        type_,
        FieldType::Int | FieldType::Double | FieldType::Currency | FieldType::Percent
    )
}

const fn is_text(type_: &FieldType) -> bool {
    !is_number(type_)
        && !matches!(
            type_,
            FieldType::Boolean
                | FieldType::Id
                | FieldType::Reference
                | FieldType::Date
                | FieldType::Datetime
                | FieldType::Time
        )
}

const fn expected(type_: &FieldType) -> &'static str {
    match type_ {
        FieldType::Boolean => "true or false",
        FieldType::Int => "a whole number",
        FieldType::Double | FieldType::Currency | FieldType::Percent => "a number",
        FieldType::Id | FieldType::Reference => "a Salesforce ID",
        FieldType::Date => "a date (YYYY-MM-DD)",
        FieldType::Datetime => "a date and time with an offset (2026-01-31T09:30:00Z)",
        FieldType::Time => "a time (09:30:00)",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::mock_describe::MockFieldDescribeBuilder;
    use crate::types::describe::PicklistValue;
    use proptest::prelude::*;
    use serde_json::json;

    fn field(type_: FieldType) -> FieldDescribe {
        MockFieldDescribeBuilder::new("F__c", type_)
            .length(0)
            .build()
    }

    #[test]
    fn numbers_share_one_form() {
        for (text, form) in [
            ("1.50", "1.5"),
            ("1.39E8", "139000000"),
            ("+007", "7"),
            ("-0.0", "0"),
            (".5", "0.5"),
            ("12.5e-3", "0.0125"),
            ("-100", "-100"),
        ] {
            assert_eq!(canonical_number(text).as_deref(), Some(form), "{text}");
        }
        for bad in ["", ".", "-", "1e", "E5", "1,000", "NaN", "inf", "1E101"] {
            assert_eq!(canonical_number(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_huge_exponent_is_refused() {
        for text in ["1e101", "1e-101", "1e2147483647", "1e-2147483648"] {
            assert_eq!(canonical(&FieldType::Double, text), None, "{text}");
        }
    }

    proptest! {
        #[test]
        fn a_canonical_number_is_the_same_number(value in -1e15..1e15_f64) {
            let canonical = canonical_number(&format!("{value:e}"));
            prop_assert_eq!(canonical.as_ref().and_then(|n| n.parse::<f64>().ok()), Some(value));
            // Reading the result again changes nothing.
            prop_assert_eq!(canonical.as_deref().and_then(canonical_number), canonical);
        }
    }

    #[test]
    fn equal_values_in_different_forms_are_the_same() {
        for (type_, a, b) in [
            (FieldType::Currency, "1000000.0", "1.0E6"),
            (FieldType::Boolean, "TRUE", "true"),
            (
                FieldType::Reference,
                "001000000000001",
                "001000000000001AAA",
            ),
            (
                FieldType::Datetime,
                "2026-01-31T10:30:00.123+0100",
                "2026-01-31T09:30:00.000Z",
            ),
            (FieldType::Time, "09:30:00", "09:30:00.000Z"),
            (FieldType::Multipicklist, "b;a", "a;b"),
            (FieldType::Textarea, "a\r\nb ", "a\nb"),
            (FieldType::String, " ", ""),
        ] {
            assert!(same(&field(type_.clone()), Some(a), Some(b)), "{type_:?}");
        }
        let text = field(FieldType::String);
        assert!(same(&text, None, Some("")));
        assert!(!same(&text, Some("02139"), Some("2139")));
        assert!(!same(&text, Some("Acme"), Some("ACME")));
        assert!(!same(&field(FieldType::Double), None, Some("0")));
    }

    #[test]
    fn a_value_of_the_wrong_type_is_refused() {
        for (type_, value) in [
            (FieldType::Int, json!("many")),
            (FieldType::Int, json!(1.5)),
            (FieldType::Double, json!(true)),
            (FieldType::Boolean, json!(1)),
            (FieldType::Date, json!("2026-02-30")),
            (FieldType::Date, json!("2026-01-31T09:30:00Z")),
            (FieldType::Date, json!(20_260_131)),
            (FieldType::Datetime, json!("2026-01-31T09:30:00")),
            (FieldType::Reference, json!("001")),
            (FieldType::String, json!({"Name": "x"})),
            (FieldType::String, json!(["x"])),
        ] {
            assert!(
                matches!(
                    to_cell(&field(type_.clone()), &value),
                    Err(RowProblem::WrongValue { .. })
                ),
                "{type_:?} {value}"
            );
        }
    }

    #[test]
    fn text_is_sent_as_given_and_numbers_as_plain_digits() {
        let text = field(FieldType::String);
        assert_eq!(to_cell(&text, &json!("02139")), Ok(Some("02139".into())));
        assert_eq!(to_cell(&text, &json!(42)), Ok(Some("42".into())));
        assert_eq!(to_cell(&text, &json!("  ")), Ok(None));
        assert_eq!(
            to_cell(&field(FieldType::Double), &json!(1e21)),
            Ok(Some("1000000000000000000000".into()))
        );
    }

    #[test]
    fn text_limits_are_checked() {
        let short = MockFieldDescribeBuilder::new("F__c", FieldType::String)
            .length(3)
            .build();
        assert_eq!(check_cell(&short, Some(" äöü ")), Ok(()));
        assert_eq!(check_cell(&short, None), Ok(()));
        // Salesforce stores one character for a CRLF.
        assert_eq!(check_cell(&short, Some("a\r\nb")), Ok(()));
        assert!(matches!(
            check_cell(&short, Some("four")),
            Err(RowProblem::TooLong {
                length: 4,
                max: 3,
                ..
            })
        ));
        assert!(matches!(
            check_cell(&field(FieldType::String), Some("#N/A")),
            Err(RowProblem::ReservedText(_))
        ));
    }

    #[test]
    fn a_restricted_picklist_takes_only_its_active_values() {
        let entry = |value: &str, active| PicklistValue {
            active,
            default_value: false,
            label: value.to_string(),
            valid_for: None,
            value: value.to_string(),
        };
        let mut picklist = MockFieldDescribeBuilder::new("F__c", FieldType::Multipicklist)
            .picklist_values(vec![entry("Hot", true), entry("Old", false)])
            .build();
        assert!(check_cell(&picklist, Some("Anything")).is_ok());
        picklist.restricted_picklist = true;
        assert!(check_cell(&picklist, Some("hot")).is_ok());
        for value in ["Old", "Hot;Cold"] {
            assert!(
                matches!(
                    check_cell(&picklist, Some(value)),
                    Err(RowProblem::NotInPicklist { .. })
                ),
                "{value}"
            );
        }
    }
}
