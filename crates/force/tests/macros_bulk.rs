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

/// serde buffers a flattened parent, so the reader has to find out that it is required.
#[test]
fn a_required_parent_in_a_flattened_struct_is_read_even_when_empty() -> anyhow::Result<()> {
    #[derive(Debug, PartialEq, Deserialize)]
    struct Row {
        #[serde(flatten)]
        links: Links,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Links {
        parent: Option<Manager>,
        owner: Owner,
        backup: Owner,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Owner {
        name: String,
        age: Option<u32>,
        manager: Manager,
    }
    let csv = "Id,Parent.Email,Owner.Name,Owner.Age,Owner.Manager.Email,\
               Backup.Name,Backup.Age,Backup.Manager.Email\n\
               1,,,,,,,\n2,,,,,Jo,41,m@example.com\n";
    let owner = |name: &str, age, email: &str| Owner {
        name: name.into(),
        age,
        manager: Manager {
            email: email.into(),
        },
    };
    let row = |backup| Links {
        parent: None,
        owner: owner("", None, ""),
        backup,
    };
    let expected = [
        row(owner("", None, "")),
        row(owner("Jo", Some(41), "m@example.com")),
    ];
    let flattened: Vec<Row> = deserialize_from_csv(csv.as_bytes())?;
    let flattened: Vec<_> = flattened.into_iter().map(|row| row.links).collect();
    assert_eq!(flattened, expected);
    assert_eq!(
        deserialize_from_csv::<Links, _>(csv.as_bytes())?,
        expected,
        "without the flatten"
    );
    Ok(())
}

/// An empty parent that cannot be read, but has a default, still gets it.
#[test]
fn an_empty_flattened_parent_can_fall_back_to_its_default() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(flatten)]
        links: Links,
        #[serde(flatten)]
        rest: HashMap<String, serde_json::Value>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Links {
        parent: Manager,
        #[serde(default)]
        owner: Owner,
    }
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Owner {
        name: String,
        age: u32,
    }
    let csv = "Parent.Email,Owner.Name,Owner.Age\n,,\n";
    let rows: Vec<Row> = deserialize_from_csv(csv.as_bytes())?;
    assert_eq!(rows[0].links.parent.email, "");
    assert_eq!(
        (rows[0].links.owner.name.as_str(), rows[0].links.owner.age),
        ("", 0)
    );
    assert_eq!(rows[0].rest["Owner.Name"], serde_json::Value::Null);
    Ok(())
}

/// The error is about the bad value, not about the empty parent that read fine.
#[test]
fn an_error_next_to_an_empty_flattened_parent_names_the_bad_value() {
    #[derive(Debug, Deserialize)]
    struct Row {
        #[serde(flatten)]
        _links: Links,
    }
    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Links {
        #[serde(rename = "Owner")]
        _owner: Manager,
        #[serde(rename = "Parent")]
        _parent: Number,
    }
    #[derive(Debug, Deserialize)]
    struct Number {
        #[serde(rename = "Age")]
        _age: u32,
    }
    for (age, expected) in [("old", "\"old\""), ("", "expected u32")] {
        let csv = format!("Owner.Email,Parent.Age\n,{age}\n");
        let error = match deserialize_from_csv::<Row, _>(csv.as_bytes()) {
            Ok(rows) => panic!("expected an error, got {rows:?}"),
            Err(error) => error.to_string(),
        };
        assert!(
            error.contains("line 2") && error.contains(expected),
            "{error}"
        );
    }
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

#[derive(Debug, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Flattened {
    id: String,
    #[serde(flatten)]
    details: Details,
}

#[derive(Debug, PartialEq, Deserialize, SObject)]
#[serde(rename_all = "PascalCase")]
struct Details {
    city: String,
    floor: Option<u32>,
    #[force(parent)]
    owner: Option<User>,
}

/// serde buffers flattened fields before it knows their types. Text that looks like
/// a number, a bool or nothing must still reach a `String`.
#[test]
fn flattened_text_is_not_turned_into_numbers() -> anyhow::Result<()> {
    for text in [
        "41",
        "0041",
        "-7",
        "1.50",
        "true",
        "inf",
        "NaN",
        "18446744073709551616",
        "Jo",
    ] {
        let csv = format!(
            "Id,City,Floor,Owner.Name,Owner.Age,Owner.Manager.Email\n\
             {text},{text},41,{text},41,{text}\n{text},{text},,{text},,\n"
        );
        let rows: Vec<Flattened> = deserialize_from_csv(csv.as_bytes())?;
        let row = |number, manager| Flattened {
            id: text.into(),
            details: Details {
                city: text.into(),
                floor: number,
                owner: Some(User {
                    name: text.into(),
                    age: number,
                    manager,
                }),
            },
        };
        let manager = Manager { email: text.into() };
        assert_eq!(
            rows,
            [row(Some(41), Some(manager)), row(None, None)],
            "{text}"
        );
    }
    // Empty text in a required field.
    let rows: Vec<Flattened> = deserialize_from_csv(&b"Id,City,Owner.Name\n1,,\n"[..])?;
    assert_eq!(
        (rows[0].details.city.as_str(), &rows[0].details.owner),
        ("", &None)
    );
    Ok(())
}

/// Correcting one column must not change another with the same value.
#[test]
fn a_corrected_guess_leaves_other_columns_alone() -> anyhow::Result<()> {
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Row {
        #[serde(flatten)]
        second: Second,
        #[serde(flatten)]
        first: First,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct First {
        a: Option<String>,
        b: serde_json::Value,
        c: String,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Second {
        d: Option<String>,
        e: String,
        f: Option<u8>,
        owner: Option<HashMap<String, Option<String>>>,
    }
    let csv = "A,B,C,D,E,F,Owner.X,Owner.Y\n,,,,,,,Jo\n7,7,7,7,7,7,7,\n";
    let rows: Vec<Row> = deserialize_from_csv(csv.as_bytes())?;
    let row = |text: Option<&str>, value, f, x: Option<&str>, y: Option<&str>| Row {
        first: First {
            a: text.map(Into::into),
            b: value,
            c: text.unwrap_or_default().into(),
        },
        second: Second {
            d: text.map(Into::into),
            e: text.unwrap_or_default().into(),
            f,
            owner: Some(HashMap::from([
                ("X".into(), x.map(Into::into)),
                ("Y".into(), y.map(Into::into)),
            ])),
        },
    };
    assert_eq!(
        rows,
        [
            row(None, serde_json::Value::Null, None, None, Some("Jo")),
            row(Some("7"), serde_json::json!(7), Some(7), Some("7"), None),
        ]
    );
    Ok(())
}

#[test]
fn a_bad_flattened_value_is_still_an_error() {
    let csv = "Id,City,Floor,Owner.Name,Owner.Age\n1,Oslo,2,Jo,old\n";
    let error = match deserialize_from_csv::<Flattened, _>(csv.as_bytes()) {
        Ok(rows) => panic!("expected an error, got {rows:?}"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains("line 2") && error.contains("\"old\""),
        "{error}"
    );
}

/// A flattened map of text has no place for a nested parent, so it gets the columns.
#[test]
fn a_flattened_map_of_text_keeps_dotted_columns() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "Id")]
        id: String,
        #[serde(flatten)]
        rest: HashMap<String, String>,
    }
    let csv = "Id,Zip,Owner.Name,Parent.Name\n1,0041,Jo,\n";
    let rows: Vec<Row> = deserialize_from_csv(csv.as_bytes())?;
    let mut rest: Vec<_> = rows[0].rest.iter().collect();
    rest.sort();
    let text: Vec<_> = rest.iter().map(|(k, v)| format!("{k}={v}")).collect();
    assert_eq!(text, ["Owner.Name=Jo", "Parent.Name=", "Zip=0041"]);
    assert_eq!(rows[0].id, "1");
    Ok(())
}

/// The same inside a parent, whether or not serde buffers the parent itself.
#[test]
fn a_flattened_map_of_text_works_inside_a_parent() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct Direct {
        #[serde(rename = "Owner")]
        owner: Owner,
    }
    #[derive(Deserialize)]
    struct Buffered {
        #[serde(flatten)]
        direct: Direct,
    }
    #[derive(Deserialize)]
    struct Owner {
        #[serde(rename = "Name")]
        name: String,
        #[serde(flatten)]
        rest: HashMap<String, String>,
    }
    let csv = "Owner.Name,Owner.Manager.Email,Owner.Boss.Name\nJo,m@example.com,\n";
    let direct: Vec<Direct> = deserialize_from_csv(csv.as_bytes())?;
    let buffered: Vec<Buffered> = deserialize_from_csv(csv.as_bytes())?;
    for owner in [&direct[0].owner, &buffered[0].direct.owner] {
        assert_eq!(owner.name, "Jo");
        assert_eq!(owner.rest.len(), 2);
        assert_eq!(owner.rest["Manager.Email"], "m@example.com");
        assert_eq!(owner.rest["Boss.Name"], "");
    }
    Ok(())
}

/// The rows after a header that does not read must not be read by position.
#[test]
fn a_bad_header_is_an_error() {
    let csv = b"Id,Na\xFFme\n001,Acme\n";
    let result = deserialize_from_csv::<(String, String), _>(&csv[..]);
    assert!(result.is_err(), "{result:?}");
}
