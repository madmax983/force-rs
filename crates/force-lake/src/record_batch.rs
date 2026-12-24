//! Assembly of Arrow [`RecordBatch`] values from Salesforce JSON records.
//!
//! Given an Arrow [`SchemaRef`] (derived from a Salesforce describe via
//! [`crate::schema_map`]) and a slice of Salesforce records as
//! [`serde_json::Value`], this module builds a columnar [`RecordBatch`] ready for
//! Parquet encoding.
//!
//! # Value conversion
//!
//! * Missing keys and JSON `null` become Arrow nulls.
//! * `Utf8` accepts JSON strings directly; other scalar JSON values are
//!   stringified.
//! * `Int32` / `Int64` / `Float64` / `Boolean` read the corresponding JSON scalar.
//! * `Decimal128(p, s)` parses the numeric string without floating-point loss.
//! * `Date32` parses Salesforce dates (`YYYY-MM-DD`) into day counts since the
//!   Unix epoch.
//! * `Timestamp(Microsecond, +00:00)` parses Salesforce datetimes such as
//!   `2024-01-15T10:30:00.000+0000` into UTC microseconds.
//! * Date, time and datetime columns also take a JSON number, the form change
//!   events on the Pub/Sub API use: epoch milliseconds for a datetime,
//!   milliseconds past midnight for a time, and for a date either days since
//!   the epoch (under one million) or epoch milliseconds.
//! * `Binary` / `LargeBinary` store the raw UTF-8 bytes of the (base64) string value.

use std::collections::HashMap;
use std::sync::Arc;

use arrow_array::builder::{
    BinaryBuilder, BooleanBuilder, Date32Builder, Decimal128Builder, Float64Builder, Int32Builder,
    Int64Builder, LargeBinaryBuilder, StringBuilder, Time64MicrosecondBuilder,
    TimestampMicrosecondBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use arrow_schema::{DataType, SchemaRef, TimeUnit};
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use serde_json::Value;

use crate::error::{LakeError, Result};

const MICROS_PER_SECOND: i64 = 1_000_000;
const SECONDS_PER_DAY: i64 = 86_400;
const MILLIS_PER_DAY: i64 = SECONDS_PER_DAY * 1_000;
/// A date number below this is a day count (year 4707 and earlier); at or
/// above it, epoch milliseconds (any instant after 1970-01-01T00:16:40Z).
const EPOCH_DAYS_LIMIT: i64 = 1_000_000;

/// Builds a [`RecordBatch`] from Salesforce JSON records against an Arrow schema.
///
/// # Errors
///
/// Returns [`LakeError::RecordMapping`] if a value cannot be converted to the
/// column's declared Arrow type, or [`LakeError::Arrow`] if the assembled arrays
/// fail Arrow's batch validation.
pub fn build_record_batch(schema: &SchemaRef, records: &[Value]) -> Result<RecordBatch> {
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(schema.fields().len());
    let rows = records.len();

    for field in schema.fields() {
        let name = field.name();
        let cells = records.iter().map(|record| record.get(name));
        let array = build_column(name, field.data_type(), rows, cells)?;
        columns.push(array);
    }

    RecordBatch::try_new(Arc::clone(schema), columns).map_err(LakeError::from)
}

/// Turns one Bulk API CSV row into the JSON record [`build_record_batch`] takes.
///
/// CSV has no types, so each cell is read as its column's type and never guessed:
/// a postal code of `02139` stays text. An empty cell is null.
pub(crate) fn record_from_csv_row(
    schema: &SchemaRef,
    mut row: HashMap<String, String>,
) -> Result<Value> {
    let mut record = serde_json::Map::with_capacity(row.len());
    for field in schema.fields() {
        let name = field.name();
        let Some(cell) = row.remove(name).filter(|cell| !cell.is_empty()) else {
            continue;
        };
        record.insert(name.clone(), typed_cell(name, field.data_type(), cell)?);
    }
    Ok(Value::Object(record))
}

fn typed_cell(name: &str, data_type: &DataType, cell: String) -> Result<Value> {
    let typed = match data_type {
        DataType::Int32 | DataType::Int64 => cell.parse::<i64>().ok().map(Value::from),
        DataType::Float64 => cell
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number),
        DataType::Boolean => cell.parse::<bool>().ok().map(Value::Bool),
        // The other columns are built from text.
        _ => return Ok(Value::String(cell)),
    };
    typed.ok_or_else(|| {
        LakeError::record_mapping(name, format!("expected {data_type}, got `{cell}`"))
    })
}

/// Cheap per-row byte estimate for variable-length string/binary buffers.
const AVG_VALUE_LEN: usize = 16;

/// Builds a single Arrow column array from the JSON cells for one field.
///
/// `rows` is the number of records being assembled; it pre-sizes each builder's
/// buffers so no reallocation/copy occurs as values are appended.
fn build_column<'a, I>(name: &str, data_type: &DataType, rows: usize, cells: I) -> Result<ArrayRef>
where
    I: Iterator<Item = Option<&'a Value>>,
{
    match data_type {
        DataType::Utf8 => {
            let mut builder = StringBuilder::with_capacity(rows, rows * AVG_VALUE_LEN);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(Value::String(s)) => builder.append_value(s),
                    Some(other) => builder.append_value(other.to_string()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Int32 => {
            let mut builder = Int32Builder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => builder.append_value(parse_i32(name, value)?),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Int64 => {
            let mut builder = Int64Builder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => builder.append_value(value.as_i64().ok_or_else(|| {
                        LakeError::record_mapping(name, format!("expected 64-bit int, got {value}"))
                    })?),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Float64 => {
            let mut builder = Float64Builder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => builder.append_value(parse_f64(name, value)?),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Boolean => {
            let mut builder = BooleanBuilder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(Value::Bool(b)) => builder.append_value(*b),
                    Some(other) => {
                        return Err(LakeError::record_mapping(
                            name,
                            format!("expected boolean, got {other}"),
                        ));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Decimal128(precision, scale) => {
            let mut builder = Decimal128Builder::with_capacity(rows)
                .with_precision_and_scale(*precision, *scale)
                .map_err(LakeError::from)?;
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => {
                        builder.append_value(parse_decimal(name, value, i32::from(*scale))?);
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Date32 => {
            let mut builder = Date32Builder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => builder.append_value(parse_date32(name, value)?),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Time64(TimeUnit::Microsecond) => {
            let mut builder = Time64MicrosecondBuilder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => builder.append_value(parse_time_micros(name, value)?),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        DataType::Timestamp(TimeUnit::Microsecond, tz) => {
            let mut builder = TimestampMicrosecondBuilder::with_capacity(rows);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(value) => builder.append_value(parse_timestamp_micros(name, value)?),
                }
            }
            let array = match tz {
                Some(zone) => builder.finish().with_timezone(zone.clone()),
                None => builder.finish(),
            };
            Ok(Arc::new(array))
        }
        DataType::Binary => {
            let mut builder = BinaryBuilder::with_capacity(rows, rows * AVG_VALUE_LEN);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(Value::String(s)) => builder.append_value(s.as_bytes()),
                    Some(other) => builder.append_value(other.to_string().as_bytes()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        // iceberg-rust maps the Iceberg `binary` type to this one.
        DataType::LargeBinary => {
            let mut builder = LargeBinaryBuilder::with_capacity(rows, rows * AVG_VALUE_LEN);
            for cell in cells {
                match non_null(cell) {
                    None => builder.append_null(),
                    Some(Value::String(s)) => builder.append_value(s.as_bytes()),
                    Some(other) => builder.append_value(other.to_string().as_bytes()),
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        other => Err(LakeError::record_mapping(
            name,
            format!("unsupported Arrow type `{other}` for Salesforce snapshot"),
        )),
    }
}

/// Returns `Some(value)` for a present, non-null JSON cell, else `None`.
fn non_null(cell: Option<&Value>) -> Option<&Value> {
    match cell {
        Some(Value::Null) | None => None,
        Some(value) => Some(value),
    }
}

fn parse_i32(name: &str, value: &Value) -> Result<i32> {
    value
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(|| LakeError::record_mapping(name, format!("expected 32-bit int, got {value}")))
}

fn parse_f64(name: &str, value: &Value) -> Result<f64> {
    value
        .as_f64()
        .ok_or_else(|| LakeError::record_mapping(name, format!("expected float, got {value}")))
}

/// Parses a decimal JSON scalar into an unscaled `i128` for `Decimal128`.
///
/// Avoids floating-point conversion by shifting the decimal point directly.
fn parse_decimal(name: &str, value: &Value, scale: i32) -> Result<i128> {
    // Borrow the string directly; only stringify the numeric case.
    let owned;
    let text: &str = match value {
        Value::String(s) => s,
        Value::Number(n) => {
            owned = n.to_string();
            &owned
        }
        other => {
            return Err(LakeError::record_mapping(
                name,
                format!("expected decimal, got {other}"),
            ));
        }
    };
    parse_decimal_str(text, scale)
        .ok_or_else(|| LakeError::record_mapping(name, format!("invalid decimal `{text}`")))
}

/// The most powers of ten an exponent can move a value that fits `Decimal128`.
const MAX_EXPONENT: i32 = 76;

/// Parses `[+-]digits[.digits][E[+-]digits]` into an unscaled `i128`. Digits past
/// `scale` are cut off. Bulk API CSV writes large numbers as `1.39E8`.
fn parse_decimal_str(text: &str, scale: i32) -> Option<i128> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (unsigned, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    let mut digits = format!("{int_part}{frac_part}");
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if digits.bytes().all(|b| b == b'0') {
        return Some(0);
    }
    if exponent.abs() > MAX_EXPONENT {
        return None;
    }

    // Move the decimal point right by `scale` and by the exponent.
    let end = i32::try_from(int_part.len()).ok()? + exponent + scale;
    let end = usize::try_from(end).unwrap_or(0);
    if end == 0 {
        return Some(0);
    }
    while digits.len() < end {
        digits.push('0');
    }
    digits.truncate(end);
    let magnitude: i128 = digits.parse().ok()?;
    Some(if negative { -magnitude } else { magnitude })
}

/// Parses a Salesforce date (`YYYY-MM-DD`) into days since the Unix epoch.
fn parse_date32(name: &str, value: &Value) -> Result<i32> {
    if let Some(number) = value.as_i64() {
        let days = if number.abs() < EPOCH_DAYS_LIMIT {
            number
        } else {
            number.div_euclid(MILLIS_PER_DAY)
        };
        return i32::try_from(days)
            .map_err(|_| LakeError::record_mapping(name, format!("date {number} out of range")));
    }
    let text = value.as_str().ok_or_else(|| {
        LakeError::record_mapping(name, format!("expected date string, got {value}"))
    })?;
    let date = match parse_ymd_fast(text.as_bytes()) {
        Some(date) => date,
        None => text
            .parse::<Date>()
            .map_err(|e| LakeError::record_mapping(name, format!("invalid date `{text}`: {e}")))?,
    };
    i32::try_from(days_since_epoch(date))
        .map_err(|_| LakeError::record_mapping(name, format!("date `{text}` out of range")))
}

/// Fast path for the fixed `YYYY-MM-DD` shape Salesforce always emits for
/// Date fields. Parsing the known-fixed shape directly via byte slicing skips
/// the general ISO 8601 parser, which shows up as real, non-trivial cost when
/// parsing thousands of dates in a batch. Returns `None` for anything that doesn't match
/// this exact shape (including a not-actually-valid calendar date) so the
/// caller falls back to the general parser, which preserves the exact
/// original error behavior for irregular input.
fn parse_ymd_fast(bytes: &[u8]) -> Option<Date> {
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if !bytes[0..4]
        .iter()
        .chain(&bytes[5..7])
        .chain(&bytes[8..10])
        .all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i16 = std::str::from_utf8(&bytes[0..4]).ok()?.parse().ok()?;
    let month: i8 = std::str::from_utf8(&bytes[5..7]).ok()?.parse().ok()?;
    let day: i8 = std::str::from_utf8(&bytes[8..10]).ok()?.parse().ok()?;
    Date::new(year, month, day).ok()
}

/// Whole days between the Unix epoch and `date` (negative before 1970).
///
/// Civil days are exactly 24 hours, so the division is exact.
fn days_since_epoch(date: Date) -> i64 {
    const UNIX_EPOCH: Date = Date::constant(1970, 1, 1);
    date.duration_since(UNIX_EPOCH).as_secs() / SECONDS_PER_DAY
}

/// Parses a Salesforce time (`HH:MM:SS(.fff)?Z?`) into microseconds past midnight.
fn parse_time_micros(name: &str, value: &Value) -> Result<i64> {
    if let Some(millis) = value.as_i64() {
        if !(0..MILLIS_PER_DAY).contains(&millis) {
            return Err(LakeError::record_mapping(
                name,
                format!("time {millis} ms is outside one day"),
            ));
        }
        return Ok(millis * 1_000);
    }
    let text = value.as_str().ok_or_else(|| {
        LakeError::record_mapping(name, format!("expected time string, got {value}"))
    })?;
    let trimmed = text.trim_end_matches('Z');
    let time = trimmed
        .parse::<Time>()
        .map_err(|e| LakeError::record_mapping(name, format!("invalid time `{text}`: {e}")))?;
    let secs =
        i64::from(time.hour()) * 3600 + i64::from(time.minute()) * 60 + i64::from(time.second());
    let micros = i64::from(time.subsec_nanosecond() / 1_000);
    Ok(secs * MICROS_PER_SECOND + micros)
}

/// Parses a Salesforce datetime into UTC microseconds since the Unix epoch.
fn parse_timestamp_micros(name: &str, value: &Value) -> Result<i64> {
    if let Some(millis) = value.as_i64() {
        return millis.checked_mul(1_000).ok_or_else(|| {
            LakeError::record_mapping(name, format!("datetime {millis} ms out of range"))
        });
    }
    let text = value.as_str().ok_or_else(|| {
        LakeError::record_mapping(name, format!("expected datetime string, got {value}"))
    })?;
    if let Some(micros) = parse_sf_datetime_fast(text) {
        return Ok(micros);
    }
    // jiff accepts both RFC 3339 (`Z` / `+HH:MM`) and the Salesforce
    // `+HHMM` offset form, normalizing to UTC.
    let parsed = text
        .parse::<Timestamp>()
        .map_err(|e| LakeError::record_mapping(name, format!("invalid datetime `{text}`: {e}")))?;
    Ok(parsed.as_microsecond())
}

/// Fast path for the fixed `YYYY-MM-DDTHH:MM:SS.mmm+HHMM` (or `-HHMM`) shape
/// the Salesforce REST/Bulk APIs emit for datetime fields (millisecond
/// precision, sign-and-4-digit UTC offset, no colon in the offset). Parsing
/// the known-fixed shape directly via byte slicing skips the general
/// ISO 8601 parser -- real, non-trivial cost when parsing thousands of
/// timestamps in a batch. Returns `None` for anything that doesn't match this
/// exact shape (or is out of range) so the caller falls back to the general
/// parser above, which owns the error reporting (and handles `Z`-suffixed /
/// colon-offset input).
fn parse_sf_datetime_fast(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 28
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'.'
    {
        return None;
    }
    let date = parse_ymd_fast(&bytes[0..10])?;
    if !bytes[11..13].iter().all(u8::is_ascii_digit)
        || !bytes[14..16].iter().all(u8::is_ascii_digit)
        || !bytes[17..19].iter().all(u8::is_ascii_digit)
        || !bytes[20..23].iter().all(u8::is_ascii_digit)
        || !bytes[24..28].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let sign: i64 = match bytes[23] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let hour: i64 = std::str::from_utf8(&bytes[11..13]).ok()?.parse().ok()?;
    let minute: i64 = std::str::from_utf8(&bytes[14..16]).ok()?.parse().ok()?;
    let second: i64 = std::str::from_utf8(&bytes[17..19]).ok()?.parse().ok()?;
    let millis: i64 = std::str::from_utf8(&bytes[20..23]).ok()?.parse().ok()?;
    let offset_hh: i64 = std::str::from_utf8(&bytes[24..26]).ok()?.parse().ok()?;
    let offset_mm: i64 = std::str::from_utf8(&bytes[26..28]).ok()?.parse().ok()?;
    if !(0..24).contains(&offset_hh) || !(0..60).contains(&offset_mm) {
        return None;
    }

    if !(0..24).contains(&hour) || !(0..60).contains(&minute) || !(0..60).contains(&second) {
        return None;
    }
    let local_seconds = days_since_epoch(date)
        .checked_mul(SECONDS_PER_DAY)?
        .checked_add(hour * 3600 + minute * 60 + second)?;
    let local_micros = local_seconds.checked_mul(MICROS_PER_SECOND)?;
    let offset_micros = sign
        .checked_mul(
            offset_hh
                .checked_mul(3600)?
                .checked_add(offset_mm.checked_mul(60)?)?,
        )?
        .checked_mul(MICROS_PER_SECOND)?;
    local_micros
        .checked_sub(offset_micros)?
        .checked_add(millis.checked_mul(1000)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow_array::{
        Array, BooleanArray, Date32Array, Decimal128Array, Int32Array, StringArray,
        TimestampMicrosecondArray,
    };
    use arrow_schema::{Field, Schema};
    use serde_json::json;

    fn schema() -> SchemaRef {
        Arc::new(Schema::new(vec![
            Field::new("Id", DataType::Utf8, false),
            Field::new("Amount", DataType::Decimal128(18, 2), true),
            Field::new("Employees", DataType::Int32, true),
            Field::new("IsWon", DataType::Boolean, true),
            Field::new("CloseDate", DataType::Date32, true),
            Field::new(
                "CreatedDate",
                DataType::Timestamp(TimeUnit::Microsecond, Some("+00:00".into())),
                true,
            ),
        ]))
    }

    #[test]
    fn builds_batch_with_values_and_nulls() {
        let records = vec![
            json!({
                "Id": "001aaa",
                "Amount": "1234.56",
                "Employees": 42,
                "IsWon": true,
                "CloseDate": "2024-01-15",
                "CreatedDate": "2024-01-15T10:30:00.000+0000"
            }),
            json!({
                "Id": "001bbb",
                "Amount": null,
                "IsWon": false,
                "CreatedDate": "2024-06-30T23:59:59.500Z"
            }),
        ];

        let batch = build_record_batch(&schema(), &records).expect("batch builds");
        assert_eq!(batch.num_rows(), 2);
        assert_eq!(batch.num_columns(), 6);

        let ids = batch
            .column(0)
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("string column");
        assert_eq!(ids.value(0), "001aaa");
        assert_eq!(ids.value(1), "001bbb");

        let amounts = batch
            .column(1)
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .expect("decimal column");
        // 1234.56 scaled by 10^2 = 123456
        assert_eq!(amounts.value(0), 123_456_i128);
        assert!(amounts.is_null(1));

        let employees = batch
            .column(2)
            .as_any()
            .downcast_ref::<Int32Array>()
            .expect("int column");
        assert_eq!(employees.value(0), 42);
        assert!(employees.is_null(1));

        let won = batch
            .column(3)
            .as_any()
            .downcast_ref::<BooleanArray>()
            .expect("bool column");
        assert!(won.value(0));
        assert!(!won.value(1));

        let close = batch
            .column(4)
            .as_any()
            .downcast_ref::<Date32Array>()
            .expect("date column");
        // 2024-01-15 is 19737 days after the Unix epoch.
        assert_eq!(close.value(0), 19_737);
        assert!(close.is_null(1));

        let created = batch
            .column(5)
            .as_any()
            .downcast_ref::<TimestampMicrosecondArray>()
            .expect("timestamp column");
        // 2024-01-15T10:30:00Z
        assert_eq!(created.value(0), 1_705_314_600_000_000);
        // .500 fractional second preserved.
        assert_eq!(created.value(1) % MICROS_PER_SECOND, 500_000);
    }

    #[test]
    fn builds_float_column_and_numeric_decimal() {
        use arrow_array::Float64Array;

        let schema = Arc::new(Schema::new(vec![
            Field::new("Score", DataType::Float64, true),
            // Same Decimal column, but fed a JSON number (not a string) below,
            // exercising the `Value::Number` borrow path in `parse_decimal`.
            Field::new("Amount", DataType::Decimal128(18, 2), true),
        ]));

        let records = vec![
            json!({ "Score": 2.5, "Amount": 12.34 }),
            json!({ "Score": null, "Amount": "56.78" }),
        ];

        let batch = build_record_batch(&schema, &records).expect("batch builds");
        assert_eq!(batch.num_rows(), 2);
        assert_eq!(batch.num_columns(), 2);

        let scores = batch
            .column(0)
            .as_any()
            .downcast_ref::<Float64Array>()
            .expect("float column");
        assert!((scores.value(0) - 2.5).abs() < f64::EPSILON);
        assert!(scores.is_null(1));

        let amounts = batch
            .column(1)
            .as_any()
            .downcast_ref::<Decimal128Array>()
            .expect("decimal column");
        // 12.34 (JSON number) scaled by 10^2 = 1234
        assert_eq!(amounts.value(0), 1_234_i128);
        // 56.78 (JSON string) scaled by 10^2 = 5678
        assert_eq!(amounts.value(1), 5_678_i128);
    }

    #[test]
    fn negative_decimal_parses() {
        assert_eq!(parse_decimal_str("-12.5", 2), Some(-1250));
        assert_eq!(parse_decimal_str("0.01", 2), Some(1));
        assert_eq!(parse_decimal_str("100", 2), Some(10_000));
        assert_eq!(parse_decimal_str("abc", 2), None);
    }

    #[test]
    fn decimal_with_an_exponent_parses() {
        assert_eq!(parse_decimal_str("1.39E8", 2), Some(13_900_000_000));
        assert_eq!(parse_decimal_str("-1.5e+3", 2), Some(-150_000));
        assert_eq!(parse_decimal_str("12.5E-1", 2), Some(125));
        assert_eq!(parse_decimal_str("1.23456E2", 2), Some(12_345));
        assert_eq!(parse_decimal_str("5E-4", 2), Some(0));
        assert_eq!(parse_decimal_str("0E400", 2), Some(0));
        for bad in ["E5", "1E", "1E+-5", "1E5.0", "1E400", "1E2147483647"] {
            assert_eq!(parse_decimal_str(bad, 2), None, "{bad}");
        }
    }

    #[test]
    fn parse_ymd_fast_rejects_malformed_shapes() {
        // Wrong length.
        assert_eq!(parse_ymd_fast(b"2024-01-1"), None);
        assert_eq!(parse_ymd_fast(b"2024-01-155"), None);
        // Dashes in the wrong place.
        assert_eq!(parse_ymd_fast(b"2024/01/15"), None);
        // Non-digit characters.
        assert_eq!(parse_ymd_fast(b"202x-01-15"), None);
        // Shape-valid but not a real calendar date.
        assert_eq!(parse_ymd_fast(b"2024-02-30"), None);
        assert_eq!(parse_ymd_fast(b"2024-13-01"), None);
        // Shape-valid, real date: matches what the general parser produces.
        assert_eq!(
            parse_ymd_fast(b"2024-01-15"),
            "2024-01-15".parse::<Date>().ok()
        );
    }

    #[test]
    fn parse_sf_datetime_fast_rejects_malformed_shapes() {
        // Wrong length (this is also the `Z`-suffixed / colon-offset case,
        // which falls back to the already-efficient RFC 3339 fast path).
        assert_eq!(parse_sf_datetime_fast("2024-06-30T23:59:59.500Z"), None);
        // Missing/misplaced separators.
        assert_eq!(parse_sf_datetime_fast("2024-01-15 10:30:00.000+0000"), None);
        assert_eq!(parse_sf_datetime_fast("2024-01-15T10-30-00.000+0000"), None);
        assert_eq!(parse_sf_datetime_fast("2024-01-15T10:30:00,000+0000"), None);
        // Non-digit time component.
        assert_eq!(parse_sf_datetime_fast("2024-01-15Tab:30:00.000+0000"), None);
        // Invalid calendar date in the date portion.
        assert_eq!(parse_sf_datetime_fast("2024-02-30T10:30:00.000+0000"), None);
        // Invalid sign byte.
        assert_eq!(parse_sf_datetime_fast("2024-01-15T10:30:00.000~0000"), None);
        // Shape- and range-valid: matches the value builds_batch_with_values_and_nulls
        // already asserts for the same input via the public build_record_batch path.
        assert_eq!(
            parse_sf_datetime_fast("2024-01-15T10:30:00.000+0000"),
            Some(1_705_314_600_000_000)
        );
    }

    #[test]
    fn fast_datetime_path_agrees_with_general_parser() {
        for text in [
            "2024-01-15T10:30:00.000+0000",
            "2024-01-15T10:30:00.123-0700",
            "2024-02-29T23:59:59.999+0530",
            "1969-12-31T23:59:59.001+0000",
            "1900-03-01T00:00:00.000-1200",
        ] {
            let general = text
                .parse::<Timestamp>()
                .map(Timestamp::as_microsecond)
                .ok();
            assert!(general.is_some(), "general parser rejected {text}");
            assert_eq!(parse_sf_datetime_fast(text), general, "{text}");
        }
        // Out-of-range clock fields fall back instead of wrapping.
        assert_eq!(parse_sf_datetime_fast("2024-01-15T24:00:00.000+0000"), None);
        assert_eq!(parse_sf_datetime_fast("2024-01-15T10:60:00.000+0000"), None);
        assert_eq!(parse_sf_datetime_fast("2024-01-15T10:30:60.000+0000"), None);
    }

    #[test]
    fn general_datetime_parser_handles_rfc3339_forms() {
        let value = json!("2024-01-15T10:30:00.5Z");
        assert_eq!(
            parse_timestamp_micros("CreatedDate", &value).ok(),
            Some(1_705_314_600_500_000)
        );
        let value = json!("2024-01-15T03:30:00-07:00");
        assert_eq!(
            parse_timestamp_micros("CreatedDate", &value).ok(),
            Some(1_705_314_600_000_000)
        );
        assert!(parse_timestamp_micros("CreatedDate", &json!("2024-01-15T10:30:00")).is_err());
    }

    #[test]
    fn date_and_time_parsing_cover_edges() {
        assert_eq!(parse_date32("D", &json!("1970-01-01")).ok(), Some(0));
        assert_eq!(parse_date32("D", &json!("1969-12-31")).ok(), Some(-1));
        assert_eq!(parse_date32("D", &json!("2024-01-15")).ok(), Some(19_737));
        assert!(parse_date32("D", &json!("2024-02-30")).is_err());
        assert!(parse_date32("D", &json!(true)).is_err());
        // Change events send numbers: days, or epoch milliseconds.
        assert_eq!(parse_date32("D", &json!(19_737)).ok(), Some(19_737));
        assert_eq!(parse_date32("D", &json!(-1)).ok(), Some(-1));
        assert_eq!(
            parse_date32("D", &json!(1_705_276_800_000_i64)).ok(),
            Some(19_737)
        );
        assert_eq!(parse_date32("D", &json!(-86_400_000_i64)).ok(), Some(-1));
        assert!(parse_date32("D", &json!(i64::MAX)).is_err());

        assert_eq!(parse_time_micros("T", &json!("00:00:00")).ok(), Some(0));
        assert_eq!(
            parse_time_micros("T", &json!("10:30:00.123Z")).ok(),
            Some(37_800_123_000)
        );
        assert!(parse_time_micros("T", &json!("25:00:00")).is_err());
        assert_eq!(
            parse_time_micros("T", &json!(37_800_123)).ok(),
            Some(37_800_123_000)
        );
        assert!(parse_time_micros("T", &json!(86_400_000)).is_err());
        assert!(parse_time_micros("T", &json!(-1)).is_err());
        assert!(parse_time_micros("T", &json!(1.5)).is_err());
    }

    #[test]
    fn timestamps_take_epoch_milliseconds() {
        assert_eq!(
            parse_timestamp_micros("TS", &json!(1_712_693_965_000_i64)).ok(),
            Some(1_712_693_965_000_000)
        );
        assert!(parse_timestamp_micros("TS", &json!(i64::MAX)).is_err());
        assert!(parse_timestamp_micros("TS", &json!(1.5)).is_err());
    }

    #[test]
    fn builds_the_binary_column_iceberg_maps_to() {
        use arrow_array::LargeBinaryArray;

        let schema: SchemaRef = Arc::new(Schema::new(vec![Field::new(
            "Body",
            DataType::LargeBinary,
            true,
        )]));
        let batch = build_record_batch(&schema, &[json!({"Body": "aGk="}), json!({})]).unwrap();
        let col = batch
            .column(0)
            .as_any()
            .downcast_ref::<LargeBinaryArray>()
            .unwrap();
        assert_eq!(col.value(0), b"aGk=");
        assert!(col.is_null(1));
    }

    #[test]
    fn builds_int64_column() {
        let schema: SchemaRef = Arc::new(Schema::new(vec![Field::new("N", DataType::Int64, true)]));
        let batch = build_record_batch(
            &schema,
            &[
                json!({"N": 5_000_000_000_i64}),
                json!({"N": null}),
                json!({}),
            ],
        )
        .unwrap();
        let col = batch
            .column(0)
            .as_any()
            .downcast_ref::<arrow_array::Int64Array>()
            .unwrap();
        assert_eq!(col.value(0), 5_000_000_000);
        assert!(col.is_null(1) && col.is_null(2));
        let err = build_record_batch(&schema, &[json!({"N": "x"})]).unwrap_err();
        assert!(err.to_string().contains("64-bit"), "{err}");
    }

    #[test]
    fn rejects_out_of_range_offset_instead_of_silently_shifting() {
        // Shape-valid (28 bytes, right separators/digit positions) but the
        // offset hour/minute are out of range. The fast path must bail out
        // to `None` rather than computing a silently-wrong timestamp; the
        // general parser it falls back to also rejects this as invalid.
        assert_eq!(parse_sf_datetime_fast("2024-01-15T10:30:00.000+9999"), None);

        let schema = Arc::new(Schema::new(vec![Field::new(
            "CreatedDate",
            DataType::Timestamp(TimeUnit::Microsecond, Some("+00:00".into())),
            true,
        )]));
        let records = vec![json!({ "CreatedDate": "2024-01-15T10:30:00.000+9999" })];
        let err = build_record_batch(&schema, &records).expect_err("invalid offset must error");
        assert!(err.to_string().contains("CreatedDate"));
    }
}
