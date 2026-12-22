//! `#[derive(SObject)]`.

use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Error, Field, Fields, LitStr, Path, Result, Token};

/// The `#[force(..)]` and `#[serde(..)]` settings on the struct.
struct Container {
    object: String,
    krate: Path,
    pascal_case: bool,
}

/// What a struct field adds to the `SELECT` list.
enum Role {
    /// Nothing.
    Skip,
    /// One field name.
    Column(String),
    /// The fields of a parent record, below this relationship name.
    Parent(String),
    /// The fields of a `#[serde(flatten)]` struct, at the same level.
    Flatten,
}

pub fn expand(input: &DeriveInput) -> Result<TokenStream> {
    let Data::Struct(data) = &input.data else {
        return Err(Error::new_spanned(
            &input.ident,
            "SObject can only be derived for structs",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(Error::new_spanned(
            &input.ident,
            "SObject needs a struct with named fields",
        ));
    };
    let container = Container::parse(input)?;
    let krate = &container.krate;

    let mut errors: Option<Error> = None;
    let mut fail = |error: Error| match &mut errors {
        Some(all) => all.combine(error),
        None => errors = Some(error),
    };
    let mut seen = HashSet::new();
    let mut pushes = Vec::new();
    for field in &fields.named {
        let role = match role(field, container.pascal_case) {
            Ok(role) => role,
            Err(error) => {
                fail(error);
                continue;
            }
        };
        if let Role::Column(name) | Role::Parent(name) = &role
            && !seen.insert(name.to_ascii_lowercase())
        {
            fail(Error::new(
                field.span(),
                format!("`{name}` is selected twice; SOQL rejects duplicate fields"),
            ));
        }
        let ty = &field.ty;
        pushes.push(match role {
            Role::Skip => continue,
            Role::Column(name) => quote! {
                out.push(::std::format!("{prefix}{}", #name));
            },
            Role::Parent(name) => quote_spanned! {ty.span()=>
                <#ty as #krate::SObject>::push_fields(&::std::format!("{prefix}{}.", #name), out);
            },
            Role::Flatten => quote_spanned! {ty.span()=>
                <#ty as #krate::SObject>::push_fields(prefix, out);
            },
        });
    }
    if let Some(errors) = errors {
        return Err(errors);
    }
    if pushes.is_empty() {
        return Err(Error::new_spanned(
            &input.ident,
            "SObject needs at least one field to select",
        ));
    }

    let ident = &input.ident;
    let object = &container.object;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #krate::SObject for #ident #ty_generics #where_clause {
            const NAME: &'static str = #object;

            fn push_fields(
                prefix: &str,
                out: &mut ::std::vec::Vec<::std::string::String>,
            ) {
                #(#pushes)*
            }
        }
    })
}

impl Container {
    fn parse(input: &DeriveInput) -> Result<Self> {
        let mut object = None;
        let mut krate = None;
        let mut rename_all = None;
        for attr in &input.attrs {
            if attr.path().is_ident("force") {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("object") {
                        object = Some(meta.value()?.parse::<LitStr>()?);
                        Ok(())
                    } else if meta.path.is_ident("crate") {
                        krate = Some(meta.value()?.parse::<LitStr>()?.parse::<Path>()?);
                        Ok(())
                    } else {
                        Err(meta.error("unknown attribute, expected `object` or `crate`"))
                    }
                })?;
            } else if attr.path().is_ident("serde") {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("rename_all") {
                        deserialize_name(&meta, &mut rename_all)
                    } else {
                        ignore(&meta)
                    }
                })?;
            }
        }
        if let Some(case) = &rename_all
            && case.value() != "PascalCase"
        {
            return Err(Error::new_spanned(
                case,
                "Salesforce field names are PascalCase; use `rename_all = \"PascalCase\"`",
            ));
        }
        let object = match object {
            Some(name) if is_identifier(&name.value()) => name.value(),
            Some(name) => {
                return Err(Error::new_spanned(
                    &name,
                    format!("`{}` is not a Salesforce object name", name.value()),
                ));
            }
            None => input.ident.unraw().to_string(),
        };
        Ok(Self {
            object,
            krate: krate.unwrap_or_else(|| syn::parse_quote!(::force)),
            pascal_case: rename_all.is_some(),
        })
    }
}

fn role(field: &Field, pascal_case: bool) -> Result<Role> {
    let mut rename = None;
    let (mut skip, mut flatten, mut parent) = (false, false, false);
    for attr in &field.attrs {
        if attr.path().is_ident("serde") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    return deserialize_name(&meta, &mut rename);
                }
                skip |= meta.path.is_ident("skip") || meta.path.is_ident("skip_deserializing");
                flatten |= meta.path.is_ident("flatten");
                ignore(&meta)
            })?;
        } else if attr.path().is_ident("force") {
            parse_force_field(attr, &mut skip, &mut parent)?;
        }
    }
    if skip {
        return Ok(Role::Skip);
    }
    if flatten {
        return Ok(Role::Flatten);
    }

    let ident = field
        .ident
        .as_ref()
        .ok_or_else(|| Error::new(field.span(), "SObject needs named fields"))?
        .unraw()
        .to_string();
    let renamed = rename.is_some();
    let name = match rename {
        Some(name) => name.value(),
        None if pascal_case => to_pascal_case(&ident),
        None => ident.clone(),
    };
    // Every REST record carries this metadata object. It is not a field.
    if name == "attributes" {
        return Ok(Role::Skip);
    }
    check_name(&name, &ident, renamed, pascal_case, parent)
        .map_err(|message| Error::new(field.span(), message))?;
    Ok(if parent {
        Role::Parent(name)
    } else {
        Role::Column(name)
    })
}

fn parse_force_field(attr: &Attribute, skip: &mut bool, parent: &mut bool) -> Result<()> {
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("skip") {
            *skip = true;
        } else if meta.path.is_ident("parent") {
            *parent = true;
        } else {
            return Err(meta.error("unknown attribute, expected `parent` or `skip`"));
        }
        Ok(())
    })
}

/// Refuses names that Salesforce would reject, or would answer under a
/// different spelling, which serde reads as a missing field.
fn check_name(
    name: &str,
    ident: &str,
    renamed: bool,
    pascal_case: bool,
    parent: bool,
) -> std::result::Result<(), String> {
    if !is_identifier(name) {
        return Err(format!("`{name}` is not a Salesforce field name"));
    }
    if !renamed && pascal_case && ident.contains("__") {
        return Err(format!(
            "serde renames `{ident}` to `{name}`; name the custom field with \
             `#[serde(rename = \"...__c\")]`"
        ));
    }
    if name.starts_with(|c: char| c.is_ascii_lowercase()) && !name.contains("__") {
        return Err(format!(
            "`{name}` is not a Salesforce field name; standard fields start with a capital. \
             Add `#[serde(rename_all = \"PascalCase\")]` to the struct or \
             `#[serde(rename = \"...\")]` to the field"
        ));
    }
    let suffix = name.get(name.len().saturating_sub(3)..).unwrap_or_default();
    if parent && suffix.eq_ignore_ascii_case("__c") {
        return Err(format!(
            "`{name}` is the lookup field; a parent record is read through `{}__r`",
            &name[..name.len() - 3]
        ));
    }
    if !parent && suffix.eq_ignore_ascii_case("__r") {
        return Err(format!(
            "`{name}` is a relationship; add `#[force(parent)]` for a parent record, or \
             `#[force(skip)]` for child records"
        ));
    }
    Ok(())
}

/// Reads `rename = "x"` or `rename(deserialize = "x")`. The deserialize name
/// is the one that has to match what Salesforce sends.
fn deserialize_name(meta: &ParseNestedMeta<'_>, out: &mut Option<LitStr>) -> Result<()> {
    if meta.input.peek(Token![=]) {
        *out = Some(meta.value()?.parse()?);
        return Ok(());
    }
    meta.parse_nested_meta(|inner| {
        let name = inner.value()?.parse::<LitStr>()?;
        if inner.path.is_ident("deserialize") {
            *out = Some(name);
        }
        Ok(())
    })
}

/// Steps over a serde setting that does not affect the field list.
fn ignore(meta: &ParseNestedMeta<'_>) -> Result<()> {
    if meta.input.peek(Token![=]) {
        meta.value()?.parse::<syn::Expr>()?;
    } else if meta.input.peek(syn::token::Paren) {
        meta.parse_nested_meta(|inner| ignore(&inner))?;
    }
    Ok(())
}

/// The same rule as serde's `rename_all = "PascalCase"` for fields.
fn to_pascal_case(ident: &str) -> String {
    let mut out = String::with_capacity(ident.len());
    let mut capitalize = true;
    for c in ident.chars() {
        if c == '_' {
            capitalize = true;
        } else if capitalize {
            out.push(c.to_ascii_uppercase());
            capitalize = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn is_identifier(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    fn ok(input: &DeriveInput) -> String {
        match expand(input) {
            Ok(tokens) => tokens.to_string(),
            Err(error) => panic!("{error}"),
        }
    }

    fn errors(input: &DeriveInput) -> Vec<String> {
        match expand(input) {
            Ok(tokens) => panic!("expected an error, got {tokens}"),
            Err(error) => error.into_iter().map(|e| e.to_string()).collect(),
        }
    }

    fn error(input: &DeriveInput) -> String {
        errors(input).join("\n")
    }

    #[test]
    fn object_defaults_to_the_struct_name() {
        let out = ok(&parse_quote! { struct Account { Id: String } });
        assert!(out.contains(r#"NAME : & 'static str = "Account""#), "{out}");
        assert!(out.contains(":: force :: SObject for Account"), "{out}");
    }

    #[test]
    fn crate_path_and_object_can_be_set() {
        let out = ok(&parse_quote! {
            #[force(object = "Order__c", crate = "sf::api")]
            struct Order { Id: String }
        });
        assert!(out.contains("sf :: api :: SObject for Order"), "{out}");
        assert!(out.contains(r#""Order__c""#), "{out}");
    }

    #[test]
    fn unrelated_serde_settings_are_ignored() {
        let out = ok(&parse_quote! {
            #[serde(rename_all(serialize = "camelCase", deserialize = "PascalCase"), bound(deserialize = "T: X"), default)]
            struct Account {
                #[serde(default = "zero", alias = "x", with = "m")] r#type: String,
                #[serde(rename(serialize = "a", deserialize = "Tier__c"))] tier: String,
            }
        });
        assert!(out.contains(r#""Type""#), "{out}");
        assert!(out.contains(r#""Tier__c""#), "{out}");
    }

    #[test]
    fn only_structs_with_named_fields() {
        assert!(error(&parse_quote! { enum A { B } }).contains("only be derived for structs"));
        assert!(error(&parse_quote! { struct A(String); }).contains("named fields"));
        assert!(error(&parse_quote! { struct A {} }).contains("at least one field"));
        assert!(
            error(&parse_quote! { struct A { #[serde(skip)] a: u8 } })
                .contains("at least one field")
        );
    }

    #[test]
    fn unknown_force_attributes_are_refused() {
        assert!(
            error(&parse_quote! { #[force(name = "A")] struct A { Id: String } })
                .contains("expected `object` or `crate`")
        );
        assert!(
            error(&parse_quote! { struct A { #[force(parnt)] Id: String } })
                .contains("expected `parent` or `skip`")
        );
    }

    #[test]
    fn names_that_would_read_back_empty_are_refused() {
        assert!(error(&parse_quote! { struct A { id: String } }).contains("start with a capital"));
        assert!(
            error(&parse_quote! {
                #[serde(rename_all = "camelCase")] struct A { id: String }
            })
            .contains("PascalCase")
        );
        assert!(
            error(&parse_quote! {
                #[serde(rename_all = "PascalCase")] struct A { tier__c: String }
            })
            .contains("serde renames `tier__c` to `TierC`")
        );
        // Custom developer names may start in lower case.
        ok(&parse_quote! { struct A { tier__c: String } });
    }

    #[test]
    fn names_that_break_the_query_are_refused() {
        for name in ["Id FROM User", "Owner.Name", "", "1st", "Naïve", "_x"] {
            let field = LitStr::new(name, proc_macro2::Span::call_site());
            let message = error(&parse_quote! { struct A { #[serde(rename = #field)] a: String } });
            assert!(
                message.contains("not a Salesforce field name"),
                "{name}: {message}"
            );
        }
        assert!(
            error(&parse_quote! { #[force(object = "A B")] struct A { Id: String } })
                .contains("not a Salesforce object name")
        );
    }

    #[test]
    fn relationship_suffixes_are_checked() {
        assert!(
            error(&parse_quote! {
                struct A { #[force(parent)] #[serde(rename = "Region__c")] region: R }
            })
            .contains("`Region__r`")
        );
        assert!(
            error(&parse_quote! { struct A { #[serde(rename = "Region__r")] region: R } })
                .contains("#[force(parent)]")
        );
    }

    #[test]
    fn every_bad_field_is_reported() {
        let all = errors(&parse_quote! {
            struct A { id: String, name: String, Email: String, #[serde(rename = "EMAIL")] e: String }
        });
        assert_eq!(all.len(), 3, "{all:?}");
        assert!(all[2].contains("selected twice"), "{all:?}");
    }
}
