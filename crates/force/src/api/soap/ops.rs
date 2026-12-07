//! Record and user operations for the SOAP Partner API: `merge`,
//! `convertLead`, `setPassword` and `resetPassword`.

use super::{
    LeadConvert, LeadConvertResult, MergeRequest, MergeResult, SoapHandler, envelope, parse,
};
use crate::error::{ForceError, Result};
use secrecy::{ExposeSecret, SecretString};

/// Salesforce merges at most two records into the master per request.
const MAX_MERGE_IDS: usize = 2;
/// Partner calls take at most 200 items.
const MAX_BATCH: usize = 200;
/// `convertLead` takes at most 100 `LeadConvert` objects.
const MAX_LEAD_CONVERTS: usize = 100;

/// Rejects batches the server would refuse, before sending anything.
fn check_batch(call: &str, len: usize, max: usize) -> Result<()> {
    if len == 0 || len > max {
        return Err(ForceError::InvalidInput(format!(
            "{call} takes 1 to {max} items, got {len}"
        )));
    }
    Ok(())
}

/// Appends `<urn:{name}>{escaped}</urn:{name}>`.
fn push_element(out: &mut String, name: &str, value: &str) {
    out.push_str("<urn:");
    out.push_str(name);
    out.push('>');
    out.push_str(envelope::escape_text(value).as_ref());
    out.push_str("</urn:");
    out.push_str(name);
    out.push('>');
}

/// Appends the element when `value` is set.
fn push_opt(out: &mut String, name: &str, value: Option<&str>) {
    if let Some(value) = value {
        push_element(out, name, value);
    }
}

/// Appends a boolean element when `value` is set.
fn push_bool(out: &mut String, name: &str, value: Option<bool>) {
    if let Some(value) = value {
        push_element(out, name, if value { "true" } else { "false" });
    }
}

/// Builds the `<urn:merge>` body.
pub(super) fn merge_body(requests: &[MergeRequest]) -> Result<String> {
    check_batch("merge", requests.len(), MAX_BATCH)?;
    let mut body = String::with_capacity(requests.len().saturating_mul(256) + 32);
    body.push_str("<urn:merge>");
    for request in requests {
        let ids = request.record_to_merge_ids.len();
        if ids == 0 || ids > MAX_MERGE_IDS {
            return Err(ForceError::InvalidInput(format!(
                "merge takes 1 or {MAX_MERGE_IDS} records to merge per request, got {ids}"
            )));
        }
        if request.master_record.id().is_none() {
            return Err(ForceError::InvalidInput(
                "merge master record needs an Id field".to_string(),
            ));
        }
        body.push_str("<urn:request>");
        envelope::serialize_sobject_as(&mut body, "urn:masterRecord", &request.master_record);
        for id in &request.record_to_merge_ids {
            push_element(&mut body, "recordToMergeIds", id);
        }
        body.push_str("</urn:request>");
    }
    body.push_str("</urn:merge>");
    Ok(body)
}

/// Builds the `<urn:convertLead>` body, with elements in WSDL order.
pub(super) fn convert_lead_body(converts: &[LeadConvert]) -> Result<String> {
    check_batch("convertLead", converts.len(), MAX_LEAD_CONVERTS)?;
    let mut body = String::with_capacity(converts.len().saturating_mul(256) + 32);
    body.push_str("<urn:convertLead>");
    for c in converts {
        if c.lead_id.is_empty() || c.converted_status.is_empty() {
            return Err(ForceError::InvalidInput(
                "convertLead needs lead_id and converted_status".to_string(),
            ));
        }
        body.push_str("<urn:leadConverts>");
        push_opt(&mut body, "accountId", c.account_id.as_deref());
        push_bool(
            &mut body,
            "bypassAccountDedupeCheck",
            c.bypass_account_dedupe_check,
        );
        push_bool(
            &mut body,
            "bypassContactDedupeCheck",
            c.bypass_contact_dedupe_check,
        );
        push_opt(&mut body, "contactId", c.contact_id.as_deref());
        push_element(&mut body, "convertedStatus", &c.converted_status);
        push_bool(
            &mut body,
            "doNotCreateOpportunity",
            c.do_not_create_opportunity,
        );
        push_element(&mut body, "leadId", &c.lead_id);
        push_opt(&mut body, "opportunityId", c.opportunity_id.as_deref());
        push_opt(&mut body, "opportunityName", c.opportunity_name.as_deref());
        push_bool(&mut body, "overwriteLeadSource", c.overwrite_lead_source);
        push_opt(&mut body, "ownerId", c.owner_id.as_deref());
        push_bool(
            &mut body,
            "sendNotificationEmail",
            c.send_notification_email,
        );
        body.push_str("</urn:leadConverts>");
    }
    body.push_str("</urn:convertLead>");
    Ok(body)
}

impl<A: crate::auth::Authenticator> SoapHandler<A> {
    /// Merges up to two records into a master record, per request (up to 200
    /// requests per call). Works on accounts, contacts, leads and cases.
    ///
    /// Returns one [`MergeResult`] per request, in order. A failed merge is
    /// reported with `success = false`, not as an error.
    ///
    /// # Errors
    ///
    /// [`ForceError::InvalidInput`] for an empty or oversized batch, a request
    /// without 1 or 2 merge Ids, or a master without `Id`. Otherwise a
    /// transport failure, a SOAP fault, or an XML parse error.
    pub async fn merge(&self, requests: &[MergeRequest]) -> Result<Vec<MergeResult>> {
        let body = merge_body(requests)?;
        let xml = self.send(&body).await?;
        parse::parse_merge_results(&xml)
    }

    /// Converts leads into accounts, contacts and (optionally) opportunities,
    /// up to 100 per call.
    ///
    /// Returns one [`LeadConvertResult`] per lead, in order. A failed
    /// conversion is reported with `success = false`, not as an error.
    ///
    /// # Errors
    ///
    /// [`ForceError::InvalidInput`] for an empty or oversized batch, or a
    /// convert without `lead_id` or `converted_status`. Otherwise a transport
    /// failure, a SOAP fault, or an XML parse error.
    pub async fn convert_lead(&self, converts: &[LeadConvert]) -> Result<Vec<LeadConvertResult>> {
        let body = convert_lead_body(converts)?;
        let xml = self.send(&body).await?;
        parse::parse_lead_convert_results(&xml)
    }

    /// Sets a user's password. Needs the "Manage Users" permission.
    ///
    /// # Errors
    ///
    /// A SOAP fault (for example `INVALID_NEW_PASSWORD` when the password
    /// breaks the org's policy), a transport failure, or an XML parse error.
    pub async fn set_password(&self, user_id: &str, password: &SecretString) -> Result<()> {
        let mut body = String::from("<urn:setPassword>");
        push_element(&mut body, "userId", user_id);
        push_element(&mut body, "password", password.expose_secret());
        body.push_str("</urn:setPassword>");
        self.send(&body).await?;
        Ok(())
    }

    /// Resets a user's password to a generated one and returns it. Salesforce
    /// does not email the user. Needs the "Manage Users" permission.
    ///
    /// # Errors
    ///
    /// A SOAP fault, a transport failure, or a response without a password.
    pub async fn reset_password(&self, user_id: &str) -> Result<SecretString> {
        let mut body = String::from("<urn:resetPassword>");
        push_element(&mut body, "userId", user_id);
        body.push_str("</urn:resetPassword>");
        let xml = self.send(&body).await?;
        parse::parse_reset_password(&xml).map(SecretString::from)
    }
}
