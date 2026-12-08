//! Marketing Cloud Engagement SOAP API (`Service.asmx`), feature `soap`.
//!
//! Untyped access to the SOAP-only parts of Marketing Cloud: retrieve any object
//! type with filters and paging, create, update, upsert and delete objects,
//! `Perform` actions and `Describe`. The OAuth token goes in the `fueloauth`
//! header; the base URL is the token's `soap_instance_url`.

pub(crate) mod types;
pub(crate) mod xml;

#[cfg(test)]
mod tests;

use crate::client::MarketingCloudClient;
use crate::error::{MarketingCloudError, Result};
use std::fmt::Write as _;
use types::SaveAction;
pub use types::{
    Filter, LogicalOperator, ObjectDefinition, ObjectResult, PropertyDefinition, RetrievePage,
    RetrieveRequest, SaveResponse, SimpleOperator, SoapObject, SoapValue,
};
use xml::{Node, escape, is_valid_name};

const NS_ENVELOPE: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const NS_XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const NS_PARTNER: &str = "http://exacttarget.com/wsdl/partnerAPI";
const NS_FUEL: &str = "http://exacttarget.com";

/// Retrieve pages followed by [`SoapHandler::retrieve_all`] before it stops
/// with an error (2,500 objects a page: 10 million objects).
pub const MAX_RETRIEVE_PAGES: usize = 4_000;

/// Handler for the Marketing Cloud SOAP API.
#[derive(Debug)]
pub struct SoapHandler<'a> {
    client: &'a MarketingCloudClient,
    account_id: Option<String>,
}

impl<'a> SoapHandler<'a> {
    pub(crate) const fn new(client: &'a MarketingCloudClient) -> Self {
        Self {
            client,
            account_id: None,
        }
    }

    /// Scopes calls to a business unit (MID): they use that unit's token.
    #[must_use]
    pub fn for_business_unit(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    /// Retrieves the first page (up to 2,500 objects) of a `RetrieveRequest`.
    ///
    /// # Errors
    ///
    /// A SOAP fault, an `Error` overall status, an empty property list or an
    /// invalid name is an error.
    pub async fn retrieve(&self, request: &RetrieveRequest) -> Result<RetrievePage> {
        let body = render_retrieve(request)?;
        let (status, root) = self.call("Retrieve", &body).await?;
        parse_retrieve(status, &root)
    }

    /// Retrieves the next page of an earlier retrieve (`ContinueRequest`).
    ///
    /// # Errors
    ///
    /// As [`retrieve`](Self::retrieve).
    pub async fn retrieve_more(&self, request_id: &str) -> Result<RetrievePage> {
        let body = format!(
            "<RetrieveRequestMsg xmlns=\"{NS_PARTNER}\"><RetrieveRequest><ContinueRequest>{}</ContinueRequest></RetrieveRequest></RetrieveRequestMsg>",
            escape(request_id)
        );
        let (status, root) = self.call("Retrieve", &body).await?;
        parse_retrieve(status, &root)
    }

    /// Retrieves every page and returns all objects.
    ///
    /// # Errors
    ///
    /// As [`retrieve`](Self::retrieve), and when a `MoreDataAvailable` page has
    /// no request ID or more than [`MAX_RETRIEVE_PAGES`] pages come back.
    pub async fn retrieve_all(&self, request: &RetrieveRequest) -> Result<Vec<SoapObject>> {
        let mut page = self.retrieve(request).await?;
        let mut objects = std::mem::take(&mut page.results);
        let mut pages = 1;
        while page.more_data_available() {
            if pages >= MAX_RETRIEVE_PAGES {
                return Err(api_error(
                    200,
                    "retrieve exceeded MAX_RETRIEVE_PAGES",
                    "TOO_MANY_PAGES",
                    page.request_id,
                ));
            }
            let Some(request_id) = page.request_id.clone() else {
                return Err(api_error(
                    200,
                    "MoreDataAvailable without a RequestID",
                    "MISSING_REQUEST_ID",
                    None,
                ));
            };
            page = self.retrieve_more(&request_id).await?;
            objects.append(&mut page.results);
            pages += 1;
        }
        Ok(objects)
    }

    /// Creates objects. Each object needs an `object_type`.
    ///
    /// # Errors
    ///
    /// A SOAP fault, an invalid name, or an `Error` status with no per-object
    /// results. A failed object is `Ok`: check [`SaveResponse::all_ok`].
    pub async fn create(&self, objects: &[SoapObject]) -> Result<SaveResponse> {
        self.save("Create", "CreateRequest", None, objects).await
    }

    /// Updates objects, matched by their key fields.
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create).
    pub async fn update(&self, objects: &[SoapObject]) -> Result<SaveResponse> {
        self.save("Update", "UpdateRequest", None, objects).await
    }

    /// Updates objects and creates the ones that do not exist
    /// (`SaveAction` `UpdateAdd` on every property).
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create).
    pub async fn upsert(&self, objects: &[SoapObject]) -> Result<SaveResponse> {
        self.save(
            "Update",
            "UpdateRequest",
            Some(SaveAction::UpdateAdd),
            objects,
        )
        .await
    }

    /// Deletes objects, matched by their key fields.
    ///
    /// A [`SoapObject::data_extension_row`] is sent with its columns as
    /// `Keys/Key`, so pass only the row's primary-key columns.
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create).
    pub async fn delete(&self, objects: &[SoapObject]) -> Result<SaveResponse> {
        let objects: Vec<SoapObject> = objects.iter().map(SoapObject::for_delete).collect();
        self.save("Delete", "DeleteRequest", None, &objects).await
    }

    /// Runs an action (such as `start` on a `TriggeredSendDefinition` or an
    /// `ImportDefinition`) on each definition.
    ///
    /// # Errors
    ///
    /// As [`create`](Self::create), and an invalid action name.
    pub async fn perform(&self, action: &str, definitions: &[SoapObject]) -> Result<SaveResponse> {
        require_name(action)?;
        require_objects(definitions)?;
        let mut body = format!(
            "<PerformRequestMsg xmlns=\"{NS_PARTNER}\"><Action>{action}</Action><Definitions>"
        );
        for definition in definitions {
            render_object(&mut body, "Definition", definition, true)?;
        }
        body.push_str("</Definitions></PerformRequestMsg>");
        let (status, root) = self.call("Perform", &body).await?;
        parse_save(status, &root, "PerformResponseMsg")
    }

    /// Describes an object type: its properties and which can be retrieved,
    /// created and updated.
    ///
    /// # Errors
    ///
    /// A SOAP fault, an invalid name, or no definition in the response.
    pub async fn describe(&self, object_type: &str) -> Result<ObjectDefinition> {
        require_name(object_type)?;
        let body = format!(
            "<DefinitionRequestMsg xmlns=\"{NS_PARTNER}\"><DescribeRequests><ObjectDefinitionRequest><ObjectType>{object_type}</ObjectType></ObjectDefinitionRequest></DescribeRequests></DefinitionRequestMsg>"
        );
        let (status, root) = self.call("Describe", &body).await?;
        parse_describe(status, &root)
    }

    /// Sends a raw SOAP body (the element inside `<s:Body>`) with this
    /// `SOAPAction`, and returns the response XML. Faults are still errors.
    ///
    /// # Errors
    ///
    /// A transport error, an invalid action name, or a SOAP fault.
    pub async fn raw(&self, action: &str, body: &str) -> Result<String> {
        require_name(action)?;
        let (_, text) = self.send_with_retry(action, body).await?;
        Ok(text)
    }

    async fn save(
        &self,
        action: &str,
        element: &str,
        save_action: Option<SaveAction>,
        objects: &[SoapObject],
    ) -> Result<SaveResponse> {
        require_objects(objects)?;
        let mut body = format!("<{element} xmlns=\"{NS_PARTNER}\"><Options>");
        if let Some(save_action) = save_action {
            let _ = write!(
                body,
                "<SaveOptions><SaveOption><PropertyName>*</PropertyName><SaveAction>{}</SaveAction></SaveOption></SaveOptions>",
                save_action.as_str()
            );
        }
        body.push_str("</Options>");
        for object in objects {
            render_object(&mut body, "Objects", object, true)?;
        }
        let _ = write!(body, "</{element}>");
        let (status, root) = self.call(action, &body).await?;
        let response = element.replace("Request", "Response");
        parse_save(status, &root, &response)
    }

    async fn call(&self, action: &str, body: &str) -> Result<(u16, Node)> {
        let (status, text) = self.send_with_retry(action, body).await?;
        let root = xml::parse_document(&text, status)?;
        Ok((status, root))
    }

    /// Sends once; on an expired or rejected token, drops it and sends once more.
    async fn send_with_retry(&self, action: &str, body: &str) -> Result<(u16, String)> {
        match self.send(action, body).await {
            Err(error) if is_auth_failure(&error) => {
                self.client
                    .invalidate_token(self.account_id.as_deref())
                    .await;
                self.send(action, body).await
            }
            other => other,
        }
    }

    async fn send(&self, action: &str, body: &str) -> Result<(u16, String)> {
        let token = self.client.token(self.account_id.as_deref()).await?;
        let url = format!(
            "{}/Service.asmx",
            token.soap_instance_url().trim_end_matches('/')
        );
        let envelope = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><s:Envelope xmlns:s=\"{NS_ENVELOPE}\" xmlns:xsi=\"{NS_XSI}\"><s:Header><fueloauth xmlns=\"{NS_FUEL}\">{}</fueloauth></s:Header><s:Body>{body}</s:Body></s:Envelope>",
            escape(token.as_str())
        );
        let response = self
            .client
            .http()
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .header("SOAPAction", action)
            .body(envelope)
            .send()
            .await?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if let Ok(root) = xml::parse_document(&text, status) {
            if let Some(fault) = root.descendant("Fault") {
                let code = fault.child_text("faultcode").unwrap_or_default();
                let message = fault.child_text("faultstring").unwrap_or_default();
                return Err(api_error(status, &message, &code, None));
            }
        }
        if !(200..300).contains(&status) {
            return Err(MarketingCloudError::from_error_body(status, &text));
        }
        Ok((status, text))
    }
}

fn api_error(
    status: u16,
    message: &str,
    code: &str,
    request_id: Option<String>,
) -> MarketingCloudError {
    MarketingCloudError::Api {
        status,
        message: message.to_string(),
        error_code: (!code.is_empty()).then(|| code.to_string()),
        documentation: None,
        request_id,
    }
}

fn is_auth_failure(error: &MarketingCloudError) -> bool {
    match error {
        MarketingCloudError::Api {
            status, message, ..
        } => {
            let message = message.to_ascii_lowercase();
            *status == 401
                || message.contains("login failed")
                || message.contains("token expired")
                || message.contains("token is expired")
        }
        _ => false,
    }
}

fn invalid(message: impl Into<String>) -> MarketingCloudError {
    MarketingCloudError::Configuration(message.into())
}

fn require_name(name: &str) -> Result<()> {
    if is_valid_name(name) {
        Ok(())
    } else {
        Err(invalid(format!("invalid SOAP name {name:?}")))
    }
}

fn require_objects(objects: &[SoapObject]) -> Result<()> {
    if objects.is_empty() {
        return Err(invalid("no objects to send"));
    }
    Ok(())
}

/// Writes `<element xsi:type="T">fields</element>`.
fn render_object(
    out: &mut String,
    element: &str,
    object: &SoapObject,
    top_level: bool,
) -> Result<()> {
    require_name(element)?;
    out.push('<');
    out.push_str(element);
    match &object.object_type {
        Some(object_type) => {
            require_name(object_type)?;
            let _ = write!(out, " xsi:type=\"{object_type}\"");
        }
        None if top_level => {
            return Err(invalid(format!(
                "{element} needs an object_type (xsi:type)"
            )));
        }
        None => {}
    }
    out.push('>');
    for (name, value) in &object.fields {
        match value {
            SoapValue::Text(text) => {
                require_name(name)?;
                let _ = write!(out, "<{name}>{}</{name}>", escape(text));
            }
            SoapValue::Object(nested) => render_object(out, name, nested, false)?,
        }
    }
    let _ = write!(out, "</{element}>");
    Ok(())
}

fn render_filter(out: &mut String, element: &str, filter: &Filter) -> Result<()> {
    match filter {
        Filter::Simple {
            property,
            operator,
            values,
        } => {
            let _ = write!(
                out,
                "<{element} xsi:type=\"SimpleFilterPart\"><Property>{}</Property><SimpleOperator>{}</SimpleOperator>",
                escape(property),
                operator.as_str()
            );
            for value in values {
                let _ = write!(out, "<Value>{}</Value>", escape(value));
            }
        }
        Filter::Complex {
            left,
            operator,
            right,
        } => {
            let _ = write!(out, "<{element} xsi:type=\"ComplexFilterPart\">");
            render_filter(out, "LeftOperand", left)?;
            let _ = write!(
                out,
                "<LogicalOperator>{}</LogicalOperator>",
                operator.as_str()
            );
            render_filter(out, "RightOperand", right)?;
        }
    }
    let _ = write!(out, "</{element}>");
    Ok(())
}

fn render_retrieve(request: &RetrieveRequest) -> Result<String> {
    if request.properties.is_empty() {
        return Err(invalid("a retrieve needs at least one property"));
    }
    if request.object_type.trim().is_empty() {
        return Err(invalid("a retrieve needs an object type"));
    }
    let mut body = format!("<RetrieveRequestMsg xmlns=\"{NS_PARTNER}\"><RetrieveRequest>");
    // `ClientIDs` is a repeated `ClientID`: one element per business unit.
    for mid in &request.client_ids {
        let _ = write!(body, "<ClientIDs><ID>{}</ID></ClientIDs>", escape(mid));
    }
    let _ = write!(
        body,
        "<ObjectType>{}</ObjectType>",
        escape(&request.object_type)
    );
    for property in &request.properties {
        let _ = write!(body, "<Properties>{}</Properties>", escape(property));
    }
    if let Some(filter) = &request.filter {
        render_filter(&mut body, "Filter", filter)?;
    }
    if request.query_all_accounts {
        body.push_str("<QueryAllAccounts>true</QueryAllAccounts>");
    }
    body.push_str("</RetrieveRequest></RetrieveRequestMsg>");
    Ok(body)
}

fn status_error(status: u16, overall: &str, request_id: Option<String>) -> MarketingCloudError {
    api_error(status, overall, "SOAP_ERROR", request_id)
}

fn parse_retrieve(status: u16, root: &Node) -> Result<RetrievePage> {
    let message = root
        .descendant("RetrieveResponseMsg")
        .ok_or_else(|| xml::invalid_xml(status, "no RetrieveResponseMsg"))?;
    let overall_status = message.child_text("OverallStatus").unwrap_or_default();
    let request_id = message.child_text("RequestID");
    if overall_status.starts_with("Error") {
        return Err(status_error(status, &overall_status, request_id));
    }
    Ok(RetrievePage {
        results: message
            .children_named("Results")
            .map(SoapObject::from_node)
            .collect(),
        overall_status,
        request_id,
    })
}

fn object_result(node: &Node) -> ObjectResult {
    ObjectResult {
        status_code: node.child_text("StatusCode").unwrap_or_default(),
        status_message: node.child_text("StatusMessage"),
        ordinal_id: node.child_text("OrdinalID").and_then(|v| v.parse().ok()),
        error_code: node.child_text("ErrorCode").and_then(|v| v.parse().ok()),
        new_id: node.child_text("NewID").and_then(|v| v.parse().ok()),
        new_object_id: node.child_text("NewObjectID").filter(|v| !v.is_empty()),
        object: node.child("Object").map(SoapObject::from_node),
    }
}

fn parse_save(status: u16, root: &Node, response: &str) -> Result<SaveResponse> {
    let message = root
        .descendant(response)
        .ok_or_else(|| xml::invalid_xml(status, format!("no {response}")))?;
    let overall_status = message.child_text("OverallStatus").unwrap_or_default();
    let request_id = message.child_text("RequestID");
    // Create/Update/Delete list `Results` per object; Perform nests `Results/Result`.
    let results: Vec<ObjectResult> = message
        .children_named("Results")
        .flat_map(|results| {
            let nested: Vec<&Node> = results.children_named("Result").collect();
            if nested.is_empty() {
                vec![results]
            } else {
                nested
            }
        })
        .map(object_result)
        .collect();
    if results.is_empty() && overall_status.starts_with("Error") {
        return Err(status_error(status, &overall_status, request_id));
    }
    Ok(SaveResponse {
        overall_status,
        request_id,
        results,
    })
}

fn flag(node: &Node, name: &str) -> bool {
    node.child_text(name)
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

fn parse_describe(status: u16, root: &Node) -> Result<ObjectDefinition> {
    let definition = root
        .descendant("ObjectDefinition")
        .ok_or_else(|| xml::invalid_xml(status, "no ObjectDefinition"))?;
    Ok(ObjectDefinition {
        object_type: definition
            .child_text("ObjectType")
            .or_else(|| definition.child_text("Name"))
            .unwrap_or_default(),
        is_retrievable: flag(definition, "IsRetrievable"),
        properties: definition
            .children_named("Properties")
            .map(|p| PropertyDefinition {
                name: p.child_text("Name").unwrap_or_default(),
                data_type: p.child_text("DataType"),
                is_retrievable: flag(p, "IsRetrievable"),
                is_updatable: flag(p, "IsUpdatable"),
                is_creatable: flag(p, "IsCreatable"),
                is_required: flag(p, "IsRequired"),
            })
            .collect(),
    })
}
