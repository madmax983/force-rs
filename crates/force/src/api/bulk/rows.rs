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
use serde::de::{
    self, DeserializeSeed, Deserializer, IntoDeserializer, MapAccess, Unexpected, Visitor,
};

/// An iterator over the records of a CSV file with a header row.
pub struct CsvRows<R, T> {
    reader: csv::Reader<R>,
    /// The first `next` reports a header row that did not read, and then stops.
    /// Without its header, a row would be read by position.
    headers: Result<StringRecord, Option<csv::Error>>,
    has_parents: bool,
    row: StringRecord,
    _record: PhantomData<fn() -> T>,
}

impl<R: Read, T> CsvRows<R, T> {
    pub fn new(reader: R) -> Self {
        let mut reader = csv::Reader::from_reader(reader);
        let headers = reader.headers().cloned().map_err(Some);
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
        let headers = match &mut self.headers {
            Ok(headers) => &*headers,
            Err(error) => return error.take().map(Err),
        };
        match self.reader.read_record(&mut self.row) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => return Some(Err(error)),
        }
        if self.has_parents
            && let Some(result) = read_nested(headers, &self.row)
        {
            return Some(result);
        }
        Some(self.row.deserialize(Some(headers)))
    }
}

/// Reads one row with nested parents. `None` means that `T` does not need
/// them, so the `csv` crate can read the row.
///
/// serde buffers the fields of a `#[serde(flatten)]` struct before it knows their
/// types, so [`CellValue::deserialize_any`] has to guess whether `123` is a number.
/// When serde refuses a guess, this finds the column, corrects it and reads the row
/// again.
///
/// An empty parent is first buffered as null, for an `Option`. If that is refused it is
/// filled: buffered as a record with empty values. If that is refused too, or its
/// values cannot be read, it is hidden. A hidden parent stays hidden and no step goes
/// back to an earlier guess for a visible one, so this ends.
fn read_nested<T: for<'de> Deserialize<'de>>(
    headers: &StringRecord,
    row: &StringRecord,
) -> Option<Result<T, csv::Error>> {
    let mut guesses = Guesses::default();
    let mut first_error: Option<RowError> = None;
    loop {
        let error = match read_guessed::<T>(headers, row, &guesses)? {
            Ok(record) => return Some(Ok(record)),
            Err(error) => error,
        };
        let refused = find_refused::<T>(&error, headers, row, &mut guesses);
        let was_null = error.found == Some(Found::Empty);
        // Most refused nulls read fine once corrected, so do not report them.
        if refused.is_none() || !was_null {
            first_error.get_or_insert(error);
        }
        match refused {
            Some(Source::Cell(column)) => guesses.text.push(column),
            Some(Source::Parent(parent)) if was_null => guesses.fill(parent),
            Some(Source::Parent(parent)) => guesses.hidden.push(parent),
            None if guesses.hide_last_filled() => {}
            None => {
                let line = row.position().map_or(0, csv::Position::line);
                let reason = first_error
                    .as_ref()
                    .map_or("", |error| error.message.as_str());
                let message = format!("CSV deserialize error: line {line}: {reason}");
                let error = std::io::Error::new(std::io::ErrorKind::InvalidData, message);
                return Some(Err(error.into()));
            }
        }
    }
}

fn read_guessed<T: for<'de> Deserialize<'de>>(
    headers: &StringRecord,
    row: &StringRecord,
    guesses: &Guesses,
) -> Option<Result<T, RowError>> {
    let not_needed = Cell::new(false);
    let columns = Columns {
        path: String::new(),
        cells: headers.iter().zip(row).collect(),
        guesses,
    };
    let result = T::deserialize(Root {
        columns,
        not_needed: &not_needed,
    });
    (!not_needed.get()).then_some(result)
}

/// Finds where the value in `error` came from.
///
/// serde reports a refused value but not its column, and several columns can hold
/// that value. So this marks all of them with a value that every type refuses. The
/// first one read is reported. Without its mark, either it fails as before, and is
/// the one, or the next one is reported.
fn find_refused<T: for<'de> Deserialize<'de>>(
    error: &RowError,
    headers: &StringRecord,
    row: &StringRecord,
    guesses: &mut Guesses,
) -> Option<Source> {
    let found = error.found.as_ref()?;
    guesses.marked = guesses.sources(found, headers, row);
    let mut last = None;
    let refused = loop {
        let Some(Err(error)) = read_guessed::<T>(headers, row, guesses) else {
            break None;
        };
        match error.found {
            Some(Found::Mark(index)) if index < guesses.marked.len() => {
                last = guesses.marked[index].take();
            }
            found_again if found_again.as_ref() == Some(found) => break last,
            _ => break None,
        }
    };
    guesses.marked.clear();
    refused
}

/// Where a buffered value comes from.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// A column, by its full name.
    Cell(String),
    /// A parent, by its full path without the last dot.
    Parent(String),
}

/// How to buffer the values whose type is not known yet.
#[derive(Default)]
struct Guesses {
    /// Columns that keep their text.
    text: Vec<String>,
    /// Empty parents to buffer as a record, not as null, because a struct requires
    /// them. Each has the length of `text` from before it was filled.
    filled: Vec<(String, usize)>,
    /// Parents that a flattened map does not take, as in `HashMap<String, String>`.
    hidden: Vec<String>,
    /// See [`find_refused`].
    marked: Vec<Option<Source>>,
}

impl Guesses {
    fn fill(&mut self, parent: String) {
        self.filled.push((parent, self.text.len()));
    }

    fn is_filled(&self, parent: &str) -> bool {
        self.filled.iter().any(|(filled, _)| filled == parent)
    }

    /// Hides the parent that was filled last, and forgets what was guessed since. serde
    /// reads the row in order, so a value that cannot be corrected is in that parent or
    /// after it. Returns `false` if there is no such parent.
    fn hide_last_filled(&mut self) -> bool {
        let Some((parent, texts)) = self.filled.pop() else {
            return false;
        };
        self.text.truncate(texts);
        self.hidden.push(parent);
        true
    }

    /// Everything that [`CellValue`] or [`ParentRecord`] would buffer as `found`.
    fn sources(
        &self,
        found: &Found,
        headers: &StringRecord,
        row: &StringRecord,
    ) -> Vec<Option<Source>> {
        let columns = Columns {
            path: String::new(),
            cells: headers.iter().zip(row).collect(),
            guesses: self,
        };
        let cells = columns
            .cells
            .iter()
            .filter(|(name, text)| {
                !self.text.iter().any(|column| column == name)
                    && !matches!(found, Found::Text(_))
                    && *found == Found::guess(text)
            })
            .map(|(name, _)| Source::Cell((*name).to_string()));
        let mut parents = Vec::new();
        columns.push_parents(found, &mut parents);
        cells.chain(parents).map(Some).collect()
    }

    /// The mark for `source`, if it has one: bytes that are not UTF-8, so even a
    /// `String` refuses them.
    fn mark(&self, source: &Source) -> Option<Vec<u8>> {
        let index = self
            .marked
            .iter()
            .position(|marked| marked.as_ref() == Some(source))?;
        let mut mark = vec![0xFF];
        mark.extend(index.to_string().bytes());
        Some(mark)
    }
}

/// A buffered value.
#[derive(Debug, PartialEq)]
enum Found {
    Empty,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    /// The bits, so that `NaN` equals itself.
    Float(u64),
    Text(String),
    Parent,
    /// An index into [`Guesses::marked`].
    Mark(usize),
}

impl Found {
    fn new(value: Unexpected<'_>) -> Option<Self> {
        Some(match value {
            Unexpected::Unit | Unexpected::Option => Self::Empty,
            Unexpected::Bool(value) => Self::Bool(value),
            Unexpected::Unsigned(value) => Self::Unsigned(value),
            Unexpected::Signed(value) => Self::Signed(value),
            Unexpected::Float(value) => Self::Float(value.to_bits()),
            Unexpected::Str(value) => Self::Text(value.to_string()),
            Unexpected::Map => Self::Parent,
            Unexpected::Bytes([0xFF, index @ ..]) => {
                Self::Mark(std::str::from_utf8(index).ok()?.parse().ok()?)
            }
            _ => return None,
        })
    }

    fn guess(text: &str) -> Self {
        if text.is_empty() {
            Self::Empty
        } else if let Ok(value) = text.parse::<bool>() {
            Self::Bool(value)
        } else if let Ok(value) = text.parse::<u64>() {
            Self::Unsigned(value)
        } else if let Ok(value) = text.parse::<i64>() {
            Self::Signed(value)
        } else if let Ok(value) = text.parse::<f64>() {
            Self::Float(value.to_bits())
        } else {
            Self::Text(text.to_string())
        }
    }
}

#[derive(Debug)]
struct RowError {
    message: String,
    /// The value that had the wrong type.
    found: Option<Found>,
}

impl fmt::Display for RowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RowError {}

impl de::Error for RowError {
    fn custom<M: fmt::Display>(message: M) -> Self {
        Self {
            message: message.to_string(),
            found: None,
        }
    }

    fn invalid_type(unexpected: Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self {
            message: format!("invalid type: {unexpected}, expected {expected}"),
            found: Found::new(unexpected),
        }
    }

    fn invalid_value(unexpected: Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self {
            message: format!("invalid value: {unexpected}, expected {expected}"),
            // A right type with a wrong value is not a wrong guess.
            found: Found::new(unexpected).filter(|found| matches!(found, Found::Mark(_))),
        }
    }
}

/// The columns at or below one relationship path.
struct Columns<'de, 'a> {
    /// Empty for the row, or a path that ends in a dot (`Owner.`).
    path: String,
    /// Names relative to `path`, with their values.
    cells: Vec<(&'de str, &'de str)>,
    guesses: &'a Guesses,
}

impl<'de> Columns<'de, '_> {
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
            guesses: self.guesses,
        }
    }

    fn is_hidden(&self, parent: &str) -> bool {
        let path = format!("{}{parent}", self.path);
        self.guesses.hidden.contains(&path)
    }

    /// Lists the parents at every level that are not hidden and buffer as `found`.
    fn push_parents(&self, found: &Found, out: &mut Vec<Source>) {
        for name in self.parents() {
            let parent = self.parent(name);
            let buffered = if parent.is_null() {
                Found::Empty
            } else {
                Found::Parent
            };
            if buffered == *found && !self.is_hidden(name) {
                out.push(Source::Parent(format!("{}{name}", self.path)));
            }
            parent.push_parents(found, out);
        }
    }

    /// Salesforce leaves every column empty when a record has no parent.
    fn is_empty(&self) -> bool {
        self.cells.iter().all(|(_, value)| value.is_empty())
    }

    /// Whether a buffered parent is null.
    fn is_null(&self) -> bool {
        let path = self.path.strip_suffix('.').unwrap_or_default();
        self.is_empty() && !self.guesses.is_filled(path)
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
        let parents = self.parents().into_iter();
        entries.extend(parents.filter(|p| !self.is_hidden(p)).map(Entry::Parent));
        visitor.visit_map(Entries::new(self, entries, Parents::ForStructs))
    }

    /// Visits the entries as nested data, for a type that takes any shape.
    fn visit_tree<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        let mut entries: Vec<_> = self
            .cells
            .iter()
            .filter(|(name, _)| {
                name.split_once('.')
                    .is_none_or(|(parent, _)| self.is_hidden(parent))
            })
            .map(|(name, value)| Entry::Cell(name, value))
            .collect();
        let parents = self.parents().into_iter();
        entries.extend(parents.filter(|p| !self.is_hidden(p)).map(Entry::Parent));
        visitor.visit_map(Entries::new(self, entries, Parents::Always))
    }
}

/// A whole row. A record type is a struct or a map; for anything else, and for a
/// struct that reads no parent, it sets `not_needed` and gives up.
struct Root<'de, 'a> {
    columns: Columns<'de, 'a>,
    not_needed: &'a Cell<bool>,
}

impl Root<'_, '_> {
    fn give_up<T>(&self) -> Result<T, RowError> {
        self.not_needed.set(true);
        Err(de::Error::custom("not needed"))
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
struct ParentRecord<'de, 'a> {
    columns: Columns<'de, 'a>,
}

impl<'de> Deserializer<'de> for ParentRecord<'de, '_> {
    type Error = RowError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        if let Some(parent) = self.columns.path.strip_suffix('.')
            && let Some(mark) = self.columns.guesses.mark(&Source::Parent(parent.into()))
        {
            return visitor.visit_byte_buf(mark);
        }
        if self.columns.is_null() {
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

struct Entries<'de, 'a> {
    columns: Columns<'de, 'a>,
    rest: std::vec::IntoIter<Entry<'de>>,
    current: Option<Entry<'de>>,
    parents: Parents,
    reads_fields: Cell<bool>,
}

impl<'de, 'a> Entries<'de, 'a> {
    fn new(columns: Columns<'de, 'a>, entries: Vec<Entry<'de>>, parents: Parents) -> Self {
        Self {
            columns,
            rest: entries.into_iter(),
            current: None,
            parents,
            reads_fields: Cell::new(false),
        }
    }
}

impl<'de> MapAccess<'de> for Entries<'de, '_> {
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
            Some(Entry::Cell(name, value)) => {
                let column = format!("{}{name}", self.columns.path);
                let buffered = self.parents == Parents::Always || self.reads_fields.get();
                seed.deserialize(CellValue {
                    text: value,
                    keep_text: self.columns.guesses.text.contains(&column),
                    empty_is_null: buffered,
                    mark: self.columns.guesses.mark(&Source::Cell(column.clone())),
                })
                .map_err(|error| RowError {
                    message: format!("column `{column}`: {error}"),
                    ..error
                })
            }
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

/// One value. A typed field reads it by the same rules as the `csv` crate.
struct CellValue<'de> {
    text: &'de str,
    keep_text: bool,
    /// For a type that takes any value, as REST would send it. A plain map gets the
    /// empty text, as from the `csv` crate.
    empty_is_null: bool,
    /// See [`find_refused`].
    mark: Option<Vec<u8>>,
}

macro_rules! parse {
    ($($method:ident $visit:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
            visitor.$visit(self.text.parse().map_err(de::Error::custom)?)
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
        if let Some(mark) = self.mark {
            return visitor.visit_byte_buf(mark);
        }
        if self.keep_text {
            return visitor.visit_borrowed_str(self.text);
        }
        match Found::guess(self.text) {
            Found::Empty if self.empty_is_null => visitor.visit_unit(),
            Found::Bool(value) => visitor.visit_bool(value),
            Found::Unsigned(value) => visitor.visit_u64(value),
            Found::Signed(value) => visitor.visit_i64(value),
            Found::Float(bits) => visitor.visit_f64(f64::from_bits(bits)),
            Found::Empty | Found::Text(_) | Found::Parent | Found::Mark(_) => {
                visitor.visit_borrowed_str(self.text)
            }
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        if self.text.is_empty() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_borrowed_str(self.text)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_borrowed_str(self.text)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_borrowed_bytes(self.text.as_bytes())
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
        let text: StrDeserializer<'_, RowError> = self.text.into_deserializer();
        text.deserialize_enum(name, variants, visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowError> {
        visitor.visit_unit()
    }

    serde::forward_to_deserialize_any! {
        seq tuple tuple_struct map struct identifier
    }
}
