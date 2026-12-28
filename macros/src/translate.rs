use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::{ToTokens, quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};
use syn::punctuated::Punctuated;
use syn::{BinOp, Expr, ExprClosure, ExprField, ExprMethodCall, Member, Pat, RangeLimits, Stmt, Token, UnOp};

const QUERY_METHODS: &[&str] = &[
    "where_",
    "select",
    "order_by",
    "order_by_descending",
    "then_by",
    "then_by_descending",
    "group_by",
    "count_by",
    "join",
    "left_join",
    "right_join",
    "all",
    "sum",
    "min",
    "max",
    "average",
    "min_by",
    "max_by",
    "all_async",
    "sum_async",
    "min_async",
    "max_async",
    "average_async",
    "min_by_async",
    "max_by_async",
    "has_query_filter",
    "execute_update",
    "to_update_sql",
    "execute_update_on",
    "execute_update_async",
    "execute_update_on_async",
];

/// The operators that return another query, which a subquery in a closure can have before the one that
/// ends it.
const QUERY_OPERATORS: &[&str] = &[
    "where_",
    "select",
    "order_by",
    "order_by_descending",
    "then_by",
    "then_by_descending",
    "reverse",
    "shuffle",
    "skip",
    "take",
    "distinct",
    "union",
    "concat",
    "intersect",
    "except",
    "join",
    "left_join",
    "right_join",
    "select_many",
    "group_by",
    "count_by",
    "from_sql",
    "as_no_tracking",
    "tag_with",
    "tag_with_call_site",
    "ignore_query_filters",
    "ignore_query_filters_named",
];

/// The operators that return one value, which end a subquery in a closure. `contains` is another one.
const SCALAR_OPERATORS: &[&str] = &[
    "any",
    "all",
    "count",
    "long_count",
    "sum",
    "min",
    "max",
    "average",
    "first",
    "first_or_default",
    "single",
    "single_or_default",
    "last",
    "last_or_default",
    "element_at",
    "element_at_or_default",
    "min_by",
    "max_by",
];

/// The methods that return an iterator, those of `linqrs` among them, beside every one whose name ends
/// with `iter`. An iterator has operators with the names of those of a query, whose closures are Rust.
const ITERATORS: &[&str] = &[
    "iter_mut",
    "by_ref",
    "drain",
    "range",
    "range_mut",
    "intersection",
    "difference",
    "symmetric_difference",
    "keys",
    "values",
    "values_mut",
    "into_keys",
    "into_values",
    "chars",
    "char_indices",
    "bytes",
    "lines",
    "split",
    "splitn",
    "rsplit",
    "rsplitn",
    "split_inclusive",
    "split_terminator",
    "rsplit_terminator",
    "split_whitespace",
    "split_ascii_whitespace",
    "matches",
    "rmatches",
    "match_indices",
    "rmatch_indices",
    "windows",
    "chunks",
    "chunks_exact",
    "rchunks",
    "chunk_by",
    "map",
    "map_while",
    "filter",
    "filter_map",
    "flat_map",
    "flatten",
    "enumerate",
    "zip",
    "chain",
    "rev",
    "cloned",
    "copied",
    "skip_while",
    "take_while",
    "step_by",
    "peekable",
    "inspect",
    "scan",
    "fuse",
    "cycle",
    "where_indexed",
    "select_indexed",
    "select_many_with",
    "skip_while_indexed",
    "take_while_indexed",
    "take_range",
    "take_last",
    "skip_last",
    "chunk",
    "order",
    "order_descending",
    "order_with",
    "then_with",
    "group_by_with",
    "group_join",
    "aggregate_by",
    "distinct_by",
    "union_by",
    "intersect_by",
    "except_by",
    "append",
    "prepend",
    "default_if_empty",
    "default_if_empty_with",
];

/// The operators whose first argument is another query.
const QUERY_ARGUMENTS: &[&str] = &["union", "concat", "intersect", "except", "join", "left_join", "right_join", "select_many"];

/// The operators whose argument is a value.
const VALUE_ARGUMENTS: &[&str] = &[
    "skip",
    "take",
    "element_at",
    "element_at_or_default",
    "contains",
    "element_at_async",
    "element_at_or_default_async",
    "contains_async",
];

/// The methods whose closure may also take a setter builder, `|u, s| { s.set(u.age, 1); }`.
const UPDATE_METHODS: &[&str] = &["execute_update", "execute_update_on", "execute_update_async", "execute_update_on_async", "to_update_sql"];

/// Translates an update closure written as statements, `|u, s| { s.set(u.age, u.age + 1); }`,
/// like the setter builder of `ExecuteUpdate` in Entity Framework 10. Only the value of each
/// `s.set(column, value)` is translated; the rest of the body stays Rust, so `if`, `match`
/// and loops choose the assignments when the query is built. The result is a closure of one
/// parameter that returns the `Setters`.
fn update_closure(closure: &ExprClosure) -> syn::Result<TokenStream> {
    if let Some(asyncness) = &closure.asyncness {
        return Err(syn::Error::new(asyncness.span(), "a query closure cannot be async"));
    }
    let mut params = Vec::new();
    let pattern = parameter(&closure.inputs[0], &mut params)?;
    let setter = match &closure.inputs[1] {
        Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => ident.ident.clone(),
        other => return Err(syn::Error::new(other.span(), "the second parameter of an update closure must be a name, such as `|u, s| ...`")),
    };
    let translator = Translator { scopes: vec![params] };
    let mut body = (*closure.body).clone();
    let mut rewriter = SetterRewriter {
        setter: &setter,
        translator: &translator,
        errors: Vec::new(),
    };
    rewriter.visit_expr_mut(&mut body);
    if let Some(error) = rewriter.errors.into_iter().reduce(|mut first, next| {
        first.combine(next);
        first
    }) {
        return Err(error);
    }
    // The statements of a block body go into the new closure, which returns the setter
    // itself: a tail expression becomes a statement, and a tail that is only the setter is
    // dropped. A body that is one expression, such as a chain of `set` calls, becomes a
    // statement.
    let is_setter = |expr: &Expr| matches!(expr, Expr::Path(path) if path.qself.is_none() && path.path.is_ident(&setter));
    let statements = match body {
        Expr::Block(block) if block.label.is_none() && block.attrs.is_empty() => {
            let mut stmts = block.block.stmts;
            match stmts.last_mut() {
                Some(Stmt::Expr(tail, None)) if is_setter(tail) => {
                    stmts.pop();
                }
                Some(Stmt::Expr(_, semi @ None)) => *semi = Some(Default::default()),
                Some(Stmt::Macro(call)) if call.semi_token.is_none() => call.semi_token = Some(Default::default()),
                _ => {}
            }
            quote!(#(#stmts)*)
        }
        body if is_setter(&body) => quote!(),
        body => quote!(#body;),
    };
    let capture = &closure.capture;
    Ok(quote_spanned!(closure.span()=> #capture |#pattern| {
        #[allow(unused_mut)]
        let mut #setter = ::linqrs::query::Setters::new();
        #statements
        #setter
    }))
}

/// Translates the value of every `s.set(column, value)` in an update closure.
struct SetterRewriter<'a> {
    setter: &'a Ident,
    translator: &'a Translator,
    errors: Vec<syn::Error>,
}

impl SetterRewriter<'_> {
    /// Whether `expr` is a call of `set` on the setter.
    fn is_set_call(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::MethodCall(call) if call.method == "set" && self.is_setter(&call.receiver))
    }

    /// Whether `expr` is the setter, or a call of `set` on it, as in `s.set(a, 1).set(b, 2)`.
    fn is_setter(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Path(path) => path.qself.is_none() && path.path.is_ident(self.setter),
            Expr::Paren(paren) => self.is_setter(&paren.expr),
            Expr::MethodCall(call) => call.method == "set" && self.is_setter(&call.receiver),
            _ => false,
        }
    }
}

impl VisitMut for SetterRewriter<'_> {
    // A `set` call that ends a block, as in `if c { s.set(u.age, 1) }`, would make the block
    // return the setter: it becomes a statement, as it is in C#.
    fn visit_block_mut(&mut self, block: &mut syn::Block) {
        visit_mut::visit_block_mut(self, block);
        if let Some(Stmt::Expr(tail, semi @ None)) = block.stmts.last_mut()
            && self.is_set_call(tail)
        {
            *semi = Some(Default::default());
        }
    }

    // Likewise for a `match` arm such as `Mode::Reset => s.set(u.age, 0),`.
    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        visit_mut::visit_arm_mut(self, arm);
        if self.is_set_call(&arm.body) {
            let body = &arm.body;
            *arm.body = syn::parse_quote!({ #body; });
        }
    }

    fn visit_expr_method_call_mut(&mut self, call: &mut ExprMethodCall) {
        self.visit_expr_mut(&mut call.receiver);
        if call.method != "set" || !self.is_setter(&call.receiver) {
            for arg in call.args.iter_mut() {
                self.visit_expr_mut(arg);
            }
            return;
        }
        if call.args.len() != 2 {
            self.errors.push(syn::Error::new(call.span(), "`set` takes a column and its value, as in `s.set(u.age, u.age + 1)`"));
            return;
        }
        if !self.translator.is_column(&call.args[0]) {
            self.errors.push(syn::Error::new(call.args[0].span(), "the first argument of `set` must be a column, such as `u.age`"));
            return;
        }
        call.args[0] = Expr::Verbatim(self.translator.set_column(&call.args[0]));
        match self.translator.body(&call.args[1]) {
            Ok(value) => call.args[1] = Expr::Verbatim(value),
            Err(error) => self.errors.push(error),
        }
    }
}

/// Translates a query closure. `outer` has the parameters of the closures around it, whose queries it
/// is in a subquery of, from the outermost one.
pub fn closure(closure: &ExprClosure, outer: &[Vec<Ident>]) -> syn::Result<TokenStream> {
    if closure.inputs.len() != 1 {
        return Err(syn::Error::new(closure.span(), "a query closure takes exactly one parameter, the entity's columns"));
    }
    if let Some(asyncness) = &closure.asyncness {
        return Err(syn::Error::new(asyncness.span(), "a query closure cannot be async"));
    }
    let mut params = Vec::new();
    let pattern = parameter(&closure.inputs[0], &mut params)?;
    let mut scopes = outer.to_vec();
    scopes.push(params);
    let body = Translator { scopes }.body(&closure.body)?;
    let capture = &closure.capture;
    Ok(quote_spanned!(closure.span()=> #capture |#pattern| #body))
}

/// The methods whose closure chooses a navigation, which is a value of Rust.
const INCLUDE_METHODS: &[&str] = &["include", "then_include", "collection", "reference"];

/// Translates the closure of `method`, such as `|b| b.posts.where_(|p| p.stars > 3)` of an `include`: only
/// the closures in it are about columns, those of the related entities.
fn navigation_closure(method: &str, closure: &ExprClosure) -> syn::Result<TokenStream> {
    if closure.inputs.len() != 1 {
        return Err(syn::Error::new(closure.span(), format!("the closure of `{method}` takes exactly one parameter, the columns of the entity")));
    }
    if let Some(asyncness) = &closure.asyncness {
        return Err(syn::Error::new(asyncness.span(), "a query closure cannot be async"));
    }
    let mut params = Vec::new();
    let pattern = parameter(&closure.inputs[0], &mut params)?;
    let mut inner = InnerClosures { params: &params, error: None };
    inner.visit_expr_mut(&mut closure.body.clone());
    if let Some(error) = inner.error {
        return Err(error);
    }
    let body = chain((*closure.body).clone(), &[])?;
    let capture = &closure.capture;
    Ok(quote_spanned!(closure.span()=> #capture |#pattern| #body))
}

/// Finds a closure in the one of an `include` that uses the parameter of that one.
struct InnerClosures<'a> {
    params: &'a [Ident],
    error: Option<syn::Error>,
}

impl VisitMut for InnerClosures<'_> {
    fn visit_expr_closure_mut(&mut self, inner: &mut ExprClosure) {
        let own = inner.inputs.to_token_stream();
        let is_used = |param: &&Ident| !mentions(own.clone(), param) && mentions(inner.body.to_token_stream(), param);
        if let Some(param) = self.params.iter().find(is_used) {
            let message = format!("a closure on a navigation can use the related entities only, not `{param}`, the entity that has them");
            self.error.get_or_insert(syn::Error::new(inner.body.span(), message));
        }
    }
}

/// Translates the closures of the query operators in `expr`, inside the closures whose parameters are
/// `outer`.
pub fn chain(mut expr: Expr, outer: &[Vec<Ident>]) -> syn::Result<TokenStream> {
    let mut rewriter = Rewriter {
        outer,
        is_value: false,
        errors: Vec::new(),
    };
    rewriter.visit_expr_mut(&mut expr);
    match rewriter.errors.into_iter().reduce(|mut first, next| {
        first.combine(next);
        first
    }) {
        Some(error) => Err(error),
        None => Ok(expr.into_token_stream()),
    }
}

struct Rewriter<'a> {
    outer: &'a [Vec<Ident>],
    /// Whether the expression is a value beside the query, such as the number of `take`, which an
    /// iterator may calculate.
    is_value: bool,
    errors: Vec<syn::Error>,
}

impl Rewriter<'_> {
    /// Replaces a navigation of a parameter of the closures around, such as `b.posts`, by the query of
    /// its entities.
    fn open(&self, expr: &mut Expr) {
        let translator = Translator { scopes: self.outer.to_vec() };
        if let Some(rows) = translator.rows(expr) {
            *expr = Expr::Verbatim(rows);
        }
    }
}

impl VisitMut for Rewriter<'_> {
    fn visit_expr_method_call_mut(&mut self, call: &mut ExprMethodCall) {
        let method = call.method.to_string();
        let translate = QUERY_METHODS.contains(&method.as_str()) && !(self.is_value && is_iterator(&call.receiver));
        let update = UPDATE_METHODS.contains(&method.as_str());
        if is_operator(&call.method) || method == "contains" {
            self.open(&mut call.receiver);
        }
        if QUERY_ARGUMENTS.contains(&method.as_str())
            && let Some(query) = call.args.first_mut()
        {
            self.open(query);
        }
        self.visit_expr_mut(&mut call.receiver);
        let is_value = self.is_value;
        self.is_value |= VALUE_ARGUMENTS.contains(&method.as_str());
        for arg in call.args.iter_mut() {
            match arg {
                Expr::Closure(setters) if update && setters.inputs.len() == 2 => match update_closure(setters) {
                    Ok(tokens) => *arg = Expr::Verbatim(tokens),
                    Err(error) => self.errors.push(error),
                },
                Expr::Closure(included) if INCLUDE_METHODS.contains(&method.as_str()) => match navigation_closure(&method, included) {
                    Ok(tokens) => *arg = Expr::Verbatim(tokens),
                    Err(error) => self.errors.push(error),
                },
                Expr::Closure(query_closure) if translate => match closure(query_closure, self.outer) {
                    Ok(tokens) => *arg = Expr::Verbatim(tokens),
                    Err(error) => self.errors.push(error),
                },
                _ => self.visit_expr_mut(arg),
            }
        }
        self.is_value = is_value;
    }
}

/// Opens each `query!(...)` in a closure that uses its parameters: they are known only when both are
/// translated together. Another one is a value of Rust, like any macro.
struct Opener<'a> {
    translator: &'a Translator,
}

impl VisitMut for Opener<'_> {
    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        if let Some(query) = nested_query(expr)
            && self.translator.mentions(expr)
        {
            *expr = query;
        }
        visit_mut::visit_expr_mut(self, expr);
    }
}

/// The query of `query!(...)`, in parentheses.
fn nested_query(expr: &Expr) -> Option<Expr> {
    let Expr::Macro(call) = expr else {
        return None;
    };
    let is_query = call.mac.path.segments.last().is_some_and(|segment| segment.ident == "query");
    let query: Expr = is_query.then(|| call.mac.parse_body().ok())??;
    Some(syn::parse_quote!((#query)))
}

/// Whether `method` is an operator of a query.
fn is_operator(method: &Ident) -> bool {
    [QUERY_OPERATORS, SCALAR_OPERATORS].iter().any(|names| names.iter().any(|name| method == name))
}

/// Whether `call` is the smaller or larger one of two values, such as `u.age.max(18)`, and not `posts.max(|p| p.likes)`.
fn is_of_two(call: &ExprMethodCall) -> bool {
    (call.method == "min" || call.method == "max") && call.args.len() == 1 && !matches!(call.args[0], Expr::Closure(_))
}

/// What a chain of query operators is called on: the table, a variable that holds a query, or a
/// navigation such as `b.posts`.
fn start_of(expr: &Expr) -> &Expr {
    match expr {
        Expr::MethodCall(call) if is_operator(&call.method) && !is_of_two(call) => start_of(&call.receiver),
        Expr::Paren(paren) => start_of(&paren.expr),
        Expr::Group(group) => start_of(&group.expr),
        _ => expr,
    }
}

/// Whether `expr` is an iterator with the operators that `linqrs` has for iterators, as far as its
/// tokens tell.
fn is_iterator(expr: &Expr) -> bool {
    match start_of(expr) {
        Expr::MethodCall(call) => ITERATORS.iter().any(|name| call.method == name) || call.method.to_string().ends_with("iter"),
        // `std::iter::once(1)` or `linqrs::range(1, 3)`.
        Expr::Call(call) => {
            let module = |path: &syn::ExprPath| path.path.segments.iter().rev().nth(1).map(|segment| segment.ident.to_string());
            matches!(&*call.func, Expr::Path(path) if matches!(module(path).as_deref(), Some("iter" | "linqrs")))
        }
        Expr::Range(_) => true,
        _ => false,
    }
}

/// Whether a query operator in `expr` has a closure to translate. Such an expression is a query and not
/// a value of Rust, although it does not use the parameter of the closure around it.
fn has_query(expr: &Expr) -> bool {
    struct Search(bool);

    impl VisitMut for Search {
        fn visit_expr_method_call_mut(&mut self, call: &mut ExprMethodCall) {
            let takes_closure = QUERY_METHODS.iter().any(|name| call.method == name);
            let has_closure = call.args.iter().any(|arg| matches!(arg, Expr::Closure(closure) if closure.inputs.len() == 1));
            self.0 |= takes_closure && has_closure && !is_iterator(&call.receiver);
            visit_mut::visit_expr_method_call_mut(self, call);
        }
    }

    let mut search = Search(false);
    search.visit_expr_mut(&mut expr.clone());
    search.0
}

/// Whether an operator in `expr` takes a query without a closure, such as `db.post.count() > 5`. The
/// query is a value of its own here, for Rust has no such operator for it.
fn combines_query(expr: &Expr) -> bool {
    match expr {
        Expr::Binary(binary) => is_count(&binary.left) || is_count(&binary.right),
        Expr::Unary(unary) => is_count(&unary.expr),
        Expr::Cast(cast) => is_count(&cast.expr),
        Expr::Paren(paren) => is_count(&paren.expr),
        Expr::Group(group) => is_count(&group.expr),
        Expr::Call(call) => is_some(&call.func) && call.args.iter().any(is_count),
        _ => false,
    }
}

/// Whether `expr` is a query that nothing but its end tells from a value of Rust, or combines one.
fn is_count(expr: &Expr) -> bool {
    let is_end = |method: &Ident| method == "any" || method == "count" || method == "long_count";
    matches!(expr, Expr::MethodCall(call) if is_end(&call.method) && call.args.is_empty() && !is_iterator(expr)) || combines_query(expr)
}

/// Checks the closure's parameter pattern and collects the names it binds: one name such as
/// `u`, or a tuple of names such as `(u, o)` for the columns of a join.
fn parameter(pat: &Pat, params: &mut Vec<Ident>) -> syn::Result<TokenStream> {
    match pat {
        Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => {
            params.push(ident.ident.clone());
            Ok(ident.ident.to_token_stream())
        }
        Pat::Wild(wild) => Ok(wild.to_token_stream()),
        Pat::Tuple(tuple) => {
            for elem in &tuple.elems {
                parameter(elem, params)?;
            }
            Ok(tuple.to_token_stream())
        }
        Pat::Paren(paren) => parameter(&paren.pat, params),
        Pat::Type(typed) => {
            let inner = parameter(&typed.pat, params)?;
            let ty = &typed.ty;
            Ok(quote!(#inner: &<#ty as ::linqrs::query::QuerySource>::Columns))
        }
        _ => Err(syn::Error::new(pat.span(), "the parameter of a query closure must be a name, such as `|u| ...`, or a tuple of names, such as `|(u, o)| ...`")),
    }
}

fn support(name: &str, span: Span, args: &[TokenStream]) -> TokenStream {
    let function = Ident::new(name, span);
    quote_spanned!(span=> ::linqrs::query::macro_support::#function(#(#args),*))
}

fn mentions(tokens: TokenStream, ident: &Ident) -> bool {
    let mut after_dot = false;
    for token in tokens {
        match token {
            TokenTree::Ident(found) => {
                if !after_dot && found == *ident {
                    return true;
                }
                after_dot = false;
            }
            TokenTree::Punct(punct) => after_dot = punct.as_char() == '.',
            TokenTree::Group(group) => {
                if mentions(group.stream(), ident) {
                    return true;
                }
                after_dot = false;
            }
            TokenTree::Literal(_) => after_dot = false,
        }
    }
    false
}

/// The number of arguments of a method that is translated to SQL.
fn arguments(method: &str) -> Option<usize> {
    match method {
        "to_lowercase" | "to_uppercase" | "len" | "is_empty" | "is_none" | "is_some" | "trim" | "trim_start" | "trim_end" | "abs" | "round" | "floor" | "ceil" | "sqrt" | "unwrap" => Some(0),
        "trunc" | "signum" | "exp" | "ln" | "log10" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" => Some(0),
        "find" | "atan2" => Some(1),
        // Those of the crate `time`.
        "year" | "month" | "day" | "ordinal" | "weekday" | "hour" | "minute" | "second" | "millisecond" | "microsecond" | "nanosecond" | "date" | "time" => Some(0),
        "whole_weeks" | "whole_days" | "whole_hours" | "whole_minutes" | "whole_seconds" | "as_seconds_f64" => Some(0),
        "contains" | "intersects" | "starts_with" | "ends_with" | "unwrap_or" | "powi" | "powf" => Some(1),
        "replace" => Some(2),
        _ => None,
    }
}

/// Whether `expr` is `g.key()` of a group, or a part of it such as `g.key().0`.
fn is_key(expr: &Expr) -> bool {
    match expr {
        Expr::MethodCall(call) => call.method == "key",
        Expr::Field(field) => is_key(&field.base),
        Expr::Paren(paren) => is_key(&paren.expr),
        _ => false,
    }
}

/// Whether `expr` is the literal `None`, or a reference to it as in `contains(&None)`.
fn is_none(expr: &Expr) -> bool {
    match expr {
        Expr::Path(path) => path.qself.is_none() && path.path.is_ident("None"),
        Expr::Reference(reference) => is_none(&reference.expr),
        Expr::Paren(paren) => is_none(&paren.expr),
        _ => false,
    }
}

/// Whether `function` is `Some`, or a path to it such as `Option::Some`.
fn is_some(function: &Expr) -> bool {
    let Expr::Path(path) = function else {
        return false;
    };
    let mut names = path.path.segments.iter().rev().map(|segment| segment.ident.to_string());
    path.qself.is_none() && names.next().as_deref() == Some("Some") && names.next().is_none_or(|parent| parent == "Option")
}

/// The unit when `function` makes a duration of the crate `time` of a number, such as `Duration::days`.
fn duration_of(function: &Expr) -> Option<&'static str> {
    const UNITS: &[&str] = &["weeks", "days", "hours", "minutes", "seconds", "milliseconds", "microseconds"];
    let Expr::Path(path) = function else {
        return None;
    };
    let mut names = path.path.segments.iter().rev().map(|segment| &segment.ident);
    let unit = names.next().and_then(|name| UNITS.iter().find(|unit| name == **unit))?;
    names.next().filter(|parent| *parent == "Duration" || *parent == "SignedDuration").map(|_| *unit)
}

/// The type `T` when `function` is `T::from` for a type of numbers, such as `f64::from` or
/// `Decimal::from`. A function `from` of a module stays a function call.
fn converts_to(function: &Expr) -> Option<TokenStream> {
    const NUMBERS: &[&str] = &["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize", "f32", "f64"];
    let Expr::Path(path) = function else {
        return None;
    };
    let mut ty = path.path.clone();
    let from = ty.segments.pop()?;
    ty.segments.pop_punct();
    let name = ty.segments.last()?.ident.to_string();
    let is_type = NUMBERS.contains(&name.as_str()) || name.starts_with(char::is_uppercase);
    (path.qself.is_none() && from.ident == "from" && from.arguments.is_none() && is_type).then(|| ty.to_token_stream())
}

struct Translator {
    /// The parameters of the closure, after those of the closures around it.
    scopes: Vec<Vec<Ident>>,
}

impl Translator {
    fn mentions(&self, expr: &Expr) -> bool {
        let tokens = expr.to_token_stream();
        self.scopes.iter().flatten().any(|param| mentions(tokens.clone(), param))
    }

    fn is_param(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Paren(paren) => self.is_param(&paren.expr),
            Expr::Path(path) => path.qself.is_none() && self.scopes.iter().flatten().any(|param| path.path.is_ident(param)),
            _ => false,
        }
    }

    fn is_column(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Field(field) => self.is_param(&field.base) || self.is_column(&field.base),
            // `p.tags[0]`, an element of a list in a document.
            Expr::Index(index) => self.is_column(&index.expr) && !self.mentions(&index.index),
            Expr::Paren(paren) => self.is_column(&paren.expr),
            _ => false,
        }
    }

    /// Translates `expr`, a column such as `p.name`, `p.blog.name` or `row.0.blog.name`: every name
    /// before the last one is a navigation. `last` is what to do with the last one. A name may have
    /// positions after it, as in `p.items[0].name`.
    fn path(&self, expr: &Expr, last: impl FnOnce(TokenStream) -> TokenStream) -> TokenStream {
        self.path_through("navigate", expr, last)
    }

    /// The same with the function `through` for each name before the last one.
    fn path_through(&self, through: &str, expr: &Expr, last: impl FnOnce(TokenStream) -> TokenStream) -> TokenStream {
        type Name<'e> = (&'e ExprField, Vec<&'e Expr>);

        fn fields<'e>(expr: &'e Expr, found: &mut Vec<Name<'e>>) {
            match expr {
                Expr::Field(field) => {
                    fields(&field.base, found);
                    found.push((field, Vec::new()));
                }
                Expr::Index(index) => {
                    fields(&index.expr, found);
                    if let Some((_, positions)) = found.last_mut() {
                        positions.push(&index.index);
                    }
                }
                Expr::Paren(paren) => fields(&paren.expr, found),
                Expr::Group(group) => fields(&group.expr, found),
                _ => {}
            }
        }

        let mut found = Vec::new();
        fields(expr, &mut found);
        // The columns of a table in a join have the number of the table before their name.
        let is_named = |(field, _): &&Name| matches!(field.member, Member::Named(_));
        let names: Vec<&Name> = found.iter().skip_while(|name| !is_named(name)).collect();
        let [(first, positions), rest @ ..] = names.as_slice() else {
            return last(expr.to_token_stream());
        };
        let related = Ident::new("related", Span::mixed_site());
        let element = |column: TokenStream, positions: &[&Expr]| {
            positions.iter().fold(column, |column, position| {
                let span = position.span();
                support("element", span, &[quote_spanned!(span=> &#column), position.to_token_stream()])
            })
        };
        let steps: Vec<TokenStream> = std::iter::once(element(first.to_token_stream(), positions))
            .chain(rest.iter().map(|(field, positions)| {
                let member = &field.member;
                element(quote_spanned!(member.span()=> #related.#member), positions)
            }))
            .collect();
        let (column, navigations) = steps.split_last().expect("there is a first one");
        navigations.iter().zip(&names).rev().fold(last(column.clone()), |inner, (navigation, (field, _))| {
            let (related, span) = (related.clone(), field.member.span());
            support(through, span, &[quote_spanned!(span=> &#navigation), quote!(|#related| #inner)])
        })
    }

    /// The query of the entities of `expr`, when that is a navigation such as `b.posts`.
    fn rows(&self, expr: &Expr) -> Option<TokenStream> {
        match expr {
            Expr::Paren(paren) => self.rows(&paren.expr),
            Expr::Group(group) => self.rows(&group.expr),
            Expr::Field(_) | Expr::Index(_) if self.is_column(expr) => {
                let keys = self.path(expr, |navigation| support("related", expr.span(), &[quote_spanned!(expr.span()=> &#navigation)]));
                let depth = self.depth(expr);
                Some(support("related_rows", expr.span(), &[keys, quote!(#depth)]))
            }
            _ => None,
        }
    }

    /// Whether a chain of query operators that starts with `start` is a query.
    fn starts_query(&self, start: &Expr) -> bool {
        !self.mentions(start) || self.is_column(start)
    }

    /// The column that `set` changes: one of the entity itself, or of a field that it owns.
    fn set_column(&self, column: &Expr) -> TokenStream {
        self.path_through("own", column, |column| column)
    }

    /// Whether the column in `place` has what `pattern` says, for `matches!`.
    fn pattern(&self, place: &TokenStream, pattern: &Pat) -> syn::Result<TokenStream> {
        let span = pattern.span();
        let error = |message: &str| Err(syn::Error::new(span, message));
        let column = || quote_spanned!(span=> ::linqrs::query::IntoExpr::into_expr(#place));
        let is = |value: TokenStream| Ok(support("is", span, &[quote!(&#place), quote!(&#value)]));
        let true_ = || support("value", span, &[quote!(&true)]);
        match pattern {
            Pat::Paren(paren) => self.pattern(place, &paren.pat),
            Pat::Wild(_) => Ok(true_()),
            Pat::Ident(ident) if ident.ident == "None" => Ok(support("eq", span, &[column(), quote!(::linqrs::query::macro_support::null())])),
            Pat::Ident(ident) if ident.subpat.is_none() && ident.by_ref.is_none() && ident.ident.to_string().starts_with(char::is_uppercase) => is(ident.to_token_stream()),
            Pat::Path(path) => is(path.to_token_stream()),
            Pat::Lit(literal) => is(literal.to_token_stream()),
            Pat::Or(or) => {
                let cases = or.cases.iter().map(|case| self.pattern(place, case)).collect::<syn::Result<Vec<_>>>()?;
                Ok(cases.into_iter().reduce(|left, right| support("or", span, &[left, right])).unwrap_or_else(true_))
            }
            Pat::Range(range) => {
                let value = |bound: &Expr| support("value", bound.span(), &[quote!(&(#bound))]);
                let least = range.start.as_deref().map(|start| support("ge", span, &[column(), value(start)]));
                let most = range.end.as_deref().map(|end| support(if matches!(range.limits, RangeLimits::Closed(_)) { "le" } else { "lt" }, span, &[column(), value(end)]));
                Ok(least.into_iter().chain(most).reduce(|left, right| support("and", span, &[left, right])).unwrap_or_else(true_))
            }
            Pat::TupleStruct(tuple) if tuple.path.is_ident("Some") && tuple.elems.len() == 1 => match &tuple.elems[0] {
                Pat::Wild(_) | Pat::Rest(_) => Ok(support("ne", span, &[column(), quote!(::linqrs::query::macro_support::null())])),
                inner @ (Pat::Path(_) | Pat::Lit(_)) => Ok(support("is_some_of", span, &[quote!(&#place), quote!(&#inner)])),
                Pat::Ident(ident) if ident.ident.to_string().starts_with(char::is_uppercase) => Ok(support("is_some_of", span, &[quote!(&#place), quote!(&#ident)])),
                // The columns of a variant are `NULL` where there is no value.
                inner => self.pattern(place, inner),
            },
            Pat::Struct(fields) => {
                let mut parts = Vec::new();
                for field in &fields.fields {
                    let member = &field.member;
                    if !matches!(&*field.pat, Pat::Wild(_)) {
                        parts.push((member.to_token_stream(), &*field.pat));
                    }
                }
                self.variant(place, &fields.path, |place| {
                    let related = Ident::new("related", Span::mixed_site());
                    let parts = parts.iter().map(|(member, pattern)| self.pattern(&quote_spanned!(span=> #related.#member), pattern)).collect::<syn::Result<Vec<_>>>()?;
                    let all = parts.into_iter().reduce(|left, right| support("and", span, &[left, right]));
                    Ok(all.map(|all| support("navigate", span, &[quote!(&#place), quote!(|#related| #all)])))
                })
            }
            Pat::TupleStruct(tuple) if tuple.elems.len() == 1 => self.variant(place, &tuple.path, |place| match &tuple.elems[0] {
                Pat::Wild(_) | Pat::Rest(_) => Ok(None),
                Pat::Struct(fields) => {
                    // The struct in a variant has no variants itself.
                    let related = Ident::new("related", Span::mixed_site());
                    let parts = fields.fields.iter().filter(|field| !matches!(&*field.pat, Pat::Wild(_)));
                    let parts = parts.map(|field| {
                        let member = &field.member;
                        self.pattern(&quote_spanned!(span=> #related.#member), &field.pat)
                    });
                    let all = parts.collect::<syn::Result<Vec<_>>>()?.into_iter().reduce(|left, right| support("and", span, &[left, right]));
                    Ok(all.map(|all| support("navigate", span, &[quote!(&#place), quote!(|#related| #all)])))
                }
                other => Err(syn::Error::new(other.span(), "a pattern in a query names no values: ask for one with `==` beside `matches!`")),
            }),
            Pat::Ident(_) => error("a pattern in a query names no values: ask for one with `==` beside `matches!`"),
            _ => error("this pattern cannot be translated to SQL"),
        }
    }

    /// Whether the enum in `place` is the variant at `path`, and what `more` asks about its fields.
    fn variant(&self, place: &TokenStream, path: &syn::Path, more: impl FnOnce(TokenStream) -> syn::Result<Option<TokenStream>>) -> syn::Result<TokenStream> {
        let span = path.span();
        let Some(variant) = path.segments.last().filter(|_| path.segments.len() > 1) else {
            return Err(syn::Error::new(span, "name the enum of a variant in a query, as in `Method::Card { .. }`"));
        };
        let related = Ident::new("related", Span::mixed_site());
        let name = variant.ident.unraw().to_string();
        let method = Ident::new(&format!("__is_{name}"), variant.ident.span());
        let field = Ident::new_raw(&crate::entity::snake_case(&name), span);
        let is = quote_spanned!(span=> #related.#method());
        let all = match more(quote_spanned!(span=> #related.#field))? {
            Some(more) => support("and", span, &[is, more]),
            None => is,
        };
        Ok(support("navigate", span, &[quote!(&#place), quote!(|#related| #all)]))
    }

    /// `matches!(p.method, Method::Card { .. })`.
    fn matches(&self, call: &syn::ExprMacro) -> syn::Result<TokenStream> {
        let (place, pattern, guard) = call.mac.parse_body_with(|input: syn::parse::ParseStream<'_>| {
            let place: Expr = input.parse()?;
            input.parse::<Token![,]>()?;
            let pattern = Pat::parse_multi_with_leading_vert(input)?;
            let guard = if input.parse::<Option<Token![if]>>()?.is_some() { Some(input.parse::<Expr>()?) } else { None };
            input.parse::<Option<Token![,]>>()?;
            Ok((place, pattern, guard))
        })?;
        let mut column = &place;
        while let Expr::Paren(syn::ExprParen { expr, .. }) | Expr::Reference(syn::ExprReference { expr, .. }) = column {
            column = expr;
        }
        if !self.is_column(column) {
            return Err(syn::Error::new(place.span(), "`matches!` in a query is about a column, such as `p.status`"));
        }
        let mut result = Ok(TokenStream::new());
        let matched = self.path(column, |place| {
            result = self.pattern(&place, &pattern);
            result.clone().unwrap_or_default()
        });
        result?;
        let matched = self.in_scope(column, matched);
        match guard {
            Some(guard) => Ok(support("and", call.span(), &[matched, self.expr(&guard)?])),
            None => Ok(matched),
        }
    }

    /// How many closures around this one the parameter belongs to that `expr` starts with: 0 for the
    /// closure's own.
    fn depth(&self, expr: &Expr) -> usize {
        match expr {
            Expr::Field(field) => self.depth(&field.base),
            Expr::Index(index) => self.depth(&index.expr),
            Expr::Paren(paren) => self.depth(&paren.expr),
            Expr::MethodCall(call) => self.depth(&call.receiver),
            Expr::Path(path) => self.scopes.iter().rev().position(|params| params.iter().any(|param| path.path.is_ident(param))).unwrap_or(0),
            _ => 0,
        }
    }

    /// Marks `tokens` as an expression of the query that the parameter of `expr` belongs to.
    fn in_scope(&self, expr: &Expr, tokens: TokenStream) -> TokenStream {
        (0..self.depth(expr)).fold(tokens, |tokens, _| support("outer", expr.span(), &[tokens]))
    }

    /// Whether `expr` is a chain of query operators on a table or on a variable of Rust, which ends
    /// with one of `operators`.
    fn is_chain(&self, expr: &Expr, operators: &[&str]) -> bool {
        match expr {
            Expr::MethodCall(call) => operators.iter().any(|name| call.method == name) && !is_of_two(call) && !is_iterator(expr) && self.starts_query(start_of(expr)),
            Expr::Paren(paren) => self.is_chain(&paren.expr, operators),
            Expr::Group(group) => self.is_chain(&group.expr, operators),
            _ => false,
        }
    }

    /// A method called on the parameter itself, such as `g.count()` or `g.key()` on a
    /// group, or a field of its result, such as `g.key().0`. These are Rust methods that
    /// already build expressions, so they stay as written. A parameter that is a column has the
    /// methods of one, such as `name.len()`.
    fn is_builder(&self, expr: &Expr) -> bool {
        match expr {
            Expr::MethodCall(call) => self.is_param(&call.receiver) && arguments(&call.method.to_string()).is_none(),
            Expr::Field(field) => self.is_builder(&field.base),
            Expr::Paren(paren) => self.is_builder(&paren.expr),
            _ => false,
        }
    }

    fn builder(&self, expr: &Expr) -> syn::Result<TokenStream> {
        match expr {
            Expr::MethodCall(call) => {
                let receiver = &call.receiver;
                let method = &call.method;
                let turbofish = &call.turbofish;
                let args = call
                    .args
                    .iter()
                    .map(|arg| match arg {
                        Expr::Closure(inner) => closure(inner, &self.scopes[..self.scopes.len() - 1]),
                        _ => Ok(arg.to_token_stream()),
                    })
                    .collect::<syn::Result<Vec<_>>>()?;
                Ok(quote_spanned!(call.span()=> #receiver.#method #turbofish (#(#args),*)))
            }
            Expr::Field(field) => {
                let base = self.builder(&field.base)?;
                let member = &field.member;
                Ok(quote_spanned!(field.span()=> (#base).#member))
            }
            Expr::Paren(paren) => self.builder(&paren.expr),
            _ => Err(syn::Error::new(expr.span(), "this expression cannot be translated to SQL")),
        }
    }

    /// Translates the body of the closure, or the value of a `set`.
    fn body(&self, expr: &Expr) -> syn::Result<TokenStream> {
        let mut expr = expr.clone();
        Opener { translator: self }.visit_expr_mut(&mut expr);
        self.expr(&expr)
    }

    /// Whether a column in `expr` tells its type. Rust finds that of a value by what is beside it.
    fn is_typed(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Paren(paren) => self.is_typed(&paren.expr),
            Expr::Group(group) => self.is_typed(&group.expr),
            Expr::Reference(reference) => self.is_typed(&reference.expr),
            Expr::If(branch) => {
                let is_typed = |block: &syn::Block| matches!(block.stmts.as_slice(), [Stmt::Expr(inner, None)] if self.is_typed(inner));
                is_typed(&branch.then_branch) || branch.else_branch.as_ref().is_some_and(|(_, otherwise)| self.is_typed(otherwise))
            }
            Expr::Block(block) => matches!(block.block.stmts.as_slice(), [Stmt::Expr(inner, None)] if self.is_typed(inner)),
            Expr::Unary(unary) => self.is_typed(&unary.expr),
            Expr::Binary(binary) if matches!(binary.op, BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_) | BinOp::Div(_) | BinOp::Rem(_) | BinOp::BitAnd(_) | BinOp::BitOr(_)) => {
                self.is_typed(&binary.left) || self.is_typed(&binary.right)
            }
            Expr::Call(call) if is_some(&call.func) => call.args.iter().all(|arg| self.is_typed(arg)),
            _ => self.mentions(expr) || has_query(expr) || combines_query(expr),
        }
    }

    fn branch(&self, block: &syn::Block) -> syn::Result<TokenStream> {
        match block.stmts.as_slice() {
            [Stmt::Expr(inner, None)] => self.expr(inner),
            _ => Err(syn::Error::new(block.span(), "each branch of an `if` in a query closure must be a single expression")),
        }
    }

    fn expr(&self, expr: &Expr) -> syn::Result<TokenStream> {
        let span = expr.span();
        if is_none(expr) {
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::null()));
        }
        if !self.mentions(expr) && !has_query(expr) && !combines_query(expr) {
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::value(&(#expr))));
        }
        if self.is_chain(expr, SCALAR_OPERATORS) {
            let query = chain(expr.clone(), &self.scopes)?;
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::value(&(#query))));
        }
        match expr {
            Expr::Paren(paren) => self.expr(&paren.expr),
            Expr::Group(group) => self.expr(&group.expr),
            Expr::Reference(reference) => self.expr(&reference.expr),
            Expr::Block(block) if block.block.stmts.len() == 1 => match &block.block.stmts[0] {
                Stmt::Expr(inner, None) => self.expr(inner),
                _ => Err(syn::Error::new(span, "a query closure body must be a single expression")),
            },
            _ if self.is_builder(expr) => {
                if self.depth(expr) > 0 && !is_key(expr) {
                    return Err(syn::Error::new(span, "a subquery can use the key of the group around it, but not a value of all its rows, such as `count` or `sum`"));
                }
                Ok(self.in_scope(expr, self.builder(expr)?))
            }
            Expr::Field(_) | Expr::Index(_) if self.is_column(expr) => {
                let column = self.path(expr, |column| quote_spanned!(span=> ::linqrs::query::IntoExpr::into_expr(#column)));
                Ok(self.in_scope(expr, column))
            }
            Expr::Field(field) if self.is_chain(&field.base, SCALAR_OPERATORS) => {
                Err(syn::Error::new(field.member.span(), "a query in a closure returns one value, not a row: choose the column before its end, as in `.select(|p| p.title).first()`"))
            }
            // The parameter: a column itself, or else a type error. The span is that of generated code,
            // or Clippy would take `|age| age` for a closure that only calls a function.
            Expr::Path(_) => {
                let column = support("parameter", Span::mixed_site().located_at(span), &[expr.to_token_stream()]);
                Ok(self.in_scope(expr, column))
            }
            Expr::If(branch) => {
                let condition = self.expr(&branch.cond)?;
                let then = self.branch(&branch.then_branch)?;
                let otherwise = match &branch.else_branch {
                    Some((_, otherwise)) => self.expr(otherwise)?,
                    None => return Err(syn::Error::new(span, "an `if` in a query closure needs an `else` branch")),
                };
                Ok(support("case", span, &[condition, then, otherwise]))
            }
            // `Some(m.id)` compares a column with a nullable one, like a cast to `int?` in C#.
            Expr::Call(call) if call.args.len() == 1 && is_some(&call.func) => Ok(support("some", span, &[self.expr(&call.args[0])?])),
            Expr::Call(call) if call.args.len() == 1 && converts_to(&call.func).is_some() => {
                let (ty, operand) = (converts_to(&call.func), self.expr(&call.args[0])?);
                Ok(quote_spanned!(span=> ::linqrs::query::macro_support::from::<_, #ty>(#operand)))
            }
            Expr::Call(call) if call.args.len() == 1 && duration_of(&call.func).is_some() => {
                let unit = duration_of(&call.func).unwrap_or_default();
                Ok(support(&format!("duration_{unit}"), span, &[self.expr(&call.args[0])?]))
            }
            Expr::Cast(cast) => {
                let (ty, operand) = (&cast.ty, self.expr(&cast.expr)?);
                Ok(quote_spanned!(span=> ::linqrs::query::macro_support::cast::<_, #ty>(#operand)))
            }
            Expr::Call(call) => {
                let function = &call.func;
                let args = call.args.iter().map(|arg| self.expr(arg)).collect::<syn::Result<Vec<_>>>()?;
                Ok(quote_spanned!(span=> #function(#(#args),*)))
            }
            Expr::Unary(unary) => match unary.op {
                UnOp::Deref(_) => self.expr(&unary.expr),
                UnOp::Not(_) => Ok(support("not", span, &[self.expr(&unary.expr)?])),
                UnOp::Neg(_) => Ok(support("neg", span, &[self.expr(&unary.expr)?])),
                _ => Err(syn::Error::new(span, "this operator cannot be translated to SQL")),
            },
            Expr::Binary(binary) => {
                let name = match binary.op {
                    BinOp::Eq(_) => "eq",
                    BinOp::Ne(_) => "ne",
                    BinOp::Lt(_) => "lt",
                    BinOp::Le(_) => "le",
                    BinOp::Gt(_) => "gt",
                    BinOp::Ge(_) => "ge",
                    BinOp::And(_) => "and",
                    BinOp::Or(_) => "or",
                    BinOp::Add(_) if self.is_typed(&binary.left) => "add",
                    BinOp::Add(_) => "add_to",
                    BinOp::Sub(_) if self.is_typed(&binary.left) => "sub",
                    BinOp::Sub(_) => "sub_from",
                    BinOp::Mul(_) => "mul",
                    BinOp::Div(_) => "div",
                    BinOp::Rem(_) => "rem",
                    BinOp::BitAnd(_) => "bit_and",
                    BinOp::BitOr(_) => "bit_or",
                    _ => {
                        let op = binary.op.to_token_stream();
                        return Err(syn::Error::new(binary.op.span(), format!("operator `{op}` cannot be translated to SQL")));
                    }
                };
                let operand = if name.starts_with("bit_") { Self::part } else { Self::expr };
                Ok(support(name, span, &[operand(self, &binary.left)?, operand(self, &binary.right)?]))
            }
            Expr::MethodCall(call) => self.method(call),
            Expr::Tuple(tuple) => {
                let items = tuple.elems.iter().map(|item| self.expr(item)).collect::<syn::Result<Vec<_>>>()?;
                Ok(quote_spanned!(span=> (#(#items,)*)))
            }
            // A list of assignments for `execute_update`, or of any expressions.
            Expr::Array(array) => {
                let items = array.elems.iter().map(|item| self.expr(item)).collect::<syn::Result<Vec<_>>>()?;
                Ok(quote_spanned!(span=> [#(#items),*]))
            }
            Expr::Macro(call) if call.mac.path.is_ident("matches") => self.matches(call),
            Expr::Macro(call) if call.mac.path.is_ident("vec") => {
                let items = call
                    .mac
                    .parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
                    .map_err(|_| syn::Error::new(span, "only `vec![a, b, ...]` can be translated to SQL, not `vec![value; count]`"))?;
                let items = items.iter().map(|item| self.expr(item)).collect::<syn::Result<Vec<_>>>()?;
                Ok(quote_spanned!(span=> ::std::vec![#(#items),*]))
            }
            _ => Err(syn::Error::new(span, "this expression cannot be translated to SQL")),
        }
    }

    /// An operand that may also be one flag beside a set of flags.
    fn part(&self, expr: &Expr) -> syn::Result<TokenStream> {
        if self.mentions(expr) || has_query(expr) || combines_query(expr) { self.expr(expr) } else { Ok(support("part", expr.span(), &[quote!(&(#expr))])) }
    }

    fn method(&self, call: &ExprMethodCall) -> syn::Result<TokenStream> {
        let span = call.span();
        let name = call.method.to_string();
        // `u.age.set(value)` in `execute_update` keeps the column and translates the value.
        if name == "set" && call.args.len() == 1 && self.is_column(&call.receiver) {
            let column = self.set_column(&call.receiver);
            let value = self.expr(&call.args[0])?;
            return Ok(quote_spanned!(span=> (#column).set(#value)));
        }
        if name == "contains" && call.args.len() == 1 && self.is_chain(&call.receiver, QUERY_OPERATORS) {
            return self.is_in(call, chain((*call.receiver).clone(), &self.scopes)?);
        }
        if QUERY_OPERATORS.contains(&name.as_str()) && self.starts_query(start_of(&call.receiver)) && !is_iterator(&call.receiver) {
            return Err(syn::Error::new(
                call.method.span(),
                "a query in a closure must return one value: end it with `any()`, `count()`, `sum(...)`, `first_or_default()` or `contains(&column)`",
            ));
        }
        // `u.age.max(18)`, not `g.max(|u| u.age)` of a group.
        if is_of_two(call) && (self.mentions(&call.receiver) || self.mentions(&call.args[0])) {
            let name = if name == "min" { "least" } else { "greatest" };
            return Ok(support(name, span, &[self.expr(&call.receiver)?, self.expr(&call.args[0])?]));
        }
        if self.mentions(&call.receiver) || has_query(&call.receiver) {
            let mut args = vec![self.expr(&call.receiver)?];
            if arguments(&name) != Some(call.args.len()) {
                return Err(syn::Error::new(call.method.span(), format!("method `{name}` cannot be translated to SQL")));
            }
            let operand = if matches!(name.as_str(), "contains" | "intersects") { Self::part } else { Self::expr };
            for arg in &call.args {
                args.push(operand(self, arg)?);
            }
            return Ok(support(&name, span, &args));
        }
        if name == "contains" && call.args.len() == 1 {
            return self.is_in(call, call.receiver.to_token_stream());
        }
        Err(syn::Error::new(call.method.span(), format!("method `{name}` cannot be translated to SQL")))
    }

    /// `candidates.contains(&column)`, on a list or on a query, which gets a method `iter` here.
    fn is_in(&self, call: &ExprMethodCall, candidates: TokenStream) -> syn::Result<TokenStream> {
        let target = self.expr(&call.args[0])?;
        Ok(quote_spanned!(call.span()=> {
            #[allow(unused_imports)]
            use ::linqrs::query::macro_support::IterRows as _;
            ::linqrs::query::macro_support::is_in(#target, (#candidates).iter())
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_quote;

    /// The expansion of `query!(expr)`, without spaces and the path of the functions.
    fn expanded(expr: Expr) -> String {
        let tokens = chain(expr, &[]).unwrap().to_string().replace(' ', "");
        tokens.replace("::linqrs::query::macro_support::", "").replace("::linqrs::query::IntoExpr::into_expr", "column")
    }

    fn error(expr: Expr) -> String {
        chain(expr, &[]).unwrap_err().to_string()
    }

    #[test]
    fn a_subquery_marks_what_is_not_its_own() {
        assert_eq!(
            expanded(parse_quote!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).any()))),
            "db.blog.where_(|b|value(&(db.post.where_(|p|eq(column(p.blog_id),outer(column(b.id)))).any())))"
        );
        // One mark for each query between the column and its own.
        assert_eq!(
            expanded(parse_quote!(db.blog.where_(|b| db.post.where_(|p| db.tag.where_(|t| t.id == b.id && t.id == p.id).any()).any()))),
            "db.blog.where_(|b|value(&(db.post.where_(|p|value(&(db.tag.where_(|t|and(eq(column(t.id),outer(outer(column(b.id)))),eq(column(t.id),outer(column(p.id))))).any()))).any())))"
        );
        // A name belongs to the innermost closure that has it.
        assert_eq!(expanded(parse_quote!(db.post.where_(|p| db.post.where_(|p| p.id > 1).any()))), "db.post.where_(|p|value(&(db.post.where_(|p|gt(column(p.id),value(&(1)))).any())))");
        assert_eq!(
            expanded(parse_quote!(db.post.group_by(|p| p.blog_id).where_(|g| db.blog.where_(|b| b.id == g.key().0).any()))),
            "db.post.group_by(|p|column(p.blog_id)).where_(|g|value(&(db.blog.where_(|b|eq(column(b.id),outer((g.key()).0))).any())))"
        );
    }

    #[test]
    fn a_name_before_the_last_one_is_a_navigation() {
        assert_eq!(expanded(parse_quote!(db.post.where_(|p| p.blog.id == 1))), "db.post.where_(|p|eq(navigate(&p.blog,|related|column(related.id)),value(&(1))))");
        assert_eq!(
            expanded(parse_quote!(db.post.select(|p| (p.blog.owner.name, (p.blog).id)))),
            "db.post.select(|p|(navigate(&p.blog,|related|navigate(&related.owner,|related|column(related.name))),navigate(&p.blog,|related|column(related.id)),))"
        );
        // The number of a table in a join is none, and neither is the last name.
        assert_eq!(expanded(parse_quote!(joined.select(|row| (row.0.id, row.1.blog.id)))), "joined.select(|row|(column(row.0.id),navigate(&row.1.blog,|related|column(related.id)),))");
        assert_eq!(expanded(parse_quote!(db.post.where_(|p| p.blog == None))), "db.post.where_(|p|eq(column(p.blog),null()))");
        assert_eq!(
            expanded(parse_quote!(db.tag.where_(|t| db.post.where_(|p| p.blog.id == t.post.id).any()))),
            "db.tag.where_(|t|value(&(db.post.where_(|p|eq(navigate(&p.blog,|related|column(related.id)),outer(navigate(&t.post,|related|column(related.id))))).any())))"
        );
    }

    #[test]
    fn a_position_after_a_name_is_an_element_of_a_list() {
        assert_eq!(expanded(parse_quote!(db.post.where_(|p| p.tags[0] == "a"))), "db.post.where_(|p|eq(column(element(&p.tags,0)),value(&(\"a\"))))");
        let nested = expanded(parse_quote!(db.post.where_(|p| p.details.items[n].tags[n + 1].any())));
        assert!(nested.contains("navigate(&p.details,|related|navigate(&element(&related.items,n),|related|related(&element(&related.tags,n+1))))"), "{nested}");
        // A list of the program has the place that it says itself.
        assert_eq!(expanded(parse_quote!(db.post.where_(|p| p.id == ids[0]))), "db.post.where_(|p|eq(column(p.id),value(&(ids[0]))))");
    }

    #[test]
    fn a_navigation_with_an_operator_is_a_query() {
        assert_eq!(expanded(parse_quote!(db.blog.where_(|b| b.posts.any()))), "db.blog.where_(|b|value(&(related_rows(related(&b.posts),0usize).any())))");
        assert_eq!(
            expanded(parse_quote!(db.blog.where_(|b| b.posts.where_(|p| p.stars > b.stars && b.tags.any()).count() > 1))),
            "db.blog.where_(|b|gt(value(&(related_rows(related(&b.posts),0usize).where_(|p|and(gt(column(p.stars),outer(column(b.stars))),value(&(related_rows(related(&b.tags),1usize).any())))).count())),value(&(1))))"
        );
        assert_eq!(
            expanded(parse_quote!(db.post.where_(|p| p.blog.posts.select(|q| q.id).contains(&p.id)))),
            "db.post.where_(|p|{#[allow(unused_imports)]useIterRowsas_;is_in(column(p.id),(related_rows(navigate(&p.blog,|related|related(&related.posts)),0usize).select(|q|column(q.id))).iter())})"
        );
        assert_eq!(
            expanded(parse_quote!(db.blog.where_(|b| (b.posts).select(|p| p.id).union(b.old_posts.select(|p| p.id)).any()))),
            "db.blog.where_(|b|value(&(related_rows(related(&b.posts),0usize).select(|p|column(p.id)).union(related_rows(related(&b.old_posts),0usize).select(|p|column(p.id))).any())))"
        );
        assert_eq!(
            expanded(parse_quote!(db.blog.where_(|b| b.posts.concat(b.old_posts).any()))),
            "db.blog.where_(|b|value(&(related_rows(related(&b.posts),0usize).concat(related_rows(related(&b.old_posts),0usize)).any())))"
        );
        let rows = "a query in a closure must return one value: end it with `any()`, `count()`, `sum(...)`, `first_or_default()` or `contains(&column)`";
        assert_eq!(error(parse_quote!(db.blog.where_(|b| b.posts.where_(|p| p.id > 1)))), rows);
    }

    #[test]
    fn a_set_is_about_the_entity_itself() {
        // `own` compiles for a field that the entity owns, and not for a navigation.
        assert_eq!(expanded(parse_quote!(db.post.execute_update(|p| p.address.city.set("a")))), "db.post.execute_update(|p|(own(&p.address,|related|related.city)).set(value(&(\"a\"))))");
        assert!(expanded(parse_quote!(db.post.execute_update(|p, s| { s.set(p.address.city, "a"); }))).contains("s.set(own(&p.address,|related|related.city),value(&(\"a\")))"));
        assert_eq!(
            expanded(parse_quote!(db.post.execute_update(|p| p.title.set(p.blog.name)))),
            "db.post.execute_update(|p|(p.title).set(navigate(&p.blog,|related|column(related.name))))"
        );
    }

    #[test]
    fn matches_becomes_conditions() {
        let of = |tokens: Expr| expanded(tokens).trim_start_matches("db.order.where_(|o|").strip_suffix(')').unwrap().to_owned();
        assert_eq!(of(parse_quote!(db.order.where_(|o| matches!(o.status, Status::Open | Status::Paid)))), "or(is(&o.status,&Status::Open),is(&o.status,&Status::Paid))");
        assert_eq!(of(parse_quote!(db.order.where_(|o| matches!(o.payment, Payment::Card { .. })))), "navigate(&o.payment,|related|related.__is_Card())");
        assert_eq!(
            of(parse_quote!(db.order.where_(|o| matches!(o.payment, Payment::Card { year: 2030, .. })))),
            "navigate(&o.payment,|related|and(related.__is_Card(),navigate(&related.r#card,|related|is(&related.year,&2030))))"
        );
        for (tokens, message) in [
            (parse_quote!(db.order.where_(|o| matches!(o.id, id))), "names no values"),
            (parse_quote!(db.order.where_(|o| matches!(o.payment, Payment::Card { year, .. }))), "names no values"),
            (parse_quote!(db.order.where_(|o| matches!(o.payment, Card { .. }))), "name the enum"),
            (parse_quote!(db.order.where_(|o| matches!(o.id + 1, 2))), "is about a column"),
            (parse_quote!(db.order.where_(|o| matches!(o.payment, [_, _]))), "cannot be translated"),
        ] {
            let error = error(tokens);
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn a_nested_macro_that_uses_the_closure_is_opened() {
        let opened = expanded(parse_quote!(db.blog.where_(|b| query!(db.post.where_(|p| p.blog_id == b.id)).any())));
        assert_eq!(opened, "db.blog.where_(|b|value(&((db.post.where_(|p|eq(column(p.blog_id),outer(column(b.id))))).any())))");
        assert_eq!(expanded(parse_quote!(db.blog.where_(|b| b.id > 1 && query!(db.post.any())))), "db.blog.where_(|b|and(gt(column(b.id),value(&(1))),value(&(query!(db.post.any())))))");
    }

    #[test]
    fn iterators_are_values_of_rust() {
        for value in ["names.iter().all(|n| n.len() > 1)", "(1..4).all(|n| n > 0)", "std::iter::once(1).all(|n| n > 0)", "numbers.iter().append(&1).where_(|n| **n > 1).count() == 3"] {
            let (value, plain): (Expr, String) = (syn::parse_str(value).unwrap(), value.replace(' ', ""));
            assert_eq!(expanded(parse_quote!(db.blog.where_(|b| b.is_new && #value))), format!("db.blog.where_(|b|and(column(b.is_new),value(&({plain}))))"));
        }
        assert_eq!(expanded(parse_quote!(db.blog.take(numbers.iter().where_(|n| **n > 1).count()))), "db.blog.take(numbers.iter().where_(|n|**n>1).count())");
        // What the macro is for is a query, by whatever name a method returns it.
        assert_eq!(expanded(parse_quote!(db.lines().where_(|l| l.id > 1))), "db.lines().where_(|l|gt(column(l.id),value(&(1))))");
    }

    #[test]
    fn a_query_without_a_closure_is_an_operand() {
        assert_eq!(expanded(parse_quote!(db.blog.where_(|_| db.post.count() > 5))), "db.blog.where_(|_|gt(value(&(db.post.count())),value(&(5))))");
        assert_eq!(expanded(parse_quote!(db.blog.where_(|_| flag && !db.post.any()))), "db.blog.where_(|_|and(value(&(flag)),not(value(&(db.post.any())))))");
        assert_eq!(expanded(parse_quote!(db.blog.select(|_| Some(db.post.count() as i64)))), "db.blog.select(|_|some(cast::<_,i64>(value(&(db.post.count())))))");
        for value in ["names.iter().count() > 5", "pattern.find_iter(text).count() > 5", "years.range(2000..).count() == 2", "old.difference(&new).any()"] {
            let (value, plain): (Expr, String) = (syn::parse_str(value).unwrap(), value.replace(' ', ""));
            assert_eq!(expanded(parse_quote!(db.blog.where_(|_| #value))), format!("db.blog.where_(|_|value(&({plain})))"));
        }
    }

    #[test]
    fn an_include_chooses_a_navigation() {
        assert_eq!(expanded(parse_quote!(db.blog.include(|b| b.posts).then_include(|p| p.author))), "db.blog.include(|b|b.posts).then_include(|p|p.author)");
        assert_eq!(
            expanded(parse_quote!(db.blog.include(|b| b.posts.where_(|p| p.stars > least).order_by(|p| p.id).take(5)).where_(|b| b.id < 9))),
            "db.blog.include(|b|b.posts.where_(|p|gt(column(p.stars),value(&(least)))).order_by(|p|column(p.id)).take(5)).where_(|b|lt(column(b.id),value(&(9))))"
        );
        assert_eq!(
            expanded(parse_quote!(db.blog.entry(&mut blog).collection(|b| b.posts.where_(|p| p.stars > 3)).load())),
            "db.blog.entry(&mutblog).collection(|b|b.posts.where_(|p|gt(column(p.stars),value(&(3))))).load()"
        );
        assert_eq!(expanded(parse_quote!(db.post.entry(post).reference(|p| p.author).load())), "db.post.entry(post).reference(|p|p.author).load()");
        // The name of the outer closure is free in the inner one.
        assert_eq!(expanded(parse_quote!(db.blog.include(|b| b.posts.where_(|b| b.id > 1)))), "db.blog.include(|b|b.posts.where_(|b|gt(column(b.id),value(&(1)))))");
        assert_eq!(
            error(parse_quote!(db.blog.include(|b| b.posts.where_(|p| p.stars > b.stars)))),
            "a closure on a navigation can use the related entities only, not `b`, the entity that has them"
        );
        assert_eq!(error(parse_quote!(db.blog.include(|a, b| b.posts))), "the closure of `include` takes exactly one parameter, the columns of the entity");
        assert_eq!(error(parse_quote!(db.blog.entry(&mut blog).collection(|| ()))), "the closure of `collection` takes exactly one parameter, the columns of the entity");
    }

    #[test]
    fn what_is_not_one_value_is_an_error() {
        let rows = "a query in a closure must return one value: end it with `any()`, `count()`, `sum(...)`, `first_or_default()` or `contains(&column)`";
        assert_eq!(error(parse_quote!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id)))), rows);
        assert_eq!(error(parse_quote!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).to_list()))), rows);
        assert_eq!(
            error(parse_quote!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).first().title == b.name))),
            "a query in a closure returns one value, not a row: choose the column before its end, as in `.select(|p| p.title).first()`"
        );
        assert_eq!(
            error(parse_quote!(db.post.group_by(|p| p.blog_id).where_(|g| db.blog.where_(|b| b.id == g.count()).any()))),
            "a subquery can use the key of the group around it, but not a value of all its rows, such as `count` or `sum`"
        );
        assert_eq!(expanded(parse_quote!(posts.where_(|p| p.sent_at.unwrap().year() == now.year()))), "posts.where_(|p|eq(year(unwrap(column(p.sent_at))),value(&(now.year()))))");
        assert_eq!(error(parse_quote!(db.blog.where_(|b| names.iter().any(|name| *name == b.name)))), "method `any` cannot be translated to SQL");
    }
}
