//! `PubSubHandler::changes`: mock gRPC events, with the records read from a mock org.

// The shared mock server unwraps.
#[allow(clippy::unwrap_used)]
mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use common::mock_server::{
    EventStreamService, make_consumer_event, make_fetch_response, make_keepalive_response,
    start_event_stream_server, start_userinfo_mock,
};
use force::SObject;
use force::auth::{AccessToken, Authenticator, TokenResponse};
use force::client::builder;
use force_pubsub::cdc::ChangeType;
use force_pubsub::proto::eventbus_v1::{ConsumerEvent, FetchResponse};
use force_pubsub::{
    Changes, PubSubConfig, PubSubError, PubSubHandler, ReconnectPolicy, ReplayPreset,
};
use serde::Deserialize;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const ACME: &str = "001000000000001AAA";
const GONE: &str = "001000000000002AAA";
const SCHEMA: &str = r#"{
    "type": "record", "name": "AccountChangeEvent",
    "fields": [
        {"name": "ChangeEventHeader", "type": {"type": "record", "name": "ChangeEventHeader", "fields": [
            {"name": "entityName", "type": "string"},
            {"name": "recordIds", "type": {"type": "array", "items": "string"}},
            {"name": "changeType", "type": "string"},
            {"name": "commitTimestamp", "type": "long"},
            {"name": "changedFields", "type": {"type": "array", "items": "string"}},
            {"name": "nulledFields", "type": {"type": "array", "items": "string"}}
        ]}},
        {"name": "Name", "type": ["null", "string"], "default": null},
        {"name": "BillingAddress", "type": ["null", {"type": "record", "name": "Address", "fields": [
            {"name": "Street", "type": ["null", "string"], "default": null},
            {"name": "City", "type": ["null", "string"], "default": null}
        ]}], "default": null},
        {"name": "Phone", "type": ["null", "string"], "default": null}
    ]
}"#;

#[derive(Debug, Clone, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    name: String,
    #[force(parent)]
    owner: Option<User>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct User {
    name: String,
}

#[derive(Debug, Clone)]
struct Token(String);

#[async_trait]
impl Authenticator for Token {
    async fn authenticate(&self) -> force::error::Result<AccessToken> {
        Ok(AccessToken::from_response(TokenResponse {
            access_token: secrecy::SecretString::new("token".into()),
            instance_url: self.0.clone(),
            token_type: "Bearer".to_string(),
            issued_at: "1704067200000".to_string(),
            signature: String::new(),
            expires_in: None,
            refresh_token: None,
        }))
    }

    async fn refresh(&self) -> force::error::Result<AccessToken> {
        self.authenticate().await
    }
}

fn event(
    replay: u8,
    entity: &str,
    kind: &str,
    ids: &[&str],
    changed: &[&str],
) -> anyhow::Result<ConsumerEvent> {
    let schema = force_pubsub::apache_avro::Schema::parse_str(SCHEMA)?;
    let payload = force_pubsub::encode_avro(
        &schema,
        &json!({
            "ChangeEventHeader": {
                "entityName": entity, "recordIds": ids, "changeType": kind,
                "commitTimestamp": 1, "changedFields": changed, "nulledFields": ["0x8"],
            },
            "Name": null, "BillingAddress": null, "Phone": null,
        }),
    )?;
    Ok(make_consumer_event("schema", vec![replay], payload))
}

/// The org: its records, its queries, and how many queries still fail.
#[derive(Default)]
struct Org {
    records: BTreeMap<&'static str, Value>,
    queries: Vec<String>,
    failures: usize,
}

impl Org {
    fn answer(&mut self, soql: String) -> ResponseTemplate {
        let found = self.records.iter().filter(|(id, _)| soql.contains(**id));
        let records: Vec<_> = found.map(|(_, record)| record.clone()).collect();
        self.queries.push(soql);
        if self.failures > 0 {
            self.failures -= 1;
            return ResponseTemplate::new(400);
        }
        ResponseTemplate::new(200).set_body_json(json!({
            "totalSize": records.len(), "done": true, "records": records,
        }))
    }
}

struct Setup {
    changes: Changes<Account, Token>,
    org: Arc<Mutex<Org>>,
    _server: MockServer,
}

impl Setup {
    async fn new(responses: Vec<FetchResponse>) -> anyhow::Result<Self> {
        let endpoint = start_event_stream_server(EventStreamService {
            topic_schema_id: "schema".to_string(),
            schema_json: SCHEMA.to_string(),
            responses,
        })
        .await;
        let (server, url) = start_userinfo_mock("00Dxx0000001gEREAY").await;
        let org = Arc::new(Mutex::new(Org::default()));
        let state = Arc::clone(&org);
        Mock::given(method("GET"))
            .and(path("/services/data/v68.0/query"))
            .respond_with(move |request: &Request| {
                let soql = request.url.query_pairs().next();
                let soql = soql.map_or_else(String::new, |(_, soql)| soql.into_owned());
                let mut org = state.lock().unwrap_or_else(PoisonError::into_inner);
                org.answer(soql)
            })
            .mount(&server)
            .await;
        let client = builder().authenticate(Token(url)).build().await?;
        let config = PubSubConfig {
            endpoint,
            reconnect_policy: ReconnectPolicy::None,
            batch_size: 10,
        };
        let pubsub = PubSubHandler::connect(client.session(), config).await?;
        let changes = pubsub.changes::<Account>(ReplayPreset::Earliest).await?;
        // Let every event arrive, so that they are read together.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let setup = Self {
            changes,
            org,
            _server: server,
        };
        setup.put(
            ACME,
            &json!({ "Name": "Acme", "Owner": { "Name": "Jo" }, "Id": ACME }),
        );
        Ok(setup)
    }

    fn put(&self, id: &'static str, record: &Value) {
        let mut org = self.org.lock().unwrap_or_else(PoisonError::into_inner);
        org.records.insert(id, record.clone());
    }

    fn fail(&self, failures: usize) {
        self.org
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .failures = failures;
    }

    fn queries(&self) -> Vec<String> {
        let org = self.org.lock().unwrap_or_else(PoisonError::into_inner);
        org.queries.clone()
    }

    fn position(&self) -> Option<u8> {
        self.changes.position()?.as_bytes().first().copied()
    }

    async fn next(&mut self) -> anyhow::Result<force_pubsub::Change<Account>> {
        let next = self.changes.next().await;
        Ok(next.ok_or_else(|| anyhow::anyhow!("the stream ended"))??)
    }
}

fn batch(events: Vec<ConsumerEvent>) -> FetchResponse {
    make_fetch_response("/data/AccountChangeEvent", events, vec![99])
}

#[tokio::test]
async fn changes_come_with_the_record_as_it_is_now() -> anyhow::Result<()> {
    let mut org = Setup::new(vec![
        batch(vec![
            event(1, "Account", "CREATE", &[ACME], &[])?,
            event(2, "Account", "UPDATE", &[ACME, GONE], &["0x2", "2-0x2"])?,
            event(3, "Contact", "UPDATE", &["003000000000001AAA"], &["0x2"])?,
        ]),
        batch(vec![event(4, "Account", "DELETE", &[GONE], &[])?]),
    ])
    .await?;
    let acme = Account {
        name: "Acme".into(),
        owner: Some(User { name: "Jo".into() }),
    };

    assert_eq!(org.position(), None);
    let created = org.next().await?;
    assert_eq!(created.kind, ChangeType::Create);
    assert_eq!(created.record.as_ref(), Some(&acme));
    assert!(created.changed("Name") && created.changed("Phone"));
    assert_eq!(org.position(), Some(1));

    let updated = org.next().await?;
    assert_eq!(updated.kind, ChangeType::Update);
    assert_eq!(
        updated
            .record_id
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some(ACME)
    );
    assert_eq!(updated.record, Some(acme));
    for changed in ["Name", "BillingCity", "BillingAddress", "Phone", "Score__c"] {
        assert!(updated.changed(changed), "{changed}");
    }
    assert!(!updated.changed("BillingStreet"));
    // The event has one more record.
    assert_eq!(org.position(), Some(1));

    let gone = org.next().await?;
    assert_eq!((gone.record, org.position()), (None, Some(2)));

    let deleted = org.next().await?;
    assert_eq!(deleted.kind, ChangeType::Delete);
    assert!(deleted.record.is_none() && !deleted.changed("Name"));
    assert_eq!(org.position(), Some(4));

    // One query for all of them, each record once.
    assert_eq!(
        org.queries(),
        [format!(
            "SELECT Name, Owner.Name, Id FROM Account WHERE Id IN ('{ACME}', '{GONE}')"
        )]
    );
    assert!(matches!(
        org.changes.next().await,
        Some(Err(PubSubError::Transport(_)))
    ));
    assert!(org.changes.next().await.is_none());
    Ok(())
}

#[tokio::test]
async fn a_failed_read_is_tried_again_and_loses_nothing() -> anyhow::Result<()> {
    let mut org = Setup::new(vec![batch(vec![event(
        1,
        "Account",
        "UPDATE",
        &[ACME],
        &["0x2"],
    )?])])
    .await?;
    org.fail(1);
    assert!(matches!(
        org.changes.next().await,
        Some(Err(PubSubError::Record(_)))
    ));
    assert_eq!(org.position(), None);
    assert!(org.next().await?.record.is_some());
    assert_eq!(org.position(), Some(1));
    Ok(())
}

#[tokio::test]
async fn a_record_that_does_not_fit_is_reported_once() -> anyhow::Result<()> {
    let mut org = Setup::new(vec![batch(vec![
        event(1, "Account", "UPDATE", &[GONE], &[])?,
        event(2, "Account", "UPDATE", &[ACME], &[])?,
    ])])
    .await?;
    org.put(GONE, &json!({ "Id": GONE, "Name": null }));
    assert!(matches!(
        org.changes.next().await,
        Some(Err(PubSubError::Record(_)))
    ));
    assert!(org.next().await?.record.is_some());
    assert_eq!(org.position(), Some(2));
    Ok(())
}

#[tokio::test]
async fn a_gap_without_a_record_has_no_id() -> anyhow::Result<()> {
    let mut org = Setup::new(vec![batch(vec![
        event(1, "Account", "GAP_OVERFLOW", &["001*"], &[])?,
        event(2, "Account", "GAP_UPDATE", &[ACME], &[])?,
        event(3, "Account", "GAP_OVERFLOW", &[], &[])?,
    ])])
    .await?;
    let gap = org.next().await?;
    assert_eq!(
        (gap.kind, &gap.record_id, &gap.record),
        (ChangeType::GapOverflow, &None, &None)
    );
    assert!(gap.changed("Name"));
    assert!(org.next().await?.record.is_some());
    assert_eq!(org.next().await?.record_id, None);
    Ok(())
}

#[tokio::test]
async fn a_quiet_channel_and_a_bad_event_move_the_position() -> anyhow::Result<()> {
    let topic = "/data/AccountChangeEvent";
    let mut org = Setup::new(vec![
        make_keepalive_response(topic, vec![7]),
        batch(vec![event(8, "Account", "NONSENSE", &[ACME], &[])?]),
    ])
    .await?;
    assert!(matches!(
        org.changes.next().await,
        Some(Err(PubSubError::ChangeEvent(_)))
    ));
    assert_eq!(org.position(), Some(8));
    assert!(matches!(
        org.changes.next().await,
        Some(Err(PubSubError::Transport(_)))
    ));
    assert_eq!(org.queries(), [""; 0]);

    let mut org = Setup::new(vec![make_keepalive_response(topic, vec![7])]).await?;
    assert!(org.changes.next().await.is_some_and(|end| end.is_err()));
    assert_eq!(org.position(), Some(7));
    Ok(())
}
