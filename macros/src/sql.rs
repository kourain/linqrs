//! `sql!`: SQL text with Rust values in braces, each of which becomes a parameter.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, LitStr, Token};

/// The text, and the values of its `{}`.
pub struct Input {
    text: LitStr,
    values: Vec<Expr>,
}

impl Parse for Input {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        if !input.peek(LitStr) {
            return Err(input.error("`sql!` starts with SQL in quotes; `RawSql::trusted` takes text that is made at run time"));
        }
        let text = input.parse()?;
        let mut values = Vec::new();
        if !input.is_empty() {
            input.parse::<Token![,]>()?;
            values.extend(Punctuated::<Expr, Token![,]>::parse_terminated(input)?);
        }
        Ok(Input { text, values })
    }
}

pub fn expand(input: Input) -> syn::Result<TokenStream> {
    let source = input.text.value();
    let error = |message: &str| syn::Error::new(input.text.span(), message);
    let mut values = input.values.into_iter();
    let mut pieces = Vec::new();
    let mut text = String::new();
    // The quote that is open at this place of the text.
    let mut quote = None;
    let mut rest = source.as_str();
    while let Some(ch) = rest.chars().next() {
        if let Some(length) = comment(rest).filter(|_| quote.is_none()) {
            text.push_str(&rest[..length]);
            rest = &rest[length..];
            continue;
        }
        if rest.starts_with("{{") || rest.starts_with("}}") {
            text.push(ch);
            rest = &rest[2..];
            continue;
        }
        if ch == '}' {
            return Err(error("this `}` closes nothing: a brace in the SQL is written `}}`"));
        }
        if ch == '{' {
            if quote.is_some() {
                return Err(error("a value in quotes would be text of the SQL, not a parameter: write `{name}` without quotes, and `{{` for a brace"));
            }
            let (content, after) = braces(&rest[1..]).ok_or_else(|| error("`{` starts a value, as in `{name}` or `{}`: a brace in the SQL is written `{{`"))?;
            let value = if content.trim().is_empty() {
                values.next().ok_or_else(|| error("a `{}` has no value: pass it after the SQL, or write it in the braces"))?
            } else {
                LitStr::new(content, input.text.span()).parse()?
            };
            if !text.is_empty() {
                pieces.push(text_piece(&std::mem::take(&mut text)));
            }
            pieces.push(quote_spanned!(value.span()=> ::linqrs::query::macro_support::sql_argument(&(#value))));
            rest = after;
            continue;
        }
        if quote.is_none() && is_placeholder(rest, &text) {
            return Err(error("a parameter is written `{}` or `{name}`: `sql!` numbers the placeholders itself"));
        }
        quote = match quote {
            None if matches!(ch, '\'' | '"' | '`') => Some(ch),
            Some(open) if open == ch => None,
            quote => quote,
        };
        text.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    if let Some(value) = values.next() {
        return Err(syn::Error::new(value.span(), "no `{}` in the SQL takes this value"));
    }
    if !text.is_empty() {
        pieces.push(text_piece(&text));
    }
    Ok(quote!(::linqrs::query::macro_support::sql([#(#pieces),*])))
}

fn text_piece(text: &str) -> TokenStream {
    quote!(::linqrs::query::macro_support::sql_text(#text))
}

/// The length of the comment that `rest` starts with. A comment stays as it is, so that a line with
/// parameters can be commented out.
fn comment(rest: &str) -> Option<usize> {
    let end = if rest.starts_with("--") {
        "\n"
    } else if rest.starts_with("/*") {
        "*/"
    } else {
        return None;
    };
    Some(rest[2..].find(end).map_or(rest.len(), |found| 2 + found + end.len()))
}

/// The expression between a `{` that is open and its `}`, and what follows: the expression may have
/// braces of its own.
fn braces(rest: &str) -> Option<(&str, &str)> {
    let mut ends = rest.match_indices('}').map(|(end, _)| (&rest[..end], &rest[end + 1..]));
    ends.find(|(content, _)| content.trim().is_empty() || syn::parse_str::<Expr>(content).is_ok())
}

/// Whether `rest` starts with a placeholder of a database, `?` or `$1`, for which no value would be
/// bound. PostgreSQL has operators on JSON that start with `?` and stand before their operand.
fn is_placeholder(rest: &str, before: &str) -> bool {
    if let Some(after) = rest.strip_prefix('?') {
        let is_operator = after.starts_with(['|', '&']) && !after.starts_with("||");
        return !is_operator && !after.trim_start().starts_with(['\'', '{', '(']);
    }
    rest.strip_prefix('$').is_some_and(|after| after.starts_with(|ch: char| ch.is_ascii_digit())) && !before.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_')
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn expanded(input: Input) -> String {
        expand(input).unwrap().to_string().replace(":: linqrs :: query :: macro_support :: ", "").replace(' ', "")
    }

    fn error(input: Input) -> String {
        expand(input).expect_err("an error").to_string()
    }

    #[test]
    fn text_and_values_alternate() {
        assert_eq!(expanded(parse_quote!("a = {x} AND b = {}", y + 1)), r#"sql([sql_text("a="),sql_argument(&(x)),sql_text("ANDb="),sql_argument(&(y+1))])"#);
        assert_eq!(expanded(parse_quote!("{}{ order }", names[0],)), "sql([sql_argument(&(names[0])),sql_argument(&(order))])");
        assert_eq!(expanded(parse_quote!("")), "sql([])");
        // An expression with braces and quotes of its own.
        assert_eq!(expanded(parse_quote!(r#"{Id { of: "}" }.number()} ;"#)), r#"sql([sql_argument(&(Id{of:"}"}.number())),sql_text(";")])"#);
    }

    #[test]
    fn quotes_and_comments_are_text() {
        assert_eq!(expanded(parse_quote!("'{{?}}' \"$1\" `?` 'it''s ?'")), r#"sql([sql_text("'{?}'\"$1\"`?`'it''s?'")])"#);
        assert_eq!(expanded(parse_quote!("1 /* {x} don't ? */ + {y} -- {} $1\n+ 2")), r#"sql([sql_text("1/*{x}don't?*/+"),sql_argument(&(y)),sql_text("--{}$1\n+2")])"#);
    }

    #[test]
    fn a_value_in_quotes_is_an_error() {
        for input in [parse_quote!("name = '{name}'"), parse_quote!("name LIKE '%{}%'", name), parse_quote!(r#""{column}""#), parse_quote!(r#"json('{"a": 1}')"#)] {
            assert_eq!(error(input), "a value in quotes would be text of the SQL, not a parameter: write `{name}` without quotes, and `{{` for a brace");
        }
    }

    #[test]
    fn braces_that_do_not_match_are_errors() {
        assert_eq!(error(parse_quote!("a = {x")), "`{` starts a value, as in `{name}` or `{}`: a brace in the SQL is written `{{`");
        assert_eq!(error(parse_quote!("a = {x:?}")), "`{` starts a value, as in `{name}` or `{}`: a brace in the SQL is written `{{`");
        assert_eq!(error(parse_quote!("a = x}")), "this `}` closes nothing: a brace in the SQL is written `}}`");
        assert_eq!(error(parse_quote!("a = {} AND b = {}", x)), "a `{}` has no value: pass it after the SQL, or write it in the braces");
        assert_eq!(error(parse_quote!("a = {0}", x)), "no `{}` in the SQL takes this value");
    }

    /// A driver may bind `NULL` to a placeholder without a value, and report nothing.
    #[test]
    fn placeholders_of_a_database_are_errors() {
        for input in [parse_quote!("a = ?"), parse_quote!("a = ?1", x), parse_quote!("a IN (?, ?)"), parse_quote!("a LIKE ?||'%'"), parse_quote!("a = $1 OR b = $2", x, y), parse_quote!("LIMIT ? OFFSET ?")] {
            assert_eq!(error(input), "a parameter is written `{}` or `{name}`: `sql!` numbers the placeholders itself");
        }
        // The operators of PostgreSQL on JSON, and a name with a `$`.
        for input in [parse_quote!("a ? 'key'"), parse_quote!("a ?| array['b']"), parse_quote!("a ?& {keys}"), parse_quote!("a ? {key}"), parse_quote!("a @? '$.b'"), parse_quote!("a$1 = $$text$$")] {
            assert!(expand(input).is_ok());
        }
    }

    #[test]
    fn the_sql_is_a_literal() {
        let error = syn::parse_str::<Input>("text, 1").err().expect("an error");
        assert_eq!(error.to_string(), "`sql!` starts with SQL in quotes; `RawSql::trusted` takes text that is made at run time");
    }
}
