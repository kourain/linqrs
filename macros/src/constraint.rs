//! The indexes and foreign keys that `#[entity(...)]` declares, on a field or on the struct.

use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Ident, LitStr, Token, Type, token};

/// An index of some fields.
pub struct Index {
    unique: bool,
    columns: Vec<Ident>,
    descending: Vec<Ident>,
    name: Option<LitStr>,
    filter: Option<LitStr>,
}

impl Index {
    /// The index of `field` alone, for `index` or `unique` on it.
    pub fn of(field: &Ident, unique: bool) -> Self {
        Index {
            unique,
            columns: vec![field.clone()],
            descending: Vec::new(),
            name: None,
            filter: None,
        }
    }

    /// Reads what is in the parentheses of `index(...)` or `unique(...)` on the struct.
    pub fn parse(meta: &ParseNestedMeta<'_>, unique: bool) -> syn::Result<Self> {
        let (mut columns, mut descending, mut name, mut filter) = (Vec::new(), Vec::new(), None, None);
        meta.parse_nested_meta(|meta| {
            if meta.input.peek(Token![=]) {
                let option = match meta.path.get_ident() {
                    Some(option) if option == "name" => &mut name,
                    Some(option) if option == "filter" => &mut filter,
                    _ => return Err(meta.error("expected `name = \"...\"` or `filter = \"...\"`")),
                };
                *option = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("descending") && meta.input.peek(token::Paren) {
                meta.parse_nested_meta(|meta| {
                    let field = field(&meta)?;
                    columns.push(field.clone());
                    descending.push(field);
                    Ok(())
                })?;
            } else {
                columns.push(field(&meta)?);
            }
            Ok(())
        })?;
        if columns.is_empty() {
            return Err(meta.error("expected the names of the fields of the index"));
        }
        Ok(Index { unique, columns, descending, name, filter })
    }

    /// The name of the index, by which the database tells it apart. Names have no case in SQLite.
    fn name_in(&self, fields: &Fields<'_>) -> syn::Result<String> {
        let name = match &self.name {
            Some(name) => name.value(),
            // `linqrs` gives it this one.
            None => {
                let columns = fields.positions(&self.columns)?.into_iter().map(|position| fields.columns[position].as_str());
                format!("IX_{}_{}", fields.table, columns.collect::<Vec<_>>().join("_"))
            }
        };
        Ok(name.to_lowercase())
    }

    fn expand(&self, fields: &Fields<'_>) -> syn::Result<TokenStream> {
        let columns = fields.positions(&self.columns)?;
        let descending = fields.positions(&self.descending)?;
        let unique = self.unique.then(|| quote!(.unique()));
        let descending = (!descending.is_empty()).then(|| quote!(.descending(&[#(#descending),*])));
        let name = self.name.iter();
        let filter = self.filter.iter();
        Ok(quote!(::linqrs::query::Index::on(&[#(#columns),*]) #unique #descending #(.name(#name))* #(.filter(#filter))*))
    }
}

/// A foreign key of some fields to the key of the entity `principal`.
pub struct ForeignKey {
    columns: Vec<Ident>,
    pub principal: Type,
    /// The fields of the principal to which it refers, or none for its key.
    principal_key: Vec<Ident>,
    on_delete: Option<Ident>,
    name: Option<LitStr>,
}

impl ForeignKey {
    /// The foreign key of `field` alone, for `foreign_key = ...` on it.
    pub fn of(field: &Ident, principal: Type, principal_key: Option<Ident>, on_delete: Option<Ident>) -> Self {
        ForeignKey {
            columns: vec![field.clone()],
            principal,
            principal_key: principal_key.into_iter().collect(),
            on_delete,
            name: None,
        }
    }

    /// Reads what is in the parentheses of `foreign_key(...)` on the struct.
    pub fn parse(meta: &ParseNestedMeta<'_>) -> syn::Result<Self> {
        let (mut columns, mut principal, mut principal_key, mut on_delete, mut name) = (Vec::new(), None, Vec::new(), None, None);
        meta.parse_nested_meta(|meta| {
            if meta.path.is_ident("principal_key") && meta.input.peek(token::Paren) {
                meta.parse_nested_meta(|meta| {
                    principal_key.push(field(&meta)?);
                    Ok(())
                })?;
            } else if !meta.input.peek(Token![=]) {
                columns.push(field(&meta)?);
            } else if meta.path.is_ident("references") {
                principal = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("on_delete") {
                on_delete = Some(delete_behavior(&meta)?);
            } else if meta.path.is_ident("name") {
                name = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error("expected `references = ...`, `principal_key(...)`, `on_delete = ...` or `name = \"...\"`"));
            }
            Ok(())
        })?;
        let Some(principal) = principal.filter(|_| !columns.is_empty()) else {
            return Err(meta.error("expected the names of the fields and `references = ...`, the entity whose key they hold"));
        };
        if !principal_key.is_empty() && principal_key.len() != columns.len() {
            return Err(meta.error("a foreign key has as many fields as its `principal_key(...)`"));
        }
        Ok(ForeignKey { columns, principal, principal_key, on_delete, name })
    }

    fn expand(&self, fields: &Fields<'_>) -> syn::Result<TokenStream> {
        let columns = fields.positions(&self.columns)?;
        let principal = &self.principal;
        let on_delete = self.on_delete.iter();
        let name = self.name.iter();
        let to = if self.principal_key.is_empty() {
            quote!(::linqrs::query::ForeignKey::to::<#principal>(&[#(#columns),*]))
        } else {
            let (names, count) = (self.principal_key.iter().map(|field| field.unraw().to_string()), self.principal_key.len());
            quote!({
                const KEY: [usize; #count] = ::linqrs::query::macro_support::positions::<#principal, #count>([#(#names),*]);
                ::linqrs::query::ForeignKey::to_columns::<#principal>(&[#(#columns),*], &KEY)
            })
        };
        Ok(quote! {
            #to #(.on_delete(::linqrs::query::DeleteBehavior::#on_delete))* #(.name(#name))*
        })
    }

    /// Fails to compile when the fields cannot hold the key, or the `NULL` of `SetNull`.
    fn check(&self, fields: &Fields<'_>) -> syn::Result<TokenStream> {
        let types: Vec<&Type> = fields.positions(&self.columns)?.into_iter().map(|position| fields.types[position]).collect();
        let principal = &self.principal;
        if !self.principal_key.is_empty() {
            let keys = &self.principal_key;
            // The types of the fields of another struct are only known where they are used.
            return Ok(quote_spanned! {principal.span()=>
                const _: fn(&#principal) = |principal| {
                    #(::linqrs::query::macro_support::refers_to_field::<#types, _>(&principal.#keys);)*
                };
            }
            .into_iter()
            .chain(self.check_set_null(&types))
            .collect());
        }
        let columns = match types.as_slice() {
            [ty] => quote!(#ty),
            _ => quote_spanned!(principal.span()=> ::linqrs::query::macro_support::Fields<(#(#types,)*)>),
        };
        let mut check = quote_spanned! {principal.span()=>
            const _: () = ::linqrs::query::macro_support::assert_refers_to::<#columns, <#principal as ::linqrs::query::EntityValues>::Key>();
        };
        check.extend(self.check_set_null(&types));
        Ok(check)
    }

    fn check_set_null(&self, types: &[&Type]) -> TokenStream {
        let mut check = TokenStream::new();
        if let Some(on_delete) = self.on_delete.as_ref().filter(|on_delete| *on_delete == "SetNull") {
            check.extend(quote_spanned! {on_delete.span()=>
                const _: () = assert!(#(<#types as ::linqrs::query::FromRow>::NULLABLE)&&*, "`SetNull` needs an `Option`, or the column cannot be `NULL`");
            });
        }
        check
    }
}

/// Reads the value of `on_delete = ...`.
pub fn delete_behavior(meta: &ParseNestedMeta<'_>) -> syn::Result<Ident> {
    let behavior: Ident = meta.value()?.parse()?;
    if ["Cascade", "SetNull", "Restrict", "NoAction"].iter().any(|known| behavior == known) {
        return Ok(behavior);
    }
    Err(syn::Error::new(behavior.span(), "expected `Cascade`, `SetNull`, `Restrict` or `NoAction`"))
}

/// Reads the name of a field.
fn field(meta: &ParseNestedMeta<'_>) -> syn::Result<Ident> {
    meta.path.get_ident().cloned().ok_or_else(|| meta.error("expected the name of a field"))
}

/// The fields of an entity, with their types and the names of their columns.
pub struct Fields<'a> {
    pub entity: &'a Ident,
    pub table: &'a str,
    pub names: &'a [&'a Ident],
    pub types: &'a [&'a Type],
    pub columns: &'a [String],
}

impl Fields<'_> {
    /// The positions of the fields `names`, which are all different.
    fn positions(&self, names: &[Ident]) -> syn::Result<Vec<usize>> {
        let mut positions = Vec::new();
        for name in names {
            let Some(position) = self.names.iter().position(|field| field.unraw() == name.unraw()) else {
                return Err(syn::Error::new(name.span(), format!("`{}` has no field `{}`", self.entity, name.unraw())));
            };
            if positions.contains(&position) {
                return Err(syn::Error::new(name.span(), format!("`{}` is here twice", name.unraw())));
            }
            positions.push(position);
        }
        Ok(positions)
    }
}

/// The constants of `EntityValues` that hold the indexes and foreign keys, and what checks them.
pub struct Constraints {
    pub constants: TokenStream,
    pub checks: TokenStream,
    /// The positions of the fields in a foreign key.
    pub referring: Vec<usize>,
}

pub fn expand(fields: &Fields<'_>, indexes: &[Index], foreign_keys: &[ForeignKey]) -> syn::Result<Constraints> {
    let mut names = Vec::new();
    for index in indexes {
        let name = index.name_in(fields)?;
        if names.contains(&name) {
            let place = index.name.as_ref().map_or(index.columns[0].span(), LitStr::span);
            return Err(syn::Error::new(place, "another index has the same name: it has these fields too, or the same `name = \"...\"`"));
        }
        names.push(name);
    }
    let mut constants = TokenStream::new();
    let mut checks = TokenStream::new();
    if !indexes.is_empty() {
        let indexes = indexes.iter().map(|index| index.expand(fields)).collect::<syn::Result<Vec<_>>>()?;
        constants.extend(quote!(const INDEXES: &'static [::linqrs::query::Index] = &[#(#indexes),*];));
    }
    let mut referring = Vec::new();
    if !foreign_keys.is_empty() {
        for key in foreign_keys {
            checks.extend(key.check(fields)?);
            referring.extend(fields.positions(&key.columns)?);
        }
        let entity = fields.entity;
        let foreign_keys = foreign_keys.iter().map(|key| key.expand(fields)).collect::<syn::Result<Vec<_>>>()?;
        constants.extend(quote!(const FOREIGN_KEYS: &'static [::linqrs::query::ForeignKey] = &[#(#foreign_keys),*];));
        // A constant of a trait is only evaluated where it is used.
        checks.extend(quote!(const _: &[::linqrs::query::ForeignKey] = <#entity as ::linqrs::query::EntityValues>::FOREIGN_KEYS;));
    }
    Ok(Constraints { constants, checks, referring })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_principal_key_names_the_fields_of_the_other_entity() {
        let expanded = |input: syn::DeriveInput| crate::entity::expand(&input).map(|tokens| tokens.to_string().replace(' ', "")).map_err(|error| error.to_string());
        let one = expanded(syn::parse_quote!(struct City { id: i64, #[entity(foreign_key = Country, principal_key = r#type)] country: String })).unwrap();
        assert!(one.contains(r#"positions::<Country,1usize>(["type"])"#) && one.contains("to_columns::<Country>(&[1usize],&KEY)") && one.contains("refers_to_field::<String,_>(&principal.r#type)"), "{one}");
        let two = expanded(syn::parse_quote!(#[entity(foreign_key(land, part, references = Region, principal_key(code, number)))] struct Place { id: i64, land: String, part: i32 })).unwrap();
        assert!(two.contains(r#"positions::<Region,2usize>(["code","number"])"#), "{two}");
        let few = expanded(syn::parse_quote!(#[entity(foreign_key(land, part, references = Region, principal_key(code)))] struct Place { id: i64, land: String, part: i32 })).unwrap_err();
        assert_eq!(few, "a foreign key has as many fields as its `principal_key(...)`");
        let alone = expanded(syn::parse_quote!(struct City { id: i64, #[entity(principal_key = code)] country: String })).unwrap_err();
        assert_eq!(alone, "`principal_key` needs a `foreign_key = ...` on the same field");
    }

    use syn::{DeriveInput, parse_quote};

    use crate::entity::expand;

    fn error(input: DeriveInput) -> String {
        expand(&input).unwrap_err().to_string()
    }

    #[test]
    fn only_fields_of_the_struct_have_an_index_or_a_foreign_key() {
        assert_eq!(error(parse_quote!(#[entity(index(autor))] struct Post { id: i64, author: String })), "`Post` has no field `autor`");
        assert_eq!(error(parse_quote!(#[entity(index(id, descending(star)))] struct Post { id: i64, stars: i32 })), "`Post` has no field `star`");
        assert_eq!(error(parse_quote!(#[entity(foreign_key(blog, references = Blog))] struct Post { id: i64, blog_id: i64 })), "`Post` has no field `blog`");
        // The names are those of the fields, not of the columns.
        assert_eq!(error(parse_quote!(#[entity(unique(full_name))] struct User { id: i64, #[entity(column = "full_name")] name: String })), "`User` has no field `full_name`");
    }

    #[test]
    fn a_field_named_like_a_keyword_needs_no_prefix() {
        let inputs: [DeriveInput; 2] = [
            parse_quote!(#[entity(index(r#type))] struct Item { id: i64, r#type: i64 }),
            parse_quote!(#[entity(index(type))] struct Item { id: i64, r#type: i64 }),
        ];
        for input in inputs {
            let expanded = expand(&input).unwrap().to_string();
            assert!(expanded.contains("Index :: on (& [1usize])"), "{expanded}");
        }
    }

    #[test]
    fn a_field_is_in_an_index_or_foreign_key_once() {
        assert_eq!(error(parse_quote!(#[entity(unique(slug, slug))] struct Post { id: i64, slug: String })), "`slug` is here twice");
        assert_eq!(error(parse_quote!(#[entity(index(slug, descending(slug)))] struct Post { id: i64, slug: String })), "`slug` is here twice");
        assert_eq!(error(parse_quote!(#[entity(foreign_key(a, a, references = Slot))] struct Book { id: i64, a: i64 })), "`a` is here twice");
    }

    #[test]
    fn two_indexes_have_two_names() {
        let same = "another index has the same name: it has these fields too, or the same `name = \"...\"`";
        assert_eq!(error(parse_quote!(#[entity(index(slug))] struct Post { id: i64, #[entity(unique)] slug: String })), same);
        assert_eq!(error(parse_quote!(#[entity(index(slug, name = "a"), index(id, name = "A"))] struct Post { id: i64, slug: String })), same);
        assert_eq!(error(parse_quote!(#[entity(table = "posts", index(slug), index(id, name = "IX_posts_slug"))] struct Post { id: i64, slug: String })), same);
        // Another order of the fields makes another index, and so does another name.
        let indexes = expand(&parse_quote!(#[entity(index(a, b), index(b, a), index(a, b, name = "again"))] struct Post { id: i64, a: i64, b: i64 }));
        assert_eq!(indexes.unwrap().to_string().matches("Index :: on").count(), 3);
    }

    #[test]
    fn an_index_or_foreign_key_that_says_too_little_is_an_error() {
        assert_eq!(error(parse_quote!(#[entity(unique(name = "a"))] struct Post { id: i64 })), "expected the names of the fields of the index");
        let references = "expected the names of the fields and `references = ...`, the entity whose key they hold";
        assert_eq!(error(parse_quote!(#[entity(foreign_key(id))] struct Post { id: i64 })), references);
        assert_eq!(error(parse_quote!(#[entity(foreign_key(references = Blog))] struct Post { id: i64 })), references);
        assert_eq!(error(parse_quote!(struct Post { id: i64, #[entity(on_delete = Cascade)] blog_id: i64 })), "`on_delete` needs a `foreign_key = ...` on the same field");
    }

    #[test]
    fn options_that_do_nothing_are_errors() {
        assert_eq!(error(parse_quote!(#[entity(view = "a", index(b))] struct A { id: i64, b: i64 })), "a view has no indexes and checks: they belong to the tables that it reads");
        assert_eq!(error(parse_quote!(#[entity(index(id, where = "id > 0"))] struct Post { id: i64 })), "expected `name = \"...\"` or `filter = \"...\"`");
        assert_eq!(error(parse_quote!(#[entity(foreign_key(id, references = Blog, on_update = Cascade))] struct Post { id: i64 })), "expected `references = ...`, `principal_key(...)`, `on_delete = ...` or `name = \"...\"`");
        let behaviors = "expected `Cascade`, `SetNull`, `Restrict` or `NoAction`";
        assert_eq!(error(parse_quote!(#[entity(foreign_key(id, references = Blog, on_delete = Nothing))] struct Post { id: i64 })), behaviors);
        assert_eq!(error(parse_quote!(struct Post { id: i64, #[entity(foreign_key = Blog, on_delete = ClientSetNull)] blog_id: i64 })), behaviors);
        assert_eq!(
            error(parse_quote!(struct Post { id: i64, #[entity(foreign_key = Blog, foreign_key = Post)] blog_id: i64 })),
            "a field has one `foreign_key`; `foreign_key(...)` on the struct declares another one"
        );
        assert_eq!(error(parse_quote!(#[entity(indexes(id))] struct Post { id: i64 })), "expected `table = \"...\"`, `view = \"...\"`, `schema = \"...\"`, `index(...)`, `unique(...)`, `foreign_key(...)` or `check(\"name\", \"condition\")`");
        assert!(error(parse_quote!(struct Post { id: i64, #[entity(uniqe)] slug: String })).contains("`index`, `unique`, `foreign_key = ...`, `principal_key = ...`, `on_delete = ...`, `default = ...`"));
    }

    #[test]
    fn a_key_in_a_foreign_key_is_not_generated() {
        let generated = |input: DeriveInput| {
            let expanded = expand(&input).unwrap().to_string();
            let is_generated = expanded.contains("const GENERATED : & 'static [usize] = & [0usize] ;");
            assert!(is_generated || expanded.contains("const GENERATED : & 'static [usize] = & [] ;"), "{expanded}");
            // Only such a key has temporary ones.
            assert_eq!(expanded.contains("const TEMPORARY_KEY"), is_generated, "{expanded}");
            is_generated
        };
        assert!(generated(parse_quote!(struct Blog { id: i64 })));
        assert!(generated(parse_quote!(struct Post { id: i64, #[entity(foreign_key = Blog)] blog_id: i64 })));
        assert!(!generated(parse_quote!(struct Profile { #[entity(key, foreign_key = User)] user_id: i64 })));
        assert!(!generated(parse_quote!(#[entity(foreign_key(id, part, references = Slot))] struct Book { id: i64, part: i64 })));
    }
}
