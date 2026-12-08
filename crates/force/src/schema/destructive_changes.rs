//! `destructiveChanges.xml` manifests for unused custom fields.
//!
//! Pairs [`FieldUsageScanner`](crate::schema::FieldUsageScanner) with a
//! Metadata API deploy: scan an object, pick the zombie fields, write the
//! manifest. A destructive deploy also needs an empty `package.xml`
//! ([`generate_empty_package_xml`]).
//!
//! ```no_run
//! # use force::client::ForceClient;
//! # use force::auth::ClientCredentials;
//! use force::schema::{FieldUsageScanner, generate_destructive_changes, zombie_fields};
//! use force::types::ApiVersion;
//! # async fn demo(client: &ForceClient<ClientCredentials>) -> anyhow::Result<()> {
//! let usage = FieldUsageScanner::new(client).scan("Account").await?;
//! let unused = zombie_fields(&usage, 0.0);
//! let xml = generate_destructive_changes("Account", unused.iter().map(|f| f.name.as_str()), ApiVersion::V68);
//! # let _ = xml;
//! # Ok(())
//! # }
//! ```
//!
//! Review the list before deploying: a field can be empty in data yet still be
//! referenced by Apex, flows or reports, and the deploy fails (or breaks them).

use crate::schema::FieldUsage;
use crate::types::ApiVersion;
use std::fmt::Write;

/// Custom fields of `usage` populated on at most `max_percentage` percent of
/// records, sorted by name.
///
/// Only fields this org can delete are returned: the name must end in `__c`
/// and carry no managed-package namespace (`ns__Field__c`). A scan of an empty
/// object (`total_count == 0`) returns nothing, since every field reads as 0%.
#[must_use]
pub fn zombie_fields(usage: &[FieldUsage], max_percentage: f64) -> Vec<&FieldUsage> {
    let mut fields: Vec<&FieldUsage> = usage
        .iter()
        .filter(|f| f.total_count > 0 && f.percentage <= max_percentage)
        .filter(|f| is_deletable_custom_field(&f.name))
        .collect();
    fields.sort_by(|a, b| a.name.cmp(&b.name));
    fields
}

/// True for an unmanaged custom field name: `Foo__c`, not `ns__Foo__c` or `Name`.
fn is_deletable_custom_field(name: &str) -> bool {
    name.strip_suffix("__c")
        .is_some_and(|base| !base.is_empty() && !base.contains("__"))
}

/// A `destructiveChanges.xml` that deletes `fields` (API names) of `sobject`.
///
/// Field names are written as `Object.Field` `CustomField` members, sorted and
/// deduplicated. With no fields, the manifest has no `<types>` block.
#[must_use]
pub fn generate_destructive_changes<'a>(
    sobject: &str,
    fields: impl IntoIterator<Item = &'a str>,
    api_version: ApiVersion,
) -> String {
    let mut members: Vec<&str> = fields.into_iter().collect();
    members.sort_unstable();
    members.dedup();

    let mut out = String::from(HEADER);
    if !members.is_empty() {
        out.push_str("    <types>\n");
        for field in members {
            let _ = writeln!(
                out,
                "        <members>{}.{}</members>",
                escape(sobject),
                escape(field)
            );
        }
        out.push_str("        <name>CustomField</name>\n    </types>\n");
    }
    write_footer(&mut out, api_version);
    out
}

/// The empty `package.xml` a destructive deploy must ship alongside
/// `destructiveChanges.xml`.
#[must_use]
pub fn generate_empty_package_xml(api_version: ApiVersion) -> String {
    let mut out = String::from(HEADER);
    write_footer(&mut out, api_version);
    out
}

const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<Package xmlns=\"http://soap.sforce.com/2006/04/metadata\">\n";

fn write_footer(out: &mut String, api_version: ApiVersion) {
    let _ = write!(
        out,
        "    <version>{}.0</version>\n</Package>\n",
        api_version.major()
    );
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(name: &str, populated: u64, total: u64) -> FieldUsage {
        FieldUsage {
            name: name.to_string(),
            type_: "string".to_string(),
            populated_count: populated,
            total_count: total,
            percentage: if total == 0 {
                0.0
            } else {
                populated as f64 * 100.0 / total as f64
            },
        }
    }

    #[test]
    fn zombies_are_unmanaged_custom_fields_under_the_threshold() {
        let scan = vec![
            usage("Used__c", 90, 100),
            usage("Rare__c", 1, 100),
            usage("Empty__c", 0, 100),
            usage("Fax", 0, 100),
            usage("pkg__Managed__c", 0, 100),
            usage("__c", 0, 100),
        ];
        let names: Vec<&str> = zombie_fields(&scan, 1.0)
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, ["Empty__c", "Rare__c"]);
    }

    #[test]
    fn an_empty_object_has_no_zombies() {
        assert_eq!(
            zombie_fields(&[usage("Empty__c", 0, 0)], 0.0),
            Vec::<&FieldUsage>::new()
        );
    }

    #[test]
    fn manifest_lists_object_qualified_members() {
        let xml = generate_destructive_changes(
            "Account",
            ["Rare__c", "Empty__c", "Rare__c"],
            ApiVersion::V68,
        );
        assert_eq!(
            xml,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Package xmlns="http://soap.sforce.com/2006/04/metadata">
    <types>
        <members>Account.Empty__c</members>
        <members>Account.Rare__c</members>
        <name>CustomField</name>
    </types>
    <version>68.0</version>
</Package>
"#
        );
    }

    #[test]
    fn empty_manifest_and_package_have_only_a_version() {
        let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<Package xmlns="http://soap.sforce.com/2006/04/metadata">
    <version>62.0</version>
</Package>
"#;
        assert_eq!(
            generate_destructive_changes("Account", [], ApiVersion::V62),
            expected
        );
        assert_eq!(generate_empty_package_xml(ApiVersion::V62), expected);
    }

    #[test]
    fn names_are_xml_escaped() {
        let xml = generate_destructive_changes("A&B", ["X<Y__c"], ApiVersion::V68);
        assert!(xml.contains("<members>A&amp;B.X&lt;Y__c</members>"));
    }
}
