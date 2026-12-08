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

/// Per-key cache slot.
#[derive(Debug, Default)]
struct Slot {
    /// The cached token, if any.
    token: Option<Arc<AccessToken>>,

    /// Bumped by every [`TokenManager::invalidate`]. An authentication that
    /// started under an older generation must not write its token back.
    generation: u64,
}

/// Thread-safe, per-MID token cache with proactive re-authentication.
///
/// - A missing or hard-expired token is fetched under a per-key single-flight
///   lock; concurrent callers wait for that one request.
/// - A token in its soft-expiry window is still valid. One caller re-fetches
///   it; everyone else keeps using it without waiting, and if the re-fetch
///   fails the valid token is returned instead of the error.
/// - [`invalidate`](Self::invalidate) wins over any authentication already in
///   flight for that key: the in-flight token goes to its caller but is not
///   cached.
#[derive(Debug)]
pub struct TokenManager {
    /// The underlying authenticator.
    authenticator: Arc<dyn Authenticator>,

    /// Cached tokens and invalidation generations keyed by business-unit override.
    cache: RwLock<HashMap<CacheKey, Slot>>,

    /// Per-key single-flight locks. An entry lives only while a caller holds
    /// or waits on it.
    locks: Mutex<HashMap<CacheKey, Arc<Mutex<()>>>>,
}

impl TokenManager {
    /// Creates a new token manager wrapping the given authenticator.
    #[must_use]
    pub fn new(authenticator: Arc<dyn Authenticator>) -> Self {
        Self {
            authenticator,
            cache: RwLock::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// Returns a valid token for the given business unit, authenticating if needed.
    ///
    /// A fresh cached token is returned as is. In the soft-expiry window the
    /// cached token is returned unless this caller wins the single-flight lock,
    /// in which case it re-authenticates and falls back to the cached token on
    /// failure. With no usable token, callers wait for one authentication.
    ///
    /// # Errors
    ///
    /// Returns an error if authentication fails and no unexpired token is cached.
    pub async fn token(&self, account_id: Option<&str>) -> Result<Arc<AccessToken>> {
        let key: CacheKey = account_id.map(ToString::to_string);

        let (cached, _) = self.snapshot(&key).await;
        match cached {
            Some(token) if !token.needs_refresh() => Ok(token),
            Some(token) if !token.is_expired() => self.soft_refresh(key, account_id).await,
            _ => self.hard_refresh(key, account_id).await,
        }
    }

    /// Removes any cached token for the given business unit.
    ///
    /// Useful for handling a `401` where the server invalidated the token early.
    /// An authentication already in flight for this business unit will not
    /// cache its result.
    pub async fn invalidate(&self, account_id: Option<&str>) {
        let key: CacheKey = account_id.map(ToString::to_string);
        let mut cache = self.cache.write().await;
        let slot = cache.entry(key).or_default();
        slot.token = None;
        slot.generation = slot.generation.wrapping_add(1);
        drop(cache);
    }

    /// Re-fetches a soft-expired but still valid token without making other
    /// callers wait.
    async fn soft_refresh(
        &self,
        key: CacheKey,
        account_id: Option<&str>,
    ) -> Result<Arc<AccessToken>> {
        let key_lock = self.key_lock(&key).await;
        let result = match key_lock.try_lock() {
            // Someone else is already re-fetching: keep using the cached token.
            Err(_) => self.usable_cached(&key).await.map(Ok),
            Ok(_guard) => {
                let (cached, generation) = self.snapshot(&key).await;
                match cached {
                    Some(token) if !token.needs_refresh() => Some(Ok(token)),
                    // Invalidated since we looked: fall through to a hard refresh.
                    None => None,
                    Some(_) => Some(
                        match self
                            .authenticate_and_store(&key, account_id, generation)
                            .await
                        {
                            Ok(token) => Ok(token),
                            Err(error) => self.usable_cached(&key).await.ok_or(error),
                        },
                    ),
                }
            }
        };
        self.release_lock(&key, key_lock).await;
        match result {
            Some(result) => result,
            None => self.hard_refresh(key, account_id).await,
        }
    }

    /// Fetches a token when none is cached or the cached one is hard-expired.
    async fn hard_refresh(
        &self,
        key: CacheKey,
        account_id: Option<&str>,
    ) -> Result<Arc<AccessToken>> {
        let key_lock = self.key_lock(&key).await;
        let result = {
            let _guard = key_lock.lock().await;
            // Double-check: another task may have refreshed while we waited.
            let (cached, generation) = self.snapshot(&key).await;
            match cached {
                Some(token) if !token.is_expired() => Ok(token),
                _ => {
                    self.authenticate_and_store(&key, account_id, generation)
                        .await
                }
            }
        };
        self.release_lock(&key, key_lock).await;
        result
    }

    /// Authenticates and caches the result unless `key` was invalidated after
    /// `generation` was read. The caller gets the new token either way.
    async fn authenticate_and_store(
        &self,
        key: &CacheKey,
        account_id: Option<&str>,
        generation: u64,
    ) -> Result<Arc<AccessToken>> {
        let token = Arc::new(self.authenticator.authenticate(account_id).await?);
        let mut cache = self.cache.write().await;
        let slot = cache.entry(key.clone()).or_default();
        if slot.generation == generation {
            slot.token = Some(token.clone());
        }
        drop(cache);
        Ok(token)
    }

    /// The token cached for `key`, if it is not hard-expired.
    ///
    /// [`invalidate`](Self::invalidate) clears the slot, so whatever is cached
    /// is safe to hand out.
    async fn usable_cached(&self, key: &CacheKey) -> Option<Arc<AccessToken>> {
        let (cached, _) = self.snapshot(key).await;
        cached.filter(|token| !token.is_expired())
    }

    /// Returns the cached token (if any) and the invalidation generation for `key`.
    async fn snapshot(&self, key: &CacheKey) -> (Option<Arc<AccessToken>>, u64) {
        let cache = self.cache.read().await;
        cache
            .get(key)
            .map_or((None, 0), |slot| (slot.token.clone(), slot.generation))
    }

    /// Fetches (creating if necessary) the single-flight lock for `key`.
    async fn key_lock(&self, key: &CacheKey) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().await;
        locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Drops this caller's handle on `key`'s lock, removing the map entry when
    /// no other caller holds or waits on it.
    ///
    /// Handles are only cloned out of the map under `locks`, so a strong count
    /// of 2 (map + this handle) observed under `locks` means nobody else has one.
    async fn release_lock(&self, key: &CacheKey, key_lock: Arc<Mutex<()>>) {
        let mut locks = self.locks.lock().await;
        if Arc::strong_count(&key_lock) == 2 {
            locks.remove(key);
        }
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

    /// One scripted authentication outcome for [`ScriptedAuth`].
    #[derive(Debug)]
    enum Step {
        /// Issue a token with this lifetime.
        Issue(SignedDuration),
        /// Fail the authentication.
        Fail,
        /// Signal `started`, wait for `release`, then issue a token.
        Gated {
            lifetime: SignedDuration,
            started: Arc<tokio::sync::Notify>,
            release: tokio::sync::oneshot::Receiver<()>,
        },
    }

    /// Authenticator that plays back a fixed script of outcomes.
    #[derive(Debug)]
    struct ScriptedAuth {
        calls: AtomicUsize,
        steps: std::sync::Mutex<std::collections::VecDeque<Step>>,
    }

    impl ScriptedAuth {
        fn new(steps: Vec<Step>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                steps: std::sync::Mutex::new(steps.into()),
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl Authenticator for ScriptedAuth {
        async fn authenticate(&self, _account_id: Option<&str>) -> Result<AccessToken> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("unscripted authenticate call");
            let lifetime = match step {
                Step::Issue(lifetime) => lifetime,
                Step::Fail => {
                    return Err(crate::error::MarketingCloudError::Auth(
                        "scripted failure".to_string(),
                    ));
                }
                Step::Gated {
                    lifetime,
                    started,
                    release,
                } => {
                    started.notify_one();
                    release.await.unwrap();
                    lifetime
                }
            };
            AccessToken::new_for_test(
                &format!("token-{n}"),
                "https://sub.rest.marketingcloudapis.com/",
                Timestamp::now() + lifetime,
            )
        }
    }

    fn gated(
        lifetime: SignedDuration,
    ) -> (
        Step,
        Arc<tokio::sync::Notify>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let started = Arc::new(tokio::sync::Notify::new());
        let (tx, rx) = tokio::sync::oneshot::channel();
        (
            Step::Gated {
                lifetime,
                started: started.clone(),
                release: rx,
            },
            started,
            tx,
        )
    }

    const HOUR: SignedDuration = SignedDuration::from_hours(1);
    /// Valid, but inside the 60s soft-expiry window.
    const SOFT: SignedDuration = SignedDuration::from_secs(30);

    /// Fails fast instead of hanging if a call that must not block does.
    async fn must_not_block<F: std::future::Future>(fut: F) -> F::Output {
        tokio::time::timeout(std::time::Duration::from_secs(5), fut)
            .await
            .expect("call blocked on the single-flight lock")
    }

    #[tokio::test]
    async fn invalidate_during_inflight_auth_is_not_undone() {
        let (step, started, release) = gated(HOUR);
        let auth = ScriptedAuth::new(vec![step, Step::Issue(HOUR)]);
        let manager = Arc::new(TokenManager::new(auth.clone()));

        let m = manager.clone();
        let inflight = tokio::spawn(async move { m.token(None).await });
        started.notified().await;

        // A 401 elsewhere invalidates while the first auth is still running.
        manager.invalidate(None).await;
        release.send(()).unwrap();

        // The waiting caller still gets the token it asked for...
        let first = inflight.await.unwrap().unwrap();
        assert_eq!(first.as_str(), "token-1");

        // ...but it must not be cached: the next call re-authenticates.
        let next = manager.token(None).await.unwrap();
        assert_eq!(next.as_str(), "token-2");
        assert_eq!(auth.calls(), 2);
    }

    #[tokio::test]
    async fn invalidate_of_other_key_does_not_drop_inflight_token() {
        let (step, started, release) = gated(HOUR);
        let auth = ScriptedAuth::new(vec![step]);
        let manager = Arc::new(TokenManager::new(auth.clone()));

        let m = manager.clone();
        let inflight = tokio::spawn(async move { m.token(None).await });
        started.notified().await;
        manager.invalidate(Some("999")).await;
        release.send(()).unwrap();
        let _ = inflight.await.unwrap().unwrap();

        let again = manager.token(None).await.unwrap();
        assert_eq!(again.as_str(), "token-1");
        assert_eq!(auth.calls(), 1);
    }

    #[tokio::test]
    async fn soft_expired_token_is_served_while_refresh_is_in_flight() {
        let (step, started, release) = gated(HOUR);
        let auth = ScriptedAuth::new(vec![Step::Issue(SOFT), step]);
        let manager = Arc::new(TokenManager::new(auth.clone()));

        let old = manager.token(None).await.unwrap();
        assert_eq!(old.as_str(), "token-1");

        // First caller in the soft window takes the lock and re-authenticates.
        let m = manager.clone();
        let refresher = tokio::spawn(async move { m.token(None).await });
        started.notified().await;

        // Everyone else gets the still-valid token without waiting.
        let served = must_not_block(manager.token(None)).await.unwrap();
        assert_eq!(served.as_str(), "token-1");

        release.send(()).unwrap();
        let fresh = refresher.await.unwrap().unwrap();
        assert_eq!(fresh.as_str(), "token-2");
        assert_eq!(manager.token(None).await.unwrap().as_str(), "token-2");
        assert_eq!(auth.calls(), 2);
    }

    #[tokio::test]
    async fn soft_refresh_failure_falls_back_to_valid_token() {
        let auth = ScriptedAuth::new(vec![Step::Issue(SOFT), Step::Fail, Step::Issue(HOUR)]);
        let manager = TokenManager::new(auth.clone());

        let _ = manager.token(None).await.unwrap();
        let fallback = manager.token(None).await.unwrap();
        assert_eq!(fallback.as_str(), "token-1");

        // The next call in the window tries again.
        assert_eq!(manager.token(None).await.unwrap().as_str(), "token-3");
        assert_eq!(auth.calls(), 3);
    }

    #[tokio::test]
    async fn hard_expired_refresh_failure_is_an_error() {
        let auth = ScriptedAuth::new(vec![Step::Issue(SignedDuration::from_secs(-1)), Step::Fail]);
        let manager = TokenManager::new(auth.clone());

        let _ = manager.token(None).await.unwrap();
        assert!(manager.token(None).await.is_err());
    }

    #[tokio::test]
    async fn invalidated_soft_token_is_never_served() {
        let (step, started, release) = gated(HOUR);
        let auth = ScriptedAuth::new(vec![Step::Issue(SOFT), step, Step::Issue(HOUR)]);
        let manager = Arc::new(TokenManager::new(auth.clone()));
        let _ = manager.token(None).await.unwrap();

        let m = manager.clone();
        let refresher = tokio::spawn(async move { m.token(None).await });
        started.notified().await;
        manager.invalidate(None).await;

        // No cached token now: this caller must wait for a fresh one rather
        // than get the invalidated "token-1" back.
        let m = manager.clone();
        let waiter = tokio::spawn(async move { m.token(None).await });
        release.send(()).unwrap();

        assert_eq!(refresher.await.unwrap().unwrap().as_str(), "token-2");
        assert_eq!(waiter.await.unwrap().unwrap().as_str(), "token-3");
        assert_eq!(auth.calls(), 3);
    }

    #[tokio::test]
    async fn lock_map_does_not_grow_without_bound() {
        let auth = ScriptedAuth::new((0..50).map(|_| Step::Issue(HOUR)).collect());
        let manager = TokenManager::new(auth);
        for mid in 0..50 {
            let _ = manager.token(Some(&mid.to_string())).await.unwrap();
        }
        assert!(manager.locks.lock().await.is_empty());
    }
}
