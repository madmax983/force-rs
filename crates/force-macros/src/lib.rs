//! Procedural macros for the `force` crate.
//!
//! Use them through `force` with its `macros` feature on. The generated code
//! names `force` types, so this crate is no use alone.

#![forbid(unsafe_code)]

mod sobject;
mod soql;

use proc_macro::TokenStream;

/// Implements `force::SObject`: the object name and the SOQL field list.
///
/// Field names come from the struct's serde attributes, so the `SELECT` list
/// and the deserializer always agree. See `force::SObject` for the attributes.
#[proc_macro_derive(SObject, attributes(force))]
pub fn derive_sobject(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    sobject::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Implementation of `force::soql!`, which passes its `$crate` path first.
#[doc(hidden)]
#[proc_macro]
pub fn soql_impl(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as soql::Input);
    soql::expand(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
