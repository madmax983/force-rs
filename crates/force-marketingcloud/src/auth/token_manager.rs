//! Proactive, per-business-unit token management.
//!
//! Because Marketing Cloud tokens are short-lived and carry no refresh token,
//! "refresh" is simply re-authentication. Tokens are cached per business unit
//! (MID) so that calls targeting different units each keep their own token, and
//! a per-key single-flight lock prevents a stampede of concurrent auth requests.

use crate::auth::credentials::Authenticator;
use crate::auth::token::AccessToken;
use crate::error::Result;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

/// Cache key: the effective per-call account id override (`None` = builder default).
type CacheKey = Option<String>;

#[derive(Debug)]
struct CacheState {
    tokens: HashMap<CacheKey, Arc<AccessToken>>,
    clear_counts: HashMap<CacheKey, u64>,
}

/// Thread-safe, per-MID token cache with proactive re-authentication.
#[derive(Debug)]
pub struct TokenManager {
    /// The underlying authenticator.
    authenticator: Arc<dyn Authenticator>,

    /// State encompassing both the cache and clear counts to allow atomic updates.
    state: RwLock<CacheState>,

    /// Per-key single-flight locks serializing concurrent refreshes.
    locks: Mutex<HashMap<CacheKey, Arc<Mutex<()>>>>,
}

impl TokenManager {
    /// Creates a new token manager wrapping the given authenticator.
    #[must_use]
    pub fn new(authenticator: Arc<dyn Authenticator>) -> Self {
        Self {
            authenticator,
            state: RwLock::new(CacheState {
                tokens: HashMap::new(),
                clear_counts: HashMap::new(),
            }),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// Returns a valid token for the given business unit, authenticating if needed.
    ///
    /// A cached token is reused unless it is missing or within its soft-expiry
    /// window, in which case it is proactively re-fetched under a single-flight
    /// lock so concurrent callers make at most one auth request per key.
    ///
    /// # Errors
    ///
    /// Returns an error if authentication fails.
    pub async fn token(&self, account_id: Option<&str>) -> Result<Arc<AccessToken>> {
        let key: CacheKey = account_id.map(ToString::to_string);

        if let Some(token) = self.cached_valid(&key).await {
            return Ok(token);
        }

        let key_lock = self.key_lock(&key).await;
        let _guard = key_lock.lock().await;

        // Double-check: another task may have refreshed while we waited.
        if let Some(token) = self.cached_valid(&key).await {
            return Ok(token);
        }

        let (token, clear_count_at_start) = {
            let clear_count = self
                .state
                .read()
                .await
                .clear_counts
                .get(&key)
                .copied()
                .unwrap_or(0);
            (
                Arc::new(self.authenticator.authenticate(account_id).await?),
                clear_count,
            )
        };

        let mut state = self.state.write().await;
        let current_clear_count = state.clear_counts.get(&key).copied().unwrap_or(0);

        if current_clear_count == clear_count_at_start {
            state.tokens.insert(key, token.clone());
        }
        drop(state);

        Ok(token)
    }

    /// Removes any cached token for the given business unit.
    ///
    /// Useful for handling a `401` where the server invalidated the token early.
    pub async fn invalidate(&self, account_id: Option<&str>) {
        let key: CacheKey = account_id.map(ToString::to_string);
        let mut state = self.state.write().await;
        state.tokens.remove(&key);
        *state.clear_counts.entry(key).or_insert(0) += 1;
    }

    /// Returns the cached token for `key` if present and not due for refresh.
    async fn cached_valid(&self, key: &CacheKey) -> Option<Arc<AccessToken>> {
        let state = self.state.read().await;
        state
            .tokens
            .get(key)
            .filter(|t| !t.needs_refresh())
            .cloned()
    }

    /// Fetches (creating if necessary) the single-flight lock for `key`.
    async fn key_lock(&self, key: &CacheKey) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().await;
        locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use jiff::{SignedDuration, Timestamp};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    struct CountingAuth {
        calls: AtomicUsize,
        lifetime: SignedDuration,
    }

    impl CountingAuth {
        fn new(lifetime: SignedDuration) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                lifetime,
            }
        }
    }

    #[async_trait]
    impl Authenticator for CountingAuth {
        async fn authenticate(&self, account_id: Option<&str>) -> Result<AccessToken> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let label = account_id.unwrap_or("default");
            Ok(AccessToken::new_for_test(
                &format!("{label}-token-{n}"),
                "https://sub.rest.marketingcloudapis.com/",
                Timestamp::now() + self.lifetime,
            )
            .unwrap())
        }
    }

    #[tokio::test]
    async fn caches_token_across_calls() {
        let auth = Arc::new(CountingAuth::new(SignedDuration::from_hours(1)));
        let manager = TokenManager::new(auth.clone());

        let t1 = manager.token(None).await.unwrap();
        let t2 = manager.token(None).await.unwrap();
        assert_eq!(t1.as_str(), t2.as_str());
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn reauthenticates_when_token_needs_refresh() {
        // Soft-expired immediately: lifetime under the 60s buffer.
        let auth = Arc::new(CountingAuth::new(SignedDuration::from_secs(30)));
        let manager = TokenManager::new(auth.clone());

        let _ = manager.token(None).await.unwrap();
        let _ = manager.token(None).await.unwrap();
        assert_eq!(auth.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn distinct_business_units_get_distinct_tokens() {
        let auth = Arc::new(CountingAuth::new(SignedDuration::from_hours(1)));
        let manager = TokenManager::new(auth.clone());

        let default = manager.token(None).await.unwrap();
        let bu = manager.token(Some("999")).await.unwrap();

        assert_ne!(default.as_str(), bu.as_str());
        assert!(bu.as_str().contains("999"));
        assert_eq!(auth.calls.load(Ordering::SeqCst), 2);

        // Each key is independently cached.
        let _ = manager.token(Some("999")).await.unwrap();
        assert_eq!(auth.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn invalidate_forces_reauthentication() {
        let auth = Arc::new(CountingAuth::new(SignedDuration::from_hours(1)));
        let manager = TokenManager::new(auth.clone());

        let _ = manager.token(None).await.unwrap();
        manager.invalidate(None).await;
        let _ = manager.token(None).await.unwrap();
        assert_eq!(auth.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_requests_single_flight() {
        let auth = Arc::new(CountingAuth::new(SignedDuration::from_hours(1)));
        let manager = Arc::new(TokenManager::new(auth.clone()));

        let mut handles = Vec::new();
        for _ in 0..25 {
            let m = manager.clone();
            handles.push(tokio::spawn(async move { m.token(None).await.unwrap() }));
        }
        for handle in handles {
            let _ = handle.await.unwrap();
        }
        // Single-flight: exactly one auth despite concurrency.
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);
    }

    #[derive(Debug)]
    struct RaceAuth {
        start_notify: std::sync::Arc<tokio::sync::Notify>,
        wait_notify: std::sync::Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl Authenticator for RaceAuth {
        async fn authenticate(
            &self,
            _account_id: Option<&str>,
        ) -> crate::error::Result<AccessToken> {
            self.start_notify.notify_one();
            self.wait_notify.notified().await;

            Ok(AccessToken::new_for_test(
                "stale_token",
                "https://test.com",
                chrono::Utc::now() + chrono::Duration::hours(1),
            )
            .unwrap())
        }
    }

    #[tokio::test]
    async fn havoc_test_invalidate_resurrects_stale_token() {
        let start_notify = std::sync::Arc::new(tokio::sync::Notify::new());
        let wait_notify = std::sync::Arc::new(tokio::sync::Notify::new());

        let auth = std::sync::Arc::new(RaceAuth {
            start_notify: start_notify.clone(),
            wait_notify: wait_notify.clone(),
        });

        let manager = std::sync::Arc::new(TokenManager::new(auth));

        let m1 = manager.clone();
        let handle = tokio::spawn(async move {
            m1.token(None).await.unwrap();
        });

        start_notify.notified().await;

        // Let authenticate proceed so invalidate can run concurrently
        wait_notify.notify_one();

        manager.invalidate(None).await;

        handle.await.unwrap();

        let is_some = {
            let state = manager.state.read().await;
            state.tokens.contains_key(&None)
        };

        assert!(
            !is_some,
            "Cache should be empty after invalidate, but an in-flight refresh resurrected it!"
        );
    }
}
