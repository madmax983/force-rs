//! `#[derive(SObject)]`.

use std::collections::HashSet;

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Error, Field, Fields, LitStr, Path, Result, Token, Type};

/// The `#[force(..)]` and `#[serde(..)]` settings on the struct.
struct Container {
    object: String,
    krate: Path,
    pascal_case: bool,
    /// The `rename_all` rule for serializing. serde checks that it is a real rule.
    serialize_case: Option<String>,
}

/// What a struct field adds to the `SELECT` list, and to a create or update.
enum Role {
    /// Nothing.
    Skip,
    /// One field.
    Column {
        name: String,
        /// The key that serde writes, which can differ from the field name.
        key: String,
        access: Access,
        value: Value,
    },
    /// A parent record's external ID, written in place of the parent's record ID.
    Lookup {
        lookup: Lookup,
        key: String,
        access: Access,
    },
    /// The fields of a parent record, below this relationship name.
    Parent(String),
    /// A subquery for child records, with this relationship name and serde key.
    Children { name: String, key: String },
    /// The fields of a `#[serde(flatten)]` struct, at the same level.
    Flatten,
}

/// What a field's Rust type can read, as far as its name tells.
struct Value {
    /// A variant of `force::ValueKind`.
    kind: &'static str,
    /// Whether it reads `null`.
    optional: bool,
}

impl Value {
    fn of(ty: &Type, custom: bool) -> Self {
        let inner = option_of(ty);
        let kind = match last_segment(inner.unwrap_or(ty)) {
            _ if custom => "Any",
            Some(segment) if segment.arguments.is_none() => {
                match segment.ident.to_string().as_str() {
                    "String" => "Text",
                    "bool" => "Boolean",
                    "f32" | "f64" => "Float",
                    "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32"
                    | "u64" | "u128" | "usize" => "Integer",
                    "SalesforceId" => "Id",
                    _ => "Any",
                }
            }
            _ => "Any",
        };
        Self {
            kind,
            // An unknown type may well read `null`.
            optional: inner.is_some() || kind == "Any",
        }
    }
}

fn last_segment(ty: &Type) -> Option<&syn::PathSegment> {
    match ty {
        Type::Path(path) if path.qself.is_none() => path.path.segments.last(),
        Type::Group(group) => last_segment(&group.elem),
        _ => None,
    }
}

/// `T` of an `Option<T>`.
fn option_of(ty: &Type) -> Option<&Type> {
    let segment = last_segment(ty).filter(|segment| segment.ident == "Option")?;
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    match arguments.args.first()? {
        syn::GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

/// When a field may be written.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    Write,
    CreateOnly,
    ReadOnly,
}

/// Fields that Salesforce sets itself on every object.
const SYSTEM_FIELDS: [&str; 10] = [
    "Id",
    "IsDeleted",
    "CreatedById",
    "CreatedDate",
    "LastModifiedById",
    "LastModifiedDate",
    "SystemModstamp",
    "LastActivityDate",
    "LastViewedDate",
    "LastReferencedDate",
];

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
    let mut linked = HashSet::new();
    let mut body = Body::default();
    for field in &fields.named {
        let role = match role(field, &container) {
            Ok(role) => role,
            Err(error) => {
                fail(error);
                continue;
            }
        };
        if let Role::Lookup { lookup, .. } = &role {
            if !linked.insert(lookup.relationship.to_ascii_lowercase()) {
                fail(Error::new(
                    field.span(),
                    format!("two fields look up `{}`; keep one", lookup.relationship),
                ));
            }
        }
        if let Role::Column { name, .. } | Role::Parent(name) | Role::Children { name, .. } = &role
            && !seen.insert(name.to_ascii_lowercase())
        {
            fail(Error::new(
                field.span(),
                format!("`{name}` is selected twice; SOQL rejects duplicate fields"),
            ));
        }
        body.push(role, &field.ty, krate);
    }
    if let Some(errors) = errors {
        return Err(errors);
    }
    if body.selects.is_empty() && body.children.is_empty() {
        return Err(Error::new_spanned(
            &input.ident,
            "SObject needs at least one field to select",
        ));
    }

    let children = body.children(krate);
    let id_key = body.id_key();
    let Body {
        selects,
        shapes,
        writes,
        ..
    } = &body;
    let ident = &input.ident;
    let object = &container.object;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        #[automatically_derived]
        impl #impl_generics #krate::SObject for #ident #ty_generics #where_clause {
            const NAME: &'static str = #object;

            #[allow(unused_variables)]
            fn push_fields(
                prefix: &str,
                out: &mut ::std::vec::Vec<::std::string::String>,
            ) {
                #(#selects)*
            }

            #[allow(unused_variables)]
            fn push_shape(
                prefix: &str,
                out: &mut ::std::vec::Vec<#krate::FieldShape>,
            ) {
                #(#shapes)*
            }

            #[allow(unused_variables)]
            fn push_writable(out: &mut ::std::vec::Vec<#krate::WritableField>) {
                #(#writes)*
            }

            #id_key

            #children
        }
    })
}

/// The statements of the generated methods.
#[derive(Default)]
struct Body {
    selects: Vec<TokenStream>,
    shapes: Vec<TokenStream>,
    writes: Vec<TokenStream>,
    children: Vec<TokenStream>,
    /// Where the serde key of `Id` can come from, each as an `Option`.
    id_keys: Vec<TokenStream>,
    child_fields: Vec<TokenStream>,
    /// How many levels of child records each entry in `children` adds.
    levels: Vec<TokenStream>,
}

impl Body {
    fn push(&mut self, role: Role, ty: &Type, krate: &Path) {
        match role {
            Role::Skip => {}
            Role::Column {
                name,
                key,
                access,
                value: Value { kind, optional },
            } => {
                self.selects.push(quote! {
                    out.push(::std::format!("{prefix}{}", #name));
                });
                if name.eq_ignore_ascii_case("Id") {
                    self.id_keys
                        .push(quote!(::core::option::Option::Some(#key)));
                }
                let kind = syn::Ident::new(kind, ty.span());
                self.shapes.push(quote! {
                    out.push(#krate::FieldShape::new(
                        ::std::format!("{prefix}{}", #name),
                        #krate::ValueKind::#kind,
                        #optional,
                    ));
                });
                let constructor = match access {
                    Access::Write => quote!(new),
                    Access::CreateOnly => quote!(create_only),
                    Access::ReadOnly => return,
                };
                self.writes.push(quote! {
                    out.push(#krate::WritableField::#constructor(#name, #key));
                });
            }
            Role::Lookup {
                lookup,
                key,
                access,
            } => {
                let Lookup {
                    object,
                    relationship,
                    field,
                    path,
                } = lookup;
                let object = match object {
                    Some(object) => quote!(::core::option::Option::Some(#object)),
                    None => quote!(::core::option::Option::None),
                };
                let create_only = access == Access::CreateOnly;
                self.writes.push(quote! {
                    out.push(#krate::WritableField::lookup(
                        #path, #key, #object, #relationship, #field, #create_only,
                    ));
                });
            }
            Role::Parent(name) => {
                let optional = option_of(ty).is_some();
                self.shapes.push(quote_spanned! {ty.span()=>
                    out.push(#krate::FieldShape::new(
                        ::std::format!("{prefix}{}", #name),
                        #krate::ValueKind::Parent,
                        #optional,
                    ));
                    <#ty as #krate::SObject>::push_shape(&::std::format!("{prefix}{}.", #name), out);
                });
                self.selects.push(quote_spanned! {ty.span()=>
                const {
                    ::core::assert!(
                        <#ty as #krate::SObject>::CHILD_LEVELS == 0,
                        "SOQL cannot select the child records of a parent; \
                         use a parent struct without `#[force(children)]`"
                    );
                }
                <#ty as #krate::SObject>::push_fields(&::std::format!("{prefix}{}.", #name), out);
                });
            }
            Role::Children { name, key } => {
                self.child_fields.push(quote_spanned! {ty.span()=>
                    out.push(#krate::ChildField::new::<#ty>(#name, #key));
                });
                self.levels
                    .push(quote_spanned!(ty.span()=> <#ty as #krate::ChildRecords>::LEVELS));
                self.children.push(quote_spanned! {ty.span()=>
                    out.push((
                        ::std::string::String::from(#name),
                        <#ty as #krate::ChildRecords>::select(),
                    ));
                });
            }
            Role::Flatten => {
                self.selects.push(quote_spanned! {ty.span()=>
                    <#ty as #krate::SObject>::push_fields(prefix, out);
                });
                self.shapes.push(quote_spanned! {ty.span()=>
                    <#ty as #krate::SObject>::push_shape(prefix, out);
                });
                self.writes.push(quote_spanned! {ty.span()=>
                    <#ty as #krate::SObject>::push_writable(out);
                });
                self.id_keys
                    .push(quote_spanned!(ty.span()=> <#ty as #krate::SObject>::id_key()));
                self.child_fields.push(quote_spanned! {ty.span()=>
                    <#ty as #krate::SObject>::push_child_fields(out);
                });
                self.levels
                    .push(quote_spanned!(ty.span()=> <#ty as #krate::SObject>::CHILD_LEVELS));
                self.children.push(quote_spanned! {ty.span()=>
                    <#ty as #krate::SObject>::push_children(out);
                });
            }
        }
    }

    /// The `id_key` method. Without an `Id`, the trait default does.
    fn id_key(&self) -> Option<TokenStream> {
        let (first, rest) = self.id_keys.split_first()?;
        Some(quote! {
            fn id_key() -> ::core::option::Option<&'static str> {
                #first #(.or(#rest))*
            }
        })
    }

    /// The trait items for child records. Without any, the trait defaults do.
    fn children(&self, krate: &Path) -> Option<TokenStream> {
        let Self {
            children,
            child_fields,
            levels,
            ..
        } = self;
        (!children.is_empty()).then(|| {
            quote! {
                const CHILD_LEVELS: usize = {
                    let mut max = 0;
                    #(
                        let levels = #levels;
                        if levels > max {
                            max = levels;
                        }
                    )*
                    max
                };

                fn push_children(
                    out: &mut ::std::vec::Vec<(
                        ::std::string::String,
                        #krate::api::SoqlQueryBuilder,
                    )>,
                ) {
                    const {
                        ::core::assert!(
                            <Self as #krate::SObject>::CHILD_LEVELS <= 4,
                            "SOQL allows four levels of child records"
                        );
                    }
                    #(#children)*
                }

                fn push_child_fields(out: &mut ::std::vec::Vec<#krate::ChildField>) {
                    #(#child_fields)*
                }
            }
        })
    }
}

impl Container {
    fn parse(input: &DeriveInput) -> Result<Self> {
        let mut object = None;
        let mut krate = None;
        let mut rename_all = Names::default();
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
                        rename_all.parse(&meta)
                    } else {
                        ignore(&meta)
                    }
                })?;
            }
        }
        if let Some(case) = &rename_all.deserialize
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
            pascal_case: rename_all.deserialize.is_some(),
            serialize_case: rename_all.serialize.map(|case| case.value()),
        })
    }
}

/// `#[force(lookup = "Account.Erp_Id__c")]`, with `Contact:` in front for a
/// relationship that can lead to several objects.
struct Lookup {
    object: Option<String>,
    relationship: String,
    field: String,
    path: String,
}

impl Lookup {
    fn parse(lit: &LitStr) -> Result<Self> {
        let path = lit.value();
        let (object, rest) = match path.split_once(':') {
            Some((object, rest)) => (Some(object), rest),
            None => (None, path.as_str()),
        };
        let names = rest
            .split_once('.')
            .filter(|(relationship, field)| is_identifier(relationship) && is_identifier(field))
            .filter(|_| object.is_none_or(is_identifier));
        let Some((relationship, field)) = names else {
            return Err(Error::new_spanned(
                lit,
                "expected a relationship and a field, such as `Account.Erp_Id__c` or \
                 `Contact:Who.Erp_Id__c`",
            ));
        };
        let suffix = |end: &str| {
            let start = relationship.len().saturating_sub(end.len());
            relationship
                .get(start..)
                .is_some_and(|text| text.eq_ignore_ascii_case(end))
        };
        if suffix("__c") {
            return Err(Error::new_spanned(
                lit,
                format!(
                    "`{relationship}` is a field; its relationship is `{}__r`",
                    &relationship[..relationship.len() - 3]
                ),
            ));
        }
        Ok(Self {
            object: object.map(str::to_owned),
            relationship: relationship.to_owned(),
            field: field.to_owned(),
            path: path.clone(),
        })
    }
}

/// The `#[force(..)]` settings on a field.
#[derive(Default)]
struct Settings {
    kind: Option<Setting>,
    lookup: Option<LitStr>,
}

/// A `#[force(..)]` setting on a field. A field takes at most one, except that a
/// lookup can be `create_only`.
#[derive(Clone, Copy, PartialEq)]
enum Setting {
    Skip,
    Parent,
    Children,
    ReadOnly,
    CreateOnly,
}

impl Settings {
    fn parse(&mut self, attr: &Attribute) -> Result<()> {
        attr.parse_nested_meta(|meta| {
            const ONE: &str = "use one of `parent`, `children`, `lookup`, `read_only`, \
                               `create_only` and `skip` (`lookup` also goes with `create_only`)";
            let kind = match meta.path.get_ident().map(ToString::to_string).as_deref() {
                Some("lookup") => {
                    if self.lookup.replace(meta.value()?.parse()?).is_some()
                        || !matches!(self.kind, None | Some(Setting::CreateOnly))
                    {
                        return Err(meta.error(ONE));
                    }
                    return Ok(());
                }
                Some("skip") => Setting::Skip,
                Some("parent") => Setting::Parent,
                Some("children") => Setting::Children,
                Some("read_only") => Setting::ReadOnly,
                Some("create_only") => Setting::CreateOnly,
                _ => {
                    return Err(meta.error(
                        "unknown attribute, expected `parent`, `children`, `lookup`, \
                         `read_only`, `create_only` or `skip`",
                    ));
                }
            };
            if self.kind.replace(kind).is_some_and(|other| other != kind)
                || (self.lookup.is_some() && kind != Setting::CreateOnly)
            {
                return Err(meta.error(ONE));
            }
            Ok(())
        })
    }
}

fn role(field: &Field, container: &Container) -> Result<Role> {
    let pascal_case = container.pascal_case;
    let mut rename = Names::default();
    let (mut skip, mut flatten, mut custom) = (false, false, false);
    let mut settings = Settings::default();
    for attr in &field.attrs {
        if attr.path().is_ident("serde") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    return rename.parse(&meta);
                }
                skip |= meta.path.is_ident("skip") || meta.path.is_ident("skip_deserializing");
                flatten |= meta.path.is_ident("flatten");
                custom |= meta.path.is_ident("with") || meta.path.is_ident("deserialize_with");
                ignore(&meta)
            })?;
        } else if attr.path().is_ident("force") {
            settings.parse(attr)?;
        }
    }
    let setting = settings.kind;
    if skip || setting == Some(Setting::Skip) {
        return Ok(Role::Skip);
    }
    if flatten {
        if setting.is_some() || settings.lookup.is_some() {
            return Err(Error::new(
                field.span(),
                "a flattened struct has its own `#[force(..)]` settings; put them on its fields",
            ));
        }
        return Ok(Role::Flatten);
    }

    let ident = field
        .ident
        .as_ref()
        .ok_or_else(|| Error::new(field.span(), "SObject needs named fields"))?
        .unraw()
        .to_string();
    let key = match (&rename.serialize, &container.serialize_case) {
        (Some(key), _) => key.value(),
        (None, Some(case)) => apply_case(&ident, case),
        (None, None) => ident.clone(),
    };
    if let Some(lookup) = &settings.lookup {
        return Ok(Role::Lookup {
            lookup: Lookup::parse(lookup)?,
            key,
            access: if setting == Some(Setting::CreateOnly) {
                Access::CreateOnly
            } else {
                Access::Write
            },
        });
    }
    let renamed = rename.deserialize.is_some();
    let name = match rename.deserialize {
        Some(name) => name.value(),
        None if pascal_case => to_pascal_case(&ident),
        None => ident.clone(),
    };
    // Every REST record carries this metadata object. It is not a field.
    if name == "attributes" {
        return Ok(Role::Skip);
    }
    let relationship = matches!(setting, Some(Setting::Parent | Setting::Children));
    check_name(&name, &ident, renamed, pascal_case, relationship)
        .map_err(|message| Error::new(field.span(), message))?;
    let system = SYSTEM_FIELDS.iter().any(|f| f.eq_ignore_ascii_case(&name));
    let access = match setting {
        Some(Setting::Parent) => return Ok(Role::Parent(name)),
        Some(Setting::Children) => return Ok(Role::Children { name, key }),
        Some(Setting::ReadOnly) => Access::ReadOnly,
        _ if system => Access::ReadOnly,
        Some(Setting::CreateOnly) => Access::CreateOnly,
        _ => Access::Write,
    };
    Ok(Role::Column {
        name,
        key,
        access,
        value: Value::of(&field.ty, custom),
    })
}

/// Refuses names that Salesforce would reject, or would answer under a
/// different spelling, which serde reads as a missing field.
fn check_name(
    name: &str,
    ident: &str,
    renamed: bool,
    pascal_case: bool,
    relationship: bool,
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
    if relationship && suffix.eq_ignore_ascii_case("__c") {
        return Err(format!(
            "`{name}` is a field; related records are read through `{}__r`",
            &name[..name.len() - 3]
        ));
    }
    if !relationship && suffix.eq_ignore_ascii_case("__r") {
        return Err(format!(
            "`{name}` is a relationship; add `#[force(parent)]` for a parent record or \
             `#[force(children)]` for child records"
        ));
    }
    Ok(())
}

/// The names from `rename = "x"` or `rename(serialize = "x", deserialize = "y")`.
/// The deserialize name is the one that has to match what Salesforce sends.
#[derive(Default)]
struct Names {
    serialize: Option<LitStr>,
    deserialize: Option<LitStr>,
}

impl Names {
    fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> Result<()> {
        if meta.input.peek(Token![=]) {
            let name: LitStr = meta.value()?.parse()?;
            self.serialize = Some(name.clone());
            self.deserialize = Some(name);
            return Ok(());
        }
        meta.parse_nested_meta(|inner| {
            let name = inner.value()?.parse::<LitStr>()?;
            if inner.path.is_ident("deserialize") {
                self.deserialize = Some(name);
            } else if inner.path.is_ident("serialize") {
                self.serialize = Some(name);
            }
            Ok(())
        })
    }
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

/// serde's `rename_all` rules for a field.
fn apply_case(ident: &str, case: &str) -> String {
    match case {
        "PascalCase" => to_pascal_case(ident),
        "camelCase" => {
            let mut name = to_pascal_case(ident);
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_lowercase();
            }
            name
        }
        "UPPERCASE" | "SCREAMING_SNAKE_CASE" => ident.to_ascii_uppercase(),
        "kebab-case" => ident.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => ident.to_ascii_uppercase().replace('_', "-"),
        _ => ident.to_owned(),
    }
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
                .contains("expected `parent`, `children`, `lookup`")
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
    fn conflicting_settings_are_refused() {
        for flags in [
            quote!(parent, children),
            quote!(skip, parent),
            quote!(read_only, create_only),
            quote!(parent, read_only),
        ] {
            let message = error(&parse_quote! { struct A { #[force(#flags)] Owner: User } });
            assert!(message.contains("use one of"), "{flags}: {message}");
        }
        assert!(
            error(&parse_quote! { struct A { #[serde(flatten)] #[force(read_only)] a: B } })
                .contains("flattened struct")
        );
    }

    #[test]
    fn lookups_are_written_and_not_selected() {
        let out = ok(&parse_quote! {
            #[serde(rename_all = "PascalCase")]
            struct Contact {
                last_name: String,
                #[force(lookup = "Account.Erp_Id__c")] account_erp: Option<String>,
                #[force(create_only, lookup = "User:Owner.Key__c")] owner_key: Option<String>,
            }
        });
        assert_eq!(
            out.matches("out . push (:: std :: format !").count(),
            1,
            "{out}"
        );
        assert!(
            out.contains(r#"lookup ("Account.Erp_Id__c" , "AccountErp" , :: core :: option :: Option :: None , "Account" , "Erp_Id__c" , false"#),
            "{out}"
        );
        assert!(
            out.contains(r#"Some ("User") , "Owner" , "Key__c" , true"#),
            "{out}"
        );
    }

    #[test]
    fn value_kinds_come_from_the_type() {
        let kind = |ty: Type, custom: bool| {
            let value = Value::of(&ty, custom);
            (value.kind, value.optional)
        };
        assert_eq!(kind(parse_quote!(String), false), ("Text", false));
        assert_eq!(
            kind(
                parse_quote!(std::option::Option<std::string::String>),
                false
            ),
            ("Text", true)
        );
        assert_eq!(kind(parse_quote!(Option<i64>), false), ("Integer", true));
        assert_eq!(kind(parse_quote!(f64), false), ("Float", false));
        assert_eq!(kind(parse_quote!(bool), false), ("Boolean", false));
        assert_eq!(kind(parse_quote!(SalesforceId), false), ("Id", false));
        for unknown in [
            parse_quote!(Rating),
            parse_quote!(Vec<String>),
            parse_quote!([u8; 2]),
        ] {
            assert_eq!(kind(unknown, false), ("Any", true));
        }
        assert_eq!(kind(parse_quote!(String), true), ("Any", true));
    }

    #[test]
    fn bad_lookups_are_refused() {
        for (path, message) in [
            ("Account", "expected a relationship and a field"),
            (
                "Account.Parent.Key__c",
                "expected a relationship and a field",
            ),
            (":Who.Key__c", "expected a relationship and a field"),
            ("Region__c.Key__c", "its relationship is `Region__r`"),
        ] {
            let found = error(&parse_quote! { struct A { #[force(lookup = #path)] a: String } });
            assert!(found.contains(message), "{path}: {found}");
        }
        for input in [
            parse_quote! { struct A { #[force(parent, lookup = "B.C")] a: String } },
            parse_quote! { struct A { #[force(lookup = "B.C", read_only)] a: String } },
            parse_quote! { struct A { #[force(lookup = "B.C", lookup = "B.D")] a: String } },
        ] {
            assert!(error(&input).contains("use one of"));
        }
        assert!(
            error(&parse_quote! { struct A {
                #[force(lookup = "B.C")] a: String,
                #[force(lookup = "b.D")] c: String,
            } })
            .contains("two fields look up `b`")
        );
    }

    /// The keys must be the ones serde writes, or a create would drop the field.
    #[test]
    fn write_keys_follow_serde() {
        for (case, key) in [
            ("lowercase", "annual_revenue"),
            ("UPPERCASE", "ANNUAL_REVENUE"),
            ("PascalCase", "AnnualRevenue"),
            ("camelCase", "annualRevenue"),
            ("snake_case", "annual_revenue"),
            ("SCREAMING_SNAKE_CASE", "ANNUAL_REVENUE"),
            ("kebab-case", "annual-revenue"),
            ("SCREAMING-KEBAB-CASE", "ANNUAL-REVENUE"),
        ] {
            assert_eq!(apply_case("annual_revenue", case), key, "{case}");
        }
        let out = ok(&parse_quote! {
            #[serde(rename_all(serialize = "camelCase", deserialize = "PascalCase"))]
            struct A {
                annual_revenue: f64,
                #[serde(rename(serialize = "t", deserialize = "Tier__c"))] tier: u8,
            }
        });
        assert!(
            out.contains(r#"new ("AnnualRevenue" , "annualRevenue")"#),
            "{out}"
        );
        assert!(out.contains(r#"new ("Tier__c" , "t")"#), "{out}");
    }

    #[test]
    fn system_and_read_only_fields_are_not_written() {
        let out = ok(&parse_quote! {
            struct A {
                Id: String,
                CreatedDate: String,
                #[force(read_only)] Total__c: f64,
                #[force(create_only)] Account__c: String,
            }
        });
        assert_eq!(out.matches("WritableField ::").count(), 1, "{out}");
        assert!(out.contains(r#"create_only ("Account__c""#), "{out}");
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
