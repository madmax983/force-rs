# Agentforce (Models, Agent API, Prompt Templates, Testing)

Four Agentforce surfaces:

- **Models API**: the Einstein LLM gateway: text generation, chat, embeddings and
  generation feedback.
- **Agent API**: headless Agentforce agent sessions (start / message / end).
- **Prompt Templates**: run a Prompt Builder template on the org.
- **Testing API**: run agent test suites and conversational tests on the org.

| | Feature flag | Accessor |
|---|---|---|
| Models | `models` | `client.models()` → `ModelsHandler` |
| Agent | `agent_api` | `client.agents()` → `AgentHandler` |
| Prompt Templates | `prompt_templates` | `client.prompt_templates()` → `PromptTemplatesHandler` |
| Testing | `agent_testing` | `client.agent_tests()` → `AgentTestingHandler` |

The umbrella feature `agentforce` enables all four. Prompt Templates and Testing are
Connect REST resources on the org (`/services/data/vXX.X/einstein/...`), so they use
the org host and any auth flow.

## Host and authentication (Models and Agent)

The Models and Agent handlers call the **fixed host `https://api.salesforce.com`** with version-less
paths, *not* the org `instance_url`. Use `.with_host(...)` for Government Cloud
(`https://api.gov.salesforce.com`) or tests.

They use the org's normal OAuth bearer token, with no exchange, **but the OAuth client
must be an External Client App** (not a classic connected app) with the Einstein/Models
platform scopes enabled. See [choosing an auth flow](../02-choosing-an-auth-flow.md).

Models requests also need the `x-sfdc-app-context` and `x-client-feature-id` headers;
the handler adds them.

## Models

```rust
use force::api::models::{GenerateTextRequest, ChatMessage, ChatGenerationRequest, ModelName};

let models = client.models();

// Text generation.
let resp = models
    .generate_text(
        ModelName::DEFAULT_GPT4_OMNI,
        &GenerateTextRequest::new("Invent 3 fun names for donuts"),
    )
    .await?;
println!("{:?}", resp.text());

// Chat.
let chat = models
    .generate_chat(
        ModelName::DEFAULT_GPT4_OMNI,
        &ChatGenerationRequest::new(vec![ChatMessage::user("Give me a pie recipe")]),
    )
    .await?;
println!("{:?}", chat.reply_text());
```

| Method | Purpose |
|---|---|
| `generate_text(model, &req)` | Single-prompt text generation |
| `generate_chat(model, &req)` | Multi-turn chat completion |
| `generate_embeddings(model, &req)` | Embedding vectors |
| `submit_feedback(&req)` | Rate a generation `GOOD` or `BAD`, with text (`POST /feedback`, HTTP 202) |

```rust
use force::api::models::{FeedbackRequest, FeedbackSentiment};

let feedback = FeedbackRequest::new("feedback-1", "generation-id", FeedbackSentiment::Good)
    .text("Accurate and short")
    .source("human");
client.models().submit_feedback(&feedback).await?;
```

`ModelName` is an open newtype with constants such as `DEFAULT_GPT4_OMNI`,
`DEFAULT_GPT4_OMNI_MINI` and `DEFAULT_OPENAI_TEXT_EMBEDDING_ADA_002`. Types across the
Trust Layer are permissive on purpose.

## Agent

```rust
use force::api::agent_api::SessionEndReason;

let agents = client.agents();

let session = agents.start_session_default("0XxHr000000ysOSKAY").await?;
let reply = agents
    .send_text(&session.session_id, 1, "How do I reset my password?")
    .await?;
println!("{:?}", reply.reply_text());
agents.end_session(&session.session_id, SessionEndReason::UserRequest).await?;
```

| Method | Purpose |
|---|---|
| `start_session(agent_id, &req)` | Start a session with an explicit `StartSessionRequest` |
| `start_session_default(agent_id)` | Start with sensible defaults (generated key + My Domain endpoint) |
| `send_message(session_id, &req)` | Send a structured `SendMessageRequest` |
| `send_text(session_id, sequence_id, text)` | Send a plain-text turn |
| `send_message_stream(session_id, &req)` | Send a turn and stream the reply (SSE) |
| `send_text_stream(session_id, sequence_id, text)` | Stream a plain-text turn |
| `end_session(session_id, reason)` | End the session (sends `x-session-end-reason` header) |

`AgentResponse::reply_text()` extracts the agent's text from the polymorphic response.

**Streaming:** `send_message_stream` posts to `.../messages/stream` and returns a
stream of `AgentStreamEvent`. The order is `ProgressIndicator`, `TextChunk` (when
chunking is on), `Inform`, `EndOfTurn`. On `ValidationFailureChunk`, discard the
chunks that you showed. The stream has its own time limit
(`with_stream_timeout`, default 5 minutes).

```rust
use futures::StreamExt;
use force::api::agent_api::AgentStreamEventKind;

let mut events = client.agents().send_text_stream("session-id", 2, "Hi").await?;
while let Some(event) = events.next().await {
    let event = event?;
    match event.kind {
        AgentStreamEventKind::TextChunk => print!("{}", event.text().unwrap_or_default()),
        AgentStreamEventKind::EndOfTurn => break,
        _ => {}
    }
}
```

## Prompt Templates

```rust
use force::api::prompt_templates::PromptTemplateRequest;

let request = PromptTemplateRequest::new()
    .record_input("Account", "001000000000001AAA")
    .input("Input:Tone", "friendly")
    .application_name("MyApp");
let response = client.prompt_templates().generate("Welcome_Email", &request).await?;
println!("{:?}", response.text());
```

| Method | Purpose |
|---|---|
| `generate(api_name, &req)` | Run the active template version |
| `generate_version(api_name, version_id, &req)` | Run one version (`versionId`) |

`.preview()` resolves the prompt without calling the LLM (`response.prompt`).
`record_input(name, id)` sends `Input:{name}` as `{"id": ...}`. Failed generations
are in `generation_errors`, not an `Err`.

## Testing

Test runs execute an `AiEvaluationDefinition` suite that you deploy with the Metadata
API, the same suite `sf agent test run` runs.

```rust
use force::api::agent_testing::TestPollPolicy;

let results = client
    .agent_tests()
    .run_and_wait("Order_Agent_Tests", TestPollPolicy::default())
    .await?;
for case in &results.test_cases {
    for metric in &case.test_results {
        println!("{:?} {} {:?}", case.test_number, metric.name, metric.metric_score);
    }
}
println!("all passed: {}", results.all_passed());
```

| Method | HTTP | Purpose |
|---|---|---|
| `start_run(definition)` | `POST einstein/ai-evaluations/runs` | Start a suite |
| `run_status(run_id)` | `GET .../runs/{id}` | `NEW`, `IN_PROGRESS`, `COMPLETED` or `ERROR` |
| `run_results(run_id)` | `GET .../runs/{id}/results` | Test cases with per-metric scores |
| `wait_for_run(run_id, policy)` / `run_and_wait(definition, policy)` | | Poll, then read results; `HttpError::Timeout` when `policy.timeout` passes |
| `start_conversational_test(&req)` | `POST einstein/ai-testing/conversational-test/run` | Multi-turn simulated user (v67.0+) |
| `conversational_test_status(worksheet, row)` / `conversational_test_results(worksheet, row)` | `GET einstein/ai-testing/test-status/...`, `.../test-results/...` | Poll, then read scored columns |

`all_passed()` counts `PASS`/`FAILED` metrics only; judge `instruction_adherence`
(`HIGH`/`LOW`/`UNCERTAIN`) yourself.

## See also

- [ADR-028 — Agentforce Models + Agent API design](../../adr/028-agentforce-api-design.md)
- [ADR-045 — Agentforce follow-ups](../../adr/045-agentforce-follow-ups.md)
- Rustdoc: `force::api::models` (`ModelsHandler`, `ModelName`, `GenerateTextRequest`), `force::api::agent_api` (`AgentHandler`, `SessionEndReason`, `AgentResponse`), `force::api::prompt_templates` and `force::api::agent_testing`
