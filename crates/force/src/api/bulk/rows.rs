//! Reads CSV rows into records, with parent columns as nested structs.
//!
//! Bulk API 2.0 returns `SELECT Id, Owner.Name` as the columns `Id` and
//! `Owner.Name`, where REST returns a nested `Owner` object. The `csv` crate
//! does not nest, so an `Option` parent would read back as `None` with no error.
//!
//! Only rows that need it take the nested path. The `csv` crate still reads the
//! rest: files with no dotted column, and types that do not ask for a parent.

use std::cell::Cell;
use std::fmt;
use std::io::Read;
use std::marker::PhantomData;

use csv::StringRecord;
use serde::Deserialize;
use serde::de::value::{BorrowedStrDeserializer, StrDeserializer};
use serde::de::{self, DeserializeSeed, Deserializer, IntoDeserializer, MapAccess, Visitor};

/// An iterator over the records of a CSV file with a header row.
pub struct CsvRows<R, T> {
    reader: csv::Reader<R>,
    headers: Option<StringRecord>,
    has_parents: bool,
    row: StringRecord,
    _record: PhantomData<fn() -> T>,
}

impl<R: Read, T> CsvRows<R, T> {
    pub fn new(reader: R) -> Self {
        let mut reader = csv::Reader::from_reader(reader);
        // A read error here comes back from the first `next`.
        let headers = reader.headers().ok().cloned();
        let has_parents = headers.iter().flatten().any(|name| name.contains('.'));
        Self {
            reader,
            headers,
            has_parents,
            row: StringRecord::new(),
            _record: PhantomData,
        }
    }
}

impl<R: Read, T: for<'de> Deserialize<'de>> Iterator for CsvRows<R, T> {
    type Item = Result<T, csv::Error>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.reader.read_record(&mut self.row) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => return Some(Err(error)),
        }
        if self.has_parents
            && let Some(headers) = &self.headers
            && let Some(result) = read_nested(headers, &self.row)
        {
            return Some(result);
        }
        Some(self.row.deserialize(self.headers.as_ref()))
    }
}

/// Reads one row with nested parents. `None` means that `T` does not need
/// them, so the `csv` crate can read the row.
fn read_nested<T: for<'de> Deserialize<'de>>(
    headers: &StringRecord,
    row: &StringRecord,
) -> Option<Result<T, csv::Error>> {
    let not_needed = Cell::new(false);
    let columns = Columns {
        path: String::new(),
        cells: headers.iter().zip(row).collect(),
    };
    let result = T::deserialize(Root {
        columns,
        not_needed: &not_needed,
    });
    if not_needed.get() {
        return None;
    }
    Some(result.map_err(|error| {
        let line = row.position().map_or(0, csv::Position::line);
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("CSV deserialize error: line {line}: {error}"),
        )
        .into()
    }))
}

#[derive(Debug)]
struct RowError(String);

impl fmt::Display for RowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RowError {}

impl de::Error for RowError {
    fn custom<M: fmt::Display>(message: M) -> Self {
        Self(message.to_string())
    }
}

/// The columns at or below one relationship path.
struct Columns<'de> {
    /// Empty for the row, or a path that ends in a dot (`Owner.`).
    path: String,
    /// Names relative to `path`, with their values.
    cells: Vec<(&'de str, &'de str)>,
}

impl<'de> Columns<'de> {
    /// The parent names in these columns, in order.
    fn parents(&self) -> Vec<&'de str> {
        let mut parents = Vec::new();
        for (name, _) in &self.cells {
            if let Some((parent, _)) = name.split_once('.')
                && !parents.contains(&parent)
            {
                parents.push(parent);
            }
        }
        parents
    }

    fn parent(&self, parent: &str) -> Self {
        Self {
            path: format!("{}{parent}.", self.path),
            cells: self
                .cells
                .iter()
                .filter_map(|(name, value)| {
                    let below = name.strip_prefix(parent)?.strip_prefix('.')?;
                    Some((below, *value))
                })
                .collect(),
        }
    }

    /// Salesforce leaves every column empty when a record has no parent.
    fn is_empty(&self) -> bool {
        self.cells.iter().all(|(_, value)| value.is_empty())
    }

    /// Visits the entries for a struct that lists its fields.
    fn visit_struct<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RowError> {
        let mut entries: Vec<_> = self
            .cells
            .iter()
            .filter(|(name, _)| {
                fields.contains(name)
                    || !name
                        .split_once('.')
                        .is_some_and(|(parent, _)| fields.contains(&parent))
            })
            .map(|(name, value)| Entry::Cell(name, value))
            .collect();
        entries.extend(
            self.parents()
                .into_iter()
                .filter(|parent| fields.contains(parent))
                .map(Entry::Parent),
        );
        visitor.visit_map(Entries::new(self, entries, Parents::Always))
    }

    /// Visits the entries for a map, or for a struct with a flattened field.
    /// Both arrive here, and only their keys tell them apart.
    fn visit_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        let mut entries: Vec<_> = self
            .cells
            .iter()
            .map(|(name, value)| Entry::Cell(name, value))
            .collect();
        entries.extend(self.parents().into_iter().map(Entry::Parent));
        visitor.visit_map(Entries::new(self, entries, Parents::ForStructs))
    }

    /// Visits the entries as nested data, for a type that takes any shape.
    fn visit_tree<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        let mut entries: Vec<_> = self
            .cells
            .iter()
            .filter(|(name, _)| !name.contains('.'))
            .map(|(name, value)| Entry::Cell(name, value))
            .collect();
        entries.extend(self.parents().into_iter().map(Entry::Parent));
        visitor.visit_map(Entries::new(self, entries, Parents::Always))
    }
}

/// A whole row. A record type is a struct or a map; for anything else, and for a
/// struct that reads no parent, it sets `not_needed` and gives up.
struct Root<'de, 'a> {
    columns: Columns<'de>,
    not_needed: &'a Cell<bool>,
}

impl Root<'_, '_> {
    fn give_up<T>(&self) -> Result<T, RowError> {
        self.not_needed.set(true);
        Err(RowError(String::new()))
    }
}

impl<'de> Deserializer<'de> for Root<'de, '_> {
    type Error = RowError;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, RowError> {
        self.give_up()
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RowError> {
        if !self.columns.parents().iter().any(|p| fields.contains(p)) {
            return self.give_up();
        }
        self.columns.visit_struct(fields, visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        self.columns.visit_map(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RowError> {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf option unit unit_struct seq tuple tuple_struct enum identifier
        ignored_any
    }
}

/// A parent record.
struct ParentRecord<'de> {
    columns: Columns<'de>,
}

impl<'de> Deserializer<'de> for ParentRecord<'de> {
    type Error = RowError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        if self.columns.is_empty() {
            return visitor.visit_unit();
        }
        self.columns.visit_tree(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        if self.columns.is_empty() {
            return visitor.visit_none();
        }
        visitor.visit_some(self)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RowError> {
        self.columns.visit_struct(fields, visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        self.columns.visit_map(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RowError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf unit unit_struct seq tuple tuple_struct enum identifier
    }
}

#[derive(Clone, Copy)]
enum Entry<'de> {
    Cell(&'de str, &'de str),
    Parent(&'de str),
}

/// When to visit [`Entry::Parent`].
#[derive(Clone, Copy, PartialEq)]
enum Parents {
    Always,
    /// Only if the keys are read as struct fields. A map keeps its flat columns.
    ForStructs,
}

struct Entries<'de> {
    columns: Columns<'de>,
    rest: std::vec::IntoIter<Entry<'de>>,
    current: Option<Entry<'de>>,
    parents: Parents,
    reads_fields: Cell<bool>,
}

impl<'de> Entries<'de> {
    fn new(columns: Columns<'de>, entries: Vec<Entry<'de>>, parents: Parents) -> Self {
        Self {
            columns,
            rest: entries.into_iter(),
            current: None,
            parents,
            reads_fields: Cell::new(false),
        }
    }
}

impl<'de> MapAccess<'de> for Entries<'de> {
    type Error = RowError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, RowError> {
        self.current = self.rest.next();
        let name = match self.current {
            None => return Ok(None),
            // Cells come first, so by now the keys have shown what they are.
            Some(Entry::Parent(_))
                if self.parents == Parents::ForStructs && !self.reads_fields.get() =>
            {
                return Ok(None);
            }
            Some(Entry::Cell(name, _) | Entry::Parent(name)) => name,
        };
        seed.deserialize(Key {
            name,
            reads_fields: &self.reads_fields,
        })
        .map(Some)
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<S::Value, RowError> {
        match self.current.take() {
            Some(Entry::Cell(name, value)) => seed.deserialize(CellValue(value)).map_err(|error| {
                RowError(format!("column `{}{name}`: {error}", self.columns.path))
            }),
            Some(Entry::Parent(name)) => seed.deserialize(ParentRecord {
                columns: self.columns.parent(name),
            }),
            None => Err(de::Error::custom("value read before its key")),
        }
    }
}

/// A map key. serde reads the keys of a struct as identifiers.
struct Key<'de, 'a> {
    name: &'de str,
    reads_fields: &'a Cell<bool>,
}

impl<'de> Deserializer<'de> for Key<'de, '_> {
    type Error = RowError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        BorrowedStrDeserializer::new(self.name).deserialize_any(visitor)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        self.reads_fields.set(true);
        self.deserialize_any(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RowError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RowError> {
        BorrowedStrDeserializer::new(self.name).deserialize_enum(name, variants, visitor)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
        byte_buf option unit unit_struct seq tuple tuple_struct map struct ignored_any
    }
}

/// One value, read by the same rules as the `csv` crate.
struct CellValue<'de>(&'de str);

macro_rules! parse {
    ($($method:ident $visit:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
            visitor.$visit(self.0.parse().map_err(de::Error::custom)?)
        }
    )*};
}

impl<'de> Deserializer<'de> for CellValue<'de> {
    type Error = RowError;

    parse! {
        deserialize_bool visit_bool
        deserialize_i8 visit_i8
        deserialize_i16 visit_i16
        deserialize_i32 visit_i32
        deserialize_i64 visit_i64
        deserialize_i128 visit_i128
        deserialize_u8 visit_u8
        deserialize_u16 visit_u16
        deserialize_u32 visit_u32
        deserialize_u64 visit_u64
        deserialize_u128 visit_u128
        deserialize_f32 visit_f32
        deserialize_f64 visit_f64
        deserialize_char visit_char
    }

    /// Guesses the type from the text.
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        let text = self.0;
        if let Ok(value) = text.parse::<bool>() {
            visitor.visit_bool(value)
        } else if let Ok(value) = text.parse::<u64>() {
            visitor.visit_u64(value)
        } else if let Ok(value) = text.parse::<i64>() {
            visitor.visit_i64(value)
        } else if let Ok(value) = text.parse::<u128>() {
            visitor.visit_u128(value)
        } else if let Ok(value) = text.parse::<i128>() {
            visitor.visit_i128(value)
        } else if let Ok(value) = text.parse::<f64>() {
            visitor.visit_f64(value)
        } else {
            visitor.visit_borrowed_str(text)
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        if self.0.is_empty() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_borrowed_str(self.0)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_borrowed_str(self.0)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_borrowed_bytes(self.0.as_bytes())
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RowError> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RowError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RowError> {
        let text: StrDeserializer<'_, RowError> = self.0.into_deserializer();
        text.deserialize_enum(name, variants, visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        seq tuple tuple_struct map struct identifier
    }
}
