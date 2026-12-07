//! Types for the Invocable Actions REST resources (`/actions`).

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Reads a JSON `null` as the type's default (Salesforce sends
/// `"errors": null` on success).
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// One action in a list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ActionSummary {
    /// The action name to invoke.
    #[serde(default)]
    pub name: String,
    /// The display label.
    #[serde(default)]
    pub label: Option<String>,
    /// The action type, such as `FLOW`, `APEX` or `CHATTERPOST`.
    #[serde(default, rename = "type")]
    pub action_type: Option<String>,
    /// The resource URL.
    #[serde(default)]
    pub url: Option<String>,
}

/// A list of standard actions, or of custom actions of one type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ActionList {
    /// The actions.
    #[serde(default, deserialize_with = "null_as_default")]
    pub actions: Vec<ActionSummary>,
}

/// An input or output parameter of an action.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionParameter {
    /// The parameter name.
    #[serde(default)]
    pub name: String,
    /// The display label.
    #[serde(default)]
    pub label: Option<String>,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// The data type, such as `STRING`, `REFERENCE` or `SOBJECT`.
    #[serde(default, rename = "type")]
    pub parameter_type: Option<String>,
    /// Whether the input must be set.
    #[serde(default)]
    pub required: bool,
    /// The sObject type of an `SOBJECT` or `REFERENCE` parameter.
    #[serde(default)]
    pub sobject_type: Option<String>,
    /// Other fields, such as `maxOccurs` and `byteLength`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The describe result of an action.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDescription {
    /// The action name.
    #[serde(default)]
    pub name: String,
    /// The display label.
    #[serde(default)]
    pub label: Option<String>,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// The action type.
    #[serde(default, rename = "type")]
    pub action_type: Option<String>,
    /// The inputs.
    #[serde(default, deserialize_with = "null_as_default")]
    pub inputs: Vec<ActionParameter>,
    /// The outputs.
    #[serde(default, deserialize_with = "null_as_default")]
    pub outputs: Vec<ActionParameter>,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An error of one action input.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionError {
    /// The Salesforce status code, such as `REQUIRED_FIELD_MISSING`.
    #[serde(default)]
    pub status_code: Option<String>,
    /// The error message.
    #[serde(default)]
    pub message: Option<String>,
    /// The fields the error is about.
    #[serde(default, deserialize_with = "null_as_default")]
    pub fields: Vec<String>,
}

/// The result of one action input, in input order.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    /// The action name.
    #[serde(default)]
    pub action_name: Option<String>,
    /// Whether this input succeeded. Other inputs can fail independently.
    #[serde(default)]
    pub is_success: bool,
    /// The errors of a failed input.
    #[serde(default, deserialize_with = "null_as_default")]
    pub errors: Vec<ActionError>,
    /// The action outputs, by output name.
    #[serde(default)]
    pub output_values: Option<Value>,
    /// Other fields, such as `version` and `sortOrder`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Request body of an invoke call.
#[derive(Debug, Serialize)]
pub struct InvokeRequest<'a, T> {
    pub inputs: &'a [T],
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn results_read_null_errors_as_empty() {
        let results: Vec<ActionResult> = serde_json::from_value(json!([
            {"actionName": "chatterPost", "errors": null, "isSuccess": true,
             "outputValues": {"feedItemId": "0D5000000000001"}, "version": 1},
            {"actionName": "chatterPost", "isSuccess": false, "outputValues": null,
             "errors": [{"statusCode": "REQUIRED_FIELD_MISSING", "message": "text", "fields": null}]}
        ]))
        .unwrap_or_default();
        assert!(results[0].is_success);
        assert_eq!(results[0].errors.len(), 0);
        assert_eq!(results[0].extra.get("version"), Some(&json!(1)));
        assert_eq!(
            results[1].errors[0].status_code.as_deref(),
            Some("REQUIRED_FIELD_MISSING")
        );
        assert_eq!(results[1].errors[0].fields.len(), 0);
    }

    #[test]
    fn describe_reads_parameters() {
        let description: ActionDescription = serde_json::from_value(json!({
            "name": "chatterPost", "label": "Post to Chatter", "type": "CHATTERPOST",
            "inputs": [{"name": "text", "type": "TEXTAREA", "required": true, "maxOccurs": 1}],
            "outputs": null
        }))
        .unwrap_or_default();
        assert_eq!(description.action_type.as_deref(), Some("CHATTERPOST"));
        assert!(description.inputs[0].required);
        assert_eq!(
            description.inputs[0].parameter_type.as_deref(),
            Some("TEXTAREA")
        );
        assert_eq!(
            description.inputs[0].extra.get("maxOccurs"),
            Some(&json!(1))
        );
        assert_eq!(description.outputs.len(), 0);
    }
}
