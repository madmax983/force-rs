//! A small namespace-prefix-agnostic DOM for SOAP responses, and escaping.

use crate::error::{MarketingCloudError, Result};
use quick_xml::Reader;
use quick_xml::events::{BytesRef, BytesStart, Event};

/// A parsed XML element, keyed on its local (prefix-stripped) name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Node {
    /// Local element name.
    pub name: String,
    /// Local part of the `xsi:type` attribute, if any.
    pub xsi_type: Option<String>,
    /// Direct text content, entities resolved.
    pub text: String,
    /// Direct child elements, in document order.
    pub children: Vec<Self>,
}

impl Node {
    /// The first direct child with this local name.
    pub fn child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Trimmed text of the first direct child with this name.
    pub fn child_text(&self, name: &str) -> Option<String> {
        self.child(name).map(|c| c.text.trim().to_string())
    }

    /// Direct children with this local name.
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Self> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Depth-first search for the first descendant (or self) with this name.
    pub fn descendant(&self, name: &str) -> Option<&Self> {
        if self.name == name {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.descendant(name))
    }
}

fn node_from_start(start: &BytesStart<'_>) -> Node {
    let name = String::from_utf8_lossy(start.local_name().as_ref()).into_owned();
    let xsi_type = start.attributes().flatten().find_map(|attr| {
        (attr.key.local_name().as_ref() == b"type").then(|| {
            let value = String::from_utf8_lossy(attr.value.as_ref()).into_owned();
            value
                .rsplit_once(':')
                .map_or_else(|| value.clone(), |(_, local)| local.to_string())
        })
    });
    Node {
        name,
        xsi_type,
        ..Node::default()
    }
}

fn resolve_ref(reference: &BytesRef<'_>) -> String {
    if let Ok(Some(ch)) = reference.resolve_char_ref() {
        return ch.to_string();
    }
    reference
        .decode()
        .ok()
        .and_then(|name| quick_xml::escape::resolve_predefined_entity(&name).map(str::to_string))
        .unwrap_or_default()
}

/// The error for a response that is not well-formed XML.
pub fn invalid_xml(status: u16, detail: impl std::fmt::Display) -> MarketingCloudError {
    MarketingCloudError::Api {
        status,
        message: format!("invalid SOAP response: {detail}"),
        error_code: Some("INVALID_XML".to_string()),
        documentation: None,
        request_id: None,
    }
}

/// Parses a document into a synthetic root whose children are the top-level elements.
pub fn parse_document(xml: &str, status: u16) -> Result<Node> {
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
                let decoded = text.decode().map_err(|e| invalid_xml(status, e))?;
                if let Some(parent) = stack.last_mut() {
                    parent.text.push_str(&decoded);
                }
            }
            Ok(Event::CData(cdata)) => {
                let decoded = cdata.decode().map_err(|e| invalid_xml(status, e))?;
                if let Some(parent) = stack.last_mut() {
                    parent.text.push_str(&decoded);
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                if let Some(parent) = stack.last_mut() {
                    parent.text.push_str(&resolve_ref(&reference));
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() < 2 {
                    return Err(invalid_xml(status, "unbalanced end tag"));
                }
                if let Some(node) = stack.pop() {
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(invalid_xml(status, error)),
        }
    }
    if stack.len() != 1 {
        return Err(invalid_xml(status, "unclosed element"));
    }
    stack
        .pop()
        .ok_or_else(|| invalid_xml(status, "empty document"))
}

/// Escapes text for an element body or attribute value.
pub fn escape(value: &str) -> std::borrow::Cow<'_, str> {
    quick_xml::escape::escape(value)
}

/// Whether `name` is safe to use as an element name or `xsi:type` value.
pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefixes_types_entities_and_cdata() {
        let root = parse_document(
            r#"<?xml version="1.0"?><s:Envelope xmlns:s="x" xmlns:xsi="y"><s:Body>
            <Results xsi:type="DataExtensionObject"><Name>A &amp; B&#33;</Name><Note><![CDATA[<b>]]></Note><Empty/></Results>
            </s:Body></s:Envelope>"#,
            200,
        )
        .unwrap();
        let results = root.descendant("Results").unwrap();
        assert_eq!(results.xsi_type.as_deref(), Some("DataExtensionObject"));
        assert_eq!(results.child_text("Name").as_deref(), Some("A & B!"));
        assert_eq!(results.child_text("Note").as_deref(), Some("<b>"));
        assert_eq!(results.child_text("Empty").as_deref(), Some(""));
        assert_eq!(results.children_named("Name").count(), 1);
        assert!(root.descendant("Missing").is_none());
    }

    #[test]
    fn prefixed_xsi_type_keeps_the_local_part() {
        let root =
            parse_document(r#"<a xmlns:p="z" t:type="p:Subscriber" xmlns:t="y"/>"#, 200).unwrap();
        assert_eq!(root.children[0].xsi_type.as_deref(), Some("Subscriber"));
    }

    #[test]
    fn malformed_documents_are_errors() {
        for bad in ["<a><b></a>", "<a>", "</a>"] {
            let Err(MarketingCloudError::Api {
                error_code, status, ..
            }) = parse_document(bad, 500)
            else {
                panic!("expected an error for {bad}");
            };
            assert_eq!(error_code.as_deref(), Some("INVALID_XML"));
            assert_eq!(status, 500);
        }
    }

    #[test]
    fn names_and_escaping() {
        assert!(is_valid_name("DataExtensionObject"));
        assert!(is_valid_name("_x-1.y"));
        assert!(!is_valid_name(""));
        assert!(!is_valid_name("1abc"));
        assert!(!is_valid_name("a b"));
        assert!(!is_valid_name("a><b"));
        assert_eq!(escape("<a & \"b\">"), "&lt;a &amp; &quot;b&quot;&gt;");
    }
}
