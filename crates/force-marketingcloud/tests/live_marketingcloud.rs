#![allow(missing_docs)]
//! Marketing Cloud Engagement live-contract smoke.
//!
//! Read-only: gated on the `MC_*` env vars. Builds an Installed-Package
//! server-to-server client and performs the simplest read call (list Content
//! Builder assets). `#[ignore]` keeps the default `cargo test` hermetic; the
//! test skips cleanly (printing the required vars) when credentials are absent.
//!
//! Required: `MC_TENANT_SUBDOMAIN`, `MC_CLIENT_ID`, `MC_CLIENT_SECRET`.
//! Optional: `MC_ACCOUNT_ID` (MID), `MC_SCOPE`, `MC_AUTH_URL`.
//! `MC_AUTOMATION_KEY` and `MC_PACKAGING=1` turn on the Spring '27 checks.

use force_marketingcloud::MarketingCloudClient;

fn env_string(key: &str) -> Option<String> {
    std::env::var(key).ok().and_then(|v| {
        let v = v.trim().to_string();
        if v.is_empty() { None } else { Some(v) }
    })
}

/// Builds a client from the `MC_*` env vars, or `None` (with a SKIP line) when absent.
fn live_client(test: &str) -> anyhow::Result<Option<MarketingCloudClient>> {
    let (Some(subdomain), Some(client_id), Some(client_secret)) = (
        env_string("MC_TENANT_SUBDOMAIN"),
        env_string("MC_CLIENT_ID"),
        env_string("MC_CLIENT_SECRET"),
    ) else {
        eprintln!(
            "SKIP {test}: Marketing Cloud creds absent (set MC_TENANT_SUBDOMAIN, MC_CLIENT_ID, MC_CLIENT_SECRET)"
        );
        return Ok(None);
    };

    let mut builder = MarketingCloudClient::builder()
        .tenant_subdomain(subdomain)
        .client_credentials(client_id, client_secret);

    if let Some(account_id) = env_string("MC_ACCOUNT_ID") {
        builder = builder.account_id(account_id);
    }
    if let Some(scope) = env_string("MC_SCOPE") {
        builder = builder.scope(scope);
    }
    if let Some(auth_url) = env_string("MC_AUTH_URL") {
        builder = builder.auth_url(auth_url);
    }

    Ok(Some(builder.build()?))
}

#[tokio::test]
#[ignore = "requires live Marketing Cloud Engagement credentials"]
async fn live_mc_assets_list() -> anyhow::Result<()> {
    let Some(client) = live_client("live_mc_assets_list")? else {
        return Ok(());
    };
    let _ = client.assets().list().await?;
    Ok(())
}

/// Reads the automation named by `MC_AUTOMATION_KEY`. Checks the by-key route.
#[tokio::test]
#[ignore = "requires live Marketing Cloud Engagement credentials"]
async fn live_mc_automation_by_key() -> anyhow::Result<()> {
    let Some(key) = env_string("MC_AUTOMATION_KEY") else {
        eprintln!("SKIP live_mc_automation_by_key: set MC_AUTOMATION_KEY");
        return Ok(());
    };
    let Some(client) = live_client("live_mc_automation_by_key")? else {
        return Ok(());
    };
    let target = force_marketingcloud::AutomationRef::key(&key);
    let automation = client.automations().get(&target).await?;
    anyhow::ensure!(
        automation.key.as_deref() == Some(key.as_str()),
        "the automation should have the requested key"
    );
    Ok(())
}

/// Lists packaging jobs when `MC_PACKAGING` is set. Read-only; prints counts only.
#[tokio::test]
#[ignore = "requires live Marketing Cloud Engagement credentials"]
async fn live_mc_packaging_jobs_list() -> anyhow::Result<()> {
    if env_string("MC_PACKAGING").is_none() {
        eprintln!("SKIP live_mc_packaging_jobs_list: set MC_PACKAGING=1");
        return Ok(());
    }
    let Some(client) = live_client("live_mc_packaging_jobs_list")? else {
        return Ok(());
    };
    let query = force_marketingcloud::PackagingJobQuery::new().page_size(1);
    let page = client.packages().list_jobs(&query).await?;
    eprintln!("listed {} packaging jobs", page.items.len());
    Ok(())
}

/// SOAP: describe `List`, then retrieve its first page. Read-only; prints counts only.
#[cfg(feature = "soap")]
#[tokio::test]
#[ignore = "requires live Marketing Cloud Engagement credentials"]
async fn live_mc_soap_describe_and_retrieve() -> anyhow::Result<()> {
    let Some(client) = live_client("live_mc_soap_describe_and_retrieve")? else {
        return Ok(());
    };
    let definition = client.soap().describe("List").await?;
    anyhow::ensure!(definition.is_retrievable, "List should be retrievable");
    let page = client
        .soap()
        .retrieve(&force_marketingcloud::RetrieveRequest::new(
            "List",
            ["ID", "ListName"],
        ))
        .await?;
    eprintln!("retrieved {} lists", page.results.len());
    Ok(())
}
