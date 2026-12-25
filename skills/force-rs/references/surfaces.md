# One snippet for each surface

Each block assumes `client` is a built `ForceClient` and the surface's feature is on.

## Files (`files`)

```rust
let version_id = client.files().upload("Invoice", "invoice.pdf", file_bytes).await?;
let bytes = client.files().download(&version_id).await?;
client.files().link_to_record(&content_document_id, &account_id).await?;
```

## Tooling (`tooling`)

```rust
use force::api::RestOperation;

let tooling = client.tooling();
let classes = tooling.query::<serde_json::Value>("SELECT Id, Name FROM ApexClass").await?;
let exec = tooling.execute_anonymous("System.debug('hi');").await?;
if !exec.is_success() { /* is_compile_error() or is_runtime_error() */ }

// Symbols (Beta): Builtin, Database, Dynamic or SObject. One request per org at a time.
use force::api::tooling::{SymbolCategory, SymbolsRequest};
let request = SymbolsRequest::new(SymbolCategory::SObject).name("Account");
let account = tooling.symbols(&request).await?.type_stubs;
```

## Bulk 2.0 (`bulk`)

```rust
use futures::StreamExt;

#[derive(serde::Serialize, serde::Deserialize)]
struct Row {
    #[serde(rename = "Name")]
    name: String,
}

let job = client.bulk().insert("Account", &[Row { name: "Acme".into() }]).await?;
if job.number_records_failed.unwrap_or(0) > 0 { /* fetch failed rows */ }

let stream = client.bulk().query::<Row>("SELECT Name FROM Account").await?.into_stream();
let mut stream = std::pin::pin!(stream);
while let Some(row) = stream.next().await {
    let row = row?;
}

// Preview a load, send only what differs, and undo it.
use force::api::bulk::LoadKey;
let bulk = client.bulk();
let plan = bulk
    .load_plan("Account", LoadKey::external_id("Erp_Id__c"))
    .max_updates(500)
    .compare(&[json!({ "Erp_Id__c": "A-1", "Name": "Acme" })])
    .await?;
println!("{plan}");
let report = plan.apply().await?;
for (row, why) in report.failed() { eprintln!("row {row}: {why}"); }
bulk.undo_load(&report.undo_log()).await?;
```

## Composite (`composite`, `composite_graph`)

```rust
let response = client.composite()
    .batch()
    .get("Account", "001000000000001AAA")?
    .post("Contact", json!({ "LastName": "Doe" }))?
    .execute()
    .await?;
if response.has_errors { /* check each response.results[i].status_code */ }

let graph = client.composite().graph(); // sObject nodes only, max 500

use force::api::composite::SObjectTree;
let ids = client.composite()
    .tree("Account") // max 200 records, 5 levels, 5 types
    .record(SObjectTree::new("Account", "acct1").field("Name", "Acme")
        .child("Contacts", SObjectTree::new("Contact", "c1").field("LastName", "Doe")))
    .execute()
    .await?
    .into_ids()?; // reference id -> SalesforceId
```

## UI (`ui`)

```rust
let account = client.ui().get_record("001000000000001AAA", Some(&["Account.Name", "Account.Industry"])).await?;
```

## GraphQL (`graphql`)

```rust
use force::api::graphql::GraphqlRequest;

let request = GraphqlRequest::new("query { uiapi { query { Account(first: 5) { edges { node { Id } } } } } }");
let data: serde_json::Value = client.graphql().query(&request).await?;
// Labels in French (Accept-Language), sent as GET. Read-only queries only; GET needs v69.0+.
let french: serde_json::Value = client.graphql().with_language("fr").via_get().query(&request).await?;
```

## Data Cloud (`data_cloud`)

Build the client with `.with_data_cloud(DataCloudConfig::default())` (see auth.md).

```rust
// Query Connect (ssot/query-sql): submits, waits for completion, reads every page.
let result = client.data_cloud()?.execute_sql("SELECT Id FROM UnifiedProfile__dlm LIMIT 10").await?;
for record in result.records() { /* HashMap<String, Value> */ }
// Step by step: submit_sql_query, sql_query_status, sql_query_rows, cancel_sql_query.
// query_sql (legacy ssot/query) is deprecated.
```

## Apex REST (`apex_rest`)

```rust
// POST /services/apexrest/MyNamespace/MyEndpoint
let out: serde_json::Value = client.apex_rest().post("MyNamespace/MyEndpoint", &json!({})).await?;
let raw = client.apex_rest().post_raw("MyService/action", &json!({})).await?;
```

## CPQ (`cpq`)

```rust
let cpq = client.cpq();
let quote = cpq.read_quote("a0x000000000001AAA").await?;
let calculated = cpq.calculate_quote(&quote).await?;
let saved = cpq.save_quote(&calculated).await?;
```

## Consent (`consent`)

```rust
use force::api::consent::ConsentValue;

let result = client.consent().read_consent("email", &["001xx000003GYk1"]).await?;
for (id, record) in &result {
    let ok = record.proceed.get("email") == Some(&ConsentValue::Yes);
}
```

## Analytics (`analytics`)

```rust
let report = force::types::SalesforceId::new("00O3000000B5Yn2")?;
let results = client.analytics().run_report(&report, true).await?;
let total = &results.fact_map["T!T"].aggregates[0].label;
let instance = client.analytics().run_report_async(&report, true).await?;
```

## Account Engagement (`account_engagement`)

```rust
let ae = client.account_engagement("0Uv000000000001AAA"); // business unit id
let page = ae.query_prospects("id,email", &[("limit", "50")]).await?; // fields required
let one = ae.get_prospect(42.into(), "id,email,score").await?; // integer ids
```

## SOAP (`soap`)

```rust
let results = client.soap().create(&records).await?;
for r in results {
    if !r.success { /* r.errors has status_code, message, fields */ }
}
```

Query results keep relationships: `record.related("Account")` (parent) and
`record.children("Contacts")` (subquery `QueryResult`). Also `merge`, `convert_lead`,
`set_password`, `reset_password`, and `last_limit_info()` for `LimitInfoHeader` usage.

## API Catalog (`api_catalog`)

```rust
use force::api::api_catalog::{McpServerAuthorizationInput, McpServerCreateInput};

let input = McpServerCreateInput::external("weather", "https://mcp.example.com/mcp")
    .with_authorization(McpServerAuthorizationInput::no_auth());
let created = client.api_catalog().create_mcp_server(&input).await?;
```

REST APIs need API v69.0+:

```rust
let catalog = client.api_catalog();
for api in catalog.list_rest_apis(None).await?.rest_apis {
    let versions = catalog.list_rest_api_versions(&api.id).await?;
    println!("{} ({}): {}", api.label, api.source.as_str(), versions.rest_api_versions.len());
}
```

## Metadata (`metadata`)

```rust
use force::api::metadata::{DeployOptions, MetadataPollPolicy, zip};

let package = zip::zip_dir("src/")?; // package.xml at the root
let options = DeployOptions { check_only: Some(true), ..DeployOptions::default() };
let result = client.metadata().deploy_and_wait(&package, &options, MetadataPollPolicy::default()).await?;
```

## Agentforce (`models`, `agent_api`, `prompt_templates`, `agent_testing`)

```rust
use force::api::agent_api::SessionEndReason;
use force::api::agent_testing::TestPollPolicy;
use force::api::models::{FeedbackRequest, FeedbackSentiment, GenerateTextRequest, ModelName};
use force::api::prompt_templates::PromptTemplateRequest;

let reply = client.models()
    .generate_text(ModelName::DEFAULT_GPT4_OMNI, &GenerateTextRequest::new("Name 3 donuts"))
    .await?;
let generation_id = reply.generation.as_ref().and_then(|g| g.id.clone()).unwrap_or_default();
client.models()
    .submit_feedback(&FeedbackRequest::new("feedback-1", generation_id, FeedbackSentiment::Good))
    .await?;

let email = client.prompt_templates()
    .generate("Welcome_Email", &PromptTemplateRequest::new().record_input("Account", "001000000000001AAA"))
    .await?;
let tests = client.agent_tests()
    .run_and_wait("Order_Agent_Tests", TestPollPolicy::default())
    .await?;

let agents = client.agents();
let session = agents.start_session_default("0XxHr000000ysOSKAY").await?;
let answer = agents.send_text(&session.session_id, 1, "Reset my password").await?;
agents.end_session(&session.session_id, SessionEndReason::UserRequest).await?;
```

## Invocable Actions (`invocable_actions`)

```rust
let results = client.actions()
    .invoke_custom("flow", "Welcome_Flow", &[serde_json::json!({"AccountId": "001000000000001AAA"})])
    .await?;
let ok = results.iter().all(|r| r.is_success);
```

## Streaming (`streaming`)

```rust
use force::api::streaming::StreamingChannel;

let mut sub = client.streaming().subscribe(vec![StreamingChannel::new("/topic/AccountUpdates")?]).await?;
while let Some(event) = sub.next_event().await? {
    println!("{:?}", event.replay_id);
}
```

## Schema (`schema`)

```rust
use force::api::RestOperation;

let describe = client.rest().describe("Account").await?;
let rust_src = force::schema::generate_rust_struct(&describe);
```

## Macros (`macros`)

```rust
use force::api::RestOperation;
use force::types::{QueryResult, SalesforceId};
use force::{SObject, soql};

#[derive(serde::Deserialize, serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
}

#[derive(serde::Deserialize, serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: String,
    #[serde(rename = "Tier__c")]
    tier: Option<String>,
    #[serde(rename = "Score__c")]
    #[force(read_only)] // formula: read, never written
    score: Option<f64>,
    #[force(children)] // (SELECT LastName FROM Contacts)
    contacts: Option<QueryResult<Contact>>,
}

let min = 50_000;
let query = Account::select()
    .where_soql(soql!("AnnualRevenue > {min} OR Name = {user_input}")?)
    .build();
let page = client.rest().query::<Account>(&query).await?;

for mut account in page.records {
    account.tier = Some("Gold".into());
    let id = SalesforceId::new(&account.id)?;
    // Sends Tier__c only. `None` fields keep their value; `to_update_clearing(&["Tier__c"])` blanks one.
    client.rest().update("Account", &id, &account.to_update()?).await?;
}
```

Save, nest and check derived structs (features `bulk`, `composite` and `rest`):

```rust
use force::SObject;
use force::types::QueryResult;

#[derive(serde::Deserialize, serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
    #[force(lookup = "ReportsTo.Erp_Id__c")] // parent by external ID; written, not selected
    boss_erp_id: Option<String>,
}

#[derive(serde::Deserialize, serde::Serialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: Option<String>,
    name: String,
    #[force(children)]
    contacts: Option<QueryResult<Contact>>,
}

println!("{}", client.check::<Account>().await?); // what does not fit the org

let contacts = vec![Contact { last_name: "Doe".into(), boss_erp_id: None }];
let accounts = [Account { id: None, name: "Acme".into(), contacts: Some(contacts.into()) }];
let report = client.insert_nested(&accounts).await?; // accounts with their contacts
for failure in report.failed() { eprintln!("{}: {}", failure.record.name, failure.message); }

// Any number of records: updates those with an Id, creates the others. Children are left out.
let report = client.save(&accounts).await?;
for failure in report.failed() { eprintln!("{}: {}", failure.record.name, failure.message); }
```

`force::schema::generate_sobject_struct(&describe)` writes such a struct from an org.

## Data utility (`data_utility`)

```rust
use force::api::RestOperation;

let describe = client.rest().describe("Account").await?;
let fake = force::data::generate_mock_record(&describe); // fix reference fields before insert
let profile = force::data::DataProfiler::new(&describe).profile_org(&client).await?;
println!("{profile}"); // fill rate per field
```

## Pub/Sub (`force-pubsub` crate)

```rust
use futures::StreamExt;
use force_pubsub::{PubSubConfig, PubSubEvent, PubSubHandler, ReplayPreset};

let handler = PubSubHandler::connect(client.session(), PubSubConfig::default()).await?;
let mut stream = handler.subscribe("/data/AccountChangeEvent", ReplayPreset::Latest).await?;
while let Some(item) = stream.next().await {
    if let Ok(PubSubEvent::Event(msg)) = item {
        println!("{}", msg.event_id);
    }
}
```

Changes to one object, as a derived struct:

```rust
use force_pubsub::{PubSubConfig, PubSubHandler, ReplayPreset};

#[derive(Debug, serde::Deserialize, force::SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    name: String,
}

let handler = PubSubHandler::connect(client.session(), PubSubConfig::default()).await?;
let mut changes = handler.changes::<Account>(ReplayPreset::Latest).await?;
while let Some(change) = changes.next().await {
    let change = change?; // `record` is read from the org; `None` if deleted
    if change.changed("Name") { println!("{:?}", change.record); }
    // Store changes.position() to resume with ReplayPreset::Custom.
}
```
