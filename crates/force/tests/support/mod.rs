//! A client for tests that talk to a mock server.

use async_trait::async_trait;
use force::auth::{AccessToken, Authenticator, TokenResponse};
use force::client::{ForceClient, builder};
use force::error::Result;
use wiremock::MockServer;

/// Hands out one token for one instance.
#[derive(Debug, Clone)]
pub struct FixedToken {
    instance_url: String,
}

#[async_trait]
impl Authenticator for FixedToken {
    async fn authenticate(&self) -> Result<AccessToken> {
        Ok(AccessToken::from_response(TokenResponse {
            access_token: secrecy::SecretString::new("token".into()),
            instance_url: self.instance_url.clone(),
            token_type: "Bearer".to_string(),
            issued_at: jiff::Timestamp::now().as_millisecond().to_string(),
            signature: String::new(),
            expires_in: Some(3600),
            refresh_token: None,
        }))
    }

    async fn refresh(&self) -> Result<AccessToken> {
        self.authenticate().await
    }
}

/// A client whose org is `server`.
pub async fn client(server: &MockServer) -> Result<ForceClient<FixedToken>> {
    let instance_url = server.uri();
    builder()
        .authenticate(FixedToken { instance_url })
        .build()
        .await
}
