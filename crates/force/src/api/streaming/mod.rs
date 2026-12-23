//! Streaming API (CometD / Bayeux 1.0 over long polling).
//!
//! Subscribes to PushTopics (`/topic/`), generic events (`/u/`), platform
//! events (`/event/`) and change events (`/data/`) on the legacy Streaming
//! API. New integrations should prefer the gRPC Pub/Sub API (the
//! `force-pubsub` crate); this surface serves orgs that still publish
//! through PushTopics and generic streaming.
//!
//! The endpoint is `{instance}/cometd/{version}`. The handler sends the
//! client's OAuth token, keeps the CometD session cookies, and uses the
//! Salesforce replay extension: each subscription starts at its
//! [`ReplayFrom`], and after a re-handshake it resumes after the last event
//! it returned, so a dropped connection loses nothing still retained.
//!
//! # Feature Flag
//!
//! ```toml
//! [dependencies]
//! force = { version = "...", features = ["streaming"] }
//! ```
//!
//! # Usage
//!
//! ```no_run
//! # async fn example(client: force::client::ForceClient<force::auth::ClientCredentials>) -> Result<(), Box<dyn std::error::Error>> {
//! use force::api::streaming::{ReplayFrom, StreamingChannel};
//!
//! let channel = StreamingChannel::new("/topic/AccountUpdates")?.replay_from(ReplayFrom::Latest);
//! let mut subscription = client.streaming().subscribe(vec![channel]).await?;
//! while let Some(event) = subscription.next_event().await? {
//!     println!("{} {:?} {:?}", event.channel, event.replay_id, event.sobject());
//! }
//! # Ok(())
//! # }
//! ```

pub(crate) mod bayeux;

pub use bayeux::{ReplayFrom, StreamingChannel, StreamingEvent};

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::error::{HttpError, Result};
use bayeux::{Advice, Incoming};

/// Long-poll and reconnect settings for a [`StreamingSubscription`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamingConfig {
    /// Extra time over the server's long-poll hold (its `advice.timeout`,
    /// 110 s on Salesforce) before a connect request times out.
    pub poll_margin: Duration,
    /// Failed connects in a row (network errors or a lost client) before
    /// [`StreamingSubscription::next_event`] returns the error.
    pub max_reconnects: u32,
    /// Wait before the first reconnect; doubles each time, up to 30 s.
    pub reconnect_backoff: Duration,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            poll_margin: Duration::from_secs(30),
            max_reconnects: 5,
            reconnect_backoff: Duration::from_secs(1),
        }
    }
}

/// The server's default long-poll hold when it sends no advice.
const DEFAULT_SERVER_TIMEOUT: Duration = Duration::from_secs(110);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Handler for the Streaming API.
///
/// Obtain one from [`ForceClient::streaming`](crate::client::ForceClient::streaming).
#[derive(Debug)]
pub struct StreamingHandler<A: crate::auth::Authenticator> {
    inner: Arc<crate::session::Session<A>>,
    config: StreamingConfig,
}

impl<A: crate::auth::Authenticator> Clone for StreamingHandler<A> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            config: self.config,
        }
    }
}

impl<A: crate::auth::Authenticator> StreamingHandler<A> {
    #[must_use]
    pub(crate) fn new(inner: Arc<crate::session::Session<A>>) -> Self {
        Self {
            inner,
            config: StreamingConfig::default(),
        }
    }

    /// Replaces the long-poll and reconnect settings.
    #[must_use]
    pub const fn with_config(mut self, config: StreamingConfig) -> Self {
        self.config = config;
        self
    }

    /// Handshakes and subscribes to `channels`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::ForceError::InvalidInput`] for an empty
    /// channel list, [`crate::error::ForceError::Api`] (code `BAYEUX_...`)
    /// when the handshake or a subscription fails, or the HTTP error of a
    /// failed request.
    pub async fn subscribe(
        &self,
        channels: Vec<StreamingChannel>,
    ) -> Result<StreamingSubscription<A>> {
        if channels.is_empty() {
            return Err(crate::error::ForceError::InvalidInput(
                "a streaming subscription needs at least one channel".to_owned(),
            ));
        }
        let instance_url = self.inner.instance_url().await?;
        let version = self.inner.config.api_version.to_string();
        let version = version.trim_start_matches('v');
        let mut subscription = StreamingSubscription {
            inner: Arc::clone(&self.inner),
            url: format!("{}/cometd/{version}", instance_url.trim_end_matches('/')),
            config: self.config,
            client_id: String::new(),
            cookies: BTreeMap::new(),
            channels,
            buffer: VecDeque::new(),
            advice: Advice::default(),
            closed: false,
        };
        subscription.handshake_and_subscribe().await?;
        Ok(subscription)
    }
}

/// A live subscription. Read it with [`next_event`](Self::next_event).
///
/// Events arrive at least once: after a reconnect the server replays from
/// the last event this subscription returned.
#[derive(Debug)]
pub struct StreamingSubscription<A: crate::auth::Authenticator> {
    inner: Arc<crate::session::Session<A>>,
    url: String,
    config: StreamingConfig,
    client_id: String,
    cookies: BTreeMap<String, String>,
    channels: Vec<StreamingChannel>,
    buffer: VecDeque<StreamingEvent>,
    advice: Advice,
    closed: bool,
}

impl<A: crate::auth::Authenticator> StreamingSubscription<A> {
    /// The subscribed channels, each with the replay position it would
    /// resume from.
    #[must_use]
    pub fn channels(&self) -> &[StreamingChannel] {
        &self.channels
    }

    /// The current Bayeux client ID.
    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Waits for the next event. Returns `Ok(None)` after
    /// [`disconnect`](Self::disconnect) or when the server says not to
    /// reconnect.
    ///
    /// Network errors and a lost client (`403::Unknown client`, or advice
    /// `handshake`) reconnect with backoff: a new handshake, then the same
    /// channels from their last replay IDs.
    ///
    /// # Errors
    ///
    /// Returns the last error after [`StreamingConfig::max_reconnects`]
    /// failed connects and handshakes in a row, or a
    /// [`crate::error::ForceError::Api`] at once when a re-subscription is
    /// refused, such as for an expired replay ID.
    pub async fn next_event(&mut self) -> Result<Option<StreamingEvent>> {
        let mut failures = 0u32;
        loop {
            if let Some(event) = self.buffer.pop_front() {
                if let Some(replay_id) = event.replay_id {
                    if let Some(channel) = self
                        .channels
                        .iter_mut()
                        .find(|channel| channel.name() == event.channel)
                    {
                        channel.advance(replay_id);
                    }
                }
                return Ok(Some(event));
            }
            if self.closed {
                return Ok(None);
            }
            match self.connect_once().await {
                Ok(()) => failures = 0,
                Err(error) => {
                    failures += 1;
                    if failures > self.config.max_reconnects {
                        return Err(error);
                    }
                    tracing::warn!(%error, attempt = failures, "Streaming API connect failed; reconnecting");
                    self.reconnect(&mut failures).await?;
                }
            }
        }
    }

    /// Stops receiving one channel.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails or the server refuses.
    pub async fn unsubscribe(&mut self, channel: &str) -> Result<()> {
        let messages = self
            .send(&bayeux::unsubscribe_message(&self.client_id, channel), None)
            .await?;
        check_all(&messages, bayeux::UNSUBSCRIBE)?;
        self.channels.retain(|known| known.name() != channel);
        if self.channels.is_empty() {
            self.closed = true;
        }
        Ok(())
    }

    /// Ends the Bayeux session. Later [`next_event`](Self::next_event) calls
    /// return buffered events, then `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns an error if the request fails.
    pub async fn disconnect(&mut self) -> Result<()> {
        self.closed = true;
        self.send(&bayeux::disconnect_message(&self.client_id), None)
            .await
            .map(|_| ())
    }

    fn backoff(&self, failures: u32) -> Duration {
        let factor = 1u32
            .checked_shl(failures.saturating_sub(1).min(16))
            .unwrap_or(u32::MAX);
        self.config
            .reconnect_backoff
            .checked_mul(factor)
            .unwrap_or(MAX_BACKOFF)
            .min(MAX_BACKOFF)
    }

    /// Handshakes and resubscribes before the next connect.
    ///
    /// A failed handshake or a failed subscribe request counts as one more
    /// failure and tries again after backoff. A subscription the server
    /// refuses returns at once: polling a client with no subscription would
    /// never deliver an event.
    async fn reconnect(&mut self, failures: &mut u32) -> Result<()> {
        loop {
            tokio::time::sleep(self.backoff(*failures)).await;
            let error = match self.handshake().await {
                Ok(()) => match self.send_subscribe().await {
                    Ok(messages) => {
                        self.take_events(messages.iter().cloned());
                        return check_all(&messages, bayeux::SUBSCRIBE);
                    }
                    Err(error) => error,
                },
                Err(error) => error,
            };
            *failures += 1;
            if *failures > self.config.max_reconnects {
                return Err(error);
            }
            tracing::warn!(%error, attempt = *failures, "Streaming API handshake failed; retrying");
        }
    }

    async fn handshake_and_subscribe(&mut self) -> Result<()> {
        self.handshake().await?;
        let messages = self.send_subscribe().await?;
        self.take_events(messages.iter().cloned());
        check_all(&messages, bayeux::SUBSCRIBE)
    }

    /// Sends a subscribe for every channel at its replay position.
    async fn send_subscribe(&mut self) -> Result<Vec<Incoming>> {
        self.send(
            &bayeux::subscribe_message(&self.client_id, &self.channels),
            None,
        )
        .await
    }

    async fn handshake(&mut self) -> Result<()> {
        self.cookies.clear();
        let messages = self.send(&bayeux::handshake_message(), None).await?;
        let handshake = messages
            .iter()
            .find(|message| message.channel == bayeux::HANDSHAKE)
            .ok_or_else(|| missing_reply(bayeux::HANDSHAKE))?;
        if handshake.successful != Some(true) {
            return Err(bayeux::bayeux_error(handshake));
        }
        self.client_id = handshake
            .client_id
            .clone()
            .ok_or_else(|| missing_reply("clientId"))?;
        if let Some(advice) = &handshake.advice {
            self.advice = advice.clone();
        }
        Ok(())
    }

    /// One long poll. Buffers the events it returns.
    async fn connect_once(&mut self) -> Result<()> {
        let hold = self
            .advice
            .timeout
            .map_or(DEFAULT_SERVER_TIMEOUT, Duration::from_millis);
        let messages = self
            .send(
                &bayeux::connect_message(&self.client_id),
                Some(hold + self.config.poll_margin),
            )
            .await?;
        let mut reply = None;
        for message in messages {
            if message.channel == bayeux::CONNECT {
                reply = Some(message);
            } else {
                self.take_events(std::iter::once(message));
            }
        }
        let reply = reply.ok_or_else(|| missing_reply(bayeux::CONNECT))?;
        if let Some(advice) = &reply.advice {
            self.advice = advice.clone();
        }
        if reply.successful != Some(true) {
            if bayeux::needs_handshake(&reply) {
                return Err(bayeux::bayeux_error(&reply));
            }
            if self.advice.reconnect.as_deref() == Some("none") {
                self.closed = true;
                return Ok(());
            }
            return Err(bayeux::bayeux_error(&reply));
        }
        if let Some(interval) = self.advice.interval.filter(|ms| *ms > 0) {
            tokio::time::sleep(Duration::from_millis(interval)).await;
        }
        Ok(())
    }

    fn take_events(&mut self, messages: impl Iterator<Item = Incoming>) {
        self.buffer.extend(messages.filter_map(bayeux::event_of));
    }

    async fn send(&mut self, body: &Value, timeout: Option<Duration>) -> Result<Vec<Incoming>> {
        let mut builder = self.inner.post(&self.url).json(body);
        if let Some(cookie) = bayeux::cookie_header(&self.cookies) {
            builder = builder.header(reqwest::header::COOKIE, cookie);
        }
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        let request = builder.build().map_err(HttpError::from)?;
        let response = self
            .inner
            .execute_and_check_success(request, "Streaming API request failed")
            .await?;
        bayeux::store_cookies(
            &mut self.cookies,
            response
                .headers()
                .get_all(reqwest::header::SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok()),
        );
        let bytes = crate::http::error::read_capped_body_bytes(response, 32 * 1024 * 1024).await?;
        serde_json::from_slice(&bytes)
            .map_err(crate::error::SerializationError::from)
            .map_err(Into::into)
    }
}

fn missing_reply(what: &str) -> crate::error::ForceError {
    crate::error::ForceError::Api(crate::error::ApiError::new(
        format!("Streaming API response has no {what}"),
        "BAYEUX_PROTOCOL",
    ))
}

fn check_all(messages: &[Incoming], channel: &str) -> Result<()> {
    match messages
        .iter()
        .find(|message| message.channel == channel && message.successful != Some(true))
    {
        Some(failed) => Err(bayeux::bayeux_error(failed)),
        None => Ok(()),
    }
}

#[cfg(all(test, feature = "mock"))]
mod tests;
