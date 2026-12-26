//! The fields of an entity that hold its related entities, like the navigation properties of Entity
//! Framework.

use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;
use syn::{Field, GenericArgument, Ident, PathArguments, Token, Type};

use crate::entity::ungrouped;

/// The options of `#[entity(...)]` on a navigation.
#[derive(Default)]
pub struct Options {
    /// Where `navigation` is.
    navigation: Option<Span>,
    /// The field of the foreign key that `navigation = ...` names.
    key: Option<Ident>,
    /// Where `auto_include` is.
    auto_include: Option<Span>,
}

impl Options {
    /// Reads the option at `meta`, and returns whether it is one of these.
    pub fn parse(&mut self, meta: &ParseNestedMeta<'_>) -> syn::Result<bool> {
        if meta.path.is_ident("navigation") {
            self.navigation = Some(meta.path.span());
            if meta.input.peek(Token![=]) {
                self.key = Some(meta.value()?.call(Ident::parse_any)?);
            }
        } else if meta.path.is_ident("auto_include") {
            self.auto_include = Some(meta.path.span());
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// Whether the field is said to be a navigation.
    pub fn is_given(&self) -> bool {
        self.navigation.is_some() || self.auto_include.is_some()
    }
}

/// How a field holds its related entities.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// `Vec<T>`.
    Many,
    /// `Option<T>`.
    One,
    /// `T`.
    Required,
}

/// The type of a navigation.
pub struct Shape<'a> {
    kind: Kind,
    entity: &'a Type,
    /// Whether the one entity is in a `Box`.
    is_boxed: bool,
}

/// The shape of a field of type `ty`, or `None` for a column. A `Vec` is a navigation unless its items
/// are values of a column. One entity is recognized by its foreign key, to one of `principals`, by
/// the `Box` in an `Option`, which no column has, or by the options.
pub fn shape_of<'a>(ty: &'a Type, options: &Options, principals: &[&Type]) -> Option<Shape<'a>> {
    let is_entity = |entity: &Type| options.is_given() || principals.iter().any(|principal| name_of(principal).is_some_and(|name| name_of(entity) == Some(name)));
    let shape = |kind, entity, is_boxed| Some(Shape { kind, entity, is_boxed });
    if let Some(item) = argument(ty, "Vec") {
        return if is_value(item) { None } else { shape(Kind::Many, item, false) };
    }
    if let Some(value) = argument(ty, "Option") {
        return match argument(value, "Box") {
            Some(entity) => shape(Kind::One, entity, true),
            None if argument(value, "Vec").is_none() && is_entity(value) => shape(Kind::One, value, false),
            None => None,
        };
    }
    let (entity, is_boxed) = match argument(ty, "Box") {
        Some(entity) => (entity, true),
        None => (ty, false),
    };
    if name_of(entity).is_some() && is_entity(entity) { shape(Kind::Required, entity, is_boxed) } else { None }
}

/// The type `T` when `ty` is written as `name<T>`.
fn argument<'a>(ty: &'a Type, name: &str) -> Option<&'a Type> {
    let Type::Path(path) = ungrouped(ty) else {
        return None;
    };
    let segment = path.path.segments.last().filter(|segment| segment.ident == name)?;
    match &segment.arguments {
        PathArguments::AngleBracketed(arguments) if arguments.args.len() == 1 => match &arguments.args[0] {
            GenericArgument::Type(ty) => Some(ty),
            _ => None,
        },
        _ => None,
    }
}

/// The last name in the path of a type.
fn name_of(ty: &Type) -> Option<&Ident> {
    match ungrouped(ty) {
        Type::Path(path) => path.path.segments.last().map(|segment| &segment.ident),
        _ => None,
    }
}

/// Whether `ty` is the type of a value and no entity: `Vec<u8>` is a column, and a `Vec<String>` is
/// better told that it is none.
fn is_value(ty: &Type) -> bool {
    const VALUES: &[&str] = &["u8", "u16", "u32", "u64", "usize", "i8", "i16", "i32", "i64", "isize", "f32", "f64", "bool", "char", "String", "str"];
    name_of(ty).is_none_or(|name| VALUES.iter().any(|value| name == value))
}

/// A field with related entities.
pub struct Navigation<'a> {
    field: &'a Field,
    name: &'a Ident,
    shape: Shape<'a>,
    /// The name of a field of its foreign key.
    key: Option<String>,
    /// Whether the program says that every query shall load it.
    auto_include: bool,
}

impl<'a> Navigation<'a> {
    /// `of_column` is where the field has an option that is about a column.
    pub fn new(field: &'a Field, options: &Options, shape: Shape<'a>, of_column: Option<Span>) -> syn::Result<Self> {
        let name = field.ident.as_ref().expect("named field");
        if let Some(place) = of_column {
            return Err(syn::Error::new(place, format!("`{name}` holds related entities and is no column: on it, `#[entity(...)]` takes `navigation` and `auto_include`")));
        }
        if let Some(place) = options.auto_include
            && shape.kind != Kind::Required
        {
            return Err(syn::Error::new(place, "`auto_include` is for a navigation that is neither an `Option` nor a `Vec`: only `include` loads this one"));
        }
        Ok(Navigation {
            field,
            name,
            shape,
            key: options.key.as_ref().map(|key| key.unraw().to_string()),
            auto_include: options.auto_include.is_some(),
        })
    }

    fn key(&self) -> TokenStream {
        match &self.key {
            Some(key) => quote!(::core::option::Option::Some(#key)),
            None => quote!(::core::option::Option::None),
        }
    }

    /// The columns that relate `owner` to the entities. They are looked up when the program is
    /// compiled.
    fn link(&self, owner: &Ident) -> TokenStream {
        let (entity, key) = (self.shape.entity, self.key());
        let function = match self.shape.kind {
            Kind::Many => quote!(to_many),
            Kind::One => quote!(to_one),
            Kind::Required => quote!(to_required),
        };
        quote_spanned!(self.field.ty.span()=> ::linqrs::query::Link::#function::<#owner, #entity>(#key))
    }

    /// The warning that every query of `owner` reads more than its own table. A macro has no other way
    /// to give one than to use something deprecated.
    fn warning(&self, owner: &Ident) -> Option<TokenStream> {
        if self.shape.kind != Kind::Required || self.auto_include {
            return None;
        }
        let (name, entity) = (self.name.unraw(), name_of(self.shape.entity)?);
        let note = format!(
            "`{owner}.{name}` is no `Option`, so every query that returns a `{owner}` also joins and reads its `{entity}`: \
             mark the field with `#[entity(auto_include)]` if that is what you want, or make it an `Option`, which only `include` loads"
        );
        // The compiler is silent about what is deprecated in the code of a macro, so the name is at the field.
        let used = Ident::new("always_included", self.field.ty.span());
        Some(quote! {
            const _: () = {
                #[deprecated(note = #note)]
                const fn #used() {}
                #used()
            };
        })
    }
}

/// What the navigations add to the code of `#[derive(Entity)]`.
pub struct Expansion {
    pub items: TokenStream,
    /// The fields of the struct that query closures receive, and their values.
    pub handle_fields: Vec<TokenStream>,
    pub handle_values: Vec<TokenStream>,
    /// In `impl Entity`.
    pub entity_items: TokenStream,
    /// In `impl FromRow`: what the width gets, the fields, in the order of the row, and more.
    pub widths: TokenStream,
    pub reads: Vec<TokenStream>,
    pub is_missing: TokenStream,
    /// In `impl SqlRow`.
    pub required: TokenStream,
}

pub fn expand(owner: &Ident, navigations: &[Navigation<'_>]) -> Expansion {
    let mut expansion = Expansion {
        items: TokenStream::new(),
        handle_fields: Vec::new(),
        handle_values: Vec::new(),
        entity_items: TokenStream::new(),
        widths: TokenStream::new(),
        reads: Vec::new(),
        is_missing: TokenStream::new(),
        required: TokenStream::new(),
    };
    if navigations.is_empty() {
        return expansion;
    }
    let (mut required, mut defaults, mut loads, mut keeps) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut visits, mut changes) = (Vec::new(), Vec::new());
    for (position, navigation) in navigations.iter().enumerate() {
        let (name, vis, entity) = (navigation.name, &navigation.field.vis, navigation.shape.entity);
        let link = navigation.link(owner);
        let span = navigation.field.ty.span();
        // A constant is evaluated wherever the entity is, so that a wrong navigation does not compile.
        expansion.items.extend(quote_spanned!(span=> const _: ::linqrs::query::Link = #link;));
        expansion.items.extend(navigation.warning(owner));
        let is_boxed = navigation.shape.is_boxed;
        let load = match navigation.shape.kind {
            Kind::Many => quote!(rows.many(&mut self.#name)?),
            Kind::One if is_boxed => quote!(self.#name = rows.one()?.map(::std::boxed::Box::new)),
            Kind::One => quote!(self.#name = rows.one()?),
            Kind::Required if is_boxed => quote!(rows.fill(&mut *self.#name)?),
            Kind::Required => quote!(rows.fill(&mut self.#name)?),
        };
        loads.push(quote!(#position => #load,));
        let (entities, entities_mut) = match navigation.shape.kind {
            Kind::One if is_boxed => (quote!(self.#name.as_deref().into_iter()), quote!(self.#name.as_deref_mut().into_iter())),
            Kind::Many | Kind::One => (quote!(self.#name.iter()), quote!(self.#name.iter_mut())),
            Kind::Required if is_boxed => (quote!(::core::iter::once(&*self.#name)), quote!(::core::iter::once(&mut *self.#name))),
            Kind::Required => (quote!(::core::iter::once(&self.#name)), quote!(::core::iter::once(&mut self.#name))),
        };
        let memory = match navigation.shape.kind {
            Kind::Many => quote!(::linqrs::query::macro_support::Memory::of(&self.#name)),
            Kind::One => quote!(::linqrs::query::macro_support::Memory::of_one(self.#name.is_some())),
            Kind::Required => quote!(::linqrs::query::macro_support::Memory::of_one(true)),
        };
        visits.push(quote!(visitor.visit(#position, const { #link }, #memory, #entities);));
        changes.push(quote!(visitor.visit(#position, #entities_mut);));
        keeps.push(quote! {
            if const { #link }.is_same(&new, &old) {
                ::core::mem::swap(&mut self.#name, &mut other.#name);
            }
        });
        match navigation.shape.kind {
            Kind::Required => {
                let index = required.len();
                let key = navigation.key();
                required.push(quote!(::linqrs::query::Required::new::<#owner, #entity>(#key)));
                expansion.handle_fields.push(quote!(#vis #name: ::linqrs::query::RequiredNavigation<#entity>));
                expansion.handle_values.push(quote!(#name: ::linqrs::query::RequiredNavigation::of::<#owner>(#position, #index).in_table(table)));
                expansion.widths.extend(quote_spanned!(span=> + <#entity as ::linqrs::query::FromRow>::WIDTH));
                let read = quote!(<#entity as ::linqrs::query::FromRow>::from_row(row)?);
                let read = if is_boxed { quote!(::std::boxed::Box::new(#read)) } else { read };
                expansion.reads.push(quote!(#name: #read));
            }
            Kind::Many | Kind::One => {
                defaults.push(quote!(#name: ::core::default::Default::default()));
                let holder = if navigation.shape.kind == Kind::Many { quote!(::std::vec::Vec) } else { quote!(::core::option::Option) };
                expansion.handle_fields.push(quote!(#vis #name: ::linqrs::query::Navigation<#entity, #holder<#entity>>));
                expansion.handle_values.push(quote!(#name: ::linqrs::query::Navigation::of::<#owner>(#position, const { #link }).in_table(table)));
            }
        }
    }
    expansion.reads.extend(defaults);
    expansion.entity_items = quote! {
        fn set_related(&mut self, position: usize, rows: ::linqrs::query::RelatedRows<'_>) -> ::core::result::Result<(), ::linqrs::query::QueryError> {
            match position {
                #(#loads)*
                _ => {}
            }
            ::core::result::Result::Ok(())
        }

        fn take_related(&mut self, other: &mut Self) {
            let new = ::linqrs::query::EntityValues::values(self);
            let old = ::linqrs::query::EntityValues::values(other);
            #(#keeps)*
        }

        fn visit_related<V: ::linqrs::query::macro_support::RelatedVisitor>(&self, visitor: &mut V) {
            #(#visits)*
        }

        fn visit_related_mut<V: ::linqrs::query::macro_support::RelatedVisitorMut>(&mut self, visitor: &mut V) {
            #(#changes)*
        }
    };
    if !required.is_empty() {
        expansion.entity_items.extend(quote!(const REQUIRED: &'static [::linqrs::query::Required] = &[#(#required),*];));
        expansion.required = quote!(const REQUIRED: &'static [::linqrs::query::Required] = <Self as ::linqrs::query::Entity>::REQUIRED;);
        expansion.is_missing = quote! {
            fn is_missing(row: &[::linqrs::query::Value]) -> bool {
                ::linqrs::query::macro_support::is_missing::<Self>(row)
            }
        };
    }
    expansion
}

#[cfg(test)]
mod tests {
    use syn::{DeriveInput, parse_quote};

    use crate::entity;

    fn expanded(input: DeriveInput) -> String {
        entity::expand(&input).unwrap().to_string().replace(' ', "")
    }

    fn error(input: DeriveInput) -> String {
        entity::expand(&input).unwrap_err().to_string()
    }

    /// The link of the field, as it is written in the code.
    fn link(function: &str, key: &str) -> String {
        format!("const_:::linqrs::query::Link=::linqrs::query::Link::{function}({key});")
    }

    #[test]
    fn the_type_tells_a_navigation_from_a_column() {
        let post = expanded(parse_quote!(
            struct Post {
                id: i64,
                #[entity(foreign_key = crate::Blog)]
                blog_id: i64,
                blog: Option<Blog>,
                data: Vec<u8>,
                more: Option<Vec<u8>>,
                note: Option<String>,
                parent: Option<Box<Post>>,
                comments: Vec<models::Comment>,
            }
        ));
        assert!(post.contains(r#"COLUMNS:&'static[&'staticstr]=&["id","blog_id","data","more","note"]"#), "{post}");
        assert!(post.contains(&link("to_one::<Post,Blog>", "::core::option::Option::None")), "{post}");
        assert!(post.contains(&link("to_one::<Post,Post>", "::core::option::Option::None")), "{post}");
        assert!(post.contains(&link("to_many::<Post,models::Comment>", "::core::option::Option::None")), "{post}");
        assert!(!post.contains("deprecated") && !post.contains("REQUIRED"), "{post}");
        // Without a foreign key, only the option tells.
        let blog = expanded(parse_quote!(struct Blog { id: i64, header: Option<Header>, #[entity(navigation = blog_id)] footer: Option<Footer> }));
        assert!(blog.contains(r#"COLUMNS:&'static[&'staticstr]=&["id","header"]"#), "{blog}");
        assert!(blog.contains(&link("to_one::<Blog,Footer>", r#"::core::option::Option::Some("blog_id")"#)), "{blog}");
        // A foreign key on the struct counts, too.
        let booking = expanded(parse_quote!(#[entity(foreign_key(hall, number, references = Seat))] struct Booking { id: i64, hall: String, number: i64, seat: Option<Seat> }));
        assert!(booking.contains(&link("to_one::<Booking,Seat>", "::core::option::Option::None")), "{booking}");
    }

    #[test]
    fn a_navigation_without_option_warns_unless_it_is_meant() {
        let warned = expanded(parse_quote!(struct Post { id: i64, #[entity(foreign_key = Blog)] blog_id: i64, blog: Blog }));
        assert!(warned.contains(&link("to_required::<Post,Blog>", "::core::option::Option::None")), "{warned}");
        let note = "`Post.blog`isno`Option`,soeveryquerythatreturnsa`Post`alsojoinsandreadsits`Blog`:markthefieldwith`#[entity(auto_include)]`ifthatiswhatyouwant,ormakeitan`Option`,whichonly`include`loads";
        assert!(warned.contains(&format!("#[deprecated(note=\"{note}\")]")), "{warned}");
        assert!(expanded(parse_quote!(struct Post { id: i64, #[entity(foreign_key = Blog)] blog_id: i64, #[entity(navigation)] blog: Box<Blog> })).contains("deprecated"));
        let meant = expanded(parse_quote!(struct Post { id: i64, #[entity(foreign_key = Blog)] blog_id: i64, #[entity(auto_include)] blog: Blog }));
        assert!(meant.contains(&link("to_required::<Post,Blog>", "::core::option::Option::None")) && !meant.contains("deprecated"), "{meant}");
    }

    #[test]
    fn options_that_do_not_fit_are_errors() {
        let auto = "`auto_include` is for a navigation that is neither an `Option` nor a `Vec`: only `include` loads this one";
        assert_eq!(error(parse_quote!(struct Blog { id: i64, #[entity(auto_include)] posts: Vec<Post> })), auto);
        assert_eq!(error(parse_quote!(struct Blog { id: i64, #[entity(auto_include)] header: Option<Header> })), auto);
        let column = "`posts` holds related entities and is no column: on it, `#[entity(...)]` takes `navigation` and `auto_include`";
        for option in ["column = \"p\"", "key", "index", "foreign_key = Post"] {
            let option: proc_macro2::TokenStream = option.parse().unwrap();
            assert_eq!(error(parse_quote!(struct Blog { id: i64, #[entity(#option)] posts: Vec<Post> })), column);
        }
        let shape = "a navigation is a `Vec<T>`, an `Option<T>` or a `T`, where `T` is the related entity";
        assert_eq!(error(parse_quote!(struct Blog { id: i64, #[entity(navigation)] data: Vec<u8> })), shape);
        assert_eq!(error(parse_quote!(struct Blog { id: i64, #[entity(navigation)] pair: (i64, i64) })), shape);
    }

    #[test]
    fn every_navigation_shows_its_entities() {
        let post = expanded(parse_quote!(
            struct Post {
                id: i64,
                #[entity(foreign_key = Blog)]
                blog_id: i64,
                #[entity(auto_include)]
                blog: Blog,
                parent: Option<Box<Post>>,
                comments: Vec<Comment>,
                #[entity(navigation)]
                header: Option<Header>,
                #[entity(auto_include, navigation = blog_id)]
                again: Box<Blog>,
            }
        ));
        let entities = [
            ("to_required::<Post,Blog>", "None", "of_one(true),::core::iter::once(&self.blog)", "::core::iter::once(&mutself.blog)"),
            ("to_one::<Post,Post>", "None", "of_one(self.parent.is_some()),self.parent.as_deref().into_iter()", "self.parent.as_deref_mut().into_iter()"),
            ("to_many::<Post,Comment>", "None", "of(&self.comments),self.comments.iter()", "self.comments.iter_mut()"),
            ("to_one::<Post,Header>", "None", "of_one(self.header.is_some()),self.header.iter()", "self.header.iter_mut()"),
            ("to_required::<Post,Blog>", "Some(\"blog_id\")", "of_one(true),::core::iter::once(&*self.again)", "::core::iter::once(&mut*self.again)"),
        ];
        for (position, (link, key, shown, changed)) in entities.iter().enumerate() {
            let shown = format!("visitor.visit({position}usize,const{{::linqrs::query::Link::{link}(::core::option::Option::{key})}},::linqrs::query::macro_support::Memory::{shown});");
            assert!(post.contains(&shown), "{shown}\n{post}");
            assert!(post.contains(&format!("visitor.visit({position}usize,{changed});")), "{changed}\n{post}");
        }
        assert!(!expanded(parse_quote!(struct Blog { id: i64 })).contains("visit_related"));
    }

    #[test]
    fn only_a_renamed_column_keeps_the_name_of_its_field() {
        assert!(!expanded(parse_quote!(struct Post { id: i64, r#type: i64 })).contains("FIELDS"));
        let renamed = expanded(parse_quote!(struct Post { id: i64, #[entity(column = "written_by")] author_id: i64 }));
        assert!(renamed.contains(r#"FIELDS:&'static[&'staticstr]=&["id","author_id"]"#), "{renamed}");
    }
}
