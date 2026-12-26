use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Field, Fields, Ident, LitStr, Type};

use crate::constraint::{self, ForeignKey, Index};
use crate::navigation::{self, Navigation};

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
        _ => return Err(syn::Error::new(ident.span(), "`#[derive(Entity)]` supports structs only; an enum that is a column derives `DbEnum`")),
    };

    let StructAttributes {
        table,
        indexes: struct_indexes,
        foreign_keys: struct_foreign_keys,
    } = struct_attributes(&input.attrs)?;
    let table = table.unwrap_or_else(|| LitStr::new(&snake_case(&ident.unraw().to_string()), ident.span()));
    // `linqrs` defines the name it refuses, and a constant is evaluated wherever the entity is.
    let check_name = quote_spanned!(table.span()=> const _: () = ::linqrs::query::macro_support::check_table_name(#table););
    let columns_ident = format_ident!("{}Columns", ident);
    let vis = &input.vis;

    let mut handle_fields = Vec::new();
    let mut handle_values = Vec::new();
    let mut column_names = Vec::new();
    let mut field_names = Vec::new();
    let mut field_types = Vec::new();
    let mut marked_keys = Vec::new();
    let mut tokens = Vec::new();
    let mut row_version = None;
    let mut column_types = Vec::new();
    let mut column_zeros = Vec::new();
    let mut indexes = Vec::new();
    let mut foreign_keys = Vec::new();
    let mut id_field = None;
    let mut type_id_field = None;
    // `UserId` for a `User` in Entity Framework, `user_id` here.
    let type_id = format!("{}_id", snake_case(&ident.unraw().to_string()));
    let fields: Vec<(&Field, FieldAttributes)> = fields.iter().map(|field| Ok((field, field_attributes(&field.attrs)?))).collect::<syn::Result<_>>()?;
    let principals: Vec<&Type> = fields.iter().filter_map(|(_, attributes)| attributes.foreign_key.as_ref()).chain(struct_foreign_keys.iter().map(|key| &key.principal)).collect();
    let (navigations, fields): (Vec<_>, Vec<_>) = fields
        .iter()
        .map(|(field, attributes)| (*field, attributes, navigation::shape_of(&field.ty, &attributes.navigation, &principals)))
        .partition(|(_, _, shape)| shape.is_some());
    let navigations = navigations
        .into_iter()
        .map(|(field, attributes, shape)| Navigation::new(field, &attributes.navigation, shape.expect("a navigation has a shape"), attributes.of_column))
        .collect::<syn::Result<Vec<_>>>()?;
    for (position, (field, attributes, _)) in fields.into_iter().enumerate() {
        let name = field.ident.as_ref().expect("named field");
        if attributes.navigation.is_given() {
            return Err(syn::Error::new(field.ty.span(), "a navigation is a `Vec<T>`, an `Option<T>` or a `T`, where `T` is the related entity"));
        }
        let column = attributes.column.clone().unwrap_or_else(|| name.unraw().to_string());
        if attributes.key {
            marked_keys.push(position);
        }
        if attributes.concurrency_token {
            tokens.push(position);
        }
        if attributes.row_version {
            if !is_integer(&field.ty) {
                return Err(syn::Error::new(field.ty.span(), "a `row_version` field must be an integer, which the database increases with every update"));
            }
            if row_version.replace(position).is_some() {
                return Err(syn::Error::new(name.span(), "an entity has at most one `row_version` field"));
            }
            tokens.push(position);
        }
        indexes.extend(attributes.index.then(|| Index::of(name, false)));
        indexes.extend(attributes.unique.then(|| Index::of(name, true)));
        foreign_keys.extend(attributes.foreign_key.clone().map(|principal| ForeignKey::of(name, principal, attributes.on_delete.clone())));
        if name.unraw() == "id" {
            id_field = Some(position);
        } else if name.unraw() == type_id {
            type_id_field = Some(position);
        }
        let field_vis = &field.vis;
        let ty = &field.ty;
        let sql_type = match &attributes.sql_type {
            Some(sql_type) => quote!(#sql_type),
            None => quote!(<#ty as ::linqrs::query::FromRow>::SQL_TYPE),
        };
        column_types.push(quote!((#sql_type, <#ty as ::linqrs::query::FromRow>::NULLABLE)));
        column_zeros.push(quote!(<#ty as ::linqrs::query::FromRow>::SQL_ZERO));
        handle_fields.push(quote!(#field_vis #name: ::linqrs::query::Column<#ty>));
        handle_values.push(quote!(#name: ::linqrs::query::Column::new(#column).in_table(table)));
        column_names.push(column);
        field_names.push(name);
        field_types.push(ty);
    }

    indexes.extend(struct_indexes);
    foreign_keys.extend(struct_foreign_keys);
    let table_name = table.value();
    let constraint_fields = constraint::Fields {
        entity: ident,
        table: &table_name,
        names: &field_names,
        types: &field_types,
        columns: &column_names,
    };
    let constraints = constraint::expand(&constraint_fields, &indexes, &foreign_keys)?;
    let (constraint_constants, check_constraints) = (constraints.constants, constraints.checks);

    // As in Entity Framework: the marked fields are the key, or else the field named `id`, or
    // else the field named after the type, such as `user_id` for a `User`. A single integer
    // key is generated by the database, unless it is the key of another row.
    let keys = if marked_keys.is_empty() { id_field.or(type_id_field).into_iter().collect() } else { marked_keys };
    let generated: Vec<usize> = match keys.as_slice() {
        [key] if is_integer(field_types[*key]) && !constraints.referring.contains(key) => vec![*key],
        _ => Vec::new(),
    };

    // `linqrs` knows the numbers, and which types are too small for them.
    let temporary_key = generated.iter().map(|key| {
        let ty = field_types[*key];
        quote!(const TEMPORARY_KEY: i64 = ::linqrs::query::macro_support::first_temporary_key(<#ty>::BITS, <#ty>::MIN != 0);)
    });

    let mut referring = constraints.referring;
    referring.sort_unstable();
    referring.dedup();
    let set_foreign_key = (!referring.is_empty()).then(|| {
        let names = referring.iter().map(|position| field_names[*position]);
        quote! {
            fn set_foreign_key(&mut self, position: usize, key: ::linqrs::query::Value) {
                match position {
                    #(#referring => ::linqrs::query::macro_support::set_foreign_key(&mut self.#names, key),)*
                    _ => {}
                }
            }
        }
    });

    let row_version_position = match row_version {
        Some(position) => quote!(::core::option::Option::Some(#position)),
        None => quote!(::core::option::Option::None),
    };
    let set_row_version = match row_version {
        Some(position) => {
            let name = field_names[position];
            quote! {
                fn set_row_version(&mut self, version: i64) {
                    if let ::core::result::Result::Ok(version) = ::core::convert::TryFrom::try_from(version) {
                        self.#name = version;
                    }
                }
            }
        }
        None => quote!(),
    };

    // The type `find` takes: the key field's type, a tuple for several, `()` without a key.
    let key_type = match keys.as_slice() {
        [key] => {
            let ty = field_types[*key];
            quote!(#ty)
        }
        keys => {
            let types = keys.iter().map(|key| field_types[*key]);
            quote!((#(#types,)*))
        }
    };

    // Only an integer key that the database generates can be set from the generated value.
    let set_generated_key = match generated.as_slice() {
        [key] => {
            let name = field_names[*key];
            quote! {
                fn set_generated_key(&mut self, key: i64) {
                    if let ::core::result::Result::Ok(key) = ::core::convert::TryFrom::try_from(key) {
                        self.#name = key;
                    }
                }
            }
        }
        _ => quote!(),
    };

    // Only a column with a name of its own needs the one of its field.
    let has_names = field_names.iter().zip(&column_names).any(|(name, column)| name.unraw() != column.as_str());
    let field_texts = field_names.iter().map(|name| name.unraw().to_string());
    let fields_constant = has_names.then(|| quote!(const FIELDS: &'static [&'static str] = &[#(#field_texts),*];));
    let navigations = navigation::expand(ident, &navigations);
    let (navigation_items, navigation_fields, navigation_values) = (navigations.items, navigations.handle_fields, navigations.handle_values);
    let (entity_navigations, required_widths, read_navigations) = (navigations.entity_items, navigations.widths, navigations.reads);
    let (is_missing, required) = (navigations.is_missing, navigations.required);

    let doc = format!("Column handles of [`{ident}`] for query closures.");
    Ok(quote! {
        #[doc = #doc]
        #[derive(Debug, Clone, Copy)]
        #[allow(dead_code)]
        #vis struct #columns_ident {
            #(#handle_fields,)*
            #(#navigation_fields,)*
        }

        #check_name

        #check_constraints

        #navigation_items

        impl ::linqrs::query::Entity for #ident {
            type Columns = #columns_ident;

            const TABLE: &'static str = #table;
            const COLUMNS: &'static [&'static str] = &[#(#column_names),*];

            fn columns_in(table: ::core::option::Option<u8>) -> Self::Columns {
                #columns_ident {
                    #(#handle_values,)*
                    #(#navigation_values,)*
                }
            }

            #entity_navigations
        }

        impl ::linqrs::query::FromRow for #ident {
            const WIDTH: usize = 0 #(+ <#field_types as ::linqrs::query::FromRow>::WIDTH)* #required_widths;

            fn from_row(row: &mut ::linqrs::query::RowReader) -> ::core::result::Result<Self, ::linqrs::query::QueryError> {
                ::core::result::Result::Ok(Self {
                    #(#field_names: <#field_types as ::linqrs::query::FromRow>::from_row(row)?,)*
                    #(#read_navigations,)*
                })
            }

            #is_missing

            fn snapshots(&self, out: &mut ::std::vec::Vec<::linqrs::query::Snapshot>) {
                out.extend(::linqrs::query::Snapshot::of(self));
            }
        }

        impl ::linqrs::query::SqlRow for #ident {
            type Columns = #columns_ident;

            const COLUMN_NAMES: &'static [&'static str] = <Self as ::linqrs::query::Entity>::COLUMNS;
            #required

            fn row_columns(table: ::core::option::Option<u8>) -> Self::Columns {
                <Self as ::linqrs::query::Entity>::columns_in(table)
            }
        }

        impl ::linqrs::query::EntityValues for #ident {
            type Key = #key_type;
            const KEY: &'static [usize] = &[#(#keys),*];
            const GENERATED: &'static [usize] = &[#(#generated),*];
            #(#temporary_key)*
            const CONCURRENCY_TOKENS: &'static [usize] = &[#(#tokens),*];
            const ROW_VERSION: ::core::option::Option<usize> = #row_version_position;
            const COLUMN_TYPES: &'static [(&'static str, bool)] = &[#(#column_types),*];
            const COLUMN_ZEROS: &'static [::core::option::Option<&'static str>] = &[#(#column_zeros),*];
            #constraint_constants
            #fields_constant

            fn values(&self) -> ::std::vec::Vec<::linqrs::query::Value> {
                ::std::vec![#(<#field_types as ::linqrs::query::SqlValue<#field_types>>::to_value(&self.#field_names)),*]
            }

            #set_generated_key

            #set_foreign_key

            #set_row_version
        }
    })
}

/// The options of `#[entity(...)]` on a field.
#[derive(Default)]
struct FieldAttributes {
    column: Option<String>,
    key: bool,
    concurrency_token: bool,
    row_version: bool,
    sql_type: Option<String>,
    index: bool,
    unique: bool,
    foreign_key: Option<Type>,
    on_delete: Option<Ident>,
    navigation: navigation::Options,
    /// An option that is about a column.
    of_column: Option<Span>,
}

fn field_attributes(attrs: &[Attribute]) -> syn::Result<FieldAttributes> {
    let mut found = FieldAttributes::default();
    let mut on_delete = None;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("entity")) {
        attr.parse_nested_meta(|meta| {
            if found.navigation.parse(&meta)? {
                return Ok(());
            }
            found.of_column.get_or_insert(meta.path.span());
            if meta.path.is_ident("column") {
                found.column = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("key") {
                found.key = true;
                Ok(())
            } else if meta.path.is_ident("concurrency_token") {
                found.concurrency_token = true;
                Ok(())
            } else if meta.path.is_ident("row_version") {
                found.row_version = true;
                Ok(())
            } else if meta.path.is_ident("sql_type") {
                found.sql_type = Some(meta.value()?.parse::<LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("index") {
                found.index = true;
                Ok(())
            } else if meta.path.is_ident("unique") {
                found.unique = true;
                Ok(())
            } else if meta.path.is_ident("foreign_key") {
                if found.foreign_key.replace(meta.value()?.parse()?).is_some() {
                    return Err(meta.error("a field has one `foreign_key`; `foreign_key(...)` on the struct declares another one"));
                }
                Ok(())
            } else if meta.path.is_ident("on_delete") {
                on_delete = Some(meta.path.span());
                found.on_delete = Some(constraint::delete_behavior(&meta)?);
                Ok(())
            } else {
                Err(meta.error(
                    "expected `column = \"...\"`, `key`, `concurrency_token`, `row_version`, `sql_type = \"...\"`, `index`, `unique`, `foreign_key = ...`, `on_delete = ...`, `navigation` or `auto_include`",
                ))
            }
        })?;
    }
    match on_delete {
        Some(place) if found.foreign_key.is_none() => Err(syn::Error::new(place, "`on_delete` needs a `foreign_key = ...` on the same field")),
        _ => Ok(found),
    }
}

/// The options of `#[entity(...)]` on the struct.
#[derive(Default)]
struct StructAttributes {
    table: Option<LitStr>,
    indexes: Vec<Index>,
    foreign_keys: Vec<ForeignKey>,
}

fn struct_attributes(attrs: &[Attribute]) -> syn::Result<StructAttributes> {
    let mut found = StructAttributes::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("entity")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                found.table = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("index") || meta.path.is_ident("unique") {
                found.indexes.push(Index::parse(&meta, meta.path.is_ident("unique"))?);
                Ok(())
            } else if meta.path.is_ident("foreign_key") {
                found.foreign_keys.push(ForeignKey::parse(&meta)?);
                Ok(())
            } else {
                Err(meta.error("expected `table = \"...\"`, `index(...)`, `unique(...)` or `foreign_key(...)`"))
            }
        })?;
    }
    Ok(found)
}

/// The type that was written: one that a `macro_rules!` macro was given has a group around it.
pub fn ungrouped(ty: &Type) -> &Type {
    match ty {
        Type::Group(group) => ungrouped(&group.elem),
        ty => ty,
    }
}

/// Whether `ty` is written as a primitive integer type, such as `i64`.
fn is_integer(ty: &Type) -> bool {
    const INTEGERS: &[&str] = &["i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64", "usize"];
    match ungrouped(ty) {
        Type::Path(path) => path.qself.is_none() && path.path.get_ident().is_some_and(|ident| INTEGERS.contains(&ident.to_string().as_str())),
        _ => false,
    }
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
