//! Preview schema utility: Struct Generator
//! Requires the `schema` feature: `force = { version = "0.3", features = ["schema"] }`

#![allow(clippy::too_many_lines)]

use force::api::RestOperation;
use force::auth::ClientCredentials;
use force::client::ForceClientBuilder;
use std::env;

#[cfg(feature = "schema")]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use force::schema::generate_rust_struct;

    let client_id =
        env::var("SALESFORCE_CLIENT_ID").unwrap_or_else(|_| "your-client-id".to_string());
    let client_secret =
        env::var("SALESFORCE_CLIENT_SECRET").unwrap_or_else(|_| "your-client-secret".to_string());
    let my_domain_url = env::var("SALESFORCE_MY_DOMAIN_URL")
        .unwrap_or_else(|_| "https://your-org.my.salesforce.com".to_string());
    let sobject_name = env::args().nth(1).unwrap_or_else(|| "Account".to_string());

    println!("Authenticating with Salesforce...");

    // Authenticate with OAuth 2.0 client credentials
    let auth = ClientCredentials::new_my_domain(&client_id, &client_secret, &my_domain_url);

    // We expect this to fail gracefully if the credentials are dummy, but in a real org
    // this will retrieve the describe and generate real code.
    let client = match ForceClientBuilder::new().authenticate(auth).build().await {
        Ok(c) => {
            // Test the connection
            if let Err(e) = c.rest().describe(&sobject_name).await {
                println!(
                    "Failed to retrieve describe metadata: {e}. Are your credentials correct?"
                );
                // CI's live run sets this so the offline fallback can't pass for a live success.
                if env::var_os("FORCE_EXAMPLES_STRICT").is_some() {
                    return Err(e.into());
                }
                return fallback_demonstration();
            }
            c
        }
        Err(e) => {
            println!(
                "Failed to authenticate: {e}. Please set SALESFORCE_CLIENT_ID, SALESFORCE_CLIENT_SECRET, and SALESFORCE_MY_DOMAIN_URL to valid credentials."
            );
            if env::var_os("FORCE_EXAMPLES_STRICT").is_some() {
                return Err(e.into());
            }
            return fallback_demonstration();
        }
    };

    println!("Retrieving describe metadata for {sobject_name}...");
    let describe = client.rest().describe(&sobject_name).await?;

    println!("\n==========================================");
    println!("GENERATED RUST CODE FOR {}", sobject_name.to_uppercase());
    println!("==========================================\n");

    let generated_code = generate_rust_struct(&describe);
    println!("{generated_code}");

    Ok(())
}

#[cfg(feature = "schema")]
fn fallback_demonstration() -> anyhow::Result<()> {
    use force::schema::generate_rust_struct;
    use force::types::SObjectDescribe;

    println!("\nFallback demonstration mode:\n");

    // Generate some dummy struct to show functionality
    let json = r#"{
        "activateable": false,
        "createable": true,
        "custom": false,
        "customSetting": false,
        "deletable": true,
        "deprecatedAndHidden": false,
        "feedEnabled": true,
        "hasSubtypes": false,
        "isSubtype": false,
        "keyPrefix": "003",
        "label": "Contact Object",
        "labelPlural": "Contacts",
        "layoutable": true,
        "mergeable": true,
        "mruEnabled": true,
        "name": "Contact",
        "queryable": true,
        "replicateable": true,
        "retrieveable": true,
        "searchable": true,
        "triggerable": true,
        "undeletable": true,
        "updateable": true,
        "urls": {
            "sobject": "/services/data/v68.0/sobjects/Contact"
        },
        "fields": [
            {
                "aggregatable": true,
                "autoNumber": false,
                "byteLength": 18,
                "calculated": false,
                "cascadeDelete": false,
                "caseSensitive": false,
                "createable": false,
                "custom": false,
                "defaultedOnCreate": true,
                "dependentPicklist": false,
                "deprecatedAndHidden": false,
                "digits": 0,
                "displayLocationInDecimal": false,
                "encrypted": false,
                "externalId": false,
                "filterable": true,
                "groupable": true,
                "highScaleNumber": false,
                "htmlFormatted": false,
                "idLookup": true,
                "label": "Contact ID",
                "length": 18,
                "name": "Id",
                "nameField": false,
                "namePointing": false,
                "nillable": false,
                "permissionable": false,
                "polymorphicForeignKey": false,
                "precision": 0,
                "queryByDistance": false,
                "referenceTo": [],
                "restrictedDelete": false,
                "restrictedPicklist": false,
                "scale": 0,
                "soapType": "tns:ID",
                "sortable": true,
                "type": "id",
                "unique": false,
                "updateable": false,
                "writeRequiresMasterRead": false
            },
            {
                "aggregatable": true,
                "autoNumber": false,
                "byteLength": 255,
                "calculated": false,
                "cascadeDelete": false,
                "caseSensitive": false,
                "createable": true,
                "custom": false,
                "defaultedOnCreate": true,
                "dependentPicklist": false,
                "deprecatedAndHidden": false,
                "digits": 0,
                "displayLocationInDecimal": false,
                "encrypted": false,
                "externalId": false,
                "filterable": true,
                "groupable": true,
                "highScaleNumber": false,
                "htmlFormatted": false,
                "idLookup": false,
                "label": "First Name",
                "length": 255,
                "name": "FirstName",
                "nameField": true,
                "namePointing": false,
                "nillable": true,
                "permissionable": false,
                "polymorphicForeignKey": false,
                "precision": 0,
                "queryByDistance": false,
                "referenceTo": [],
                "restrictedDelete": false,
                "restrictedPicklist": false,
                "scale": 0,
                "soapType": "xsd:string",
                "sortable": true,
                "type": "string",
                "unique": false,
                "updateable": true,
                "writeRequiresMasterRead": false
            }
        ],
        "childRelationships": [],
        "recordTypeInfos": []
    }"#;

    let describe: SObjectDescribe = serde_json::from_str(json)?;
    println!("{}", generate_rust_struct(&describe));
    Ok(())
}

#[cfg(not(feature = "schema"))]
fn main() {
    println!("This example requires the 'schema' feature. Run with:");
    println!("cargo run --example generate_struct --features schema");
}
