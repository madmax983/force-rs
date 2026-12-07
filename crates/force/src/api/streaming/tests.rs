use super::*;
use crate::error::ForceError;
use crate::test_utils::mock_auth::MockAuthenticator;
use crate::test_utils::must::Must;
use serde_json::json;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const COMETD: &str = "/cometd/68.0";

async fn setup() -> (MockServer, crate::client::ForceClient<MockAuthenticator>) {
    let server = MockServer::start().await;
    let auth = MockAuthenticator::new("test_token", &server.uri());
    let client = crate::client::builder()
        .authenticate(auth)
        .build()
        .await
        .must();
    (server, client)
}

fn fast() -> StreamingConfig {
    StreamingConfig {
        poll_margin: Duration::from_secs(5),
        max_reconnects: 2,
        reconnect_backoff: Duration::from_millis(1),
    }
}

fn channel(name: &str) -> StreamingChannel {
    StreamingChannel::new(name).must()
}

async fn mount_handshake(server: &MockServer, client_id: &str, cookie: &str) {
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/handshake"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", format!("BAYEUX_BROWSER={cookie}; Path=/").as_str())
                .set_body_json(json!([{
                    "channel": "/meta/handshake", "successful": true, "clientId": client_id,
                    "version": "1.0", "advice": {"reconnect": "retry", "interval": 0, "timeout": 1000}
                }])),
        )
        .up_to_n_times(1)
        .mount(server)
        .await;
}

async fn mount_connect(server: &MockServer, body: serde_json::Value) {
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/connect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

fn event(channel: &str, replay_id: i64) -> serde_json::Value {
    json!({
        "channel": channel,
        "data": {"event": {"replayId": replay_id, "type": "updated", "createdDate": "2026-12-07T00:00:00.000Z"},
                 "sobject": {"Id": "001000000000001AAA", "Name": "Acme"}}
    })
}

#[tokio::test]
async fn delivers_events_and_resumes_after_a_lost_client() {
    let (server, client) = setup().await;
    mount_handshake(&server, "client-1", "first").await;
    mount_handshake(&server, "client-2", "second").await;
    // The first subscription echoes the handshake cookie and starts at -1.
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .and(body_string_contains("\"/topic/AccountUpdates\":-1"))
        .and(header("cookie", "BAYEUX_BROWSER=first"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": true, "subscription": "/topic/AccountUpdates"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    // After the lost client, it resubscribes after the last delivered event.
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .and(body_string_contains("\"/topic/AccountUpdates\":6"))
        .and(body_string_contains("client-2"))
        .and(header("cookie", "BAYEUX_BROWSER=second"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": true, "subscription": "/topic/AccountUpdates"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    mount_connect(
        &server,
        json!([
            event("/topic/AccountUpdates", 5),
            event("/topic/AccountUpdates", 6),
            {"channel": "/meta/connect", "successful": true, "advice": {"interval": 1, "timeout": 1000}}
        ]),
    )
    .await;
    mount_connect(
        &server,
        json!([{"channel": "/meta/connect", "successful": false, "error": "403::Unknown client",
                "advice": {"reconnect": "handshake"}}]),
    )
    .await;
    mount_connect(
        &server,
        json!([event("/topic/AccountUpdates", 7), {"channel": "/meta/connect", "successful": true}]),
    )
    .await;
    mount_connect(
        &server,
        json!([{"channel": "/meta/connect", "successful": false, "error": "400::bye",
                "advice": {"reconnect": "none"}}]),
    )
    .await;

    let mut subscription = client
        .streaming()
        .with_config(fast())
        .subscribe(vec![channel("/topic/AccountUpdates")])
        .await
        .must();
    assert_eq!(subscription.client_id(), "client-1");

    let first = subscription.next_event().await.must().must();
    assert_eq!(first.replay_id, Some(5));
    assert_eq!(first.event_type(), Some("updated"));
    assert_eq!(
        first.sobject().and_then(|s| s.get("Name")),
        Some(&json!("Acme"))
    );
    let second = subscription.next_event().await.must().must();
    assert_eq!(second.replay_id, Some(6));
    assert_eq!(subscription.channels()[0].replay(), ReplayFrom::After(6));

    let third = subscription.next_event().await.must().must();
    assert_eq!(third.replay_id, Some(7));
    assert_eq!(subscription.client_id(), "client-2");

    assert_eq!(
        subscription.next_event().await.must(),
        None,
        "advice none closes"
    );
    assert_eq!(subscription.next_event().await.must(), None);
}

#[tokio::test]
async fn a_refused_subscription_is_an_api_error() {
    let (server, client) = setup().await;
    mount_handshake(&server, "client-1", "c").await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "channel": "/meta/subscribe", "successful": false, "subscription": "/topic/Nope",
            "error": "400::The channel you requested to subscribe to does not exist {/topic/Nope}"
        }])))
        .mount(&server)
        .await;

    let result = client
        .streaming()
        .subscribe(vec![channel("/topic/Nope")])
        .await;
    let Err(ForceError::Api(error)) = result else {
        panic!("expected an API error");
    };
    assert_eq!(error.error_code, "BAYEUX_400");
}

#[tokio::test]
async fn a_failed_handshake_and_no_channels_are_errors() {
    let (server, client) = setup().await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/handshake"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "channel": "/meta/handshake", "successful": false, "error": "401::Authentication invalid"
        }])))
        .mount(&server)
        .await;

    assert!(matches!(
        client.streaming().subscribe(Vec::new()).await,
        Err(ForceError::InvalidInput(_))
    ));
    let Err(ForceError::Api(error)) = client
        .streaming()
        .subscribe(vec![channel("/topic/A")])
        .await
    else {
        panic!("expected an API error");
    };
    assert_eq!(error.error_code, "BAYEUX_401");
}

#[tokio::test]
async fn repeated_connect_failures_return_the_error() {
    let (server, client) = setup().await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/handshake"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "channel": "/meta/handshake", "successful": true, "clientId": "client-1"
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": true, "subscription": "/topic/A"}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/connect"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!([
            {"errorCode": "BAD", "message": "nope"}
        ])))
        .mount(&server)
        .await;

    let mut subscription = client
        .streaming()
        .with_config(fast())
        .subscribe(vec![channel("/topic/A")])
        .await
        .must();
    assert!(subscription.next_event().await.is_err());
    let connects = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| String::from_utf8_lossy(&request.body).contains("/meta/connect"))
        .count();
    assert_eq!(connects, 3, "one try and two reconnects");
}

#[tokio::test]
async fn unsubscribing_the_last_channel_and_disconnecting_end_the_stream() {
    let (server, client) = setup().await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/handshake"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
            "channel": "/meta/handshake", "successful": true, "clientId": "client-1"
        }])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": true, "subscription": "/event/Order__e"},
            event("/event/Order__e", 1)
        ])))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/unsubscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/unsubscribe", "successful": true, "subscription": "/event/Order__e"}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/disconnect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/disconnect", "successful": true}
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let handler = client.streaming();
    assert!(format!("{:?}", handler.clone()).contains("StreamingHandler"));
    let mut subscription = handler
        .subscribe(vec![channel("/event/Order__e")])
        .await
        .must();
    subscription.unsubscribe("/event/Order__e").await.must();
    assert_eq!(subscription.channels().len(), 0);
    let buffered = subscription.next_event().await.must().must();
    assert_eq!(
        buffered.replay_id,
        Some(1),
        "an event sent with the subscribe reply is kept"
    );
    assert_eq!(subscription.next_event().await.must(), None);
    subscription.disconnect().await.must();
}

#[test]
fn backoff_doubles_up_to_the_cap() {
    let config = StreamingConfig {
        reconnect_backoff: Duration::from_secs(4),
        ..StreamingConfig::default()
    };
    assert_eq!(StreamingConfig::default().max_reconnects, 5);
    let waits: Vec<Duration> = (1..=5)
        .map(|failures| {
            let factor = 1u32.checked_shl(failures - 1).unwrap_or(u32::MAX);
            config
                .reconnect_backoff
                .checked_mul(factor)
                .unwrap_or(MAX_BACKOFF)
                .min(MAX_BACKOFF)
        })
        .collect();
    assert_eq!(waits, [4, 8, 16, 30, 30].map(Duration::from_secs));
}

fn count_requests(requests: &[wiremock::Request], meta: &str) -> usize {
    requests
        .iter()
        .filter(|request| String::from_utf8_lossy(&request.body).contains(meta))
        .count()
}

async fn mount_lost_client(server: &MockServer) {
    mount_connect(
        server,
        json!([{"channel": "/meta/connect", "successful": false, "error": "403::Unknown client",
                "advice": {"reconnect": "handshake"}}]),
    )
    .await;
}

#[tokio::test]
async fn a_refused_resubscription_returns_at_once() {
    let (server, client) = setup().await;
    mount_handshake(&server, "client-1", "first").await;
    mount_handshake(&server, "client-2", "second").await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": true, "subscription": "/topic/A"}
        ])))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": false, "subscription": "/topic/A",
             "error": "400::The replayId {5} you provided was invalid"}
        ])))
        .mount(&server)
        .await;
    mount_lost_client(&server).await;

    let mut subscription = client
        .streaming()
        .with_config(fast())
        .subscribe(vec![channel("/topic/A")])
        .await
        .must();
    let Err(ForceError::Api(error)) = subscription.next_event().await else {
        panic!("expected the refusal");
    };
    assert_eq!(error.error_code, "BAYEUX_400");
    let requests = server.received_requests().await.unwrap_or_default();
    assert_eq!(
        count_requests(&requests, "/meta/connect"),
        1,
        "no connect polls an unsubscribed client"
    );
}

#[tokio::test]
async fn a_failed_rehandshake_retries_before_connecting() {
    let (server, client) = setup().await;
    mount_handshake(&server, "client-1", "first").await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/handshake"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    mount_handshake(&server, "client-2", "second").await;
    Mock::given(method("POST"))
        .and(path(COMETD))
        .and(body_string_contains("/meta/subscribe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"channel": "/meta/subscribe", "successful": true, "subscription": "/topic/A"}
        ])))
        .mount(&server)
        .await;
    mount_lost_client(&server).await;
    mount_connect(
        &server,
        json!([event("/topic/A", 3), {"channel": "/meta/connect", "successful": true}]),
    )
    .await;

    let mut subscription = client
        .streaming()
        .with_config(fast())
        .subscribe(vec![channel("/topic/A")])
        .await
        .must();
    let event = subscription.next_event().await.must().must();
    assert_eq!(event.replay_id, Some(3));
    assert_eq!(subscription.client_id(), "client-2");
    let requests = server.received_requests().await.unwrap_or_default();
    assert_eq!(count_requests(&requests, "/meta/handshake"), 3);
    assert_eq!(count_requests(&requests, "/meta/subscribe"), 2);
    assert_eq!(count_requests(&requests, "/meta/connect"), 2);
}
