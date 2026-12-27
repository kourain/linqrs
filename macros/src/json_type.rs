//! `#[derive(JsonType)]`: a struct or an enum in a JSON document, with the names that `serde` gives it.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Expr, Fields, LitStr, Token, token};

/// What `serde` is told about a type, a field or a variant, as far as it changes the document.
#[derive(Default)]
struct Serde {
    rename: Option<String>,
    rename_all: Option<LitStr>,
    flatten: bool,
    /// Whether the document has nothing for it, or what a function makes of it.
    hidden: bool,
    /// Options with which the document is another one than the fields tell.
    other: Option<(proc_macro2::Span, String)>,
}

impl Serde {
    fn of(attributes: &[Attribute]) -> syn::Result<Self> {
        let mut found = Serde::default();
        for attribute in attributes.iter().filter(|attribute| attribute.path().is_ident("serde")) {
            attribute.parse_nested_meta(|meta| {
                let name = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
                match name.as_str() {
                    "rename" => found.rename = written(meta.input)?.map(|name| name.value()),
                    "rename_all" => found.rename_all = written(meta.input)?,
                    "flatten" => found.flatten = true,
                    "skip" | "skip_serializing" => found.hidden = true,
                    "with" | "serialize_with" | "getter" => {
                        found.hidden = true;
                        meta.value()?.parse::<Expr>()?;
                    }
                    "into" | "tag" | "content" | "untagged" | "remote" => {
                        found.other = Some((meta.path.span(), name));
                        ignore(meta.input)?;
                    }
                    _ => ignore(meta.input)?,
                }
                Ok(())
            })?;
        }
        Ok(found)
    }
}

/// The name of `rename = "..."` or `rename(serialize = "...", deserialize = "...")` in what is written.
fn written(input: ParseStream) -> syn::Result<Option<LitStr>> {
    if input.peek(Token![=]) {
        input.parse::<Token![=]>()?;
        return input.parse().map(Some);
    }
    let (content, mut found);
    syn::parenthesized!(content in input);
    found = None;
    for option in Punctuated::<syn::MetaNameValue, Token![,]>::parse_terminated(&content)? {
        if let (true, Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(name), .. })) = (option.path.is_ident("serialize"), option.value) {
            found = Some(name);
        }
    }
    Ok(found)
}

/// Goes over the value of an option.
fn ignore(input: ParseStream) -> syn::Result<()> {
    if input.peek(Token![=]) {
        input.parse::<Token![=]>()?;
        input.parse::<Expr>()?;
    } else if input.peek(token::Paren) {
        input.parse::<proc_macro2::Group>()?;
    }
    Ok(())
}

/// `name`, of a field in `snake_case` or of a variant in `PascalCase`, as the `rule` of `serde` writes it.
fn renamed(name: &str, rule: &LitStr, is_variant: bool) -> syn::Result<String> {
    let snake = if is_variant {
        let mut snake = String::new();
        for (position, letter) in name.char_indices() {
            if position > 0 && letter.is_uppercase() {
                snake.push('_');
            }
            snake.push(letter.to_ascii_lowercase());
        }
        snake
    } else {
        name.to_owned()
    };
    let pascal = || {
        if is_variant {
            return name.to_owned();
        }
        let mut is_first = true;
        let mut pascal = String::new();
        for letter in name.chars() {
            match letter {
                '_' => is_first = true,
                letter if std::mem::take(&mut is_first) => pascal.push(letter.to_ascii_uppercase()),
                letter => pascal.push(letter),
            }
        }
        pascal
    };
    Ok(match rule.value().as_str() {
        "lowercase" if is_variant => name.to_ascii_lowercase(),
        "lowercase" => name.to_owned(),
        "UPPERCASE" => name.to_ascii_uppercase(),
        "PascalCase" => pascal(),
        "camelCase" => {
            let pascal = pascal();
            let first = pascal.chars().next().map_or(0, char::len_utf8);
            pascal[..first].to_ascii_lowercase() + &pascal[first..]
        }
        "snake_case" => snake,
        "SCREAMING_SNAKE_CASE" => snake.to_ascii_uppercase(),
        "kebab-case" => snake.replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => snake.to_ascii_uppercase().replace('_', "-"),
        _ => return Err(syn::Error::new(rule.span(), "`serde` has no such rule for names")),
    })
}

pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(input.generics.span(), "`#[derive(JsonType)]` does not support generic types"));
    }
    let serde = Serde::of(&input.attrs)?;
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => expand_struct(input, &serde, fields),
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => {
                let (ident, ty) = (&input.ident, &fields.unnamed[0].ty);
                Ok(quote! {
                    impl ::linqrs::query::macro_support::JsonPart for #ident {
                        type Type = <#ty as ::linqrs::query::macro_support::JsonPart>::Type;
                        type Element = ::linqrs::query::macro_support::JsonColumn<#ident>;

                        fn element(place: &::linqrs::query::macro_support::JsonPlace) -> Self::Element {
                            place.flattened()
                        }
                    }
                })
            }
            _ => Err(syn::Error::new(input.ident.span(), "`#[derive(JsonType)]` needs a struct with named fields or one field, or an enum")),
        },
        Data::Enum(data) => expand_enum(input, &serde, data),
        Data::Union(_) => Err(syn::Error::new(input.ident.span(), "`#[derive(JsonType)]` is for structs and enums")),
    }
}

/// `name` in a path, whose quotes no database escapes in the same way.
fn check_name(name: &str, span: proc_macro2::Span) -> syn::Result<()> {
    if name.contains(['\'', '"', '\\', '\0', '{', '}']) {
        return Err(syn::Error::new(span, format!("a query cannot name the field `{name}` of a document")));
    }
    Ok(())
}

fn expand_struct(input: &DeriveInput, serde: &Serde, fields: &syn::FieldsNamed) -> syn::Result<TokenStream> {
    if let Some((span, option)) = serde.other.as_ref().filter(|(_, option)| matches!(option.as_str(), "into" | "remote")) {
        return Err(syn::Error::new(*span, format!("with `{option}`, the document does not have the fields of the struct")));
    }
    let (ident, vis, handle) = (&input.ident, &input.vis, format_ident!("{}JsonFields", input.ident));
    let (mut items, mut values) = (Vec::new(), Vec::new());
    for field in &fields.named {
        let (name, ty, visibility, own) = (field.ident.as_ref().expect("named field"), &field.ty, &field.vis, Serde::of(&field.attrs)?);
        if own.hidden {
            continue;
        }
        items.push(quote!(#visibility #name: ::linqrs::query::macro_support::JsonColumn<#ty>));
        if own.flatten {
            values.push(quote!(#name: place.flattened()));
            continue;
        }
        let plain = name.unraw().to_string();
        let written = match (own.rename, &serde.rename_all) {
            (Some(name), _) => name,
            (None, Some(rule)) => renamed(&plain, rule, false)?,
            (None, None) => plain,
        };
        check_name(&written, name.span())?;
        values.push(quote!(#name: place.field(#written)));
    }
    Ok(quote! {
        #[doc(hidden)]
        #[derive(Debug, Clone, Copy)]
        #[allow(dead_code)]
        #vis struct #handle { #(#items,)* }

        impl ::linqrs::query::JsonType for #ident {
            type Fields = #handle;

            fn fields(place: &::linqrs::query::macro_support::JsonPlace) -> #handle {
                #handle { #(#values,)* }
            }
        }

        impl ::linqrs::query::macro_support::JsonPart for #ident {
            type Type = ::linqrs::query::Json<#ident>;
            type Element = #handle;

            fn element(place: &::linqrs::query::macro_support::JsonPlace) -> #handle {
                <#ident as ::linqrs::query::JsonType>::fields(place)
            }
        }
    })
}

fn expand_enum(input: &DeriveInput, serde: &Serde, data: &syn::DataEnum) -> syn::Result<TokenStream> {
    if let Some((span, option)) = &serde.other {
        return Err(syn::Error::new(*span, format!("with `{option}`, the document does not have the name of the variant")));
    }
    if data.variants.is_empty() {
        return Err(syn::Error::new(input.ident.span(), "an enum without variants has no values"));
    }
    let (ident, mut variants, mut names) = (&input.ident, Vec::new(), Vec::new());
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new(variant.span(), "a variant with fields is no single value in a document: derive `JsonType` for the struct in it"));
        }
        let (own, plain) = (Serde::of(&variant.attrs)?, variant.ident.unraw().to_string());
        let name = match (own.rename, &serde.rename_all) {
            (Some(name), _) => name,
            (None, Some(rule)) => renamed(&plain, rule, true)?,
            (None, None) => plain,
        };
        variants.push(&variant.ident);
        names.push(name);
    }
    let positions = 0..variants.len();
    let conflict = quote_spanned!(ident.span()=> ::linqrs::query::SqlValue<#ident>);
    Ok(quote! {
        impl #conflict for #ident {
            fn to_value(&self) -> ::linqrs::query::Value {
                ::linqrs::query::Value::Text(::std::string::String::from(match self {
                    #(Self::#variants => #names,)*
                }))
            }
        }

        impl ::linqrs::query::FromValue for #ident {
            const SQL_TYPE: &'static str = "TEXT";
            const STORE: ::linqrs::query::StoreType = ::linqrs::query::StoreType::Text;

            fn from_value(value: ::linqrs::query::Value) -> ::core::result::Result<Self, ::linqrs::query::Value> {
                match ::linqrs::query::macro_support::variant_of_name(&value, &[#(#names),*]) {
                    #(::core::option::Option::Some(#positions) => ::core::result::Result::Ok(Self::#variants),)*
                    _ => ::core::result::Result::Err(value),
                }
            }
        }

        impl ::linqrs::query::macro_support::JsonPart for #ident {
            type Type = #ident;
            type Element = ::linqrs::query::macro_support::JsonColumn<#ident>;

            fn element(place: &::linqrs::query::macro_support::JsonPlace) -> Self::Element {
                place.flattened()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn expanded(input: DeriveInput) -> String {
        expand(&input).unwrap().to_string().replace(' ', "")
    }

    fn error(input: DeriveInput) -> String {
        expand(&input).unwrap_err().to_string()
    }

    /// The rules of `serde_derive`, for fields and for variants.
    #[test]
    fn names_are_those_of_serde() {
        let rules = ["lowercase", "UPPERCASE", "PascalCase", "camelCase", "snake_case", "SCREAMING_SNAKE_CASE", "kebab-case", "SCREAMING-KEBAB-CASE"];
        let all = |name: &str, is_variant| rules.map(|rule| renamed(name, &LitStr::new(rule, proc_macro2::Span::call_site()), is_variant).unwrap());
        assert_eq!(all("very_tasty", false), ["very_tasty", "VERY_TASTY", "VeryTasty", "veryTasty", "very_tasty", "VERY_TASTY", "very-tasty", "VERY-TASTY"]);
        assert_eq!(all("VeryTasty", true), ["verytasty", "VERYTASTY", "VeryTasty", "veryTasty", "very_tasty", "VERY_TASTY", "very-tasty", "VERY-TASTY"]);
        assert!(renamed("a", &LitStr::new("Title", proc_macro2::Span::call_site()), false).is_err());
    }

    #[test]
    fn options_of_serde_change_the_fields() {
        let fields = expanded(parse_quote!(
            #[serde(rename_all(serialize = "camelCase", deserialize = "lowercase"), deny_unknown_fields, default)]
            struct Details {
                first_name: String,
                #[serde(rename(serialize = "no", deserialize = "nr"), default = "five")]
                number: i32,
                #[serde(flatten)]
                rest: Rest,
                #[serde(skip)]
                hidden: i32,
                #[serde(with = "module")]
                made: Date,
                r#type: String,
            }
        ));
        for part in [r#"first_name:place.field("firstName")"#, r#"number:place.field("no")"#, "rest:place.flattened()", r#"r#type:place.field("type")"#] {
            assert!(fields.contains(part), "{part} in {fields}");
        }
        assert!(!fields.contains("hidden:") && !fields.contains("made:"), "{fields}");
        let names = expanded(parse_quote!(#[serde(rename_all = "kebab-case")] enum Kind { VeryPlain, #[serde(rename = "x", alias = "y")] Odd }));
        assert!(names.contains(r#"Self::VeryPlain=>"very-plain""#) && names.contains(r#"Self::Odd=>"x""#), "{names}");
    }

    #[test]
    fn what_a_query_cannot_ask_is_an_error() {
        assert_eq!(error(parse_quote!(struct Point(i32, i32);)), "`#[derive(JsonType)]` needs a struct with named fields or one field, or an enum");
        assert_eq!(error(parse_quote!(struct Of<T> { value: T })), "`#[derive(JsonType)]` does not support generic types");
        assert_eq!(error(parse_quote!(struct Quoted { #[serde(rename = "it's")] it: i32 })), "a query cannot name the field `it's` of a document");
        assert_eq!(error(parse_quote!(#[serde(into = "String")] struct Text { it: i32 })), "with `into`, the document does not have the fields of the struct");
        assert_eq!(error(parse_quote!(enum Paid { Cash, Card { number: String } })), "a variant with fields is no single value in a document: derive `JsonType` for the struct in it");
        assert_eq!(error(parse_quote!(#[serde(tag = "kind")] enum Paid { Cash })), "with `tag`, the document does not have the name of the variant");
    }
}
