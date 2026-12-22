use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Fields, LitStr};

pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let ident = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(input.generics.span(), "`#[derive(Entity)]` does not support generic structs"));
    }
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => return Err(syn::Error::new(ident.span(), "`#[derive(Entity)]` needs a struct with named fields")),
        },
        _ => return Err(syn::Error::new(ident.span(), "`#[derive(Entity)]` supports structs only")),
    };

    let table = match name_attribute(&input.attrs, "table")? {
        Some(table) => table,
        None => snake_case(&ident.unraw().to_string()),
    };
    let columns_ident = format_ident!("{}Columns", ident);
    let vis = &input.vis;

    let mut handle_fields = Vec::new();
    let mut handle_values = Vec::new();
    let mut column_names = Vec::new();
    for field in fields {
        let name = field.ident.as_ref().expect("named field");
        let column = match name_attribute(&field.attrs, "column")? {
            Some(column) => column,
            None => name.unraw().to_string(),
        };
        let field_vis = &field.vis;
        let ty = &field.ty;
        handle_fields.push(quote!(#field_vis #name: ::linqrs::query::Column<#ty>));
        handle_values.push(quote!(#name: ::linqrs::query::Column::new(#column).in_table(table)));
        column_names.push(column);
    }

    let doc = format!("Column handles of [`{ident}`] for query closures.");
    Ok(quote! {
        #[doc = #doc]
        #[derive(Debug, Clone, Copy)]
        #vis struct #columns_ident {
            #(#handle_fields,)*
        }

        impl ::linqrs::query::Entity for #ident {
            type Columns = #columns_ident;

            const TABLE: &'static str = #table;
            const COLUMNS: &'static [&'static str] = &[#(#column_names),*];

            fn columns_in(table: ::core::option::Option<u8>) -> Self::Columns {
                #columns_ident {
                    #(#handle_values,)*
                }
            }
        }
    })
}

fn name_attribute(attrs: &[Attribute], key: &str) -> syn::Result<Option<String>> {
    let mut found = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("entity")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident(key) {
                found = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else {
                Err(meta.error(format!("expected `{key} = \"...\"`")))
            }
        })?;
    }
    Ok(found)
}

fn snake_case(name: &str) -> String {
    let mut snake = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if ch.is_uppercase() {
            if index > 0 {
                snake.push('_');
            }
            snake.extend(ch.to_lowercase());
        } else {
            snake.push(ch);
        }
    }
    snake
}
