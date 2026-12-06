//! DPoP (RFC 9449) proof-of-possession for OAuth tokens.
//!
//! An External Client App with **Require DPoP** binds every access and
//! refresh token to a key pair the client holds. Each token request and each
//! API call then carries a `DPoP` header: a fresh JWT signed with that key,
//! naming the HTTP method and URL (and, for API calls, a hash of the token).
//! A call without a valid proof revokes the token.
//!
//! [`DpopKey`] holds the ES256 (P-256) key. [`Dpop`] adds the server nonce
//! cache and is what an authenticator takes, through its `with_dpop` method.
//! Tokens it obtains carry the [`Dpop`], and the HTTP layer signs every
//! request made with them.
//!
//! # Nonces
//!
//! Salesforce answers the first token request with HTTP 400
//! `use_dpop_nonce` and a `DPoP-Nonce` header. The request is retried once
//! with the nonce in the proof. A resource server may do the same with
//! HTTP 401 and `WWW-Authenticate: DPoP error="use_dpop_nonce"`; that is also
//! retried once. Nonces are cached per origin and updated from every
//! `DPoP-Nonce` response header.
//!
//! # Examples
//!
//! ```no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use force::auth::{ClientCredentials, Dpop, DpopKey};
//!
//! // Generate a key for this process, or load a persisted one with
//! // `DpopKey::from_pkcs8_pem` (needed when refresh tokens outlive it).
//! let dpop = Dpop::new(DpopKey::generate()?);
//! let auth = ClientCredentials::new_my_domain("id", "secret", "https://acme.my.salesforce.com")
//!     .with_dpop(dpop);
//! let client = force::client::builder().authenticate(auth).build().await?;
//! # Ok(())
//! # }
//! ```

use crate::error::{AuthenticationError, ForceError, Result};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _, LineEnding};
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Method, Url};
use secrecy::SecretString;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

/// Request header that carries the proof.
pub const DPOP_HEADER: &str = "DPoP";
/// Response header that carries a server nonce.
pub const DPOP_NONCE_HEADER: &str = "DPoP-Nonce";
/// OAuth error code asking the client to retry with a nonce.
pub const USE_DPOP_NONCE: &str = "use_dpop_nonce";

/// Most origins whose nonce is cached; the cache is cleared past this.
const MAX_CACHED_NONCES: usize = 64;
/// Longest nonce accepted from a server.
const MAX_NONCE_LEN: usize = 1024;

/// An ES256 (P-256) key that signs DPoP proofs.
///
/// `Debug` shows only the key's thumbprint.
#[derive(Clone)]
pub struct DpopKey {
    signing: SigningKey,
    /// Canonical public JWK members (RFC 7638 order): `crv`, `kty`, `x`, `y`.
    x: String,
    y: String,
    thumbprint: String,
}

impl DpopKey {
    /// Generates a new random key from the OS random source.
    ///
    /// # Errors
    ///
    /// Returns an error if the OS random source fails.
    pub fn generate() -> Result<Self> {
        // A random 32-byte string is a valid scalar with overwhelming
        // probability; retry the rare out-of-range value.
        for _ in 0..16 {
            let mut bytes = zeroize::Zeroizing::new([0u8; 32]);
            getrandom::getrandom(bytes.as_mut()).map_err(|e| {
                ForceError::Authentication(AuthenticationError::Dpop(format!(
                    "key generation failed: {e}"
                )))
            })?;
            if let Ok(signing) = SigningKey::from_slice(bytes.as_ref()) {
                return Ok(Self::from_signing_key(signing));
            }
        }
        Err(ForceError::Authentication(AuthenticationError::Dpop(
            "key generation failed".to_string(),
        )))
    }

    /// Loads a P-256 private key from PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`).
    ///
    /// # Errors
    ///
    /// Returns an error if the PEM is not a PKCS#8 P-256 private key.
    pub fn from_pkcs8_pem(pem: &str) -> Result<Self> {
        let signing = SigningKey::from_pkcs8_pem(pem).map_err(|e| {
            ForceError::Authentication(AuthenticationError::Dpop(format!(
                "key is not a PKCS#8 P-256 private key: {e}"
            )))
        })?;
        Ok(Self::from_signing_key(signing))
    }

    /// Exports the private key as PKCS#8 PEM, to persist a generated key.
    ///
    /// # Errors
    ///
    /// Returns an error if encoding fails.
    pub fn to_pkcs8_pem(&self) -> Result<SecretString> {
        let pem = self.signing.to_pkcs8_pem(LineEnding::LF).map_err(|e| {
            ForceError::Authentication(AuthenticationError::Dpop(format!("key export failed: {e}")))
        })?;
        Ok(SecretString::from(pem.as_str().to_owned()))
    }

    fn from_signing_key(signing: SigningKey) -> Self {
        let point = signing.verifying_key().to_sec1_point(false);
        // An uncompressed point always has both coordinates.
        let x = point
            .x()
            .map_or_else(String::new, |v| URL_SAFE_NO_PAD.encode(v));
        let y = point
            .y()
            .map_or_else(String::new, |v| URL_SAFE_NO_PAD.encode(v));
        let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        let thumbprint = URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()));
        Self {
            signing,
            x,
            y,
            thumbprint,
        }
    }

    /// The RFC 7638 JWK SHA-256 thumbprint, base64url. This is the
    /// `dpop_jkt` value for an authorization request.
    #[must_use]
    pub fn thumbprint(&self) -> &str {
        &self.thumbprint
    }

    /// The public key as a JWK.
    #[must_use]
    pub fn public_jwk(&self) -> serde_json::Value {
        serde_json::json!({"crv": "P-256", "kty": "EC", "x": self.x, "y": self.y})
    }

    /// Signs a DPoP proof JWT.
    ///
    /// `htu` is the request URL without query and fragment (see [`htu`]).
    /// `access_token` adds the `ath` claim (API calls); `nonce` adds the
    /// server nonce.
    ///
    /// # Errors
    ///
    /// Returns an error if the random source or signing fails.
    pub fn proof(
        &self,
        htm: &str,
        htu: &str,
        access_token: Option<&str>,
        nonce: Option<&str>,
    ) -> Result<String> {
        let header = serde_json::json!({
            "typ": "dpop+jwt",
            "alg": "ES256",
            "jwk": self.public_jwk(),
        });
        let mut claims = serde_json::json!({
            "jti": random_jti()?,
            "htm": htm,
            "htu": htu,
            "iat": jiff::Timestamp::now().as_second(),
        });
        if let Some(token) = access_token {
            claims["ath"] = serde_json::Value::String(ath(token));
        }
        if let Some(nonce) = nonce {
            claims["nonce"] = serde_json::Value::String(nonce.to_owned());
        }
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature: Signature =
            self.signing
                .try_sign(signing_input.as_bytes())
                .map_err(|e| {
                    ForceError::Authentication(AuthenticationError::Dpop(format!(
                        "proof signing failed: {e}"
                    )))
                })?;
        Ok(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        ))
    }
}

impl fmt::Debug for DpopKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DpopKey")
            .field("alg", &"ES256")
            .field("thumbprint", &self.thumbprint)
            .finish_non_exhaustive()
    }
}

/// A DPoP key plus the server nonces seen so far.
///
/// Cheap to clone; clones share the nonce cache. Pass one to an
/// authenticator's `with_dpop`.
#[derive(Clone)]
pub struct Dpop {
    key: Arc<DpopKey>,
    nonces: Arc<Mutex<HashMap<String, String>>>,
}

impl Dpop {
    /// Wraps a key with an empty nonce cache.
    #[must_use]
    pub fn new(key: DpopKey) -> Self {
        Self {
            key: Arc::new(key),
            nonces: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The signing key.
    #[must_use]
    pub fn key(&self) -> &DpopKey {
        &self.key
    }

    /// The cached nonce for `url`'s origin.
    #[must_use]
    pub fn nonce_for(&self, url: &Url) -> Option<String> {
        let nonces = self.nonces.lock().unwrap_or_else(PoisonError::into_inner);
        nonces.get(&origin(url)).cloned()
    }

    /// Caches the `DPoP-Nonce` from `headers` for `url`'s origin.
    ///
    /// Returns true when the headers carried a usable nonce.
    pub fn record_nonce(&self, url: &Url, headers: &HeaderMap) -> bool {
        let Some(nonce) = headers
            .get(DPOP_NONCE_HEADER)
            .and_then(|v| v.to_str().ok())
            .filter(|n| is_valid_nonce(n))
        else {
            return false;
        };
        let mut nonces = self.nonces.lock().unwrap_or_else(PoisonError::into_inner);
        let key = origin(url);
        if nonces.len() >= MAX_CACHED_NONCES && !nonces.contains_key(&key) {
            nonces.clear();
        }
        nonces.insert(key, nonce.to_owned());
        true
    }

    /// Builds the `DPoP` header value for a request.
    ///
    /// # Errors
    ///
    /// Returns an error if signing fails.
    pub fn proof_header(
        &self,
        method: &Method,
        url: &Url,
        access_token: Option<&str>,
    ) -> Result<HeaderValue> {
        let nonce = self.nonce_for(url);
        let proof = self
            .key
            .proof(method.as_str(), &htu(url), access_token, nonce.as_deref())?;
        let mut value = HeaderValue::from_str(&proof).map_err(|e| {
            ForceError::Authentication(AuthenticationError::Dpop(format!(
                "proof is not a valid header: {e}"
            )))
        })?;
        value.set_sensitive(true);
        Ok(value)
    }
}

impl fmt::Debug for Dpop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dpop")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

/// The `htu` claim for a URL: the URL without query and fragment.
#[must_use]
pub fn htu(url: &Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.set_fragment(None);
    u.to_string()
}

/// The `ath` claim: base64url SHA-256 of the access token.
#[must_use]
pub fn ath(access_token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(access_token.as_bytes()))
}

/// True for a 401 asking for a DPoP nonce (RFC 9449 section 9).
#[must_use]
pub fn is_resource_nonce_challenge(headers: &HeaderMap) -> bool {
    headers
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.contains(USE_DPOP_NONCE))
        && headers.contains_key(DPOP_NONCE_HEADER)
}

/// RFC 9449 nonce syntax: `NQCHAR` (`%x21 / %x23-5B / %x5D-7E`), non-empty.
fn is_valid_nonce(nonce: &str) -> bool {
    !nonce.is_empty()
        && nonce.len() <= MAX_NONCE_LEN
        && nonce
            .bytes()
            .all(|b| b == 0x21 || (0x23..=0x5B).contains(&b) || (0x5D..=0x7E).contains(&b))
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn random_jti() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|e| {
        ForceError::Authentication(AuthenticationError::Dpop(format!(
            "proof id generation failed: {e}"
        )))
    })?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::must::Must;
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier as _;

    fn decode_part(part: &str) -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).must()).must()
    }

    #[test]
    fn proof_has_rfc9449_shape_and_verifies() {
        let key = DpopKey::generate().must();
        let jwt = key
            .proof(
                "GET",
                "https://acme.my.salesforce.com/services/data/v68.0/limits",
                Some("00Dtoken"),
                Some("n-1"),
            )
            .must();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header = decode_part(parts[0]);
        assert_eq!(header["typ"], "dpop+jwt");
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["jwk"], key.public_jwk());
        assert!(header["jwk"].get("d").is_none(), "private key leaked");
        let claims = decode_part(parts[1]);
        assert_eq!(claims["htm"], "GET");
        assert_eq!(
            claims["htu"],
            "https://acme.my.salesforce.com/services/data/v68.0/limits"
        );
        assert_eq!(claims["ath"], ath("00Dtoken"));
        assert_eq!(claims["nonce"], "n-1");
        assert!(claims["iat"].as_i64().must() > 1_700_000_000);
        assert!(claims["jti"].as_str().must().len() >= 16);

        let sig = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).must()).must();
        let vk: &VerifyingKey = key.signing.verifying_key();
        vk.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig)
            .must();
    }

    #[test]
    fn proof_omits_ath_and_nonce_when_absent_and_jti_is_unique() {
        let key = DpopKey::generate().must();
        let a = key.proof("POST", "https://x.test/t", None, None).must();
        let b = key.proof("POST", "https://x.test/t", None, None).must();
        let ca = decode_part(a.split('.').nth(1).must());
        let cb = decode_part(b.split('.').nth(1).must());
        assert!(ca.get("ath").is_none());
        assert!(ca.get("nonce").is_none());
        assert_ne!(ca["jti"], cb["jti"]);
    }

    #[test]
    fn ath_matches_rfc9449_example() {
        // RFC 9449 section 7.1 example.
        assert_eq!(
            ath("Kz~8mXK1EalYznwH-LC-1fBAo.4Ljp~zsPE_NeO.gxU"),
            "fUHyO2r2Z3DZ53EsNrWBb0xWXoaNy59IiKCAqksmQEo"
        );
    }

    #[test]
    fn thumbprint_matches_rfc7638_canonical_form() {
        let key = DpopKey::generate().must();
        let jwk = key.public_jwk();
        let canonical = format!(
            r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
            jwk["x"].as_str().must(),
            jwk["y"].as_str().must()
        );
        assert_eq!(
            key.thumbprint(),
            URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes()))
        );
        assert_eq!(key.thumbprint().len(), 43);
    }

    #[test]
    fn pem_round_trip_keeps_the_key() {
        use secrecy::ExposeSecret as _;
        let key = DpopKey::generate().must();
        let pem = key.to_pkcs8_pem().must();
        let back = DpopKey::from_pkcs8_pem(pem.expose_secret()).must();
        assert_eq!(back.thumbprint(), key.thumbprint());
        assert!(DpopKey::from_pkcs8_pem("not a key").is_err());
    }

    #[test]
    fn debug_hides_the_private_key() {
        let key = DpopKey::generate().must();
        let s = format!("{:?}", Dpop::new(key.clone()));
        assert!(s.contains(key.thumbprint()));
        assert!(!s.contains("signing"));
    }

    #[test]
    fn htu_strips_query_and_fragment() {
        let url = Url::parse("https://a.test:8443/services/data/v68.0/query?q=SELECT+Id#x").must();
        assert_eq!(htu(&url), "https://a.test:8443/services/data/v68.0/query");
    }

    #[test]
    fn nonces_are_cached_per_origin_and_validated() {
        let dpop = Dpop::new(DpopKey::generate().must());
        let a = Url::parse("https://a.test/x").must();
        let b = Url::parse("https://b.test/x").must();
        let mut headers = HeaderMap::new();
        headers.insert(DPOP_NONCE_HEADER, HeaderValue::from_static("abc"));
        assert!(dpop.record_nonce(&a, &headers));
        assert_eq!(
            dpop.nonce_for(&Url::parse("https://a.test/other").must())
                .as_deref(),
            Some("abc")
        );
        assert_eq!(dpop.nonce_for(&b), None);

        let mut bad = HeaderMap::new();
        bad.insert(DPOP_NONCE_HEADER, HeaderValue::from_static("has space"));
        assert!(!dpop.record_nonce(&b, &bad));
        assert!(!dpop.record_nonce(&b, &HeaderMap::new()));
    }

    #[test]
    fn nonce_cache_is_bounded() {
        let dpop = Dpop::new(DpopKey::generate().must());
        let mut headers = HeaderMap::new();
        headers.insert(DPOP_NONCE_HEADER, HeaderValue::from_static("n"));
        for i in 0..(MAX_CACHED_NONCES * 3) {
            let url = Url::parse(&format!("https://h{i}.test/")).must();
            dpop.record_nonce(&url, &headers);
        }
        let len = dpop
            .nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        assert!(len <= MAX_CACHED_NONCES);
    }

    #[test]
    fn resource_nonce_challenge_detection() {
        let mut h = HeaderMap::new();
        h.insert(
            reqwest::header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"DPoP error="use_dpop_nonce", error_description="nonce""#),
        );
        assert!(!is_resource_nonce_challenge(&h), "nonce header required");
        h.insert(DPOP_NONCE_HEADER, HeaderValue::from_static("n"));
        assert!(is_resource_nonce_challenge(&h));
        h.insert(
            reqwest::header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"DPoP error="invalid_token""#),
        );
        assert!(!is_resource_nonce_challenge(&h));
    }

    #[test]
    fn proof_header_uses_cached_nonce_and_is_sensitive() {
        let dpop = Dpop::new(DpopKey::generate().must());
        let url = Url::parse("https://a.test/services/data?x=1").must();
        let mut headers = HeaderMap::new();
        headers.insert(DPOP_NONCE_HEADER, HeaderValue::from_static("srv-nonce"));
        dpop.record_nonce(&url, &headers);
        let value = dpop.proof_header(&Method::PATCH, &url, Some("tok")).must();
        assert!(value.is_sensitive());
        let claims = decode_part(value.to_str().must().split('.').nth(1).must());
        assert_eq!(claims["nonce"], "srv-nonce");
        assert_eq!(claims["htm"], "PATCH");
        assert_eq!(claims["htu"], "https://a.test/services/data");
    }

    proptest::proptest! {
        #[test]
        fn prop_valid_nonce_matches_nqchar(s in "\\PC{0,40}") {
            let expected = !s.is_empty()
                && s.bytes().all(|b| b == 0x21 || (0x23..=0x5B).contains(&b) || (0x5D..=0x7E).contains(&b));
            proptest::prop_assert_eq!(is_valid_nonce(&s), expected);
        }

        #[test]
        fn prop_htu_never_has_query_or_fragment(path in "[a-z0-9/]{0,30}", q in "[a-z0-9=&]{0,20}", frag in "[a-z]{0,10}") {
            let url = Url::parse(&format!("https://h.test/{path}?{q}#{frag}")).must();
            let h = htu(&url);
            proptest::prop_assert!(!h.contains('?') && !h.contains('#'));
            proptest::prop_assert!(h.starts_with("https://h.test/"));
        }
    }
}

#[cfg(all(test, feature = "mock", feature = "rest"))]
mod flow_tests;
