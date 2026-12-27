use proc_macro2::{Ident, Span, TokenStream};
use quote::{ToTokens, quote};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Field, Fields, GenericArgument, LitStr, Path, PathArguments, Token, Type};

use crate::entity::ungrouped;

/// The source type of a `Table<E, S>` or `Queryable<E, R, O, S>` field, or `None` for a field
/// of another type.
fn table_source(ty: &Type) -> Option<&Type> {
    table_types(ty).map(|(_, source)| source)
}

/// The entity and source types of a `Table<E, S>` or `Queryable<E, R, O, S>` field.
fn table_types(ty: &Type) -> Option<(&Type, &Type)> {
    let Type::Path(path) = ungrouped(ty) else {
        return None;
    };
    let segment = path.path.segments.last()?;
    let PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return None;
    };
    let types: Vec<&Type> = arguments
        .args
        .iter()
        .filter_map(|argument| match argument {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .collect();
    match (segment.ident.to_string().as_str(), types.as_slice()) {
        ("Table", [entity, source]) | ("Queryable", [entity, _, _, source]) => Some((entity, source)),
        _ => None,
    }
}

fn is_db_context(attribute: &&Attribute) -> bool {
    attribute.path().is_ident("db_context")
}

/// Whether `new` takes the value of `field`, which has `#[db_context(parameter)]`.
fn is_parameter(field: &Field) -> syn::Result<bool> {
    let mut is_parameter = false;
    for attribute in field.attrs.iter().filter(is_db_context) {
        if table_source(&field.ty).is_some() {
            return Err(syn::Error::new(attribute.span(), "a table runs on the source of the context, so it is no parameter"));
        }
        attribute.parse_nested_meta(|meta| {
            if !meta.path.is_ident("parameter") {
                return Err(meta.error("expected `parameter`"));
            }
            is_parameter = true;
            Ok(())
        })?;
    }
    Ok(is_parameter)
}

/// The options of `#[db_context(...)]` on the struct.
#[derive(Default)]
struct Options {
    /// The tables that `exclude_from_migrations("...")` names.
    excluded: Vec<LitStr>,
    /// The functions of `use_seeding(...)` and `use_async_seeding(...)`.
    seeding: Option<Path>,
    async_seeding: Option<Path>,
}

fn options(attributes: &[Attribute]) -> syn::Result<Options> {
    let mut options = Options::default();
    for attribute in attributes.iter().filter(is_db_context) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("parameter") {
                return Err(meta.error("`#[db_context(parameter)]` belongs on a field"));
            }
            let seeding = match meta.path.get_ident() {
                Some(name) if name == "use_seeding" => Some(&mut options.seeding),
                Some(name) if name == "use_async_seeding" => Some(&mut options.async_seeding),
                Some(name) if name == "exclude_from_migrations" => None,
                _ => return Err(meta.error("expected `exclude_from_migrations(\"table\")`, `use_seeding(function)` or `use_async_seeding(function)`")),
            };
            let content;
            syn::parenthesized!(content in meta.input);
            match seeding {
                Some(function) => match function.replace(content.parse()?) {
                    Some(_) => Err(meta.error("a context has one function for this")),
                    None => Ok(()),
                },
                None => {
                    options.excluded.extend(Punctuated::<LitStr, Token![,]>::parse_terminated(&content)?);
                    Ok(())
                }
            }
        })?;
    }
    Ok(options)
}

/// Implements `DbContext` for a struct of tables on one source, and adds `new(source)`, which
/// binds every table to the source, like constructing a `DbContext` with its options, and then sets
/// up a context that implements `OnModelCreating`. The fields with `#[db_context(parameter)]` are
/// further parameters of `new`.
pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let ident = &input.ident;
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => return Err(syn::Error::new(ident.span(), "`#[derive(DbContext)]` needs a struct with named fields")),
        },
        _ => return Err(syn::Error::new(ident.span(), "`#[derive(DbContext)]` supports structs only")),
    };

    let Options { excluded, seeding, async_seeding } = options(&input.attrs)?;
    let seeding = seeding.map(|function| {
        quote! {
            fn run_seeding(&self) -> ::core::result::Result<(), ::linqrs::query::QueryError> {
                #function(self)
            }
        }
    });
    let async_seeding = async_seeding.map(|function| {
        quote! {
            fn run_async_seeding(&self) -> impl ::core::future::Future<Output = ::core::result::Result<(), ::linqrs::query::QueryError>> {
                #function(self)
            }
        }
    });

    // Every table must run on the same source, the type of the context's `new` parameter.
    let mut source: Option<&Type> = None;
    let mut first_table = None;
    for field in fields {
        if let Some(table_source) = table_source(&field.ty) {
            match source {
                None => {
                    source = Some(table_source);
                    first_table = field.ident.as_ref();
                }
                Some(source) if source.to_token_stream().to_string() != table_source.to_token_stream().to_string() => {
                    return Err(syn::Error::new(
                        table_source.span(),
                        format!("every table of a context must run on the same source, `{}`", source.to_token_stream()),
                    ));
                }
                Some(_) => {}
            }
        }
    }
    let (Some(source), Some(first_table)) = (source, first_table) else {
        return Err(syn::Error::new(ident.span(), "`#[derive(DbContext)]` needs a field of type `Table<E, S>`"));
    };
    let source_text = source.to_token_stream().to_string();

    // A table is bound to the source, a parameter keeps its name, a field of the source's type
    // receives it, and any other field starts from its default.
    let mut source_field = None;
    let mut parameters = Vec::new();
    let mut inits = Vec::new();
    // A parameter may have the name `source` too.
    let source_name = Ident::new("source", Span::mixed_site());
    for field in fields {
        let name = field.ident.as_ref().expect("named field");
        let ty = &field.ty;
        inits.push(if is_parameter(field)? {
            parameters.push(quote!(#name: #ty));
            quote!(#name)
        } else if table_source(ty).is_some() {
            quote!(#name: <#ty>::from_source(::core::clone::Clone::clone(&#source_name)))
        } else if ty.to_token_stream().to_string() == source_text {
            source_field.get_or_insert(name);
            quote!(#name: ::core::clone::Clone::clone(&#source_name))
        } else {
            quote!(#name: ::core::default::Default::default())
        });
    }
    let entities: Vec<&Type> = fields.iter().filter_map(|field| table_types(&field.ty).map(|(entity, _)| entity)).collect();
    let tables: Vec<&Ident> = fields.iter().filter(|field| table_source(&field.ty).is_some()).filter_map(|field| field.ident.as_ref()).collect();

    let source_expr = match source_field {
        Some(field) => quote!(&self.#field),
        None => quote!(self.#first_table.source()),
    };

    let vis = &input.vis;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    let doc = format!("Creates the context with every table on `source`, which a field of type `{source_text}` also receives, and calls its `on_model_creating`, if it has one.");
    Ok(quote! {
        impl #impl_generics #ident #ty_generics #where_clause {
            #[doc = #doc]
            #vis fn new(#source_name: #source #(, #parameters)*) -> Self {
                let mut context = Self {
                    #(#inits,)*
                };
                context.on_model_creating();
                context
            }

            /// Sets up the tables with the `on_model_creating` of `OnModelCreating`, if the context has
            /// one, and gives their query filters to the related entities that queries load. `new`
            /// calls it. Call it again after a change of a field that the filters read.
            #vis fn on_model_creating(&mut self) {
                #[allow(unused_imports)]
                use ::linqrs::query::macro_support::NoModel as _;
                // A filter that asks another table is about that table alone, not about its context.
                #(::linqrs::query::macro_support::ContextFilters::default().share(&mut self.#tables);)*
                ::linqrs::query::macro_support::Model(&mut *self).create();
                let filters = ::linqrs::query::macro_support::ContextFilters::of([#(::linqrs::query::macro_support::TableFilters::of(&self.#tables)),*]);
                #(filters.share(&mut self.#tables);)*
            }
        }

        impl #impl_generics ::linqrs::query::DbContext for #ident #ty_generics #where_clause {
            type Source = #source;

            fn source(&self) -> &#source {
                #source_expr
            }

            fn tables() -> ::std::vec::Vec<::linqrs::query::TableSchema> {
                ::linqrs::query::macro_support::context_tables(::std::vec![#(::linqrs::query::TableSchema::of::<#entities>()),*])
            }

            fn excluded_from_migrations() -> &'static [&'static str] {
                &[#(#excluded),*]
            }

            #seeding

            #async_seeding
        }
    })
}

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn error(input: DeriveInput) -> String {
        expand(&input).unwrap_err().to_string()
    }

    #[test]
    fn parameters_follow_the_source_in_the_order_of_the_fields() {
        let input = parse_quote!(
            struct Db {
                #[db_context(parameter)]
                user_name: String,
                user: Table<User, Source>,
                label: String,
                #[db_context(parameter)]
                tenant: i64,
            }
        );
        let expanded = expand(&input).unwrap().to_string();
        assert!(expanded.contains("fn new (source : Source , user_name : String , tenant : i64) -> Self"), "{expanded}");
    }

    #[test]
    fn a_table_is_no_parameter() {
        assert_eq!(error(parse_quote!(struct Db { #[db_context(parameter)] user: Table<User, Source> })), "a table runs on the source of the context, so it is no parameter");
        assert_eq!(error(parse_quote!(#[db_context(parameter)] struct Db { user: Table<User, Source> })), "`#[db_context(parameter)]` belongs on a field");
    }

    #[test]
    fn options_that_do_nothing_are_errors() {
        assert_eq!(error(parse_quote!(struct Db { user: Table<User, Source>, #[db_context(param)] tenant: i64 })), "expected `parameter`");
        assert!(error(parse_quote!(#[db_context(seeding(seed))] struct Db { user: Table<User, Source> })).contains("`use_seeding(function)`"));
        assert_eq!(error(parse_quote!(#[db_context(use_seeding(a), use_seeding(b))] struct Db { user: Table<User, Source> })), "a context has one function for this");
        assert_eq!(error(parse_quote!(struct Db { user: Table<User, Source>, #[db_context] tenant: i64 })), "expected attribute arguments in parentheses: #[db_context(...)]");
    }
}
