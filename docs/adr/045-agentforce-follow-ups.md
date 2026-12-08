# ADR-045: Agentforce follow-ups (feedback, Prompt Templates, Testing, Invocable Actions)

**Status:** Accepted
**Date:** 2026-12-07
**Deciders:** Mark

## Context

[ADR-028](028-agentforce-api-design.md) shipped the Models and Agent APIs and deferred
Models `feedback`. [ADR-035](035-winter-27-v68-adoption.md) listed Prompt Template
generations, Invocable Actions and the Agentforce Testing API as follow-ups. Agent work
needs all four: rate generations, run Prompt Builder templates, call the flows and Apex
that agents call, and test agents in CI.

Unlike Models and Agent, the last three are resources on the org
(`/services/data/vXX.X/...`), so they use the org host and any auth flow.

## Decision

### Models `submit_feedback`

`ModelsHandler::submit_feedback(&FeedbackRequest)` posts to
`/einstein/platform/v1/feedback` with the Models headers. The body is camelCase
(`id`, `generationId`, `feedback`, `feedbackText`, `source`, `appFeedback`,
`appGenerationId`, `appGeneration`). `feedback` is `FeedbackSentiment` (`GOOD`/`BAD`)
and is sent as `null` when unset; the optional fields are left out when unset.
Salesforce answers HTTP 202 with a short message; an empty body reads as a
`FeedbackResponse` with no message. No new feature: it belongs to `models`.

### Feature `prompt_templates`

`client.prompt_templates()` → `PromptTemplatesHandler`:
`generate(api_name, &req)` and `generate_version(api_name, version_id, &req)` post to
`einstein/prompt-templates/{api_name}/generations` (with `versionId` for a version).
`PromptTemplateRequest` builds `isPreview`, `inputParams.valueMap` (each value wrapped
as `{"value": ...}`; `record_input` makes `Input:{name}` → `{"id": ...}`),
`additionalConfig` (typed common settings plus a flattened map), `citationMode` and
`outputLanguage`. The response types type what callers read (`generations[].text`,
`generationErrors`, `prompt`, `requestId`) and keep the rest in `extra`, because the
Trust Layer fields vary. Template names must be `[A-Za-z][A-Za-z0-9_]*`.

### Feature `invocable_actions`

`client.actions()` → `ActionsHandler`: `list_standard`, `list_custom_types`,
`list_custom(type)`, `describe_standard(name)`, `describe_custom(type, name)`,
`invoke_standard(name, &inputs)` and `invoke_custom(type, name, &inputs)` over
`actions/standard` and `actions/custom/{type}`. Inputs are any `Serialize` slice and go
out as `{"inputs": [...]}`. The result is one `ActionResult` per input, in order, and a
failed input is `Ok` with `is_success == false`, as with SOAP per-record results.
`errors: null` reads as empty. Names allow letters, digits, `_` and single dots
(`Account.Log_Call`), so a name cannot change the endpoint; an empty input list is
rejected before sending.

Invocable Actions is generic platform REST, not Agentforce-specific, so it is its own
feature in `full` and not in `agentforce`.

### Feature `agent_testing`

`client.agent_tests()` → `AgentTestingHandler`:

- Test runs: `start_run(definition)`, `run_status(run_id)`, `run_results(run_id)` over
  `einstein/ai-evaluations/runs`. The suite is `AiEvaluationDefinition` metadata,
  which the `metadata` feature can deploy. `TestRunStatus` (`NEW`, `IN_PROGRESS`,
  `COMPLETED`, `ERROR`, plus `Unknown` for new values) has `is_terminal`.
  `wait_for_run` and `run_and_wait` poll at `TestPollPolicy::interval` (default 5 s)
  until a terminal status, then read the results. They fail with
  `HttpError::Timeout` when `timeout` (default 30 min) passes, as Bulk and Data Cloud
  polling do. `TestRunResults::all_passed` counts `PASS`/`FAILED` metrics; the
  `instruction_adherence` scores (`HIGH`/`LOW`/`UNCERTAIN`) are left to the caller.
- Conversational tests (v67.0+): `start_conversational_test`,
  `conversational_test_status` and `conversational_test_results` over
  `einstein/ai-testing/`. Their documented shapes are thinner, so the types are
  permissive: status strings, `Value` for inputs, scorers and cell content, and
  `extra` maps. `ConversationalTestRow` reads `cellStatuses` and `columns` into one
  field.

Times stay ISO 8601 strings, as Salesforce sends them, so a format change cannot fail
a whole result. IDs used in paths must be alphanumeric.

`agentforce` now enables `models`, `agent_api`, `prompt_templates` and
`agent_testing`. All three new features are in `full`.

## Consequences

- No breaking change: new features, new methods and new types only.
- The response types are permissive and need a live-contract pass to tighten.
- Out of scope, still open from ADR-035: Named Credentials, Agent Data Libraries, a
  hosted MCP client, and the ephemeral conversational test endpoint.

## Verification

- `force` unit tests with wiremock (`mock` feature) for every method: request paths,
  bodies and query parameters; result decoding, including `null` lists and unknown
  statuses; polling to completion and to timeout; and that invalid names, IDs and empty
  inputs send no request.
- The surface docs and skill snippets compile in the onramp CI scripts.
