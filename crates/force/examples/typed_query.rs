//! Query with `#[derive(SObject)]` and `soql!`.
//!
//! ```bash
//! SF_CLIENT_ID=xxx SF_CLIENT_SECRET=yyy SF_MY_DOMAIN_URL=https://your-org.my.salesforce.com \
//!     cargo run --example typed_query --features macros
//! ```

use anyhow::Context;
use force::api::RestOperation;
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;
use force::types::QueryResult;
use force::{SObject, soql};
use serde::Deserialize;

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct User {
    name: String,
}

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Contact {
    last_name: String,
}

#[derive(Debug, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: String,
    name: String,
    annual_revenue: Option<f64>,
    #[force(parent)]
    owner: Option<User>,
    #[force(children)]
    contacts: Option<QueryResult<Contact>>,
}

fn required_env(name: &str) -> anyhow::Result<String> {
    std::env::var(name).with_context(|| format!("{name} environment variable not set"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let auth = ClientCredentials::new_my_domain(
        required_env("SF_CLIENT_ID")?,
        required_env("SF_CLIENT_SECRET")?,
        required_env("SF_MY_DOMAIN_URL")?,
    );
    let client = ForceClientBuilder::new().authenticate(auth).build().await?;

    // The field list comes from the struct; the values are escaped.
    let min_revenue = 1_000_000;
    let industries = ["Energy", "Technology"];
    let query = Account::select()
        .where_soql(soql!(
            "AnnualRevenue > {min_revenue} OR Industry IN {industries}"
        )?)
        .select_children("Contacts", Contact::select().order_by("LastName").limit(3))
        .order_by("Name")
        .limit(10)
        .build();
    println!("{query}\n");

    for account in client.rest().query::<Account>(&query).await?.records {
        println!(
            "{} {}: revenue {:?}, owner {}, contacts {:?}",
            account.id,
            account.name,
            account.annual_revenue,
            account.owner.map_or_else(|| "(none)".into(), |o| o.name),
            account
                .contacts
                .into_iter()
                .flat_map(|contacts| contacts.records)
                .map(|contact| contact.last_name)
                .collect::<Vec<_>>()
        );
    }

    // `soql!` also writes a whole query, for example an aggregate.
    let days = 30;
    let recent = client
        .rest()
        .query::<serde_json::Value>(&soql!(
            "SELECT COUNT(Id) total FROM Account WHERE CreatedDate = LAST_N_DAYS:{days}"
        )?)
        .await?;
    println!("\nCreated in the last {days} days: {:?}", recent.records);

    Ok(())
}
