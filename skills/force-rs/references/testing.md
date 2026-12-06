# Testing code that uses force-rs

Stub Salesforce with `wiremock` (dev-dependency). Return the mock server URI as
`instance_url` from the token stub. The client then sends every API call to the
mock.

```toml
[dev-dependencies]
wiremock = "0.6"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use force::api::RestOperation;
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;
use serde_json::json;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn counts_accounts() -> anyhow::Result<()> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/oauth2/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "tok",
            "instance_url": server.uri(),
            "token_type": "Bearer",
            "issued_at": "1",
            "signature": "s"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("/services/data/v[0-9.]+/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "totalSize": 1,
            "done": true,
            "records": [{ "attributes": { "type": "Account" }, "Id": "001000000000001AAA" }]
        })))
        .mount(&server)
        .await;

    let auth = ClientCredentials::new("id", "secret", format!("{}/services/oauth2/token", server.uri()));
    let client = ForceClientBuilder::new().authenticate(auth).build().await?;

    let page = client.rest().query::<serde_json::Value>("SELECT Id FROM Account").await?;
    assert_eq!(page.total_size, 1);
    Ok(())
}
```

- Handlers on other hosts (`models`, `agents`, `account_engagement`) take
  `.with_host(server.uri())`.
- Error tests: return the Salesforce error body, for example
  `[{"errorCode":"MALFORMED_QUERY","message":"..."}]` with status 400, and match on
  `ForceError`.
- Live org tests: gate them on env vars and skip when the vars are not set. See
  `docs/guide/04-live-contract-testing.md` in the repo.
