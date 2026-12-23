use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, GenericArgument, PathArguments, Type};

/// The source type of a `Table<E, S>` or `Queryable<E, R, O, S>` field, or `None` for a field
/// of another type.
fn table_source(ty: &Type) -> Option<&Type> {
    table_types(ty).map(|(_, source)| source)
}

/// The entity and source types of a `Table<E, S>` or `Queryable<E, R, O, S>` field.
fn table_types(ty: &Type) -> Option<(&Type, &Type)> {
    let Type::Path(path) = ty else {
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

/// Implements `DbContext` for a struct of tables on one source, and adds `new(source)`, which
/// binds every table to the source, like constructing a `DbContext` with its options, and then sets
/// up a context that implements `OnModelCreating`.
pub fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let ident = &input.ident;
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => return Err(syn::Error::new(ident.span(), "`#[derive(DbContext)]` needs a struct with named fields")),
        },
        _ => return Err(syn::Error::new(ident.span(), "`#[derive(DbContext)]` supports structs only")),
    };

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

    // A table is bound to the source, a field of the source's type receives it, and any other
    // field starts from its default.
    let mut source_field = None;
    let inits = fields.iter().map(|field| {
        let name = field.ident.as_ref().expect("named field");
        let ty = &field.ty;
        if table_source(ty).is_some() {
            quote!(#name: <#ty>::from_source(::core::clone::Clone::clone(&source)))
        } else if ty.to_token_stream().to_string() == source_text {
            source_field.get_or_insert(name);
            quote!(#name: ::core::clone::Clone::clone(&source))
        } else {
            quote!(#name: ::core::default::Default::default())
        }
    });
    let inits: Vec<TokenStream> = inits.collect();
    let entities: Vec<&Type> = fields.iter().filter_map(|field| table_types(&field.ty).map(|(entity, _)| entity)).collect();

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
            #vis fn new(source: #source) -> Self {
                #[allow(unused_imports)]
                use ::linqrs::query::macro_support::NoModel as _;
                let mut context = Self {
                    #(#inits,)*
                };
                ::linqrs::query::macro_support::Model(&mut context).create();
                context
            }
        }

        impl #impl_generics ::linqrs::query::DbContext for #ident #ty_generics #where_clause {
            type Source = #source;

            fn source(&self) -> &#source {
                #source_expr
            }

            fn tables() -> ::std::vec::Vec<::linqrs::query::TableSchema> {
                ::std::vec![#(::linqrs::query::TableSchema::of::<#entities>()),*]
            }
        }
    })
}
