//! `soql!`: checks a SOQL template and binds values into it.

use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Error, Expr, ExprReference, Ident, LitStr, Path, Result, Token};

/// `$crate; "template", name = expr, ...`
pub struct Input {
    krate: Path,
    template: LitStr,
    args: Vec<(Ident, Expr)>,
}

impl Parse for Input {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let krate = input.call(Path::parse_mod_style)?;
        input.parse::<Token![;]>()?;
        if !input.peek(LitStr) {
            return Err(input.error("soql! needs a string literal first"));
        }
        let template = input.parse()?;
        let mut args = Vec::new();
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            if !(input.peek(Ident::peek_any) && input.peek2(Token![=]) && !input.peek2(Token![==]))
            {
                return Err(input.error("soql! arguments are named: `name = value`"));
            }
            let name = input.call(Ident::parse_any)?;
            input.parse::<Token![=]>()?;
            args.push((name, input.parse()?));
        }
        Ok(Self {
            krate,
            template,
            args,
        })
    }
}

pub fn expand(input: &Input) -> Result<TokenStream> {
    let krate = &input.krate;
    let span = input.template.span();
    let parts =
        parse_template(&input.template.value()).map_err(|message| Error::new(span, message))?;

    // One entry for each distinct placeholder, so an argument is evaluated once.
    let mut names: Vec<&str> = Vec::new();
    for part in &parts {
        if let Part::Bind { name, .. } = part
            && !names.contains(&name.as_str())
        {
            names.push(name);
        }
    }
    for (index, (name, _)) in input.args.iter().enumerate() {
        if !names.iter().any(|used| name == used) {
            return Err(Error::new_spanned(
                name,
                format!("`{name}` is not used in the query"),
            ));
        }
        if input.args[..index].iter().any(|(other, _)| other == name) {
            return Err(Error::new_spanned(name, format!("`{name}` is set twice")));
        }
    }

    let slot = |index: usize, span: Span| Ident::new(&format!("arg{index}"), span);
    let mut values = Vec::new();
    let mut slots = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let arg = input.args.iter().find(|(arg, _)| arg == name);
        let value = if let Some((_, value)) = arg {
            value.clone()
        } else {
            let mut ident =
                parse_ident(name).ok_or_else(|| Error::new(span, bad_placeholder(name)))?;
            ident.set_span(span);
            syn::parse_quote!(#ident)
        };
        slots.push(slot(index, Span::mixed_site().located_at(value.span())));
        // Set the operand in the tree: quoting `&#value` would borrow only `a` of `a + b`.
        let mut borrow: ExprReference = syn::parse_quote!(&value);
        *borrow.expr = value;
        values.push(borrow);
    }

    let mut capacity = 0;
    let parts = parts.iter().map(|part| match part {
        Part::Text(text) => {
            capacity += text.len();
            quote!(#krate::__private::Part::Text(#text))
        }
        Part::Bind { name, list } => {
            capacity += 24;
            let slot = names
                .iter()
                .position(|other| other == name)
                .map(|index| &slots[index]);
            let kind = if *list { quote!(List) } else { quote!(Value) };
            quote_spanned!(slot.map_or(span, Ident::span)=> #krate::__private::Part::#kind(#slot))
        }
    });
    let parts: Vec<_> = parts.collect();
    Ok(quote! {
        match (#(#values,)*) {
            (#(#slots,)*) => #krate::__private::soql(#capacity, &[#(#parts),*]),
        }
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Part {
    Text(String),
    Bind { name: String, list: bool },
}

/// The token before a placeholder, which decides what may go there.
#[derive(PartialEq, Eq)]
enum Before {
    /// `=`, `<`, `>`, `LIKE`, `LIMIT`, `OFFSET`, or the `:` of a date literal.
    Value,
    /// `IN`, `INCLUDES` or `EXCLUDES`.
    List,
    /// `(` or `,`, which only take a value inside parentheses.
    Item,
    /// `SELECT`, `FROM`, a field name, a finished value.
    Other,
}

fn parse_template(template: &str) -> std::result::Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut text = String::new();
    let mut before = Before::Other;
    let mut depth = 0_usize;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.next_if_eq(&'{').is_none() => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => return Err(format!("`{{{name}` has no closing `}}`")),
                    }
                }
                if parse_ident(&name).is_none() {
                    return Err(bad_placeholder(&name));
                }
                let list = match before {
                    Before::List => true,
                    Before::Value => false,
                    Before::Item if depth > 0 => false,
                    Before::Item | Before::Other => {
                        return Err(format!(
                            "`{{{name}}}` is not in a value position. soql! binds values after an \
                             operator, LIKE, IN, LIMIT or OFFSET, not object names, field names or \
                             query text"
                        ));
                    }
                };
                if chars.peek().is_some_and(|c| is_word(*c) || *c == '\'') {
                    return Err(format!("put a space after `{{{name}}}`"));
                }
                if !text.is_empty() {
                    parts.push(Part::Text(std::mem::take(&mut text)));
                }
                parts.push(Part::Bind { name, list });
                before = Before::Other;
            }
            '}' if chars.next_if_eq(&'}').is_none() => {
                return Err("`}` has no opening `{`; write `}}` for a literal brace".to_owned());
            }
            '\'' => {
                text.push(c);
                quoted(&mut chars, &mut text)?;
                before = Before::Other;
            }
            '(' | ',' => {
                depth += usize::from(c == '(');
                text.push(c);
                before = Before::Item;
            }
            ')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| "`)` has no opening `(`".to_owned())?;
                text.push(c);
                before = Before::Other;
            }
            '=' | '<' | '>' | ':' => {
                text.push(c);
                before = Before::Value;
            }
            c if is_word(c) => {
                let mut word = String::from(c);
                while let Some(c) = chars.next_if(|c| is_word(*c)) {
                    word.push(c);
                }
                before = match word.to_ascii_uppercase().as_str() {
                    "LIKE" | "LIMIT" | "OFFSET" => Before::Value,
                    "IN" | "INCLUDES" | "EXCLUDES" => Before::List,
                    _ => Before::Other,
                };
                text.push_str(&word);
            }
            c => {
                text.push(c);
                if !c.is_whitespace() {
                    before = Before::Other;
                }
            }
        }
    }
    if depth > 0 {
        return Err("`(` has no closing `)`".to_owned());
    }
    if !text.is_empty() {
        parts.push(Part::Text(text));
    }
    if parts.is_empty() {
        return Err("the query is empty".to_owned());
    }
    Ok(parts)
}

/// Copies a string literal up to and including its closing quote.
fn quoted(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    text: &mut String,
) -> std::result::Result<(), String> {
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' if chars.next_if_eq(&c).is_none() => {
                return Err(
                    "a placeholder cannot go inside quotes. soql! adds the quotes: write \
                     `Name = {name}`, and put LIKE wildcards in the value. For a literal brace, \
                     double it"
                        .to_owned(),
                );
            }
            '\\' => {
                text.push(c);
                text.extend(chars.next());
            }
            '\'' => {
                text.push(c);
                return Ok(());
            }
            c => text.push(c),
        }
    }
    Err("a string literal has no closing quote".to_owned())
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.'
}

fn parse_ident(name: &str) -> Option<Ident> {
    syn::parse_str::<Ident>(name)
        .ok()
        .filter(|ident| ident == name)
}

#[allow(clippy::literal_string_with_formatting_args)] // the message shows soql! syntax
fn bad_placeholder(name: &str) -> String {
    if name.trim().is_empty() {
        "placeholders are named: `{name}`".to_owned()
    } else {
        format!(
            "`{{{name}}}` is not a variable name. For an expression, name it: \
             `soql!(\"... {{value}}\", value = {name})`"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Part {
        Part::Text(s.to_owned())
    }

    fn bind(name: &str, list: bool) -> Part {
        Part::Bind {
            name: name.to_owned(),
            list,
        }
    }

    fn error(template: &str) -> String {
        match parse_template(template) {
            Ok(parts) => panic!("expected an error for {template}, got {parts:?}"),
            Err(message) => message,
        }
    }

    fn expand_str(tokens: &str) -> std::result::Result<String, String> {
        syn::parse_str::<Input>(tokens)
            .and_then(|input| expand(&input))
            .map(|tokens| tokens.to_string())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn value_positions() {
        for template in [
            "A = {x}",
            "A != {x}",
            "A >= {x}",
            "A <> {x}",
            "A like {x}",
            "LIMIT {x}",
            "OFFSET {x}",
            "D = LAST_N_DAYS:{x}",
            "A IN ({x}, 'b')",
            "A IN ('b', {x})",
            "DISTANCE(L__c, GEOLOCATION({x}, 1), 'mi') < 2",
        ] {
            let parts = parse_template(template);
            assert!(
                matches!(&parts, Ok(parts) if parts.contains(&bind("x", false))),
                "{template}: {parts:?}"
            );
        }
        for template in [
            "A IN {x}",
            "A NOT IN{x}",
            "A includes {x}",
            "A EXCLUDES {x}",
        ] {
            let parts = parse_template(template);
            assert!(
                matches!(&parts, Ok(parts) if parts.contains(&bind("x", true))),
                "{template}: {parts:?}"
            );
        }
    }

    #[test]
    fn other_positions_are_refused() {
        for template in [
            "SELECT {x} FROM A",
            "SELECT Id, {x} FROM A",
            "SELECT Id FROM {x}",
            "SELECT Id FROM A WHERE {x}",
            "SELECT Id FROM A ORDER BY {x}",
            "A = {x} {x}",
            "{x}",
            "A IN {x}{x}",
        ] {
            assert!(
                error(template).contains("not in a value position"),
                "{template}"
            );
        }
        assert!(error("A = {x}b").contains("space after"));
        assert!(error("A = {x}'b'").contains("space after"));
    }

    #[test]
    fn placeholders_in_quotes_are_refused() {
        assert!(error("A LIKE '%{x}%'").contains("inside quotes"));
        assert!(error("A = '}'").contains("inside quotes"));
        // The escaped quote does not end the literal.
        assert!(error(r"A = 'O\'{x}'").contains("inside quotes"));
    }

    #[test]
    fn literals_and_braces_pass_through() {
        assert_eq!(
            parse_template(r"A = 'it\'s (:{{}}' AND B = {{"),
            Ok(vec![text(r"A = 'it\'s (:{}' AND B = {")])
        );
        assert_eq!(
            parse_template("A = {x} AND B = 1"),
            Ok(vec![text("A = "), bind("x", false), text(" AND B = 1")])
        );
    }

    #[test]
    fn unbalanced_templates_are_refused() {
        assert!(error("A = 'b").contains("closing quote"));
        assert!(error(r"A = 'b\'").contains("closing quote"));
        assert!(error("(A = 1").contains("no closing `)`"));
        assert!(error("A = 1)").contains("no opening `(`"));
        assert!(error("A = {x").contains("no closing `}`"));
        assert!(error("A = x}").contains("no opening `{`"));
        assert!(error("").contains("empty"));
    }

    #[test]
    fn placeholder_names_are_identifiers() {
        assert!(error("A = {}").contains("are named"));
        assert!(error("A = {a.b}").contains("value = a.b"));
        assert!(error("A = { x }").contains("not a variable name"));
        assert!(error("A = {self}").contains("not a variable name"));
    }

    #[test]
    fn arguments_are_checked() {
        let unused = expand_str(r#"force; "A = {x}", x = 1, y = 2"#);
        assert_eq!(unused, Err("`y` is not used in the query".to_owned()));
        let twice = expand_str(r#"force; "A = {x}", x = 1, x = 2"#);
        assert_eq!(twice, Err("`x` is set twice".to_owned()));
        let positional = expand_str(r#"force; "A = {x}", 1"#);
        assert!(matches!(positional, Err(e) if e.contains("are named")));
        let equality = expand_str(r#"force; "A = {x}", x == 1"#);
        assert!(matches!(equality, Err(e) if e.contains("are named")));
        let not_literal = expand_str("force; query");
        assert!(matches!(not_literal, Err(e) if e.contains("string literal")));
    }

    #[test]
    fn a_repeated_argument_is_evaluated_once() -> std::result::Result<(), String> {
        let out = expand_str(r#"force; "A = {x} OR B = {x}", x = next(),"#)?;
        assert_eq!(out.matches("next ()").count(), 1, "{out}");
        assert_eq!(out.matches("Part :: Value (arg0)").count(), 2, "{out}");
        Ok(())
    }
}
