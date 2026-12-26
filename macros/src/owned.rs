//! `#[derive(Owned)]`: a struct or enum whose fields are columns of the entity that has it.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Field, Fields, Ident, LitStr, Token, Type, Visibility};

use crate::entity::{option_type, snake_case};

/// A field that is owned: its name, its type, and what its columns start with.
pub struct OwnedField<'a> {
    pub vis: &'a Visibility,
    pub name: &'a Ident,
    pub ty: &'a Type,
    pub prefix: String,
}

impl OwnedField<'_> {
    pub fn field(&self) -> TokenStream {
        let (vis, name, ty) = (self.vis, self.name, self.ty);
        quote!(#vis #name: ::linqrs::query::macro_support::OwnedColumns<#ty>)
    }

    fn list(&self) -> TokenStream {
        let (inner, optional, prefix) = (option_type(self.ty).unwrap_or(self.ty), option_type(self.ty).is_some(), &self.prefix);
        list(prefix, quote!(<#inner as ::linqrs::query::Owned>), optional)
    }

    pub fn read(&self) -> TokenStream {
        let (name, ty) = (self.name, self.ty);
        quote_spanned!(ty.span()=> #name: <#ty as ::linqrs::query::macro_support::OwnedField>::read_from(row)?)
    }
}

fn list(prefix: &str, owned: TokenStream, optional: bool) -> TokenStream {
    quote! {
        ::linqrs::query::macro_support::Columns {
            prefix: #prefix,
            names: #owned::COLUMNS,
            types: #owned::COLUMN_TYPES,
            zeros: #owned::COLUMN_ZEROS,
            stores: #owned::COLUMN_STORES,
            optional: #optional,
        }
    }
}

/// The columns of the struct itself, and then those of its owned fields.
pub fn lists(names: &[String], types: &[TokenStream], zeros: &[TokenStream], stores: &[TokenStream], owned: &[OwnedField<'_>]) -> TokenStream {
    let owned = owned.iter().map(OwnedField::list);
    quote! {
        &[
            ::linqrs::query::macro_support::Columns { prefix: "", names: &[#(#names),*], types: &[#(#types),*], zeros: &[#(#zeros),*], stores: &[#(#stores),*], optional: false },
            #(#owned),*
        ]
    }
}

/// The names of the columns of `lists`, as a constant expression.
pub fn names_of(lists: &TokenStream) -> TokenStream {
    quote! {{
        const LISTS: &[::linqrs::query::macro_support::Columns] = #lists;
        const BYTES: [u8; ::linqrs::query::macro_support::size(LISTS)] = ::linqrs::query::macro_support::bytes(LISTS);
        const NAMES: [&'static str; ::linqrs::query::macro_support::count(LISTS)] = ::linqrs::query::macro_support::names(LISTS, &BYTES);
        ::linqrs::query::macro_support::check_names(&NAMES);
        &NAMES
    }}
}

/// The same for their types or zeros.
pub fn others_of(lists: &TokenStream, function: &str, ty: TokenStream) -> TokenStream {
    let function = format_ident!("{function}");
    quote! {{
        const LISTS: &[::linqrs::query::macro_support::Columns] = #lists;
        const ALL: [#ty; ::linqrs::query::macro_support::count(LISTS)] = ::linqrs::query::macro_support::#function(LISTS);
        &ALL
    }}
}

fn constants(lists: &TokenStream) -> TokenStream {
    let names = names_of(lists);
    let types = others_of(lists, "types", quote!((&'static str, bool)));
    let zeros = others_of(lists, "zeros", quote!(::core::option::Option<&'static str>));
    let stores = others_of(lists, "stores", quote!(::linqrs::query::StoreType));
    quote! {
        const COLUMN_STORES: &'static [::linqrs::query::StoreType] = #stores;
        const COLUMNS: &'static [&'static str] = #names;
        const COLUMN_TYPES: &'static [(&'static str, bool)] = #types;
        const COLUMN_ZEROS: &'static [::core::option::Option<&'static str>] = #zeros;
    }
}

/// What the column of a field holds, unless its type is `given`.
pub fn store_of(given: bool, ty: &Type) -> TokenStream {
    if given { quote!(::linqrs::query::StoreType::Given) } else { quote!(<#ty as ::linqrs::query::FromRow>::STORE) }
}

/// The options of `#[owned(...)]`.
#[derive(Default)]
struct Options {
    column: Option<LitStr>,
    sql_type: Option<LitStr>,
    owned: bool,
    name: Option<LitStr>,
}

impl Options {
    fn parse(attributes: &[Attribute], allowed: &[&str]) -> syn::Result<Self> {
        let mut found = Options::default();
        for attribute in attributes.iter().filter(|attribute| attribute.path().is_ident("owned")) {
            attribute.parse_nested_meta(|meta| {
                let name = meta.path.get_ident().map(Ident::to_string).unwrap_or_default();
                if !allowed.contains(&name.as_str()) {
                    return Err(meta.error(format!("expected {}", allowed.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(" or "))));
                }
                match name.as_str() {
                    "owned" => found.owned = true,
                    "column" => found.column = Some(meta.value()?.parse()?),
                    "sql_type" => found.sql_type = Some(meta.value()?.parse()?),
                    _ => found.name = Some(meta.value()?.parse()?),
                }
                Ok(())
            })?;
        }
        Ok(found)
    }
}

/// The fields of a struct or of a variant with names.
struct Parts<'a> {
    names: Vec<&'a Ident>,
    types: Vec<&'a Type>,
    visibilities: Vec<&'a Visibility>,
    columns: Vec<String>,
    sql_types: Vec<TokenStream>,
    zeros: Vec<TokenStream>,
    stores: Vec<TokenStream>,
    owned: Vec<OwnedField<'a>>,
}

impl<'a> Parts<'a> {
    fn of(fields: impl Iterator<Item = &'a Field>) -> syn::Result<Self> {
        let mut parts = Parts { names: Vec::new(), types: Vec::new(), visibilities: Vec::new(), columns: Vec::new(), sql_types: Vec::new(), zeros: Vec::new(), stores: Vec::new(), owned: Vec::new() };
        for field in fields {
            let options = Options::parse(&field.attrs, &["owned", "column", "sql_type"])?;
            let (name, ty) = (field.ident.as_ref().expect("named field"), &field.ty);
            let column = options.column.map_or_else(|| name.unraw().to_string(), |column| column.value());
            if options.owned {
                parts.owned.push(OwnedField { vis: &field.vis, name, ty, prefix: column });
                continue;
            }
            parts.stores.push(store_of(options.sql_type.is_some(), ty));
            let sql_type = options.sql_type.map_or_else(|| quote!(<#ty as ::linqrs::query::FromRow>::SQL_TYPE), |sql_type| quote!(#sql_type));
            parts.sql_types.push(quote!((#sql_type, <#ty as ::linqrs::query::FromRow>::NULLABLE)));
            parts.zeros.push(quote!(<#ty as ::linqrs::query::FromRow>::SQL_ZERO));
            parts.names.push(name);
            parts.types.push(ty);
            parts.visibilities.push(&field.vis);
            parts.columns.push(column);
        }
        Ok(parts)
    }

    fn lists(&self) -> TokenStream {
        lists(&self.columns, &self.sql_types, &self.zeros, &self.stores, &self.owned)
    }

    /// The struct with the columns, which `vis` tells who sees, and its value for the columns from `first` on of
    /// `names`, `table` and `nullable`.
    fn handle(&self, handle: &Ident, vis: &Visibility, public: bool, first: &TokenStream) -> (TokenStream, TokenStream) {
        let Parts { names, types, visibilities, owned, .. } = self;
        let owned_fields = owned.iter().map(OwnedField::field);
        let positions = 0..names.len();
        let visibilities = visibilities.iter().map(|own| if public { quote!(#vis) } else { quote!(#own) });
        let item = quote! {
            #[doc(hidden)]
            #[derive(Debug, Clone, Copy)]
            #[allow(dead_code)]
            #vis struct #handle {
                #(#visibilities #names: ::linqrs::query::Column<#types>,)*
                #(#owned_fields,)*
            }
        };
        let widths = widths(names.len(), owned);
        let owned_values = owned.iter().zip(widths).map(|(field, width)| {
            let name = field.name;
            quote!(#name: ::linqrs::query::macro_support::OwnedColumns::at(names, #first + #width, table, nullable))
        });
        let value = quote! {
            #handle {
                #(#names: ::linqrs::query::Column::new(names[#first + #positions]).in_table(table).or_missing(nullable),)*
                #(#owned_values,)*
            }
        };
        (item, value)
    }

    /// How many columns there are.
    fn width(&self) -> TokenStream {
        let (count, types) = (self.names.len(), self.owned.iter().map(|field| field.ty));
        quote!((#count #(+ <#types as ::linqrs::query::macro_support::OwnedField>::WIDTH)*))
    }

    /// The fields that are read from `row`.
    fn reads(&self) -> TokenStream {
        let (names, types, owned) = (&self.names, &self.types, self.owned.iter().map(OwnedField::read));
        quote!(#(#names: <#types as ::linqrs::query::FromRow>::from_row(row)?,)* #(#owned,)*)
    }

    /// Adds the fields to `values`, where `field` tells how each one is reached.
    fn writes(&self, field: impl Fn(&Ident) -> TokenStream) -> TokenStream {
        let (types, fields) = (&self.types, self.names.iter().map(|name| field(name)));
        let owned = self.owned.iter().map(|owned| {
            let field = field(owned.name);
            quote!(::linqrs::query::macro_support::OwnedField::write_to(#field, values);)
        });
        quote!(#(values.push(<#types as ::linqrs::query::SqlValue<#types>>::to_value(#fields));)* #(#owned)*)
    }

    /// All fields, for a pattern.
    fn all(&self) -> Vec<&'a Ident> {
        self.names.iter().copied().chain(self.owned.iter().map(|owned| owned.name)).collect()
    }
}

/// Where the columns of each owned field begin, after `count` others.
pub fn widths(count: usize, owned: &[OwnedField<'_>]) -> Vec<TokenStream> {
    let types: Vec<&Type> = owned.iter().map(|field| field.ty).collect();
    (0..owned.len())
        .map(|index| {
            let before = &types[..index];
            quote!((#count #(+ <#before as ::linqrs::query::macro_support::OwnedField>::WIDTH)*))
        })
        .collect()
}

pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(input.generics.span(), "`#[derive(Owned)]` does not support generic types"));
    }
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) if !fields.named.is_empty() => expand_struct(input, Parts::of(fields.named.iter())?),
            _ => Err(syn::Error::new(input.ident.span(), "`#[derive(Owned)]` needs a struct with named fields, or an enum")),
        },
        Data::Enum(data) => expand_enum(input, &data.variants),
        Data::Union(_) => Err(syn::Error::new(input.ident.span(), "`#[derive(Owned)]` is for structs and enums")),
    }
}

fn expand_struct(input: &DeriveInput, parts: Parts<'_>) -> syn::Result<TokenStream> {
    Options::parse(&input.attrs, &[])?;
    let (ident, vis, handle) = (&input.ident, &input.vis, format_ident!("{}Columns", input.ident));
    let constants = constants(&parts.lists());
    let (item, value) = parts.handle(&handle, vis, false, &quote!(0));
    let (reads, writes) = (parts.reads(), parts.writes(|name| quote!(&self.#name)));
    Ok(quote! {
        #item

        impl ::linqrs::query::Owned for #ident {
            type Columns = #handle;
            #constants

            fn columns_at(names: &'static [&'static str], table: ::core::option::Option<u8>, nullable: bool) -> Self::Columns {
                #value
            }

            fn write(&self, values: &mut ::std::vec::Vec<::linqrs::query::Value>) {
                #writes
            }

            fn read(row: &mut ::linqrs::query::RowReader) -> ::core::result::Result<Self, ::linqrs::query::QueryError> {
                ::core::result::Result::Ok(Self { #reads })
            }
        }
    })
}

/// What a variant has.
enum Content<'a> {
    Nothing,
    /// Fields with names.
    Fields(Parts<'a>),
    /// One struct that is `Owned` itself, as in `Card(CardPayment)`.
    Struct(&'a Type),
}

fn expand_enum(input: &DeriveInput, variants: &Punctuated<syn::Variant, Token![,]>) -> syn::Result<TokenStream> {
    Options::parse(&input.attrs, &[])?;
    if variants.is_empty() {
        return Err(syn::Error::new(input.ident.span(), "an enum without variants has no values"));
    }
    let (ident, vis, handle) = (&input.ident, &input.vis, format_ident!("{}Columns", input.ident));
    let (mut items, mut lists, mut fields, mut values, mut methods) = (TokenStream::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut reads, mut writes, mut names, mut tells): (Vec<TokenStream>, Vec<TokenStream>, Vec<String>, Vec<TokenStream>) = Default::default();
    let mut widths: Vec<TokenStream> = Vec::new();
    for variant in variants {
        let options = Options::parse(&variant.attrs, &["name", "column"])?;
        let name = options.name.as_ref().map_or_else(|| variant.ident.unraw().to_string(), LitStr::value);
        if names.contains(&name) {
            return Err(syn::Error::new(variant.span(), format!("another variant is stored as `{name}`")));
        }
        let snake = snake_case(&variant.ident.unraw().to_string());
        let prefix = options.column.map_or_else(|| snake.clone(), |column| column.value());
        let content = match &variant.fields {
            Fields::Unit => Content::Nothing,
            Fields::Named(fields) if fields.named.is_empty() => Content::Nothing,
            Fields::Named(fields) => Content::Fields(Parts::of(fields.named.iter())?),
            Fields::Unnamed(fields) if fields.unnamed.len() == 1 => Content::Struct(&fields.unnamed[0].ty),
            Fields::Unnamed(fields) => return Err(syn::Error::new(fields.span(), "a variant has fields with names, or one struct that derives `Owned`: columns need names")),
        };
        let (own, field) = (&variant.ident, Ident::new_raw(&snake, variant.ident.span()));
        let method = format_ident!("__is_{}", variant.ident.unraw().to_string());
        methods.push(quote! {
            #[doc(hidden)]
            #[allow(non_snake_case)]
            #vis fn #method(&self) -> ::linqrs::query::Expr<bool> {
                ::linqrs::query::macro_support::Is::is(&self.__variant, #name)
            }
        });
        // The column that tells the variant is the first one.
        let before = widths.clone();
        let first = quote!((0 #(+ #before)*));
        let width = match &content {
            Content::Nothing => quote!(0),
            Content::Fields(parts) => parts.width(),
            Content::Struct(ty) => quote!(<#ty as ::linqrs::query::macro_support::OwnedField>::WIDTH),
        };
        let row = quote!(let row = &mut ::linqrs::query::macro_support::variant_row(row, <Self as ::linqrs::query::Owned>::COLUMNS.len() - 1, #first, #width)?;);
        let (pattern, write, read) = match &content {
            Content::Nothing => {
                let (pattern, value) = if matches!(variant.fields, Fields::Unit) { (quote!(), quote!()) } else { (quote!({}), quote!({})) };
                (pattern, quote!(), quote!(#row let _ = row; Self::#own #value))
            }
            Content::Fields(parts) => {
                let columns = format_ident!("{}{}Columns", ident, variant.ident.unraw().to_string());
                let (item, value) = parts.handle(&columns, vis, true, &quote!(1 + #first));
                items.extend(item);
                fields.push(quote!(#vis #field: ::linqrs::query::macro_support::Part<#columns>));
                values.push(quote!(#field: ::linqrs::query::macro_support::Part(#value)));
                let part = parts.lists();
                lists.push(list_of(&prefix, &part));
                let (all, reads) = (parts.all(), parts.reads());
                (quote!({ #(#all),* }), parts.writes(|name| quote!(#name)), quote!(#row Self::#own { #reads }))
            }
            Content::Struct(ty) => {
                fields.push(quote!(#vis #field: ::linqrs::query::macro_support::OwnedColumns<::core::option::Option<#ty>>));
                values.push(quote!(#field: ::linqrs::query::macro_support::OwnedColumns::at(names, 1 + #first, table, true)));
                lists.push(list(&prefix, quote_spanned!(ty.span()=> <#ty as ::linqrs::query::Owned>), true));
                (quote!((owned)), quote!(::linqrs::query::Owned::write(owned, values);), quote!(#row Self::#own(<#ty as ::linqrs::query::Owned>::read(row)?)))
            }
        };
        writes.push(quote! {
            Self::#own #pattern => {
                values.extend((0..#first).map(|_| ::linqrs::query::Value::Null));
                #write
            }
        });
        tells.push(quote!(Self::#own { .. } => #name));
        reads.push(quote!(#name => { #read }));
        names.push(name);
        widths.push(width);
    }
    let lists = quote! {
        &[
            ::linqrs::query::macro_support::Columns { prefix: "", names: &[""], types: &[("TEXT", false)], zeros: &[::core::option::Option::None], stores: &[::linqrs::query::StoreType::Text], optional: false },
            #(#lists),*
        ]
    };
    let constants = constants(&lists);
    Ok(quote! {
        #items

        #[doc(hidden)]
        #[derive(Debug, Clone, Copy)]
        #[allow(dead_code)]
        #vis struct #handle {
            __variant: ::linqrs::query::Column<::std::string::String>,
            #(#fields,)*
        }

        #[allow(dead_code)]
        impl #handle {
            #(#methods)*
        }

        impl ::linqrs::query::Owned for #ident {
            type Columns = #handle;
            #constants

            fn columns_at(names: &'static [&'static str], table: ::core::option::Option<u8>, nullable: bool) -> Self::Columns {
                let __variant = ::linqrs::query::macro_support::variant_column(names, table, nullable);
                // The columns of a variant are `NULL` in every other one.
                #[allow(unused_variables)]
                let nullable = true;
                #handle { __variant, #(#values,)* }
            }

            fn write(&self, values: &mut ::std::vec::Vec<::linqrs::query::Value>) {
                let end = values.len() + <Self as ::linqrs::query::Owned>::COLUMNS.len();
                values.push(::linqrs::query::Value::Text(::std::string::String::from(::linqrs::query::Owned::variant(self))));
                match self {
                    #(#writes)*
                }
                values.resize(end, ::linqrs::query::Value::Null);
            }

            fn read(row: &mut ::linqrs::query::RowReader) -> ::core::result::Result<Self, ::linqrs::query::QueryError> {
                let variant: ::std::string::String = row.read()?;
                ::core::result::Result::Ok(match variant.as_str() {
                    #(#reads)*
                    _ => return ::core::result::Result::Err(::linqrs::query::macro_support::unknown_variant::<Self>(variant)),
                })
            }

            fn variant(&self) -> &'static str {
                match self {
                    #(#tells,)*
                }
            }
        }
    })
}

/// The columns of `lists`, those of a variant, as one list with its name before them.
fn list_of(prefix: &str, lists: &TokenStream) -> TokenStream {
    let names = names_of(lists);
    let types = others_of(lists, "types", quote!((&'static str, bool)));
    let zeros = others_of(lists, "zeros", quote!(::core::option::Option<&'static str>));
    let stores = others_of(lists, "stores", quote!(::linqrs::query::StoreType));
    quote!(::linqrs::query::macro_support::Columns { prefix: #prefix, names: #names, types: #types, zeros: #zeros, stores: #stores, optional: true })
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    #[test]
    fn what_has_no_columns_is_an_error() {
        for (input, message) in [
            (parse_quote!(struct A(i64);), "needs a struct with named fields, or an enum"),
            (parse_quote!(struct A {}), "needs a struct with named fields, or an enum"),
            (parse_quote!(struct A<T> { a: T }), "does not support generic types"),
            (parse_quote!(enum A { B(i64, i64) }), "columns need names"),
            (parse_quote!(enum A { B, #[owned(name = "B")] C }), "another variant is stored as `B`"),
            (parse_quote!(enum A {}), "has no values"),
            (parse_quote!(struct A { #[owned(key)] a: i64 }), "expected `owned` or `column` or `sql_type`"),
        ] {
            let error = expand(&input).unwrap_err().to_string();
            assert!(error.contains(message), "{error}");
        }
    }
}
