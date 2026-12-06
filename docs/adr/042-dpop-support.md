# ADR-042: DPoP (RFC 9449) Proof-of-Possession Support

**Date:** 2026-12-06
**Status:** Accepted
**Feature flag:** `dpop`
**Supersedes:** decision 7 of [ADR-035](035-winter-27-v68-adoption.md) (DPoP fails fast) for clients that configure a key

## Context

Winter '27 lets an External Client App or connected app **Require DPoP**
([Salesforce DPoP guide](https://help.salesforce.com/s/articleView?id=xcloud.remoteaccess_dpop_guide.htm&type=5)).
Salesforce then binds access and refresh tokens to a client key and returns
`token_type: "DPoP"`. From 2027-03-30, new installs of apps without a
proof-of-possession control (IP allowlist or DPoP) are blocked.

v0.6.0 only refused DPoP-bound tokens (ADR-035), so DPoP apps could not use force-rs.

Salesforce specifics, from the guide:

- Proofs are JWS with `typ: dpop+jwt` and the public `jwk` in the header; the
  example uses ES256 on P-256.
- Claims: `jti`, `htm`, `htu`, `iat`, plus `ath` (SHA-256 of the token) on API
  calls and `nonce` once the server issued one.
- The token endpoint answers the first request with HTTP 400
  `use_dpop_nonce` and a `DPoP-Nonce` header. Nonces last 24 hours.
- API calls use `Authorization: DPoP <token>` plus a `DPoP` header.
- Authorization code flows send `dpop_jkt` (the key thumbprint) to `/authorize`.

## Decision

1. **Feature `dpop`, in `full`.** Deps: `p256` (ECDSA, PKCS#8 PEM), `sha2`,
   `getrandom`, `zeroize`. ES256 only; RSA DPoP keys are not supported.
2. **Types.** `DpopKey` (generate, PKCS#8 PEM import/export, RFC 7638
   thumbprint, `proof`) and `Dpop` (shared key plus a per-origin nonce cache,
   capped at 64 origins). Debug output shows only the thumbprint.
3. **Opt-in per authenticator.** `with_dpop(Dpop)` on `ClientCredentials`,
   `JwtBearerFlow`, `SamlBearerFlow` and `AuthorizationCode`; `AuthorizeUrlBuilder::dpop_jkt`.
   Username-password is excluded (Salesforce does not support DPoP for it).
   All token requests go through one helper (`auth::request_token`), which adds
   the proof and retries once on a `use_dpop_nonce` 400 that carries a nonce.
4. **The signer travels with the token.** A token whose `token_type` is DPoP
   gets the authenticator's `Dpop` attached. A Bearer token does not, so an app
   that does not require DPoP sends no proofs.
5. **Proof per attempt.** `HttpExecutor` signs inside the retry loop, so every
   attempt (503 retry, post-refresh retry) has a new `jti`. `htu` drops query
   and fragment (RFC 9449 section 4.2). A 401 with
   `WWW-Authenticate: ... use_dpop_nonce` and a `DPoP-Nonce` is retried once
   with the nonce, before the usual refresh-and-retry. Every `DPoP-Nonce`
   response header updates the cache.
6. **Raw-token consumers refuse bound tokens.** SOAP and Metadata (`SessionHeader`), the
   Data Cloud token exchange and `force-pubsub` (gRPC metadata, userinfo)
   cannot attach a proof. They call `AccessToken::bearer_secret`, which returns
   `UnsupportedTokenType` for a DPoP-bound token, so the token is never sent
   and never revoked. The token manager still refuses a bound token that has
   no signer.

## Consequences

- Apps with Require DPoP work for REST, Tooling, Bulk, Composite, UI, GraphQL,
  Apex REST, Analytics and the other executor-based surfaces.
- `AuthenticationError` gains a cfg-gated `Dpop` variant.
- Keys generated per process are lost on restart. A flow with stored refresh
  tokens must persist the key (`to_pkcs8_pem`) or start over.
- Not built: RSA keys, a DPoP path for SOAP, Metadata, Data Cloud and Pub/Sub (unclear
  whether Salesforce accepts proofs there), and persisting nonces.

## Related

- [ADR-002](002-authentication-strategy.md): authenticator trait.
- [ADR-027](027-authorization-code-pkce-auth.md): authorization code + PKCE.
- [ADR-035](035-winter-27-v68-adoption.md): Winter '27 adoption and the DPoP guard.
