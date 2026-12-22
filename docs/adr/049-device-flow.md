# ADR-049: OAuth 2.0 Device Flow

## Status

Accepted (2026-12-08)

> **Update (2026-12-22):** since 2026-11-30 Salesforce
> [accepts this flow](https://help.salesforce.com/s/articleView?id=005461280&type=1) only
> from a local External Client App with no other OAuth flow and an allowed callback URL.
> "Connected App" below means that app. The request format did not change.

## Context

Headless CLIs, SSH sessions and devices without a browser cannot use the
Authorization Code flow: there is no redirect to catch. Salesforce supports the
OAuth 2.0 Device Flow on `/services/oauth2/token`:

1. `response_type=device_code`, `client_id`, optional `scope` returns
   `device_code`, `user_code`, `verification_uri` and `interval` (codes live 10 minutes).
2. The user opens `verification_uri` on any device and enters `user_code`.
3. The app polls with `grant_type=device`, `client_id`, `code=<device_code>`.
   Until approval the endpoint answers `authorization_pending`; polling too fast
   gives `slow_down`; denial gives `access_denied`; an expired or spent code gives
   `invalid_grant` (`expired_token` in RFC 8628).

A `refresh_token` comes back when the Connected App has the `refresh_token` scope.
Salesforce uses its own `grant_type=device`, not RFC 8628's
`urn:ietf:params:oauth:grant-type:device_code`. Issue #1515, salvaged from the
closed Vantage spec PR #1240.

## Decision

1. **Feature `device_flow`, no new dependency.** Included in `full`.
2. **One type, two ways to drive it.** `DeviceFlow` is an `Authenticator`: `authenticate`
   requests codes, calls a prompt callback (`on_prompt`, default one line on stderr),
   and polls. For custom UIs, `start()` returns a `DeviceAuthorization`, `poll()` does
   one request and returns `DevicePoll::{Token, Pending, SlowDown}`, and
   `wait_for_token()` loops. A token from `wait_for_token` is handed to the next
   `authenticate`, so `ForceClientBuilder::authenticate(flow)` does not prompt twice.
3. **Polling rules (RFC 8628 §3.5).** Wait `interval` (default 5 s, capped at 60 s)
   before each poll; `slow_down` adds 5 s. Stop at the code's expiry (`expires_in`
   if sent, else 10 minutes) without another request. `access_denied`, `expired_token`
   and `invalid_grant` end the flow as `AuthenticationError::TokenRequestFailed`
   with a `device flow:` message. Other errors pass through unchanged.
4. **Refresh first.** Every token request (`authenticate` and `refresh`) tries the
   stored refresh token before asking the user. A rejected refresh token is cleared
   and the user is asked again. `refresh_token()` / `set_refresh_token()` persist a
   session across runs, as on `AuthorizationCode`.
5. **No new error variants.** Outcomes the caller handles in a loop are `DevicePoll`
   values; terminal ones reuse `TokenRequestFailed`, keeping `AuthenticationError`
   unchanged. The poll reads the OAuth `error` code from the shared token-request
   error (`"{error}: {description}"`, or the JSON body when the description is missing).
6. **Secrets.** `device_code`, refresh token and optional client secret are
   `SecretString` and redacted from `Debug`. `with_dpop` signs every request,
   like the other flows.

## Consequences

- Positive: CLIs and devices can sign in a real user without a browser on the
  same machine, and stay signed in through the refresh token.
- Negative: `authenticate` can block for up to the code lifetime (10 minutes) while
  the user acts. A process that must not block should drive `start`/`poll` itself.
- No live-contract test: the flow needs a person to approve the code.
