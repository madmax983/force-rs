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

/// State containing both the cached tokens and a generation counter
/// to prevent TOCTOU (Time-of-check to time-of-use) stale resurrections.
#[derive(Debug)]
struct CacheState {
    tokens: HashMap<CacheKey, Arc<AccessToken>>,
    clear_count: u64,
}

/// Cache key: the effective per-call account id override (`None` = builder default).
type CacheKey = Option<String>;

/// Thread-safe, per-MID token cache with proactive re-authentication.
#[derive(Debug)]
pub struct TokenManager {
    /// The underlying authenticator.
    authenticator: Arc<dyn Authenticator>,

    /// Cached tokens keyed by business-unit override.
    /// Cached tokens and a generation counter to prevent stale resurrections.
    cache: RwLock<CacheState>,

    /// Per-key single-flight locks serializing concurrent refreshes.
    locks: Mutex<HashMap<CacheKey, Arc<Mutex<()>>>>,
}

impl TokenManager {
    /// Creates a new token manager wrapping the given authenticator.
    #[must_use]
    pub fn new(authenticator: Arc<dyn Authenticator>) -> Self {
        Self {
            authenticator,
            cache: RwLock::new(CacheState {
                tokens: HashMap::new(),
                clear_count: 0,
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

        let clear_count_at_start = {
            let cache = self.cache.read().await;
            if let Some(token) = cache
                .tokens
                .get(&key)
                .filter(|t| !t.needs_refresh())
                .cloned()
            {
                return Ok(token);
            }
            cache.clear_count
        };

        let key_lock = self.key_lock(&key).await;
        let _guard = key_lock.lock().await;

        // Double-check: another task may have refreshed while we waited.
        let (existing_token, current_clear_count) = {
            let cache = self.cache.read().await;
            (
                cache
                    .tokens
                    .get(&key)
                    .filter(|t| !t.needs_refresh())
                    .cloned(),
                cache.clear_count,
            )
        };

        if let Some(token) = existing_token {
            return Ok(token);
        }

        if current_clear_count != clear_count_at_start {
            // The cache was invalidated while we waited for the lock.
            // We proceed to fetch a new token, but must track this new epoch.
        }

        let token = Arc::new(self.authenticator.authenticate(account_id).await?);

        let mut cache = self.cache.write().await;
        if cache.clear_count != current_clear_count {
            // The cache was invalidated while we were authenticating.
            // We should not cache the token because it might be based on stale credentials,
            // or the server might have invalidated it immediately.
            return Ok(token);
        }

        cache.tokens.insert(key, token.clone());
        drop(cache);
        Ok(token)
    }

    /// Removes any cached token for the given business unit.
    ///
    /// Useful for handling a `401` where the server invalidated the token early.
    pub async fn invalidate(&self, account_id: Option<&str>) {
        let key: CacheKey = account_id.map(ToString::to_string);
        let mut cache = self.cache.write().await;
        cache.tokens.remove(&key);
        cache.clear_count += 1;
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
            AccessToken::new_for_test(
                &format!("{label}-token-{n}"),
                "https://sub.rest.marketingcloudapis.com/",
                Timestamp::now() + self.lifetime,
            )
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
}
