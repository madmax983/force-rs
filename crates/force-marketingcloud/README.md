# force-marketingcloud

REST client for Salesforce **Marketing Cloud Engagement** (formerly ExactTarget).

It does not depend on `force`, because Marketing Cloud auth is different: a per-tenant
auth subdomain, Installed Package JSON client credentials, ~20-minute tokens with **no
refresh token**, and business-unit (MID) tenancy. See
[ADR-034](../../docs/adr/034-marketing-cloud-engagement-crate.md).

## Scope

- **Auth** — Installed-Package client credentials, with a token cache per business
  unit that refreshes early and only once at a time.
- **Transactional Messaging** — single-recipient email and SMS sends, plus status.
- **Content Builder Assets** — create / get / update / delete / list.
- **Contacts** — create, delete by contact key.
- **Data Extensions** — sync rowset upsert, async row insert, and row queries.
- **Journeys (Interaction)** — list journeys and fire entry events.
- **Raw calls** — `raw_get` / `raw_post` / `raw_request` for any other endpoint,
  relative to the token's `rest_instance_url`.

- **SOAP** (feature `soap`) — untyped retrieve (filters, paging), create, update,
  upsert, delete, perform and describe over `Service.asmx`, plus `raw` for any other
  call. See [ADR-048](../../docs/adr/048-marketing-cloud-soap.md).

## Quick start

```rust,no_run
use force_marketingcloud::{MarketingCloudClient, Recipient, SendEmailRequest};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let client = MarketingCloudClient::builder()
        .tenant_subdomain("mc9xxxxxxxxxxxxxxxx")
        .client_credentials("client-id", "client-secret")
        .account_id("1234567") // optional default business unit (MID)
        .build()?;

    let request = SendEmailRequest::new(
        "transactional_welcome",
        Recipient::new("contact-001", "jane@example.com"),
    );
    let response = client
        .transactional()
        .send_email("MSG-KEY-123", &request)
        .await?;
    println!("request id: {:?}", response.request_id);

    // Target a different business unit for a single call:
    let journeys = client.journeys().for_business_unit("7654321").list().await?;
    println!("{} journeys", journeys.items.len());

    Ok(())
}
```

## SOAP

```rust
use force_marketingcloud::{Filter, MarketingCloudClient, RetrieveRequest, SoapObject};

async fn sync(client: &MarketingCloudClient) -> force_marketingcloud::Result<()> {
    // Every row of a data extension where Points > 5 (follows ContinueRequest).
    let request = RetrieveRequest::data_extension("Members", ["Email", "Points"])
        .filter(Filter::simple("Points", force_marketingcloud::SimpleOperator::GreaterThan, ["5"]));
    for row in client.soap().retrieve_all(&request).await? {
        println!("{:?}", row.properties());
    }

    // Upsert a row; a failed row is Ok with an Error status.
    let saved = client
        .soap()
        .upsert(&[SoapObject::data_extension_row("Members", [("Email", "a@example.com"), ("Points", "7")])])
        .await?;
    assert!(saved.all_ok());
    Ok(())
}
```

Enable it with `force-marketingcloud = { version = "0.6", features = ["soap"] }`.

## License

MIT OR Apache-2.0
