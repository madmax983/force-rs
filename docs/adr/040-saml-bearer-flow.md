# ADR-040: SAML Bearer Assertion Flow

## Status

Accepted (2026-12-06)

## Context

Enterprises that standardize on SAML federation often forbid client secrets
and long-lived refresh tokens in integrations. Salesforce supports the OAuth 2.0
SAML Bearer Assertion flow ([RFC 7522](https://www.rfc-editor.org/rfc/rfc7522)):
`POST /services/oauth2/token` with
`grant_type=urn:ietf:params:oauth:grant-type:saml2-bearer` and
`assertion=<base64url SAML 2.0 assertion, no padding>`. Salesforce never issues
a refresh token in this flow. It was the last standard OAuth flow `force` lacked
(former vantage spec `saml-bearer-flow.md`, now removed).

## Decision

1. **Feature `saml_bearer`, no new dependency.** `base64` is already a dependency.
   Included in `full`.
2. **The caller signs.** Building and signing assertions (XML-DSig, canonicalization,
   certificates) is out of scope: it belongs to the IdP. `force` only exchanges.
3. **A provider, not a value.** `SamlAssertionProvider::assertion()` is called on
   every token request, so `refresh()` (called by the `TokenManager` on expiry or
   401) exchanges a *fresh* assertion. Assertions are short-lived and usually
   single-use, so a stored value would fail on the first refresh. `from_fn`
   wraps an async closure. `with_assertion` exists for one-shot scripts, and its
   docs say it cannot refresh.
4. **`SamlAssertion` newtype** holds the base64url form. `xml()` encodes.
   `encoded()` validates and normalizes standard base64 and padding. `Debug` is
   redacted. Assertions over 1 MiB are refused before any request.
5. **Errors.** Salesforce rejections go through the shared `handle_oauth_error`
   with the context `SAML bearer assertion rejected`, giving
   `AuthenticationError::TokenRequestFailed` and the existing `invalid_grant`
   fix hint. Provider failures are also `TokenRequestFailed`, with their source
   message. Invalid encodings are `InvalidCredentials`.

## Consequences

- Positive: SAML-mandated orgs can use `force` without secrets in the app.
- Negative: callers must bring their own signer. No live-contract test, since
  it needs an IdP certificate registered on a Connected App.
