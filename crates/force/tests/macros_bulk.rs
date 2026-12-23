//! `#[derive(SObject)]` structs read from Bulk API CSV, where a parent field is a
//! dotted column (`Owner.Name`).

#![cfg(all(feature = "macros", feature = "bulk"))]

use std::collections::HashMap;

use force::SObject;
use force::api::bulk::{deserialize_from_csv, process_csv_batches};
use serde::Deserialize;

#[derive(Debug, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct User {
    name: String,
    age: Option<u32>,
    #[force(parent)]
    manager: Option<Manager>,
}

#[derive(Debug, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
#[force(object = "User")]
struct Manager {
    email: String,
}

#[derive(Debug, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Account {
    id: String,
    amount: Option<f64>,
    #[force(parent)]
    owner: Option<User>,
}

const CSV: &str = "\
Id,Amount,Owner.Name,Owner.Age,Owner.Manager.Email
001,1.5,Jo,41,m@example.com
002,,Sam,,
003,2,,,
";

fn accounts() -> Vec<Account> {
    vec![
        Account {
            id: "001".into(),
            amount: Some(1.5),
            owner: Some(User {
                name: "Jo".into(),
                age: Some(41),
                manager: Some(Manager {
                    email: "m@example.com".into(),
                }),
            }),
        },
        Account {
            id: "002".into(),
            amount: None,
            owner: Some(User {
                name: "Sam".into(),
                age: None,
                manager: None,
            }),
        },
        Account {
            id: "003".into(),
            amount: Some(2.0),
            owner: None,
        },
    ]
}

#[test]
fn parents_are_read_from_dotted_columns() -> anyhow::Result<()> {
    assert_eq!(
        Account::fields().join(","),
        CSV.lines().next().unwrap_or_default()
    );
    assert_eq!(
        deserialize_from_csv::<Account, _>(CSV.as_bytes())?,
        accounts()
    );

    let mut batches = Vec::new();
    process_csv_batches(CSV.as_bytes(), 2, |batch: Vec<Account>| {
        batches.push(batch);
        Ok(())
    })?;
    assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(
        batches.into_iter().flatten().collect::<Vec<_>>(),
        accounts()
    );
    Ok(())
}

proptest::proptest! {
    /// Text in a parent column reads back unchanged, whatever it looks like.
    #[test]
    fn parent_text_is_kept(name in "[ -~\n]{1,12}", email in "[a-z0-9.,\"]{1,12}") {
        let quote = |text: &str| format!("\"{}\"", text.replace('"', "\"\""));
        let csv = format!(
            "Id,Owner.Name,Owner.Manager.Email\n1,{},{}\n",
            quote(&name),
            quote(&email)
        );
        let rows: Vec<Account> = deserialize_from_csv(csv.as_bytes())?;
        let owner = rows.into_iter().next().and_then(|row| row.owner);
        proptest::prop_assert_eq!(owner, Some(User {
            name,
            age: None,
            manager: Some(Manager { email }),
        }));
    }
}

#[test]
fn a_required_parent_is_read_even_when_its_columns_are_empty() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Row {
        owner: Owner,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Owner {
        name: String,
    }
    let rows: Vec<Row> = deserialize_from_csv(&b"Id,Owner.Name\n1,Jo\n2,\n"[..])?;
    assert_eq!(rows[0].owner.name, "Jo");
    assert_eq!(rows[1].owner.name, "");
    Ok(())
}

#[test]
fn a_bad_parent_value_is_an_error_that_names_the_column() {
    let csv = "Id,Amount,Owner.Name,Owner.Age\n001,,Jo,41\n002,,Jo,old\n";
    let error = match deserialize_from_csv::<Account, _>(csv.as_bytes()) {
        Ok(rows) => panic!("expected an error, got {rows:?}"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("Owner.Age") && error.contains("line 3"),
        "{error}"
    );
}

#[test]
fn dotted_columns_still_read_into_flat_types() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Flat {
        #[serde(rename = "Id")]
        id: String,
        #[serde(rename = "Owner.Name")]
        owner_name: Option<String>,
    }
    let csv = "Id,Owner.Name\n001,Jo\n";
    let flat: Vec<Flat> = deserialize_from_csv(csv.as_bytes())?;
    assert_eq!(
        (flat[0].id.as_str(), flat[0].owner_name.as_deref()),
        ("001", Some("Jo"))
    );

    let map: Vec<HashMap<String, String>> = deserialize_from_csv(csv.as_bytes())?;
    assert_eq!(map[0].len(), 2);
    assert_eq!(map[0]["Owner.Name"], "Jo");

    let tuple: Vec<(String, String)> = deserialize_from_csv(csv.as_bytes())?;
    assert_eq!(tuple, [("001".to_string(), "Jo".to_string())]);
    Ok(())
}

#[test]
fn one_struct_can_read_a_column_flat_and_nested() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Both {
        #[serde(rename = "Owner.Name")]
        owner_name: String,
        #[serde(rename = "Owner")]
        owner: HashMap<String, String>,
    }
    let rows: Vec<Both> =
        deserialize_from_csv(&b"Owner.Name,Owner.Manager.Email\nJo,m@example.com\n"[..])?;
    assert_eq!(rows[0].owner_name, "Jo");
    assert_eq!(rows[0].owner["Name"], "Jo");
    assert_eq!(rows[0].owner["Manager.Email"], "m@example.com");
    Ok(())
}

#[test]
fn flattened_structs_keep_their_parents() -> anyhow::Result<()> {
    #[derive(Deserialize, SObject)]
    #[serde(rename_all = "PascalCase")]
    struct Outer {
        id: String,
        #[serde(flatten)]
        inner: Inner,
        #[force(parent)]
        parent: Option<Manager>,
    }
    #[derive(Deserialize, SObject)]
    #[serde(rename_all = "PascalCase")]
    struct Inner {
        #[force(parent)]
        owner: Option<User>,
    }
    let csv = "Id,Owner.Name,Owner.Age,Owner.Manager.Email,Parent.Email\n\
               a,Jo,41,,p@example.com\nb,,,,\n";
    let rows: Vec<Outer> = deserialize_from_csv(csv.as_bytes())?;
    assert_eq!(rows[0].id, "a");
    assert_eq!(
        rows[0].inner.owner,
        Some(User {
            name: "Jo".into(),
            age: Some(41),
            manager: None
        })
    );
    assert_eq!(
        rows[0].parent.as_ref().map(|p| p.email.as_str()),
        Some("p@example.com")
    );
    assert!(rows[1].inner.owner.is_none() && rows[1].parent.is_none());
    Ok(())
}
