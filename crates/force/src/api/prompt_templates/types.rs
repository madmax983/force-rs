//! Request and response types for Prompt Template generations.
//!
//! The response keeps unknown fields in `extra`, because the Trust Layer
//! fields differ by model and change between releases.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One input value, wrapped as `{"value": ...}` on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WrappedValue {
    /// A string, or an object such as `{"id": "001..."}` for a record input.
    pub value: Value,
}

/// The inputs that resolve a template's merge fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptInputParams {
    /// Values keyed by input API name, such as `Input:Account`.
    pub value_map: BTreeMap<String, WrappedValue>,
}

/// Whether the response cites the sources that grounded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationMode {
    /// Add citations after generation.
    PostGeneration,
    /// No citations.
    Off,
}

/// LLM settings for one generation request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptAdditionalConfig {
    /// The calling application's name, recorded in the audit trail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_name: Option<String>,
    /// How many generations to return.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_generations: Option<u32>,
    /// Sampling temperature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    /// Other provider settings, sent as given.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Request body of `POST einstein/prompt-templates/{name}/generations`.
///
/// # Examples
///
/// ```
/// use force::api::prompt_templates::PromptTemplateRequest;
///
/// let request = PromptTemplateRequest::new()
///     .record_input("Account", "001000000000001AAA")
///     .input("Input:Tone", "friendly")
///     .application_name("MyApp");
/// assert!(request.input_params.value_map.contains_key("Input:Account"));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptTemplateRequest {
    /// Resolve the template only, without calling the LLM.
    pub is_preview: bool,
    /// The template inputs.
    pub input_params: PromptInputParams,
    /// LLM settings.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_config: Option<PromptAdditionalConfig>,
    /// Citation behaviour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citation_mode: Option<CitationMode>,
    /// Response language code, such as `en_US`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_language: Option<String>,
}

impl PromptTemplateRequest {
    /// Creates a generation request with no inputs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets an input by its full API name, such as `Input:Tone`.
    #[must_use]
    pub fn input(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.input_params.value_map.insert(
            name.into(),
            WrappedValue {
                value: value.into(),
            },
        );
        self
    }

    /// Sets a record input: key `Input:{name}`, value `{"id": record_id}`.
    #[must_use]
    pub fn record_input(self, name: &str, record_id: impl Into<String>) -> Self {
        let id = record_id.into();
        self.input(format!("Input:{name}"), serde_json::json!({ "id": id }))
    }

    /// Resolves the template without generating (`isPreview: true`).
    #[must_use]
    pub const fn preview(mut self) -> Self {
        self.is_preview = true;
        self
    }

    /// Sets the application name recorded with the generation.
    #[must_use]
    pub fn application_name(mut self, name: impl Into<String>) -> Self {
        self.additional_config
            .get_or_insert_with(PromptAdditionalConfig::default)
            .application_name = Some(name.into());
        self
    }

    /// Sets the citation mode.
    #[must_use]
    pub const fn citation_mode(mut self, mode: CitationMode) -> Self {
        self.citation_mode = Some(mode);
        self
    }

    /// Sets the response language, such as `en_US`.
    #[must_use]
    pub fn output_language(mut self, language: impl Into<String>) -> Self {
        self.output_language = Some(language.into());
        self
    }
}

/// One generated response.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptGeneration {
    /// The generated text.
    #[serde(default)]
    pub text: Option<String>,
    /// The response ID, for feedback.
    #[serde(default)]
    pub response_id: Option<String>,
    /// Structured output, for a template with a JSON response format.
    #[serde(default)]
    pub structured_response: Option<Value>,
    /// Trust Layer safety scores.
    #[serde(default)]
    pub safety_score_representation: Option<Value>,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A generation that failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptGenerationError {
    /// The error message.
    #[serde(default)]
    pub error_message: Option<String>,
    /// The HTTP status of the failure.
    #[serde(default)]
    pub http_error_code: Option<String>,
    /// The error message in the user's language.
    #[serde(default)]
    pub localized_error_message: Option<String>,
    /// The Salesforce message code.
    #[serde(default)]
    pub message_code: Option<String>,
}

/// Response of a Prompt Template generation request.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptTemplateResponse {
    /// The generated responses. Empty for a preview.
    #[serde(default)]
    pub generations: Vec<PromptGeneration>,
    /// Generations that failed.
    #[serde(default)]
    pub generation_errors: Vec<PromptGenerationError>,
    /// The resolved prompt sent to the LLM.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The template's API name.
    #[serde(default)]
    pub prompt_template_dev_name: Option<String>,
    /// The request ID, for the audit trail.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Source citations, when requested.
    #[serde(default)]
    pub citations: Option<Value>,
    /// Other fields, such as `requestMessages` and `slotsMaskingInformation`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PromptTemplateResponse {
    /// The text of the first generation, if any.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        self.generations.first()?.text.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_serializes_the_connect_shape() {
        let request = PromptTemplateRequest::new()
            .record_input("Account", "001000000000001AAA")
            .input("Input:Tone", "friendly")
            .application_name("MyApp")
            .citation_mode(CitationMode::PostGeneration)
            .output_language("en_US");
        let body = serde_json::to_value(&request).unwrap_or_default();
        assert_eq!(
            body,
            json!({
                "isPreview": false,
                "inputParams": {"valueMap": {
                    "Input:Account": {"value": {"id": "001000000000001AAA"}},
                    "Input:Tone": {"value": "friendly"}
                }},
                "additionalConfig": {"applicationName": "MyApp"},
                "citationMode": "post_generation",
                "outputLanguage": "en_US"
            })
        );
    }

    #[test]
    fn a_minimal_preview_sends_only_required_fields() {
        let body = serde_json::to_value(PromptTemplateRequest::new().preview()).unwrap_or_default();
        assert_eq!(
            body,
            json!({"isPreview": true, "inputParams": {"valueMap": {}}})
        );
    }

    #[test]
    fn additional_config_passes_extra_settings_through() {
        let mut config = PromptAdditionalConfig {
            num_generations: Some(2),
            temperature: Some(0.2),
            ..PromptAdditionalConfig::default()
        };
        config.extra.insert("maxTokens".to_owned(), json!(256));
        let body = serde_json::to_value(&config).unwrap_or_default();
        assert_eq!(
            body,
            json!({"numGenerations": 2, "temperature": 0.2, "maxTokens": 256})
        );
    }

    #[test]
    fn response_reads_generations_errors_and_keeps_unknown_fields() {
        let response: PromptTemplateResponse = serde_json::from_value(json!({
            "generations": [{"text": "Hi Acme", "responseId": "r1", "parameters": {}}],
            "generationErrors": [{"errorMessage": "x", "httpErrorCode": "500"}],
            "prompt": "Write to Acme",
            "promptTemplateDevName": "Welcome",
            "requestId": "req-1",
            "isSummarized": false
        }))
        .unwrap_or_default();
        assert_eq!(response.text(), Some("Hi Acme"));
        assert_eq!(response.generations[0].response_id.as_deref(), Some("r1"));
        assert!(response.generations[0].extra.contains_key("parameters"));
        assert_eq!(
            response.generation_errors[0].http_error_code.as_deref(),
            Some("500")
        );
        assert_eq!(response.extra.get("isSummarized"), Some(&json!(false)));
        assert_eq!(PromptTemplateResponse::default().text(), None);
    }
}
