use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Attribute, Data, DeriveInput, Expr, Field, Fields, GenericArgument, Ident, LitStr, PathArguments, Token, Type, parenthesized};

use crate::constraint::{self, ForeignKey, Index};
use crate::navigation::{self, Navigation};
use crate::owned::{self, OwnedField};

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
        schema,
        is_view,
        indexes: struct_indexes,
        foreign_keys: struct_foreign_keys,
        checks: mut table_checks,
    } = struct_attributes(&input.attrs)?;
    let table = table.unwrap_or_else(|| LitStr::new(&snake_case(&ident.unraw().to_string()), ident.span()));
    let qualified_table = match &schema {
        Some(schema) => qualified(&schema.value(), &table.value()).map_err(|message| syn::Error::new(schema.span(), message))?,
        None => table.value().replace('.', ".."),
    };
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
    let mut column_stores = Vec::new();
    let mut made = Made::default();
    let mut indexes = Vec::new();
    let mut foreign_keys = Vec::new();
    let mut id_field = None;
    let mut type_id_field = None;
    // `UserId` for a `User` in Entity Framework, `user_id` here.
    let type_id = format!("{}_id", snake_case(&ident.unraw().to_string()));
    let fields: Vec<(&Field, FieldAttributes)> = fields.iter().map(|field| Ok((field, field_attributes(&field.attrs)?))).collect::<syn::Result<_>>()?;
    let principals: Vec<&Type> = fields.iter().filter_map(|(_, attributes)| attributes.foreign_key.as_ref()).chain(struct_foreign_keys.iter().map(|key| &key.principal)).collect();
    let mut owned_fields = Vec::new();
    for (field, attributes) in &fields {
        let Some(place) = attributes.owned else {
            continue;
        };
        if attributes.is_more_than_owned() {
            return Err(syn::Error::new(place, "an `owned` field is several columns: `column = \"...\"` says what their names begin with, and the other options belong on the fields of its type"));
        }
        let name = field.ident.as_ref().expect("named field");
        owned_fields.push(OwnedField { vis: &field.vis, name, ty: &field.ty, prefix: attributes.column.clone().unwrap_or_else(|| name.unraw().to_string()) });
    }
    let (navigations, fields): (Vec<_>, Vec<_>) = fields
        .iter()
        .filter(|(_, attributes)| attributes.owned.is_none())
        .map(|(field, attributes)| (*field, attributes, navigation::shape_of(&field.ty, &attributes.navigation, &principals)))
        .partition(|(_, _, shape)| shape.is_some());
    let navigations = navigations
        .into_iter()
        .map(|(field, attributes, shape)| Navigation::new(ident, field, &attributes.navigation, shape.expect("a navigation has a shape"), attributes.of_column))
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
        foreign_keys.extend(attributes.foreign_key.clone().map(|principal| ForeignKey::of(name, principal, attributes.principal_key.clone(), attributes.on_delete.clone())));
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
        column_stores.push(owned::store_of(attributes.sql_type.is_some(), ty));
        made.add(position, field, attributes)?;
        if let Some(condition) = &attributes.check {
            let name = format!("CK_{}_{column}", table.value());
            table_checks.push((LitStr::new(&name, condition.span()), condition.clone()));
        }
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

    let made_items = made.expand(&field_names, &field_types);
    for (position, (name, _)) in table_checks.iter().enumerate() {
        if table_checks[..position].iter().any(|(other, _)| other.value().eq_ignore_ascii_case(&name.value())) {
            return Err(syn::Error::new(name.span(), format!("two checks are named `{}`", name.value())));
        }
    }
    let checks = table_checks.iter().map(|(name, condition)| quote!((#name, #condition)));
    let checks = (!table_checks.is_empty()).then(|| quote!(const CHECKS: &'static [(&'static str, &'static str)] = &[#(#checks),*];));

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
    let single_key = if let [key] = keys.as_slice() { Some(field_names[*key]) } else { None };
    let navigations = navigation::expand(ident, single_key, &navigations)?;
    let tables_between = navigations.tables_between;
    let (navigation_items, navigation_fields, navigation_values) = (navigations.items, navigations.handle_fields, navigations.handle_values);
    let (entity_navigations, required_widths, read_navigations) = (navigations.entity_items, navigations.widths, navigations.reads);
    let (is_missing, required) = (navigations.is_missing, navigations.required);

    // The columns of owned fields come after all others, so that these have the positions of their fields.
    let (columns, types_constant, zeros_constant, stores_constant) = if owned_fields.is_empty() {
        (quote!(&[#(#column_names),*]), quote!(&[#(#column_types),*]), quote!(&[#(#column_zeros),*]), quote!(&[#(#column_stores),*]))
    } else {
        let lists = owned::lists(&column_names, &column_types, &column_zeros, &column_stores, &owned_fields);
        (
            owned::names_of(&lists),
            owned::others_of(&lists, "types", quote!((&'static str, bool))),
            owned::others_of(&lists, "zeros", quote!(::core::option::Option<&'static str>)),
            owned::others_of(&lists, "stores", quote!((::linqrs::query::StoreType, bool))),
        )
    };
    let owned_handles = owned_fields.iter().map(OwnedField::field);
    let owned_values = owned_fields.iter().zip(owned::widths(column_names.len(), &owned_fields)).map(|(field, first)| {
        let name = field.name;
        quote!(#name: ::linqrs::query::macro_support::OwnedColumns::at(<Self as ::linqrs::query::Entity>::COLUMNS, #first, table, false))
    });
    let (owned_reads, owned_names) = (owned_fields.iter().map(OwnedField::read), owned_fields.iter().map(|field| field.name));
    let owned_types: Vec<&Type> = owned_fields.iter().map(|field| field.ty).collect();
    let values = quote!(::std::vec![#(<#field_types as ::linqrs::query::SqlValue<#field_types>>::to_value(&self.#field_names)),*]);
    let values = if owned_fields.is_empty() {
        values
    } else {
        quote! {
            let mut values = #values;
            #(::linqrs::query::macro_support::OwnedField::write_to(&self.#owned_names, &mut values);)*
            values
        }
    };

    let doc = format!("Column handles of [`{ident}`] for query closures.");
    Ok(quote! {
        #[doc = #doc]
        #[derive(Debug, Clone, Copy)]
        #[allow(dead_code)]
        #vis struct #columns_ident {
            #(#handle_fields,)*
            #(#owned_handles,)*
            #(#navigation_fields,)*
        }

        #check_name

        #check_constraints

        #navigation_items

        impl ::linqrs::query::Entity for #ident {
            type Columns = #columns_ident;

            const TABLE: &'static str = #qualified_table;
            const COLUMNS: &'static [&'static str] = #columns;

            fn columns_in(table: ::core::option::Option<u8>) -> Self::Columns {
                #columns_ident {
                    #(#handle_values,)*
                    #(#owned_values,)*
                    #(#navigation_values,)*
                }
            }

            #entity_navigations
        }

        impl ::linqrs::query::FromRow for #ident {
            const WIDTH: usize = 0 #(+ <#field_types as ::linqrs::query::FromRow>::WIDTH)* #(+ <#owned_types as ::linqrs::query::macro_support::OwnedField>::WIDTH)* #required_widths;

            fn from_row(row: &mut ::linqrs::query::RowReader) -> ::core::result::Result<Self, ::linqrs::query::QueryError> {
                ::core::result::Result::Ok(Self {
                    #(#field_names: <#field_types as ::linqrs::query::FromRow>::from_row(row)?,)*
                    #(#owned_reads,)*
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
            const IS_VIEW: bool = #is_view;
            #(#temporary_key)*
            const CONCURRENCY_TOKENS: &'static [usize] = &[#(#tokens),*];
            const ROW_VERSION: ::core::option::Option<usize> = #row_version_position;
            const COLUMN_TYPES: &'static [(&'static str, bool)] = #types_constant;
            const COLUMN_ZEROS: &'static [::core::option::Option<&'static str>] = #zeros_constant;
            const COLUMN_STORES: &'static [(::linqrs::query::StoreType, bool)] = #stores_constant;
            #constraint_constants
            #checks
            #tables_between
            #fields_constant

            fn values(&self) -> ::std::vec::Vec<::linqrs::query::Value> {
                #values
            }

            #made_items

            #set_generated_key

            #set_foreign_key

            #set_row_version
        }
    })
}

/// The name of a table in a schema, as `Entity::TABLE` has it: a dot that belongs to a name is doubled.
pub(crate) fn qualified(schema: &str, table: &str) -> Result<String, &'static str> {
    if schema.is_empty() {
        return Err("a schema has a name: leave `schema` out for the one that the connection uses");
    }
    if table.starts_with('.') {
        return Err("the name of a table in a schema cannot begin with a dot");
    }
    Ok(format!("{}.{}", schema.replace('.', ".."), table.replace('.', "..")))
}

/// The columns that the database makes: those with a default, and the computed ones.
#[derive(Default)]
struct Made {
    defaults: Vec<(usize, TokenStream)>,
    /// What tells whether a value of the column stands for "not set".
    unset: Vec<TokenStream>,
    computed: Vec<(usize, TokenStream)>,
}

impl Made {
    fn add(&mut self, position: usize, field: &Field, attributes: &FieldAttributes) -> syn::Result<()> {
        let ty = &field.ty;
        let (value, sql) = (&attributes.default, &attributes.default_sql);
        let first = [value.as_ref().map(Spanned::span), sql.as_ref().map(Spanned::span), attributes.computed.as_ref().map(Spanned::span)];
        if first.iter().flatten().count() > 1 {
            return Err(syn::Error::new(first.into_iter().flatten().last().expect("there are two"), "a column has one of `default`, `default_sql` and `computed`"));
        }
        let Some(place) = first.into_iter().flatten().next() else {
            return match (&attributes.sentinel, attributes.stored) {
                (Some(sentinel), _) => Err(syn::Error::new(sentinel.span(), "`sentinel` needs a `default` or `default_sql` on the same field")),
                (_, Some(stored)) => Err(syn::Error::new(stored, "`stored` needs a `computed = \"...\"` on the same field")),
                _ => Ok(()),
            };
        };
        for (is_there, option) in [
            (attributes.key, "key"),
            (attributes.row_version, "row_version"),
            (attributes.concurrency_token, "concurrency_token"),
            (attributes.foreign_key.is_some(), "foreign_key"),
        ] {
            if is_there {
                return Err(syn::Error::new(place, format!("the context has to know the value of a `{option}`, so the database cannot make it")));
            }
        }
        if let Some(sql) = &attributes.computed {
            if let Some(sentinel) = &attributes.sentinel {
                return Err(syn::Error::new(sentinel.span(), "a computed column is never set, so it needs no `sentinel`"));
            }
            let stored = attributes.stored.is_some();
            self.computed.push((position, quote!((#position, #sql, #stored))));
            return Ok(());
        }
        if let Some(stored) = attributes.stored {
            return Err(syn::Error::new(stored, "`stored` needs a `computed = \"...\"` on the same field"));
        }
        let inner = option_type(ty).unwrap_or(ty);
        let given = |expr: &Expr| quote_spanned!(expr.span()=> ::linqrs::query::macro_support::given_value::<#inner, _>(&#expr));
        self.defaults.push((
            position,
            match (value, sql) {
                (Some(value), _) => {
                    let value = given(value);
                    quote!(::linqrs::query::ColumnDefault::Value(#value))
                }
                (_, sql) => quote!(::linqrs::query::ColumnDefault::Sql(::std::string::String::from(#sql))),
            },
        ));
        // `false` is a value of its own when the default is `true`, as in Entity Framework.
        let sentinel = attributes.sentinel.as_ref().or(value.as_ref().filter(|_| is_bool(ty)));
        let unset = match sentinel {
            Some(sentinel) => given(sentinel),
            None => quote_spanned!(ty.span()=> <#ty as ::linqrs::query::SqlValue<#ty>>::to_value(&<#ty as ::linqrs::query::macro_support::Unset>::unset())),
        };
        self.unset.push(quote!(#position => *value == #unset));
        Ok(())
    }

    fn expand(&self, names: &[&Ident], types: &[&Type]) -> TokenStream {
        let (default_positions, defaults): (Vec<usize>, Vec<&TokenStream>) = self.defaults.iter().map(|(position, sql)| (*position, sql)).unzip();
        let (computed_positions, computed): (Vec<usize>, Vec<&TokenStream>) = self.computed.iter().map(|(position, column)| (*position, column)).unzip();
        let unset = &self.unset;
        let with_defaults = (!defaults.is_empty()).then(|| {
            quote! {
                const DEFAULTS: &'static [usize] = &[#(#default_positions),*];

                fn column_default(position: usize) -> ::core::option::Option<::linqrs::query::ColumnDefault> {
                    match position {
                        #(#default_positions => ::core::option::Option::Some(#defaults),)*
                        _ => ::core::option::Option::None,
                    }
                }

                fn is_unset(position: usize, value: &::linqrs::query::Value) -> bool {
                    match position {
                        #(#unset,)*
                        _ => false,
                    }
                }
            }
        });
        let with_computed = (!computed.is_empty()).then(|| quote!(const COMPUTED: &'static [(usize, &'static str, bool)] = &[#(#computed),*];));
        let mut positions = [default_positions, computed_positions].concat();
        positions.sort_unstable();
        let made_names = positions.iter().map(|position| names[*position]);
        let made_types = positions.iter().map(|position| types[*position]);
        let with_values = (!positions.is_empty()).then(|| {
            quote! {
                fn read_made(position: usize, value: ::linqrs::query::Value) -> ::core::result::Result<::linqrs::query::Value, ::linqrs::query::QueryError> {
                    match position {
                        #(#positions => ::linqrs::query::macro_support::read_made::<#made_types>(value),)*
                        _ => ::core::result::Result::Ok(value),
                    }
                }

                fn set_made(&mut self, position: usize, value: ::linqrs::query::Value) {
                    match position {
                        #(#positions => ::linqrs::query::macro_support::set_foreign_key(&mut self.#made_names, value),)*
                        _ => {}
                    }
                }
            }
        });
        quote!(#with_defaults #with_computed #with_values)
    }
}

/// The `T` of an `Option<T>`.
pub fn option_type(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ungrouped(ty) else {
        return None;
    };
    let segment = path.path.segments.last().filter(|segment| segment.ident == "Option")?;
    match &segment.arguments {
        PathArguments::AngleBracketed(arguments) => match arguments.args.first()? {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        },
        _ => None,
    }
}

fn is_bool(ty: &Type) -> bool {
    matches!(ungrouped(ty), Type::Path(path) if path.path.is_ident("bool"))
}

/// The options of `#[entity(...)]` on a field.
#[derive(Default)]
struct FieldAttributes {
    default: Option<Expr>,
    default_sql: Option<LitStr>,
    /// The value that stands for "not set".
    sentinel: Option<Expr>,
    computed: Option<LitStr>,
    stored: Option<Span>,
    check: Option<LitStr>,
    /// Where `owned` is.
    owned: Option<Span>,
    column: Option<String>,
    key: bool,
    concurrency_token: bool,
    row_version: bool,
    sql_type: Option<String>,
    index: bool,
    unique: bool,
    foreign_key: Option<Type>,
    principal_key: Option<Ident>,
    on_delete: Option<Ident>,
    navigation: navigation::Options,
    /// An option that is about a column.
    of_column: Option<Span>,
}

impl FieldAttributes {
    /// Whether there is another option than `owned` and `column`.
    fn is_more_than_owned(&self) -> bool {
        let made = self.default.is_some() || self.default_sql.is_some() || self.sentinel.is_some() || self.computed.is_some() || self.stored.is_some();
        let keyed = self.key || self.concurrency_token || self.row_version || self.index || self.unique || self.foreign_key.is_some();
        made || keyed || self.check.is_some() || self.sql_type.is_some() || self.navigation.is_given()
    }
}

fn field_attributes(attrs: &[Attribute]) -> syn::Result<FieldAttributes> {
    let mut found = FieldAttributes::default();
    let mut on_delete = None;
    let mut principal_key = None;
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
            } else if meta.path.is_ident("owned") {
                found.owned = Some(meta.path.span());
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
            } else if meta.path.is_ident("default") {
                found.default = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("default_sql") {
                found.default_sql = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("sentinel") {
                found.sentinel = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("computed") {
                found.computed = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("stored") {
                found.stored = Some(meta.path.span());
                Ok(())
            } else if meta.path.is_ident("check") {
                if !meta.input.peek(Token![=]) {
                    return Err(meta.error("a check of a field is `check = \"stars >= 0\"`; `check(\"name\", \"condition\")` is one of the struct"));
                }
                found.check = Some(meta.value()?.parse()?);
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
            } else if meta.path.is_ident("principal_key") {
                principal_key = Some(meta.path.span());
                found.principal_key = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("on_delete") {
                on_delete = Some(meta.path.span());
                found.on_delete = Some(constraint::delete_behavior(&meta)?);
                Ok(())
            } else {
                Err(meta.error(
                    "expected `column = \"...\"`, `key`, `concurrency_token`, `row_version`, `sql_type = \"...\"`, `index`, `unique`, `foreign_key = ...`, `principal_key = ...`, `on_delete = ...`, `default = ...`, `default_sql = \"...\"`, `sentinel = ...`, `computed = \"...\"`, `stored`, `check = \"...\"`, `owned`, `navigation` or `auto_include`",
                ))
            }
        })?;
    }
    match (on_delete, principal_key) {
        (Some(place), _) if found.foreign_key.is_none() => Err(syn::Error::new(place, "`on_delete` needs a `foreign_key = ...` on the same field")),
        (_, Some(place)) if found.foreign_key.is_none() => Err(syn::Error::new(place, "`principal_key` needs a `foreign_key = ...` on the same field")),
        _ => Ok(found),
    }
}

/// The options of `#[entity(...)]` on the struct.
#[derive(Default)]
struct StructAttributes {
    table: Option<LitStr>,
    schema: Option<LitStr>,
    /// Whether the table is a view, which someone else creates.
    is_view: bool,
    indexes: Vec<Index>,
    foreign_keys: Vec<ForeignKey>,
    /// The names and conditions of the checks.
    checks: Vec<(LitStr, LitStr)>,
}

fn struct_attributes(attrs: &[Attribute]) -> syn::Result<StructAttributes> {
    let mut found = StructAttributes::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("entity")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("table") {
                found.table = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("view") {
                found.table = Some(meta.value()?.parse()?);
                found.is_view = true;
                Ok(())
            } else if meta.path.is_ident("schema") {
                found.schema = Some(meta.value()?.parse()?);
                Ok(())
            } else if meta.path.is_ident("index") || meta.path.is_ident("unique") {
                found.indexes.push(Index::parse(&meta, meta.path.is_ident("unique"))?);
                Ok(())
            } else if meta.path.is_ident("foreign_key") {
                found.foreign_keys.push(ForeignKey::parse(&meta)?);
                Ok(())
            } else if meta.path.is_ident("check") {
                let content;
                parenthesized!(content in meta.input);
                let name = content.parse()?;
                content.parse::<Token![,]>()?;
                found.checks.push((name, content.parse()?));
                Ok(())
            } else {
                Err(meta.error("expected `table = \"...\"`, `view = \"...\"`, `schema = \"...\"`, `index(...)`, `unique(...)`, `foreign_key(...)` or `check(\"name\", \"condition\")`"))
            }
        })?;
    }
    if found.is_view && !(found.indexes.is_empty() && found.checks.is_empty()) {
        return Err(syn::Error::new(found.table.span(), "a view has no indexes and checks: they belong to the tables that it reads"));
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

pub fn snake_case(name: &str) -> String {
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

#[cfg(test)]
mod tests {
    use syn::parse_quote;

    use super::*;

    fn error(input: DeriveInput) -> String {
        expand(&input).unwrap_err().to_string()
    }

    #[test]
    fn a_column_is_made_in_one_way() {
        for (input, message) in [
            (parse_quote!(struct Item { id: i64, #[entity(default = 3, default_sql = "3")] stars: i32 }), "a column has one of `default`, `default_sql` and `computed`"),
            (parse_quote!(struct Item { id: i64, #[entity(default = 3, computed = "id")] stars: i32 }), "a column has one of `default`, `default_sql` and `computed`"),
            (parse_quote!(struct Item { id: i64, #[entity(sentinel = 3)] stars: i32 }), "`sentinel` needs a `default` or `default_sql` on the same field"),
            (parse_quote!(struct Item { id: i64, #[entity(stored)] stars: i32 }), "`stored` needs a `computed = \"...\"` on the same field"),
            (parse_quote!(struct Item { id: i64, #[entity(default = 1, stored)] stars: i32 }), "`stored` needs a `computed = \"...\"` on the same field"),
            (parse_quote!(struct Item { id: i64, #[entity(computed = "id", sentinel = 3)] stars: i32 }), "a computed column is never set, so it needs no `sentinel`"),
            (parse_quote!(struct Item { #[entity(key, default = 3)] number: i64 }), "the context has to know the value of a `key`, so the database cannot make it"),
            (parse_quote!(struct Item { id: i64, #[entity(row_version, default = 3)] version: i64 }), "the context has to know the value of a `row_version`, so the database cannot make it"),
            (parse_quote!(struct Item { id: i64, #[entity(foreign_key = Blog, default = 3)] blog_id: i64 }), "the context has to know the value of a `foreign_key`, so the database cannot make it"),
            (parse_quote!(struct Item { id: i64, #[entity(check("a", "id > 0"))] stars: i32 }), "a check of a field is `check = \"stars >= 0\"`; `check(\"name\", \"condition\")` is one of the struct"),
            (parse_quote!(#[entity(check("CK_a", "id > 0"), check("ck_A", "id > 1"))] struct Item { id: i64 }), "two checks are named `ck_A`"),
        ] {
            assert_eq!(error(input), message);
        }
    }
}
