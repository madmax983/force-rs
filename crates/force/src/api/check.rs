//! Compares a derived struct with the org's describe. Start with
//! [`ForceClient::check`](crate::client::ForceClient::check).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use super::rest::RestHandler;
use super::rest_operation::RestOperation;
use super::sobject::{ChildField, FieldShape, SObject, ValueKind, WritableField};
use crate::auth::Authenticator;
use crate::error::Result;
use crate::types::describe::{FieldDescribe, FieldType, SObjectDescribe};

/// What a struct is used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Usage {
    /// Queries, and reading a record.
    Read,
    /// Creating records.
    Create,
    /// Updating records.
    Update,
}

/// Something in a struct that does not fit the org.
///
/// A `path` is what a query would select (`Owner.Name`), with the relationship in front
/// for a child record (`Contacts.LastName`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StructProblem {
    /// The org has no such field or relationship, or the user cannot see it.
    Missing {
        /// The field or relationship.
        path: String,
        /// `Read`, or `Create` for a lookup, which is not selected.
        usage: Usage,
    },
    /// The org spells the name with other capital letters. A query works, but the answer
    /// has the org's spelling, so the field reads as missing.
    WrongCase {
        /// The name in the struct.
        path: String,
        /// The name in the org.
        actual: String,
    },
    /// The Rust type cannot read the field.
    WrongType {
        /// The field.
        path: String,
        /// What the struct expects.
        expected: ValueKind,
        /// What the field is.
        actual: FieldType,
    },
    /// The field can be empty, and the Rust type cannot. Use an `Option`.
    NotOptional {
        /// The field.
        path: String,
    },
    /// The field cannot be set, for example because it is a formula. Mark it
    /// `#[force(read_only)]`, or `#[force(create_only)]` if only updates are refused.
    ///
    /// If `path` is the object's name, no record can be created or updated.
    NotWritable {
        /// The field.
        path: String,
        /// `Create` or `Update`.
        usage: Usage,
    },
    /// A new record needs this field, and the struct does not set it.
    Required {
        /// The field.
        path: String,
    },
    /// The relationship leads to other objects than the struct says.
    WrongObject {
        /// The relationship.
        path: String,
        /// The object in the struct.
        expected: String,
        /// The objects in the org.
        actual: Vec<String>,
    },
    /// The lookup can lead to several objects, so it must name one:
    /// `#[force(lookup = "Contact:Who.Erp_Id__c")]`.
    AmbiguousObject {
        /// The relationship.
        path: String,
        /// The objects in the org.
        actual: Vec<String>,
    },
    /// The lookup uses a field that is not an external ID.
    NotExternalId {
        /// The field.
        path: String,
    },
}

impl StructProblem {
    /// What does not work because of this problem. A problem with `Create` can affect
    /// updates as well.
    #[must_use]
    pub const fn usage(&self) -> Usage {
        match self {
            Self::Missing { usage, .. } | Self::NotWritable { usage, .. } => *usage,
            Self::WrongCase { .. } | Self::WrongType { .. } | Self::NotOptional { .. } => {
                Usage::Read
            }
            Self::Required { .. }
            | Self::WrongObject { .. }
            | Self::AmbiguousObject { .. }
            | Self::NotExternalId { .. } => Usage::Create,
        }
    }
}

impl fmt::Display for StructProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path, .. } => {
                write!(f, "{path} does not exist, or the user cannot see it")
            }
            Self::WrongCase { path, actual } => {
                write!(f, "{path} is spelled `{actual}` in the org")
            }
            Self::WrongType {
                path,
                expected,
                actual,
            } => {
                let field = format!("{actual:?}").to_lowercase();
                let expected = rust_type(*expected);
                write!(
                    f,
                    "{path} is a {field} field, which `{expected}` cannot read"
                )?;
                match kinds(actual).first() {
                    Some(kind) => write!(f, "; use `{}`", rust_type(*kind)),
                    None => Ok(()),
                }
            }
            Self::NotOptional { path } => write!(f, "{path} can be empty; use an `Option`"),
            Self::NotWritable { path, usage } => match usage {
                Usage::Update => write!(f, "{path} cannot be updated"),
                _ => write!(f, "{path} cannot be set"),
            },
            Self::Required { path } => write!(f, "{path} is required, and the struct lacks it"),
            Self::WrongObject {
                path,
                expected,
                actual,
            } => write!(f, "{path} leads to {}, not {expected}", actual.join(", ")),
            Self::AmbiguousObject { path, actual } => write!(
                f,
                "{path} can lead to {}; put the object in front of the lookup",
                actual.join(", ")
            ),
            Self::NotExternalId { path } => write!(f, "{path} is not an external ID"),
        }
    }
}

/// What [`ForceClient::check`](crate::client::ForceClient::check) found. It prints as a
/// list with one problem on each line.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct StructReport {
    object: String,
    problems: Vec<StructProblem>,
}

impl StructReport {
    /// Whether the struct fits the org for every use.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.problems.is_empty()
    }

    /// Every problem.
    #[must_use]
    pub fn problems(&self) -> &[StructProblem] {
        &self.problems
    }

    /// The problems for one use. A struct that is only queried needs only
    /// [`Usage::Read`].
    pub fn affecting(&self, usage: Usage) -> impl Iterator<Item = &StructProblem> {
        self.problems
            .iter()
            .filter(move |problem| problem.usage() == usage)
    }
}

impl fmt::Display for StructReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.problems.len() {
            0 => return write!(f, "{}: no problems", self.object),
            1 => write!(f, "{}: 1 problem", self.object)?,
            count => write!(f, "{}: {count} problems", self.object)?,
        }
        for problem in &self.problems {
            let usage = match problem.usage() {
                Usage::Read => "read",
                Usage::Create => "create",
                Usage::Update => "update",
            };
            write!(f, "\n- {problem} ({usage})")?;
        }
        Ok(())
    }
}

const fn rust_type(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Text => "String",
        ValueKind::Boolean => "bool",
        ValueKind::Integer => "i64",
        ValueKind::Float => "f64",
        ValueKind::Id => "SalesforceId",
        ValueKind::Parent => "SObject",
        ValueKind::Any => "Value",
    }
}

/// The Rust types that can read a field, the usual one first. Empty if any may.
const fn kinds(field: &FieldType) -> &'static [ValueKind] {
    use ValueKind::{Boolean, Float, Id, Integer, Text};
    match field {
        FieldType::Boolean => &[Boolean],
        FieldType::Int => &[Integer, Float],
        // Salesforce writes these with a decimal point, even whole numbers.
        FieldType::Double | FieldType::Currency | FieldType::Percent => &[Float],
        FieldType::Location | FieldType::Address | FieldType::AnyType => &[],
        // A formula or text field can hold an ID.
        FieldType::String | FieldType::Textarea | FieldType::Reference | FieldType::Id => {
            &[Text, Id]
        }
        _ => &[Text],
    }
}

/// See [`ForceClient::check`](crate::client::ForceClient::check).
pub async fn check<T: SObject, A: Authenticator>(rest: &RestHandler<A>) -> Result<StructReport> {
    const {
        // Also stops a struct that contains itself, which would never end here.
        assert!(
            T::CHILD_LEVELS <= 5,
            "a query can select at most 5 levels of child records"
        );
    }
    let mut checker = Checker {
        rest,
        describes: HashMap::new(),
        problems: Vec::new(),
    };
    let mut levels = vec![Level::of::<T>()];
    while let Some(level) = levels.pop() {
        checker.level(level, &mut levels).await?;
    }
    Ok(StructReport {
        object: T::NAME.to_string(),
        problems: checker.problems,
    })
}

/// A struct for one level of child records.
struct Level {
    object: String,
    /// What is in front of its fields: empty, or `Contacts.`.
    prefix: String,
    shapes: Vec<FieldShape>,
    writes: Vec<WritableField>,
    children: Vec<ChildField>,
    /// The field that links it to the level above.
    parent_field: Option<String>,
}

impl Level {
    fn of<T: SObject>() -> Self {
        let mut level = Self {
            object: T::NAME.to_string(),
            prefix: String::new(),
            shapes: Vec::new(),
            writes: Vec::new(),
            children: Vec::new(),
            parent_field: None,
        };
        T::push_shape("", &mut level.shapes);
        T::push_writable(&mut level.writes);
        T::push_child_fields(&mut level.children);
        level
    }

    fn child(field: &ChildField, prefix: String, parent_field: String) -> Self {
        let mut level = Self {
            object: field.object.to_string(),
            prefix,
            shapes: Vec::new(),
            writes: Vec::new(),
            children: Vec::new(),
            parent_field: Some(parent_field),
        };
        (field.shape)("", &mut level.shapes);
        (field.writable)(&mut level.writes);
        (field.children)(&mut level.children);
        level
    }
}

type Describe = Arc<SObjectDescribe>;

struct Checker<'a, A: Authenticator> {
    rest: &'a RestHandler<A>,
    describes: HashMap<String, Describe>,
    problems: Vec<StructProblem>,
}

impl<A: Authenticator> Checker<'_, A> {
    async fn describe(&mut self, object: &str) -> Result<Describe> {
        let key = object.to_ascii_lowercase();
        if let Some(describe) = self.describes.get(&key) {
            return Ok(Arc::clone(describe));
        }
        let describe = Arc::new(self.rest.describe(object).await?);
        self.describes.insert(key, Arc::clone(&describe));
        Ok(describe)
    }

    async fn level(&mut self, level: Level, next: &mut Vec<Level>) -> Result<()> {
        let object = self.describe(&level.object).await?;
        self.reads(&level, &object).await?;
        self.writes(&level, &object).await?;
        for field in level.children.iter().rev() {
            let path = format!("{}{}", level.prefix, field.relationship);
            let found = object.child_relationships.iter().find_map(|child| {
                let name = child.relationship_name.as_deref()?;
                name.eq_ignore_ascii_case(field.relationship)
                    .then_some((name, child))
            });
            let Some((name, child)) = found else {
                let usage = Usage::Read;
                self.problems.push(StructProblem::Missing { path, usage });
                continue;
            };
            self.compare_case(&path, field.relationship, name);
            if !child.child_sobject.eq_ignore_ascii_case(field.object) {
                self.problems.push(StructProblem::WrongObject {
                    path,
                    expected: field.object.to_string(),
                    actual: vec![child.child_sobject.clone()],
                });
                continue;
            }
            next.push(Level::child(field, format!("{path}."), child.field.clone()));
        }
        Ok(())
    }

    fn compare_case(&mut self, path: &str, name: &str, actual: &str) {
        if name != actual {
            self.problems.push(StructProblem::WrongCase {
                path: path.to_string(),
                actual: actual.to_string(),
            });
        }
    }

    /// Checks what a query selects.
    async fn reads(&mut self, level: &Level, object: &Describe) -> Result<()> {
        // The object at the end of each relationship path. `None` if it is missing, or if
        // it can be one of several.
        let mut objects: HashMap<String, Option<Describe>> =
            HashMap::from([(String::new(), Some(Arc::clone(object)))]);
        for shape in &level.shapes {
            let (parents, name) = shape.path.rsplit_once('.').unwrap_or(("", &shape.path));
            let Some(object) = self.parent(level, &mut objects, parents).await? else {
                continue;
            };
            let path = format!("{}{}", level.prefix, shape.path);
            if shape.kind == ValueKind::Parent {
                self.parent(level, &mut objects, &shape.path).await?;
                let nillable = relationship(&object, name).is_some_and(|field| field.nillable);
                if nillable && !shape.optional {
                    self.problems.push(StructProblem::NotOptional { path });
                }
                continue;
            }
            let Some(field) = field(&object, name) else {
                let usage = Usage::Read;
                self.problems.push(StructProblem::Missing { path, usage });
                continue;
            };
            self.compare_case(&path, name, &field.name);
            let allowed = kinds(&field.type_);
            if shape.kind != ValueKind::Any && !allowed.is_empty() && !allowed.contains(&shape.kind)
            {
                self.problems.push(StructProblem::WrongType {
                    path: path.clone(),
                    expected: shape.kind,
                    actual: field.type_.clone(),
                });
            }
            if field.nillable && !shape.optional {
                self.problems.push(StructProblem::NotOptional { path });
            }
        }
        Ok(())
    }

    /// Follows a relationship path such as `Owner.Manager`, and reports the first name in
    /// it that is wrong, once.
    async fn parent(
        &mut self,
        level: &Level,
        objects: &mut HashMap<String, Option<Describe>>,
        path: &str,
    ) -> Result<Option<Describe>> {
        if let Some(object) = objects.get(path) {
            return Ok(object.clone());
        }
        let mut object = objects.get("").cloned().flatten();
        let mut end = 0;
        for name in path.split('.') {
            end += name.len();
            let so_far = &path[..end];
            end += 1;
            if let Some(known) = objects.get(so_far) {
                object.clone_from(known);
                continue;
            }
            if let Some(from) = object.take() {
                let full = format!("{}{so_far}", level.prefix);
                if let Some(field) = relationship(&from, name) {
                    let actual = field.relationship_name.as_deref().unwrap_or(name);
                    self.compare_case(&full, name, actual);
                    // A query reads the fields of several objects through `Name`.
                    if let [only] = field.reference_to.as_slice() {
                        object = Some(self.describe(only).await?);
                    }
                } else {
                    self.problems.push(StructProblem::Missing {
                        path: full,
                        usage: Usage::Read,
                    });
                }
            }
            objects.insert(so_far.to_string(), object.clone());
        }
        Ok(object)
    }

    /// Checks what creates and updates send.
    async fn writes(&mut self, level: &Level, object: &Describe) -> Result<()> {
        if level.writes.is_empty() {
            return Ok(());
        }
        let mut usages = Vec::new();
        for (usage, allowed) in [
            (Usage::Create, object.createable),
            (Usage::Update, object.updateable),
        ] {
            if allowed {
                usages.push(usage);
            } else {
                let path = format!("{}{}", level.prefix, object.name);
                self.problems
                    .push(StructProblem::NotWritable { path, usage });
            }
        }
        let mut written: HashSet<&str> = level.parent_field.as_deref().into_iter().collect();
        for write in &level.writes {
            let path = format!("{}{}", level.prefix, write.name());
            let field = match write.link() {
                Some(link) => relationship(object, link.relationship),
                None => field(object, write.name()),
            };
            let Some(field) = field else {
                // `reads` reports the others.
                if write.link().is_some() {
                    let usage = Usage::Create;
                    self.problems.push(StructProblem::Missing { path, usage });
                }
                continue;
            };
            written.insert(&field.name);
            for usage in &usages {
                let allowed = match usage {
                    Usage::Update => field.updateable || write.is_create_only(),
                    _ => field.createable,
                };
                if !allowed {
                    self.problems.push(StructProblem::NotWritable {
                        path: path.clone(),
                        usage: *usage,
                    });
                }
            }
            self.link(write, field, path).await?;
        }
        if object.createable {
            let missing = object
                .fields
                .iter()
                .filter(|field| {
                    // Salesforce sets a missing checkbox to false.
                    field.createable
                        && !field.nillable
                        && !field.defaulted_on_create
                        && field.type_ != FieldType::Boolean
                        && !written.contains(field.name.as_str())
                })
                .map(|field| StructProblem::Required {
                    path: format!("{}{}", level.prefix, field.name),
                });
            self.problems.extend(missing);
        }
        Ok(())
    }

    /// Checks the parent of a lookup. `through` is the field that holds its ID.
    async fn link(
        &mut self,
        write: &WritableField,
        through: &FieldDescribe,
        path: String,
    ) -> Result<()> {
        let Some(link) = write.link() else {
            return Ok(());
        };
        let targets = &through.reference_to;
        let target = match (link.object, targets.as_slice()) {
            (Some(object), _) => {
                let target = targets.iter().find(|to| to.eq_ignore_ascii_case(object));
                let Some(target) = target else {
                    self.problems.push(StructProblem::WrongObject {
                        path,
                        expected: object.to_string(),
                        actual: targets.clone(),
                    });
                    return Ok(());
                };
                target
            }
            (None, [target]) => target,
            (None, []) => return Ok(()),
            (None, _) => {
                self.problems.push(StructProblem::AmbiguousObject {
                    path,
                    actual: targets.clone(),
                });
                return Ok(());
            }
        };
        let target = self.describe(target).await?;
        match field(&target, link.field) {
            None => self.problems.push(StructProblem::Missing {
                path,
                usage: Usage::Create,
            }),
            Some(field) if !(field.external_id || field.id_lookup) => {
                self.problems.push(StructProblem::NotExternalId { path });
            }
            Some(_) => {}
        }
        Ok(())
    }
}

fn field<'a>(object: &'a SObjectDescribe, name: &str) -> Option<&'a FieldDescribe> {
    let mut fields = object.fields.iter();
    fields.find(|field| field.name.eq_ignore_ascii_case(name))
}

/// The field that a relationship goes through: `OwnerId` for `Owner`.
fn relationship<'a>(object: &'a SObjectDescribe, name: &str) -> Option<&'a FieldDescribe> {
    object.fields.iter().find(|field| {
        field
            .relationship_name
            .as_deref()
            .is_some_and(|relationship| relationship.eq_ignore_ascii_case(name))
    })
}

#[cfg(all(test, feature = "macros"))]
mod tests {
    use serde::Deserialize;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::SObject;
    use crate::test_utils::mock_auth::MockAuthenticator;
    use crate::test_utils::mock_describe::{MockFieldDescribeBuilder, MockSObjectDescribeBuilder};
    use crate::test_utils::must::Must;
    use crate::types::describe::ChildRelationship;
    use crate::types::{QueryResult, SalesforceId};

    fn text(name: &str) -> FieldDescribe {
        MockFieldDescribeBuilder::new(name, FieldType::String).build()
    }

    fn number(name: &str, type_: FieldType) -> FieldDescribe {
        MockFieldDescribeBuilder::new(name, type_).build()
    }

    fn id() -> FieldDescribe {
        MockFieldDescribeBuilder::new("Id", FieldType::Id)
            .nillable(false)
            .createable(false)
            .updateable(false)
            .build()
    }

    fn required(name: &str) -> FieldDescribe {
        MockFieldDescribeBuilder::new(name, FieldType::String)
            .nillable(false)
            .build()
    }

    fn formula(name: &str) -> FieldDescribe {
        MockFieldDescribeBuilder::new(name, FieldType::Double)
            .createable(false)
            .updateable(false)
            .build()
    }

    fn external_id(name: &str) -> FieldDescribe {
        FieldDescribe {
            external_id: true,
            ..text(name)
        }
    }

    fn reference(name: &str, relationship: &str, to: &[&str]) -> FieldDescribe {
        FieldDescribe {
            relationship_name: Some(relationship.to_string()),
            reference_to: to.iter().map(ToString::to_string).collect(),
            ..MockFieldDescribeBuilder::new(name, FieldType::Reference).build()
        }
    }

    fn object(name: &str, fields: Vec<FieldDescribe>) -> SObjectDescribe {
        let object = MockSObjectDescribeBuilder::new(name);
        fields
            .into_iter()
            .fold(object, MockSObjectDescribeBuilder::field)
            .build()
    }

    fn org() -> Vec<SObjectDescribe> {
        let mut account = object(
            "Account",
            vec![
                id(),
                required("Name"),
                number("AnnualRevenue", FieldType::Currency),
                number("NumberOfEmployees", FieldType::Int),
                formula("Score__c"),
                external_id("Erp_Id__c"),
                reference("OwnerId", "Owner", &["User"]),
                reference("ParentId", "Parent", &["Account"]),
            ],
        );
        account.child_relationships.push(ChildRelationship {
            cascade_delete: false,
            child_sobject: "Contact".to_string(),
            deprecated_and_hidden: false,
            field: "AccountId".to_string(),
            relationship_name: Some("Contacts".to_string()),
            restricted_delete: false,
        });
        let contact = object(
            "Contact",
            vec![
                id(),
                required("LastName"),
                FieldDescribe {
                    nillable: false,
                    ..reference("AccountId", "Account", &["Account"])
                },
            ],
        );
        let user = object("User", vec![id(), required("Name"), text("Title")]);
        let task = object(
            "Task",
            vec![
                id(),
                text("Subject"),
                reference("WhoId", "Who", &["Contact", "Lead"]),
            ],
        );
        vec![account, contact, user, task]
    }

    async fn report<T: SObject>(org: Vec<SObjectDescribe>) -> Result<StructReport> {
        let server = MockServer::start().await;
        for object in org {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/services/data/v68.0/sobjects/{}/describe",
                    object.name
                )))
                .respond_with(ResponseTemplate::new(200).set_body_json(object))
                // Each describe is read once.
                .expect(0..=1)
                .mount(&server)
                .await;
        }
        crate::client::builder()
            .authenticate(MockAuthenticator::new("token", &server.uri()))
            .build()
            .await?
            .check::<T>()
            .await
    }

    async fn lines<T: SObject>() -> Vec<String> {
        let report = report::<T>(org()).await.must().to_string();
        report.lines().skip(1).map(str::to_string).collect()
    }

    #[derive(Deserialize, SObject)]
    #[serde(rename_all = "PascalCase")]
    #[force(crate = "crate")]
    #[allow(dead_code)]
    struct User {
        name: String,
        title: Option<String>,
    }

    #[tokio::test]
    async fn a_struct_that_fits_has_no_problems() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Contact {
            id: SalesforceId,
            last_name: String,
        }
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Account {
            id: String,
            name: String,
            annual_revenue: Option<f64>,
            number_of_employees: Option<f64>,
            owner_id: Option<SalesforceId>,
            #[serde(rename = "Score__c")]
            #[force(read_only)]
            score: Option<f64>,
            #[force(parent)]
            owner: Option<User>,
            #[force(lookup = "Parent.Erp_Id__c")]
            parent_key: Option<String>,
            #[force(children)]
            contacts: Option<QueryResult<Contact>>,
        }
        let report = report::<Account>(org()).await.must();
        assert!(report.is_ok(), "{report}");
        assert_eq!(report.to_string(), "Account: no problems");
    }

    #[tokio::test]
    async fn every_read_problem_is_found() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(object = "User", crate = "crate")]
        #[allow(dead_code)]
        struct Boss {
            title: String,
            nope: Option<String>,
        }
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(object = "User", crate = "crate")]
        #[allow(dead_code)]
        struct Gone {
            name: Option<String>,
            title: Option<String>,
        }
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(object = "Account", crate = "crate")]
        #[allow(dead_code)]
        struct Account {
            #[serde(rename = "NAME")]
            name: String,
            annual_revenue: Option<i64>,
            number_of_employees: Option<bool>,
            #[serde(rename = "Score__c")]
            #[force(read_only)]
            score: f64,
            industry: Option<String>,
            #[force(parent)]
            owner: Boss,
            #[force(parent)]
            partner: Option<Gone>,
        }
        assert_eq!(
            lines::<Account>().await,
            [
                "- NAME is spelled `Name` in the org (read)",
                "- AnnualRevenue is a currency field, which `i64` cannot read; use `f64` (read)",
                "- NumberOfEmployees is a int field, which `bool` cannot read; use `i64` (read)",
                "- Score__c can be empty; use an `Option` (read)",
                "- Industry does not exist, or the user cannot see it (read)",
                "- Owner can be empty; use an `Option` (read)",
                "- Owner.Title can be empty; use an `Option` (read)",
                "- Owner.Nope does not exist, or the user cannot see it (read)",
                "- Partner does not exist, or the user cannot see it (read)",
            ]
        );
    }

    #[tokio::test]
    async fn every_write_problem_is_found() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Account {
            #[serde(rename = "Score__c")]
            score: Option<f64>,
            #[force(lookup = "Owner.Title")]
            owner_key: Option<String>,
            #[force(lookup = "Partner__r.Key__c")]
            partner_key: Option<String>,
            #[force(lookup = "Parent.Nope__c", create_only)]
            parent_key: Option<String>,
        }
        assert_eq!(
            lines::<Account>().await,
            [
                "- Score__c cannot be set (create)",
                "- Score__c cannot be updated (update)",
                "- Owner.Title is not an external ID (create)",
                "- Partner__r.Key__c does not exist, or the user cannot see it (create)",
                "- Parent.Nope__c does not exist, or the user cannot see it (create)",
                "- Name is required, and the struct lacks it (create)",
            ]
        );
    }

    #[tokio::test]
    async fn a_lookup_must_name_an_object_that_fits() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Task {
            subject: Option<String>,
            #[force(lookup = "Who.Erp_Id__c")]
            who_key: Option<String>,
        }
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(object = "Task", crate = "crate")]
        #[allow(dead_code)]
        struct WrongTask {
            subject: Option<String>,
            #[force(lookup = "User:Who.Erp_Id__c")]
            who_key: Option<String>,
        }
        assert_eq!(
            lines::<Task>().await,
            [
                "- Who.Erp_Id__c can lead to Contact, Lead; put the object in front of the lookup (create)"
            ]
        );
        assert_eq!(
            lines::<WrongTask>().await,
            ["- User:Who.Erp_Id__c leads to Contact, Lead, not User (create)"]
        );
    }

    #[tokio::test]
    async fn children_are_checked_under_their_relationship() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Contact {
            nope: Option<String>,
        }
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Account {
            name: String,
            #[force(children)]
            contacts: Option<QueryResult<Contact>>,
            #[force(children)]
            cases: Option<QueryResult<Contact>>,
        }
        // Not AccountId: the parent sets it.
        assert_eq!(
            lines::<Account>().await,
            [
                "- Cases does not exist, or the user cannot see it (read)",
                "- Contacts.Nope does not exist, or the user cannot see it (read)",
                "- Contacts.LastName is required, and the struct lacks it (create)",
            ]
        );
    }

    #[tokio::test]
    async fn a_child_struct_for_another_object_is_found() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(object = "Account", crate = "crate")]
        #[allow(dead_code)]
        struct WrongChild {
            name: String,
            #[force(children)]
            contacts: Option<QueryResult<User>>,
        }
        assert_eq!(
            lines::<WrongChild>().await,
            ["- Contacts leads to Contact, not User (create)"]
        );
    }

    #[tokio::test]
    async fn the_fields_of_a_polymorphic_parent_are_not_checked() {
        #[derive(Deserialize, SObject)]
        #[serde(rename_all = "PascalCase")]
        #[force(crate = "crate")]
        #[allow(dead_code)]
        struct Task {
            subject: Option<String>,
            #[force(parent)]
            who: Option<User>,
        }
        assert_eq!(lines::<Task>().await, [""; 0]);
    }

    #[tokio::test]
    async fn an_object_that_cannot_be_written_is_one_problem_for_each_use() {
        let mut org = org();
        for object in &mut org {
            object.createable = false;
            object.updateable = false;
        }
        let report = report::<User>(org).await.must();
        assert_eq!(
            report.to_string(),
            "User: 2 problems\n- User cannot be set (create)\n- User cannot be updated (update)"
        );
        assert_eq!(report.affecting(Usage::Read).count(), 0);
        assert_eq!(report.affecting(Usage::Update).count(), 1);
        assert_eq!(report.problems().len(), 2);
    }

    #[tokio::test]
    async fn an_unknown_object_is_an_error() {
        assert!(report::<User>(Vec::new()).await.is_err());
    }
}
