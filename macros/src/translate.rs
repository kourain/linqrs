use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::{ToTokens, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};
use syn::punctuated::Punctuated;
use syn::{BinOp, Expr, ExprClosure, ExprMethodCall, Pat, Stmt, Token, UnOp};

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
    "include_many",
    "include_one",
    "has_query_filter",
    "execute_update",
    "to_update_sql",
    "execute_update_on",
    "execute_update_async",
    "execute_update_on_async",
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
    let translator = Translator { params };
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
        match self.translator.expr(&call.args[1]) {
            Ok(value) => call.args[1] = Expr::Verbatim(value),
            Err(error) => self.errors.push(error),
        }
    }
}

pub fn closure(closure: &ExprClosure) -> syn::Result<TokenStream> {
    if closure.inputs.len() != 1 {
        return Err(syn::Error::new(closure.span(), "a query closure takes exactly one parameter, the entity's columns"));
    }
    if let Some(asyncness) = &closure.asyncness {
        return Err(syn::Error::new(asyncness.span(), "a query closure cannot be async"));
    }
    let mut params = Vec::new();
    let pattern = parameter(&closure.inputs[0], &mut params)?;
    let body = Translator { params }.expr(&closure.body)?;
    let capture = &closure.capture;
    Ok(quote_spanned!(closure.span()=> #capture |#pattern| #body))
}

pub fn chain(mut expr: Expr) -> syn::Result<TokenStream> {
    let mut rewriter = Rewriter { errors: Vec::new() };
    rewriter.visit_expr_mut(&mut expr);
    match rewriter.errors.into_iter().reduce(|mut first, next| {
        first.combine(next);
        first
    }) {
        Some(error) => Err(error),
        None => Ok(expr.into_token_stream()),
    }
}

struct Rewriter {
    errors: Vec<syn::Error>,
}

impl VisitMut for Rewriter {
    fn visit_expr_method_call_mut(&mut self, call: &mut ExprMethodCall) {
        self.visit_expr_mut(&mut call.receiver);
        let method = call.method.to_string();
        let translate = QUERY_METHODS.contains(&method.as_str());
        let update = UPDATE_METHODS.contains(&method.as_str());
        for arg in call.args.iter_mut() {
            match arg {
                Expr::Closure(setters) if update && setters.inputs.len() == 2 => match update_closure(setters) {
                    Ok(tokens) => *arg = Expr::Verbatim(tokens),
                    Err(error) => self.errors.push(error),
                },
                Expr::Closure(query_closure) if translate => match closure(query_closure) {
                    Ok(tokens) => *arg = Expr::Verbatim(tokens),
                    Err(error) => self.errors.push(error),
                },
                _ => self.visit_expr_mut(arg),
            }
        }
    }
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
        "to_lowercase" | "to_uppercase" | "len" | "is_empty" | "is_none" | "is_some" | "trim" | "trim_start" | "trim_end" | "abs" | "round" | "floor" | "ceil" | "sqrt" => Some(0),
        "contains" | "intersects" | "starts_with" | "ends_with" | "unwrap_or" | "powi" | "powf" => Some(1),
        "replace" => Some(2),
        _ => None,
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
    params: Vec<Ident>,
}

impl Translator {
    fn mentions(&self, expr: &Expr) -> bool {
        let tokens = expr.to_token_stream();
        self.params.iter().any(|param| mentions(tokens.clone(), param))
    }

    fn is_param(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Paren(paren) => self.is_param(&paren.expr),
            Expr::Path(path) => path.qself.is_none() && self.params.iter().any(|param| path.path.is_ident(param)),
            _ => false,
        }
    }

    fn is_column(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Field(field) => self.is_param(&field.base) || self.is_column(&field.base),
            Expr::Paren(paren) => self.is_column(&paren.expr),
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
                        Expr::Closure(inner) => closure(inner),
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

    fn branch(&self, block: &syn::Block) -> syn::Result<TokenStream> {
        match block.stmts.as_slice() {
            [Stmt::Expr(inner, None)] => self.expr(inner),
            _ => Err(syn::Error::new(block.span(), "each branch of an `if` in a query closure must be a single expression")),
        }
    }

    fn expr(&self, expr: &Expr) -> syn::Result<TokenStream> {
        let span = expr.span();
        if let Expr::Path(path) = expr
            && path.qself.is_none()
            && path.path.is_ident("None")
        {
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::null()));
        }
        if !self.mentions(expr) {
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::value(&(#expr))));
        }
        match expr {
            Expr::Paren(paren) => self.expr(&paren.expr),
            Expr::Group(group) => self.expr(&group.expr),
            Expr::Reference(reference) => self.expr(&reference.expr),
            Expr::Block(block) if block.block.stmts.len() == 1 => match &block.block.stmts[0] {
                Stmt::Expr(inner, None) => self.expr(inner),
                _ => Err(syn::Error::new(span, "a query closure body must be a single expression")),
            },
            _ if self.is_builder(expr) => self.builder(expr),
            Expr::Field(_) if self.is_column(expr) => Ok(quote_spanned!(span=> ::linqrs::query::IntoExpr::into_expr(#expr))),
            // The parameter: a column itself, or else a type error. The span is that of generated code,
            // or Clippy would take `|age| age` for a closure that only calls a function.
            Expr::Path(_) => Ok(support("parameter", Span::mixed_site().located_at(span), &[expr.to_token_stream()])),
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
                    BinOp::Add(_) => "add",
                    BinOp::Sub(_) => "sub",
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
        if self.mentions(expr) { self.expr(expr) } else { Ok(support("part", expr.span(), &[quote!(&(#expr))])) }
    }

    fn method(&self, call: &ExprMethodCall) -> syn::Result<TokenStream> {
        let span = call.span();
        let name = call.method.to_string();
        // `u.age.set(value)` in `execute_update` keeps the column and translates the value.
        if name == "set" && call.args.len() == 1 && self.is_column(&call.receiver) {
            let column = &call.receiver;
            let value = self.expr(&call.args[0])?;
            return Ok(quote_spanned!(span=> (#column).set(#value)));
        }
        if self.mentions(&call.receiver) {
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
            let target = self.expr(&call.args[0])?;
            let values = &call.receiver;
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::is_in(#target, (#values).iter())));
        }
        Err(syn::Error::new(call.method.span(), format!("method `{name}` cannot be translated to SQL")))
    }
}
