//! Event-based parsing of SOAP Partner API response bodies.
//!
//! Responses are parsed into a small, namespace-prefix-agnostic DOM ([`Node`],
//! keyed on local element names) which the per-call parsers then navigate. This
//! keeps the parsers tolerant of prefix and element-ordering differences
//! between the canonical Partner WSDL shape and what a live org emits.

use super::types::{
    DeleteResult, DescribeGlobalResult, DescribeGlobalSObject, DescribeSObjectResult,
    FieldDescribe, LeadConvertResult, LimitInfo, MergeResult, PicklistEntry, QueryResult,
    Relationship, SObject, SaveResult, SearchResult, SoapError, UpsertResult, UserInfo,
};
use crate::error::{ForceError, Result};
use quick_xml::Reader;
use quick_xml::events::{BytesRef, BytesStart, Event};

/// A minimal parsed XML element, keyed on its local (prefix-stripped) name.
#[derive(Debug, Default)]
pub struct Node {
    /// The local element name (namespace prefix stripped).
    pub name: String,
    /// The accumulated direct text content (entity references resolved).
    pub text: String,
    /// Whether the element carried `xsi:nil="true"`.
    pub nil: bool,
    /// Direct child elements, in document order.
    pub children: Vec<Self>,
}

impl Node {
    /// Returns the trimmed, owned text content of this node.
    pub fn text_owned(&self) -> String {
        self.text.trim().to_string()
    }

    /// Returns the first direct child element with the given local name.
    pub fn find_child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Returns the trimmed text of the first direct child with the given name.
    pub fn child_text(&self, name: &str) -> Option<String> {
        self.find_child(name).map(Self::text_owned)
    }

    /// Parses the first direct child with the given name as a boolean.
    pub fn child_bool(&self, name: &str) -> Option<bool> {
        self.child_text(name).and_then(|t| match t.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        })
    }

    /// Parses the first direct child with the given name as an `i64`.
    pub fn child_i64(&self, name: &str) -> Option<i64> {
        self.child_text(name).and_then(|t| t.parse().ok())
    }

    /// Iterates over direct children with the given local name.
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Self> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Depth-first search for the first descendant (or self) with the given name.
    pub fn find_descendant(&self, name: &str) -> Option<&Self> {
        if self.name == name {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find_descendant(name) {
                return Some(found);
            }
        }
        None
    }
}

/// Builds a node from a start/empty tag, capturing its local name and `xsi:nil`.
fn node_from_start(start: &BytesStart<'_>) -> Node {
    let name = String::from_utf8_lossy(start.local_name().as_ref()).into_owned();
    let mut nil = false;
    for attr in start.attributes().flatten() {
        if attr.key.local_name().as_ref() == b"nil" && attr.value.as_ref() == b"true" {
            nil = true;
        }
    }
    Node {
        name,
        nil,
        ..Node::default()
    }
}

/// Resolves an XML general/character entity reference to its text.
fn resolve_ref(reference: &BytesRef<'_>) -> String {
    if let Ok(Some(ch)) = reference.resolve_char_ref() {
        return ch.to_string();
    }
    if let Ok(name) = reference.decode() {
        if let Some(resolved) = quick_xml::escape::resolve_predefined_entity(&name) {
            return resolved.to_string();
        }
    }
    String::new()
}

/// Parses an XML document into a synthetic root [`Node`] whose children are the
/// document's top-level elements.
pub fn parse_document(xml: &str) -> Result<Node> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<Node> = vec![Node::default()];

    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => stack.push(node_from_start(&start)),
            Ok(Event::Empty(start)) => {
                let node = node_from_start(&start);
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                }
            }
            Ok(Event::Text(text)) => {
                if let (Some(parent), Ok(decoded)) = (stack.last_mut(), text.decode()) {
                    parent.text.push_str(&decoded);
                }
            }
            Ok(Event::CData(cdata)) => {
                if let (Some(parent), Ok(decoded)) = (stack.last_mut(), cdata.decode()) {
                    parent.text.push_str(&decoded);
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                if let Some(parent) = stack.last_mut() {
                    parent.text.push_str(&resolve_ref(&reference));
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() > 1 {
                    if let Some(node) = stack.pop() {
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(node);
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ForceError::InvalidInput(format!(
                    "failed to parse SOAP response XML: {err}"
                )));
            }
            Ok(_) => {}
        }
    }

    stack
        .into_iter()
        .next()
        .ok_or_else(|| ForceError::InvalidInput("empty SOAP response".to_string()))
}

/// Returns the `<result>` element nodes beneath the operation response element.
fn operation_result_nodes(root: &Node) -> Vec<&Node> {
    let Some(body) = root.find_descendant("Body") else {
        return Vec::new();
    };
    // The single element child of <Body> is the `<...Response>` wrapper.
    let Some(response) = body.children.iter().find(|c| !c.name.is_empty()) else {
        return Vec::new();
    };
    response.children_named("result").collect()
}

/// Owned counterpart of [`operation_result_nodes`]: consumes `root` and moves
/// out the `<result>` elements instead of borrowing them, so the per-record
/// parsers ([`parse_record`]) can take fields by value instead of cloning
/// them out of a borrowed DOM.
fn take_operation_results(root: Node) -> Vec<Node> {
    let Some(body) = take_descendant(root, "Body") else {
        return Vec::new();
    };
    // The single element child of <Body> is the `<...Response>` wrapper.
    let Some(response) = take_first_nonempty_child(body) else {
        return Vec::new();
    };
    take_named_children(response, "result")
}

/// Owned counterpart of [`Node::find_descendant`]: consumes `node`, doing the
/// same self-or-descendant, document-order depth-first search, and returns
/// the first matching subtree by value instead of by reference. Sibling
/// subtrees that are searched and don't contain a match are dropped.
fn take_descendant(mut node: Node, name: &str) -> Option<Node> {
    if node.name == name {
        return Some(node);
    }
    while !node.children.is_empty() {
        let child = node.children.remove(0);
        if let Some(found) = take_descendant(child, name) {
            return Some(found);
        }
    }
    None
}

/// Removes and returns the first direct child with a non-empty local name.
fn take_first_nonempty_child(mut node: Node) -> Option<Node> {
    let idx = node.children.iter().position(|c| !c.name.is_empty())?;
    Some(node.children.remove(idx))
}

/// Moves out all direct children with the given local name, dropping the rest.
fn take_named_children(node: Node, name: &str) -> Vec<Node> {
    node.children
        .into_iter()
        .filter(|c| c.name == name)
        .collect()
}

/// Trims leading/trailing whitespace from an owned `String` without
/// allocating a new buffer. `truncate`/`drain` shrink the existing allocation
/// in place; in the common case (no surrounding whitespace, since SOAP
/// responses are not pretty-printed) this is a length-field write only.
fn into_trimmed(mut s: String) -> String {
    let start = s.len() - s.trim_start().len();
    let end = start + s[start..].trim_end().len();
    s.truncate(end);
    if start > 0 {
        s.drain(..start);
    }
    s
}

/// Parses a per-record `<errors>` element.
fn parse_error(node: &Node) -> SoapError {
    SoapError {
        status_code: node.child_text("statusCode").unwrap_or_default(),
        message: node.child_text("message").unwrap_or_default(),
        fields: node
            .children_named("fields")
            .map(Node::text_owned)
            .collect(),
    }
}

/// Parses a response `sObject` (a `<records>` or `<record>` element).
///
/// De-duplicates the repeated `Id` element (a Partner WSDL quirk). An element
/// with child elements is a relationship: a parent record when it has a
/// `<type>` child, otherwise a child subquery `QueryResult`. A nil
/// relationship (`xsi:nil="true"`, no children) stays a `None` field.
///
/// Consumes `node` instead of borrowing it: each field's name and text move
/// directly into the result instead of being cloned out of a borrowed DOM,
/// which matters here because this runs once per field per record.
fn parse_record(node: Node) -> SObject {
    let mut obj = SObject::new(String::new());
    obj.fields.reserve(node.children.len());
    let mut seen_id = false;
    for child in node.children {
        if child.name == "type" {
            obj.sobject_type = into_trimmed(child.text);
            continue;
        }
        if child.name == "Id" {
            if seen_id {
                continue;
            }
            seen_id = true;
        }
        if child.children.iter().any(|c| !c.name.is_empty()) {
            let name = child.name.clone();
            let relationship = if child.find_child("type").is_some() {
                Relationship::Record(Box::new(parse_record(child)))
            } else {
                Relationship::Records(query_result_from_node(child))
            };
            obj.relationships.push((name, relationship));
            continue;
        }
        let value = if child.nil {
            None
        } else {
            Some(into_trimmed(child.text))
        };
        obj.fields.push((child.name, value));
    }
    obj
}

/// Builds a [`QueryResult`] from a `<result>` element or a child subquery.
fn query_result_from_node(node: Node) -> QueryResult {
    let done = node.child_bool("done").unwrap_or(true);
    let query_locator = node
        .find_child("queryLocator")
        .filter(|n| !n.nil)
        .map(Node::text_owned)
        .filter(|s| !s.is_empty());
    let size = node.child_i64("size").unwrap_or(0);
    let records = take_named_children(node, "records")
        .into_iter()
        .map(parse_record)
        .collect();
    QueryResult {
        done,
        query_locator,
        size,
        records,
    }
}

/// Parses a `createResponse`/`updateResponse` body into `SaveResult`s.
pub fn parse_save_results(xml: &str) -> Result<Vec<SaveResult>> {
    let root = parse_document(xml)?;
    Ok(operation_result_nodes(&root)
        .into_iter()
        .map(|node| SaveResult {
            id: node.child_text("id").filter(|s| !s.is_empty()),
            success: node.child_bool("success").unwrap_or(false),
            errors: node.children_named("errors").map(parse_error).collect(),
        })
        .collect())
}

/// Parses an `upsertResponse` body into `UpsertResult`s.
pub fn parse_upsert_results(xml: &str) -> Result<Vec<UpsertResult>> {
    let root = parse_document(xml)?;
    Ok(operation_result_nodes(&root)
        .into_iter()
        .map(|node| UpsertResult {
            created: node.child_bool("created").unwrap_or(false),
            id: node.child_text("id").filter(|s| !s.is_empty()),
            success: node.child_bool("success").unwrap_or(false),
            errors: node.children_named("errors").map(parse_error).collect(),
        })
        .collect())
}

/// Parses a `deleteResponse` body into `DeleteResult`s.
pub fn parse_delete_results(xml: &str) -> Result<Vec<DeleteResult>> {
    let root = parse_document(xml)?;
    Ok(operation_result_nodes(&root)
        .into_iter()
        .map(|node| DeleteResult {
            id: node.child_text("id").filter(|s| !s.is_empty()),
            success: node.child_bool("success").unwrap_or(false),
            errors: node.children_named("errors").map(parse_error).collect(),
        })
        .collect())
}

/// Parses a `retrieveResponse` body into records, skipping nil (not-found) slots.
pub fn parse_retrieve(xml: &str) -> Result<Vec<SObject>> {
    let root = parse_document(xml)?;
    Ok(take_operation_results(root)
        .into_iter()
        .filter(|node| !node.nil)
        .map(parse_record)
        .collect())
}

/// Parses a `retrieveResponse` body while preserving not-found slots.
///
/// Unlike [`parse_retrieve`], which drops the nil (not-found) entries, this
/// returns one positional [`Option`] per requested Id: `None` for a nil slot and
/// `Some(record)` otherwise. This preserves the caller's Id-to-result alignment,
/// which the typed retrieve relies on.
pub fn parse_retrieve_optional(xml: &str) -> Result<Vec<Option<SObject>>> {
    let root = parse_document(xml)?;
    Ok(take_operation_results(root)
        .into_iter()
        .map(|node| {
            if node.nil {
                None
            } else {
                Some(parse_record(node))
            }
        })
        .collect())
}

/// Parses a `query`/`queryMore`/`queryAll` response body into a [`QueryResult`].
pub fn parse_query_result(xml: &str) -> Result<QueryResult> {
    let root = parse_document(xml)?;
    let mut results = take_operation_results(root);
    if results.is_empty() {
        return Ok(QueryResult {
            done: true,
            query_locator: None,
            size: 0,
            records: Vec::new(),
        });
    }
    Ok(query_result_from_node(results.remove(0)))
}

/// Parses a `searchResponse` body into a [`SearchResult`].
pub fn parse_search_result(xml: &str) -> Result<SearchResult> {
    let root = parse_document(xml)?;
    let mut results = take_operation_results(root);
    if results.is_empty() {
        return Ok(SearchResult::default());
    }
    let result = results.remove(0);
    let records = take_named_children(result, "searchRecords")
        .into_iter()
        .map(|mut sr| {
            if let Some(idx) = sr.children.iter().position(|c| c.name == "record") {
                parse_record(sr.children.remove(idx))
            } else {
                parse_record(sr)
            }
        })
        .collect();
    Ok(SearchResult { records })
}

/// Parses a picklist entry element.
fn parse_picklist_entry(node: &Node) -> PicklistEntry {
    PicklistEntry {
        value: node.child_text("value").unwrap_or_default(),
        label: node.child_text("label"),
        active: node.child_bool("active"),
        default_value: node.child_bool("defaultValue"),
    }
}

/// Parses a `<fields>` element from a describe result.
fn parse_field_describe(node: &Node) -> FieldDescribe {
    FieldDescribe {
        name: node.child_text("name").unwrap_or_default(),
        label: node.child_text("label"),
        field_type: node.child_text("type"),
        length: node.child_i64("length"),
        nillable: node.child_bool("nillable"),
        custom: node.child_bool("custom"),
        picklist_values: node
            .children_named("picklistValues")
            .map(parse_picklist_entry)
            .collect(),
    }
}

/// Parses a `describeSObjectResponse` body into a [`DescribeSObjectResult`].
pub fn parse_describe_sobject(xml: &str) -> Result<DescribeSObjectResult> {
    let root = parse_document(xml)?;
    let results = operation_result_nodes(&root);
    let result = results
        .into_iter()
        .next()
        .ok_or_else(|| ForceError::InvalidInput("missing describeSObject result".to_string()))?;
    Ok(describe_sobject_from_node(result))
}

/// Parses a `describeSObjectsResponse` body into multiple describe results.
pub fn parse_describe_sobjects(xml: &str) -> Result<Vec<DescribeSObjectResult>> {
    let root = parse_document(xml)?;
    Ok(operation_result_nodes(&root)
        .into_iter()
        .map(describe_sobject_from_node)
        .collect())
}

/// Builds a [`DescribeSObjectResult`] from a `<result>` node.
fn describe_sobject_from_node(result: &Node) -> DescribeSObjectResult {
    DescribeSObjectResult {
        name: result.child_text("name").unwrap_or_default(),
        label: result.child_text("label"),
        label_plural: result.child_text("labelPlural"),
        key_prefix: result.child_text("keyPrefix").filter(|s| !s.is_empty()),
        custom: result.child_bool("custom").unwrap_or(false),
        createable: result.child_bool("createable").unwrap_or(false),
        updateable: result.child_bool("updateable").unwrap_or(false),
        deletable: result.child_bool("deletable").unwrap_or(false),
        queryable: result.child_bool("queryable").unwrap_or(false),
        fields: result
            .children_named("fields")
            .map(parse_field_describe)
            .collect(),
    }
}

/// Parses a `describeGlobalResponse` body into a [`DescribeGlobalResult`].
pub fn parse_describe_global(xml: &str) -> Result<DescribeGlobalResult> {
    let root = parse_document(xml)?;
    let results = operation_result_nodes(&root);
    let Some(result) = results.into_iter().next() else {
        return Ok(DescribeGlobalResult::default());
    };
    Ok(DescribeGlobalResult {
        encoding: result.child_text("encoding"),
        max_batch_size: result.child_i64("maxBatchSize"),
        sobjects: result
            .children_named("sobjects")
            .map(|node| DescribeGlobalSObject {
                name: node.child_text("name").unwrap_or_default(),
                label: node.child_text("label"),
                key_prefix: node.child_text("keyPrefix").filter(|s| !s.is_empty()),
                custom: node.child_bool("custom").unwrap_or(false),
                createable: node.child_bool("createable").unwrap_or(false),
                queryable: node.child_bool("queryable").unwrap_or(false),
                updateable: node.child_bool("updateable").unwrap_or(false),
                deletable: node.child_bool("deletable").unwrap_or(false),
            })
            .collect(),
    })
}

/// Parses a `getUserInfoResponse` body into a [`UserInfo`].
pub fn parse_user_info(xml: &str) -> Result<UserInfo> {
    let root = parse_document(xml)?;
    let results = operation_result_nodes(&root);
    let result = results
        .into_iter()
        .next()
        .ok_or_else(|| ForceError::InvalidInput("missing getUserInfo result".to_string()))?;
    Ok(UserInfo {
        user_id: result.child_text("userId").unwrap_or_default(),
        user_full_name: result.child_text("userFullName").unwrap_or_default(),
        user_email: result.child_text("userEmail").unwrap_or_default(),
        user_name: result.child_text("userName").unwrap_or_default(),
        organization_id: result.child_text("organizationId").unwrap_or_default(),
        organization_name: result.child_text("organizationName").unwrap_or_default(),
        profile_id: result.child_text("profileId").filter(|s| !s.is_empty()),
        role_id: result.child_text("roleId").filter(|s| !s.is_empty()),
        session_seconds_valid: result.child_i64("sessionSecondsValid"),
        user_default_currency_iso_code: result.child_text("userDefaultCurrencyIsoCode"),
        user_language: result.child_text("userLanguage"),
        user_locale: result.child_text("userLocale"),
        user_time_zone: result.child_text("userTimeZone"),
        user_type: result.child_text("userType"),
        currency_symbol: result.child_text("currencySymbol"),
        org_default_currency_iso_code: result.child_text("orgDefaultCurrencyIsoCode"),
        org_disallow_html_attachments: result.child_bool("orgDisallowHtmlAttachments"),
        org_has_person_accounts: result.child_bool("orgHasPersonAccounts"),
        accessibility_mode: result.child_bool("accessibilityMode"),
    })
}

/// Parses a `getServerTimestampResponse` body into its ISO-8601 timestamp string.
pub fn parse_server_timestamp(xml: &str) -> Result<String> {
    let root = parse_document(xml)?;
    let results = operation_result_nodes(&root);
    results
        .into_iter()
        .next()
        .and_then(|result| result.child_text("timestamp"))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ForceError::InvalidInput("missing server timestamp".to_string()))
}

/// Collects the trimmed text of every direct child named `name`.
fn texts(node: &Node, name: &str) -> Vec<String> {
    node.children_named(name)
        .map(Node::text_owned)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Returns the trimmed text of the first non-nil child named `name`.
fn non_nil_text(node: &Node, name: &str) -> Option<String> {
    node.find_child(name)
        .filter(|n| !n.nil)
        .map(Node::text_owned)
        .filter(|s| !s.is_empty())
}

/// Parses a `mergeResponse` body into `MergeResult`s.
pub fn parse_merge_results(xml: &str) -> Result<Vec<MergeResult>> {
    let root = parse_document(xml)?;
    Ok(operation_result_nodes(&root)
        .into_iter()
        .map(|node| MergeResult {
            id: non_nil_text(node, "id"),
            success: node.child_bool("success").unwrap_or(false),
            merged_record_ids: texts(node, "mergedRecordIds"),
            updated_related_ids: texts(node, "updatedRelatedIds"),
            errors: node.children_named("errors").map(parse_error).collect(),
        })
        .collect())
}

/// Parses a `convertLeadResponse` body into `LeadConvertResult`s.
pub fn parse_lead_convert_results(xml: &str) -> Result<Vec<LeadConvertResult>> {
    let root = parse_document(xml)?;
    Ok(operation_result_nodes(&root)
        .into_iter()
        .map(|node| LeadConvertResult {
            lead_id: non_nil_text(node, "leadId"),
            account_id: non_nil_text(node, "accountId"),
            contact_id: non_nil_text(node, "contactId"),
            opportunity_id: non_nil_text(node, "opportunityId"),
            related_person_account_id: non_nil_text(node, "relatedPersonAccountId"),
            success: node.child_bool("success").unwrap_or(false),
            errors: node.children_named("errors").map(parse_error).collect(),
        })
        .collect())
}

/// Parses a `resetPasswordResponse` body into the generated password.
pub fn parse_reset_password(xml: &str) -> Result<String> {
    let root = parse_document(xml)?;
    operation_result_nodes(&root)
        .into_iter()
        .next()
        .and_then(|result| result.child_text("password"))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ForceError::InvalidInput("missing resetPassword result".to_string()))
}

/// Reads the `LimitInfoHeader` of a response, if it has one.
///
/// Only the header fragment is parsed, not the whole response, so this stays
/// cheap on large query responses. A malformed header yields no entries.
pub fn parse_limit_info(xml: &str) -> Vec<LimitInfo> {
    const TAG: &str = "LimitInfoHeader";
    let Some(first) = xml.find(TAG) else {
        return Vec::new();
    };
    // The closing tag is the next occurrence: the header does not nest.
    let after = first + TAG.len();
    let Some(last) = xml[after..].find(TAG).map(|i| after + i) else {
        return Vec::new();
    };
    let Some(start) = xml[..first].rfind('<') else {
        return Vec::new();
    };
    let Some(end) = xml[last..].find('>').map(|i| last + i + 1) else {
        return Vec::new();
    };
    let Ok(root) = parse_document(&xml[start..end]) else {
        return Vec::new();
    };
    root.find_descendant(TAG).map_or_else(Vec::new, |header| {
        header
            .children_named("limitInfo")
            .map(|n| LimitInfo {
                limit_type: n.child_text("type").unwrap_or_default(),
                current: n.child_i64("current").unwrap_or(0),
                limit: n.child_i64("limit").unwrap_or(0),
            })
            .collect()
    })
}
