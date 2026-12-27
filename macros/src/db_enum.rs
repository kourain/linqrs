use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Fields, LitStr};

pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let ident = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new(ident.span(), "`#[derive(DbEnum)]` supports enums only"));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(input.generics.span(), "`#[derive(DbEnum)]` does not support generic enums"));
    }
    if data.variants.is_empty() {
        return Err(syn::Error::new(ident.span(), "`#[derive(DbEnum)]` needs an enum with a variant"));
    }
    let is_text = is_text(&input.attrs)?;

    let mut variants = Vec::new();
    let mut names: Vec<LitStr> = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new(variant.span(), "a column holds one value, so a variant of `#[derive(DbEnum)]` cannot have fields"));
        }
        let name = match variant_name(&variant.attrs)? {
            Some(name) if !is_text => return Err(syn::Error::new(name.span(), "a variant is stored as its number; `#[db_enum(text)]` on the enum stores its name")),
            Some(name) => name,
            None => LitStr::new(&variant.ident.unraw().to_string(), variant.ident.span()),
        };
        if names.iter().any(|other| other.value() == name.value()) {
            return Err(syn::Error::new(name.span(), format!("another variant is stored as `{}`", name.value())));
        }
        variants.push(&variant.ident);
        names.push(name);
    }
    let positions = 0..variants.len();
    let numbers = quote!(&[#(Self::#variants as i128),*]);

    let store = if is_text { quote!(::linqrs::query::StoreType::Text) } else { quote!(::linqrs::query::macro_support::enum_store(#numbers)) };
    let (sql_type, values, position, conversion) = if is_text {
        let values: Vec<_> = names.iter().map(|name| quote!(Text(::std::string::String::from(#name)))).collect();
        ("TEXT", values, quote!(variant_of_text(&value, #numbers, &[#(#names),*])), quote!())
    } else {
        let values = variants.iter().map(|variant| quote!(Int(Self::#variant as i64))).collect();
        // A constant is evaluated wherever the enum is, so that a number that no column holds
        // does not compile. A variant may be deprecated while rows still hold it.
        let checks = variants.iter().map(|variant| quote_spanned!(variant.span()=> ::linqrs::query::macro_support::check_variant_number(#ident::#variant as i128);));
        let conversion = quote! {
            #[allow(deprecated)]
            const _: () = { #(#checks)* };

            impl ::linqrs::query::macro_support::AsNumber for #ident {
                const TYPE: ::linqrs::query::NumberType = ::linqrs::query::NumberType::BigInt;
            }
        };
        ("INTEGER", values, quote!(variant_of_number(&value, #numbers)), conversion)
    };

    Ok(quote! {
        impl ::linqrs::query::SqlValue<#ident> for #ident {
            fn to_value(&self) -> ::linqrs::query::Value {
                match self {
                    #(Self::#variants => ::linqrs::query::Value::#values,)*
                }
            }
        }

        impl ::linqrs::query::FromValue for #ident {
            const SQL_TYPE: &'static str = #sql_type;
            #[allow(deprecated)]
            const STORE: ::linqrs::query::StoreType = #store;

            fn from_value(value: ::linqrs::query::Value) -> ::core::result::Result<Self, ::linqrs::query::Value> {
                match ::linqrs::query::macro_support::#position {
                    #(::core::option::Option::Some(#positions) => ::core::result::Result::Ok(Self::#variants),)*
                    _ => ::core::result::Result::Err(value),
                }
            }
        }

        #conversion
    })
}

/// Whether the enum has `#[db_enum(text)]`.
fn is_text(attrs: &[Attribute]) -> syn::Result<bool> {
    let mut found = false;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("db_enum")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("text") {
                found = true;
                Ok(())
            } else {
                Err(meta.error("expected `text`"))
            }
        })?;
    }
    Ok(found)
}

/// The name of `#[db_enum(name = "...")]` on a variant.
fn variant_name(attrs: &[Attribute]) -> syn::Result<Option<LitStr>> {
    let mut found = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("db_enum")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                found = Some(meta.value()?.parse()?);
                Ok(())
            } else {
                Err(meta.error("expected `name = \"...\"`"))
            }
        })?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn error(input: DeriveInput) -> String {
        expand(&input).unwrap_err().to_string()
    }

    #[test]
    fn what_no_column_holds_is_an_error() {
        assert_eq!(error(parse_quote!(struct Price(i64);)), "`#[derive(DbEnum)]` supports enums only");
        assert_eq!(error(parse_quote!(enum Status<const N: usize> { Open })), "`#[derive(DbEnum)]` does not support generic enums");
        assert_eq!(error(parse_quote!(enum Status {})), "`#[derive(DbEnum)]` needs an enum with a variant");
        for input in [parse_quote!(enum Status { Open, Closed(i64) }), parse_quote!(enum Status { Open, Closed { at: i64 } }), parse_quote!(enum Status { Open, Closed() })] {
            assert_eq!(error(input), "a column holds one value, so a variant of `#[derive(DbEnum)]` cannot have fields");
        }
    }

    /// The compiler knows the numbers, not the macro: it evaluates a check of each that is stored.
    #[test]
    fn numbers_that_are_stored_are_checked() {
        let checks = |input: DeriveInput| expand(&input).unwrap().to_string().matches("check_variant_number").count();
        assert_eq!(checks(parse_quote!(#[repr(u64)] enum Mask { None, All = u64::MAX })), 2);
        assert_eq!(checks(parse_quote!(#[repr(u64)] #[db_enum(text)] enum Mask { None, All = u64::MAX })), 0);
    }

    #[test]
    fn options_that_do_nothing_are_errors() {
        assert_eq!(error(parse_quote!(#[db_enum(string)] enum Status { Open })), "expected `text`");
        assert_eq!(error(parse_quote!(#[db_enum(text)] enum Status { #[db_enum(rename = "open")] Open })), "expected `name = \"...\"`");
        assert_eq!(
            error(parse_quote!(enum Status { #[db_enum(name = "open")] Open })),
            "a variant is stored as its number; `#[db_enum(text)]` on the enum stores its name"
        );
    }

    #[test]
    fn two_variants_cannot_have_one_name() {
        assert_eq!(error(parse_quote!(#[db_enum(text)] enum Status { Open, #[db_enum(name = "Open")] New })), "another variant is stored as `Open`");
        assert!(expand(&parse_quote!(#[db_enum(text)] enum Status { Open, #[db_enum(name = "open")] New })).is_ok());
    }
}
