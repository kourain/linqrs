use proc_macro2::{Ident, Span, TokenStream, TokenTree};
use quote::{ToTokens, quote, quote_spanned};
use syn::spanned::Spanned;
use syn::visit_mut::VisitMut;
use syn::{BinOp, Expr, ExprClosure, ExprMethodCall, Pat, Stmt, UnOp};

const QUERY_METHODS: &[&str] = &["where_", "select", "order_by", "order_by_descending", "then_by", "then_by_descending"];

pub fn closure(closure: &ExprClosure) -> syn::Result<TokenStream> {
    if closure.inputs.len() != 1 {
        return Err(syn::Error::new(closure.span(), "a query closure takes exactly one parameter, the entity's columns"));
    }
    if let Some(asyncness) = &closure.asyncness {
        return Err(syn::Error::new(asyncness.span(), "a query closure cannot be async"));
    }
    let (pattern, param) = parameter(&closure.inputs[0])?;
    let body = Translator { param }.expr(&closure.body)?;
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
        let translate = QUERY_METHODS.contains(&call.method.to_string().as_str());
        for arg in call.args.iter_mut() {
            match arg {
                Expr::Closure(query_closure) if translate => match closure(query_closure) {
                    Ok(tokens) => *arg = Expr::Verbatim(tokens),
                    Err(error) => self.errors.push(error),
                },
                _ => self.visit_expr_mut(arg),
            }
        }
    }
}

fn parameter(pat: &Pat) -> syn::Result<(TokenStream, Option<Ident>)> {
    match pat {
        Pat::Ident(ident) if ident.by_ref.is_none() && ident.subpat.is_none() => Ok((ident.ident.to_token_stream(), Some(ident.ident.clone()))),
        Pat::Wild(wild) => Ok((wild.to_token_stream(), None)),
        Pat::Type(typed) => {
            let (inner, param) = parameter(&typed.pat)?;
            let ty = &typed.ty;
            Ok((quote!(#inner: &<#ty as ::linqrs::query::Entity>::Columns), param))
        }
        _ => Err(syn::Error::new(pat.span(), "the parameter of a query closure must be a name, such as `|u| ...`")),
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

struct Translator {
    param: Option<Ident>,
}

impl Translator {
    fn mentions(&self, expr: &Expr) -> bool {
        self.param.as_ref().is_some_and(|param| mentions(expr.to_token_stream(), param))
    }

    fn is_column(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Field(field) => self.is_column(&field.base),
            Expr::Paren(paren) => self.is_column(&paren.expr),
            Expr::Path(path) => path.qself.is_none() && self.param.as_ref().is_some_and(|param| path.path.is_ident(param)),
            _ => false,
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
            Expr::Field(_) if self.is_column(expr) => Ok(quote_spanned!(span=> ::linqrs::query::IntoExpr::into_expr(#expr))),
            Expr::Path(_) => Err(syn::Error::new(span, "a query closure cannot use the whole entity; name a column such as `u.name`")),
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
                    _ => {
                        let op = binary.op.to_token_stream();
                        return Err(syn::Error::new(binary.op.span(), format!("operator `{op}` cannot be translated to SQL")));
                    }
                };
                let left = self.expr(&binary.left)?;
                let right = self.expr(&binary.right)?;
                Ok(support(name, span, &[left, right]))
            }
            Expr::MethodCall(call) => self.method(call),
            Expr::Tuple(tuple) => {
                let items = tuple.elems.iter().map(|item| self.expr(item)).collect::<syn::Result<Vec<_>>>()?;
                Ok(quote_spanned!(span=> (#(#items,)*)))
            }
            _ => Err(syn::Error::new(span, "this expression cannot be translated to SQL")),
        }
    }

    fn method(&self, call: &ExprMethodCall) -> syn::Result<TokenStream> {
        let span = call.span();
        let name = call.method.to_string();
        if self.mentions(&call.receiver) {
            let receiver = self.expr(&call.receiver)?;
            return match (name.as_str(), call.args.len()) {
                ("starts_with" | "ends_with" | "contains", 1) => Ok(support(&name, span, &[receiver, self.expr(&call.args[0])?])),
                ("to_lowercase" | "to_uppercase" | "len" | "is_none" | "is_some", 0) => Ok(support(&name, span, &[receiver])),
                _ => Err(syn::Error::new(call.method.span(), format!("method `{name}` cannot be translated to SQL"))),
            };
        }
        if name == "contains" && call.args.len() == 1 {
            let target = self.expr(&call.args[0])?;
            let values = &call.receiver;
            return Ok(quote_spanned!(span=> ::linqrs::query::macro_support::is_in(#target, (#values).iter())));
        }
        Err(syn::Error::new(call.method.span(), format!("method `{name}` cannot be translated to SQL")))
    }
}
