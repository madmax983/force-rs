//! Bayeux 1.0 messages for the Salesforce Streaming API (CometD).
//!
//! Pure functions only: building outgoing messages, reading responses, and
//! the replay and cookie bookkeeping. The handler does the I/O.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ApiError, ForceError, Result};

pub const HANDSHAKE: &str = "/meta/handshake";
pub const CONNECT: &str = "/meta/connect";
pub const SUBSCRIBE: &str = "/meta/subscribe";
pub const UNSUBSCRIBE: &str = "/meta/unsubscribe";
pub const DISCONNECT: &str = "/meta/disconnect";

/// Where a subscription starts reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReplayFrom {
    /// Only events published after subscribing (`-1`).
    Latest,
    /// Every event still retained, up to 72 hours (`-2`).
    Earliest,
    /// Events after this replay ID.
    After(i64),
}

impl ReplayFrom {
    /// The value sent in the replay extension.
    #[must_use]
    pub const fn as_replay_id(self) -> i64 {
        match self {
            Self::Latest => -1,
            Self::Earliest => -2,
            Self::After(id) => id,
        }
    }
}

/// A channel to subscribe to, with where to start.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StreamingChannel {
    name: String,
    replay: ReplayFrom,
}

impl StreamingChannel {
    /// A channel that starts at [`ReplayFrom::Latest`].
    ///
    /// Accepts PushTopics (`/topic/`), generic events (`/u/`), platform
    /// events (`/event/`) and change events (`/data/`).
    ///
    /// # Errors
    ///
    /// Returns [`ForceError::InvalidInput`] for another prefix, an empty
    /// name or characters other than letters, digits, `_`, `-` and `/`.
    pub fn new(name: impl Into<String>) -> Result<Self> {
        let name = name.into();
        let rest = ["/topic/", "/u/", "/event/", "/data/"]
            .iter()
            .find_map(|prefix| name.strip_prefix(prefix));
        let valid = rest.is_some_and(|rest| {
            !rest.is_empty()
                && !rest.contains("//")
                && !rest.ends_with('/')
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'))
        });
        if !valid {
            return Err(ForceError::InvalidInput(format!(
                "streaming channel must be /topic/, /u/, /event/ or /data/ and a name: {name:?}"
            )));
        }
        Ok(Self {
            name,
            replay: ReplayFrom::Latest,
        })
    }

    /// Sets where the subscription starts.
    #[must_use]
    pub const fn replay_from(mut self, replay: ReplayFrom) -> Self {
        self.replay = replay;
        self
    }

    /// The channel name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Where the subscription starts now. After events arrive this is
    /// [`ReplayFrom::After`] the last delivered replay ID.
    #[must_use]
    pub const fn replay(&self) -> ReplayFrom {
        self.replay
    }

    pub(crate) const fn advance(&mut self, replay_id: i64) {
        self.replay = ReplayFrom::After(replay_id);
    }
}

/// The server's connection advice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Advice {
    /// `retry`, `handshake` or `none`.
    #[serde(default)]
    pub(crate) reconnect: Option<String>,
    /// Milliseconds to wait before the next connect.
    #[serde(default)]
    pub(crate) interval: Option<u64>,
    /// Milliseconds the server holds a connect open.
    #[serde(default)]
    pub(crate) timeout: Option<u64>,
}

/// A message received from the server.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Incoming {
    #[serde(default)]
    pub(crate) channel: String,
    #[serde(default)]
    pub(crate) client_id: Option<String>,
    #[serde(default)]
    pub(crate) successful: Option<bool>,
    #[serde(default)]
    pub(crate) error: Option<String>,
    #[serde(default)]
    pub(crate) advice: Option<Advice>,
    #[serde(default)]
    pub(crate) subscription: Option<String>,
    #[serde(default)]
    pub(crate) data: Option<Value>,
}

/// One event delivered on a subscribed channel.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamingEvent {
    /// The channel, such as `/topic/AccountUpdates`.
    pub channel: String,
    /// The event's replay ID (`data.event.replayId`), if present.
    pub replay_id: Option<i64>,
    /// The whole `data` object.
    pub data: Value,
}

impl StreamingEvent {
    /// The record of a PushTopic event (`data.sobject`).
    #[must_use]
    pub fn sobject(&self) -> Option<&Value> {
        self.data.get("sobject")
    }

    /// The payload of a platform, change or generic event (`data.payload`).
    #[must_use]
    pub fn payload(&self) -> Option<&Value> {
        self.data.get("payload")
    }

    /// The PushTopic event type: `created`, `updated`, `deleted` or
    /// `undeleted` (`data.event.type`).
    #[must_use]
    pub fn event_type(&self) -> Option<&str> {
        self.data.get("event")?.get("type")?.as_str()
    }
}

pub fn handshake_message() -> Value {
    json!([{
        "channel": HANDSHAKE,
        "version": "1.0",
        "minimumVersion": "1.0",
        "supportedConnectionTypes": ["long-polling"],
        "ext": {"replay": true}
    }])
}

pub fn subscribe_message(client_id: &str, channels: &[StreamingChannel]) -> Value {
    let replay: BTreeMap<&str, i64> = channels
        .iter()
        .map(|channel| (channel.name(), channel.replay().as_replay_id()))
        .collect();
    Value::Array(
        channels
            .iter()
            .map(|channel| {
                json!({
                    "channel": SUBSCRIBE,
                    "clientId": client_id,
                    "subscription": channel.name(),
                    "ext": {"replay": replay}
                })
            })
            .collect(),
    )
}

pub fn connect_message(client_id: &str) -> Value {
    json!([{
        "channel": CONNECT,
        "clientId": client_id,
        "connectionType": "long-polling"
    }])
}

pub fn unsubscribe_message(client_id: &str, channel: &str) -> Value {
    json!([{"channel": UNSUBSCRIBE, "clientId": client_id, "subscription": channel}])
}

pub fn disconnect_message(client_id: &str) -> Value {
    json!([{"channel": DISCONNECT, "clientId": client_id}])
}

/// The error of a failed meta message, as [`ForceError::Api`] with the
/// Bayeux code (such as `403`) as `error_code`.
pub fn bayeux_error(message: &Incoming) -> ForceError {
    let error = message.error.as_deref().unwrap_or("unknown Bayeux error");
    let code = error.split("::").next().unwrap_or(error);
    let subscription = message
        .subscription
        .as_deref()
        .map_or_else(String::new, |channel| format!(" ({channel})"));
    ForceError::Api(ApiError::new(
        format!("{} failed{subscription}: {error}", message.channel),
        format!("BAYEUX_{code}"),
    ))
}

/// Whether a failed message means the server forgot this client, so the
/// client must handshake again.
pub fn needs_handshake(message: &Incoming) -> bool {
    message
        .advice
        .as_ref()
        .and_then(|advice| advice.reconnect.as_deref())
        == Some("handshake")
        || message
            .error
            .as_deref()
            .is_some_and(|error| error.starts_with("403::"))
}

/// Turns a non-meta message into an event.
pub fn event_of(message: Incoming) -> Option<StreamingEvent> {
    if message.channel.starts_with("/meta/") {
        return None;
    }
    let data = message.data?;
    let replay_id = data
        .get("event")
        .and_then(|event| event.get("replayId"))
        .and_then(Value::as_i64);
    Some(StreamingEvent {
        channel: message.channel,
        replay_id,
        data,
    })
}

/// Updates a cookie jar from `Set-Cookie` header values (name and value
/// only; Salesforce needs them echoed for the CometD session).
pub fn store_cookies<'a>(
    jar: &mut BTreeMap<String, String>,
    set_cookie: impl Iterator<Item = &'a str>,
) {
    for header in set_cookie {
        let pair = header.split(';').next().unwrap_or_default();
        if let Some((name, value)) = pair.split_once('=') {
            let name = name.trim();
            if !name.is_empty() {
                jar.insert(name.to_owned(), value.trim().to_owned());
            }
        }
    }
}

/// The `Cookie` header value for a jar, or `None` when it is empty.
pub fn cookie_header(jar: &BTreeMap<String, String>) -> Option<String> {
    (!jar.is_empty()).then(|| {
        jar.iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incoming(value: Value) -> Incoming {
        serde_json::from_value(value).unwrap_or_default()
    }

    #[test]
    fn channels_accept_streaming_prefixes_only() {
        for good in [
            "/topic/AccountUpdates",
            "/u/notifications",
            "/event/Order_Placed__e",
            "/data/AccountChangeEvent",
            "/data/ChangeEvents",
        ] {
            assert!(StreamingChannel::new(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "/topic/",
            "/meta/handshake",
            "topic/X",
            "/topic/a b",
            "/topic/a//b",
            "/topic/x/",
            "/topic/../x",
        ] {
            assert!(StreamingChannel::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn replay_values_and_advance() {
        assert_eq!(ReplayFrom::Latest.as_replay_id(), -1);
        assert_eq!(ReplayFrom::Earliest.as_replay_id(), -2);
        assert_eq!(ReplayFrom::After(42).as_replay_id(), 42);
        let mut channel = StreamingChannel::new("/topic/A")
            .unwrap_or_else(|error| panic!("{error}"))
            .replay_from(ReplayFrom::Earliest);
        assert_eq!(channel.replay(), ReplayFrom::Earliest);
        channel.advance(7);
        assert_eq!(channel.replay(), ReplayFrom::After(7));
    }

    #[test]
    fn subscribe_sends_the_replay_map_for_every_channel() {
        let channels = [
            StreamingChannel::new("/topic/A").unwrap_or_else(|error| panic!("{error}")),
            StreamingChannel::new("/event/B__e")
                .unwrap_or_else(|error| panic!("{error}"))
                .replay_from(ReplayFrom::After(9)),
        ];
        let message = subscribe_message("client-1", &channels);
        assert_eq!(
            message,
            json!([
                {"channel": "/meta/subscribe", "clientId": "client-1", "subscription": "/topic/A",
                 "ext": {"replay": {"/topic/A": -1, "/event/B__e": 9}}},
                {"channel": "/meta/subscribe", "clientId": "client-1", "subscription": "/event/B__e",
                 "ext": {"replay": {"/topic/A": -1, "/event/B__e": 9}}}
            ])
        );
        assert_eq!(handshake_message()[0]["ext"], json!({"replay": true}));
        assert_eq!(connect_message("c")[0]["connectionType"], "long-polling");
        assert_eq!(
            unsubscribe_message("c", "/topic/A")[0]["subscription"],
            "/topic/A"
        );
        assert_eq!(disconnect_message("c")[0]["channel"], DISCONNECT);
    }

    #[test]
    fn events_carry_their_replay_id_and_helpers() {
        let event = event_of(incoming(json!({
            "channel": "/topic/A",
            "data": {"event": {"replayId": 12, "type": "updated"}, "sobject": {"Id": "001"}}
        })));
        let event = event.unwrap_or_else(|| panic!("expected an event"));
        assert_eq!(event.replay_id, Some(12));
        assert_eq!(event.event_type(), Some("updated"));
        assert_eq!(event.sobject(), Some(&json!({"Id": "001"})));
        assert_eq!(event.payload(), None);

        let platform = event_of(incoming(json!({
            "channel": "/event/B__e",
            "data": {"schema": "s", "payload": {"Amount__c": 5}, "event": {"replayId": 3}}
        })))
        .unwrap_or_else(|| panic!("expected an event"));
        assert_eq!(platform.payload(), Some(&json!({"Amount__c": 5})));

        assert_eq!(
            event_of(incoming(json!({"channel": "/meta/connect", "data": {}}))),
            None
        );
        assert_eq!(event_of(incoming(json!({"channel": "/topic/A"}))), None);
    }

    #[test]
    fn errors_name_the_code_and_channel_and_detect_rehandshake() {
        let unknown = incoming(json!({
            "channel": "/meta/connect", "successful": false, "error": "403::Unknown client",
            "advice": {"reconnect": "handshake"}
        }));
        assert!(needs_handshake(&unknown));
        let ForceError::Api(error) = bayeux_error(&unknown) else {
            panic!("expected an API error");
        };
        assert_eq!(error.error_code, "BAYEUX_403");
        assert_eq!(error.message, "/meta/connect failed: 403::Unknown client");

        let denied = incoming(json!({
            "channel": "/meta/subscribe", "successful": false,
            "subscription": "/topic/Nope", "error": "400::The channel you requested to subscribe to does not exist"
        }));
        assert!(!needs_handshake(&denied));
        let ForceError::Api(error) = bayeux_error(&denied) else {
            panic!("expected an API error");
        };
        assert_eq!(error.error_code, "BAYEUX_400");
        assert!(error.message.contains("(/topic/Nope)"));

        let bare = incoming(json!({"channel": "/meta/handshake", "successful": false}));
        let ForceError::Api(error) = bayeux_error(&bare) else {
            panic!("expected an API error");
        };
        assert_eq!(error.error_code, "BAYEUX_unknown Bayeux error");
    }

    #[test]
    fn cookies_are_stored_by_name_and_echoed() {
        let mut jar = BTreeMap::new();
        assert_eq!(cookie_header(&jar), None);
        store_cookies(
            &mut jar,
            [
                "BAYEUX_BROWSER=abc; Path=/; Secure",
                "sfdc-stream=!xyz=; Path=/",
                "=ignored",
                "noequals",
            ]
            .into_iter(),
        );
        store_cookies(&mut jar, ["BAYEUX_BROWSER=def"].into_iter());
        assert_eq!(
            cookie_header(&jar).as_deref(),
            Some("BAYEUX_BROWSER=def; sfdc-stream=!xyz=")
        );
    }
}
