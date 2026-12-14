//! The one place an f-string format spec becomes Rust, for both codegen paths.
//!
//! Allowlist: a spec is emitted only when the value is provably `str`, `int` or
//! `float`. Everything else is a transpile error.
//!
//! Contract: `.pmat-tickets/GH-286-fstring-format-spec.yaml`

use crate::hir::fstring_format::{
    translate_for_kind_with_adapter, translate_python_format_spec, RadixKind, SpecAdapter,
    SpecValueKind,
};
use crate::hir::{AssignTarget, BinOp, HirExpr, HirStmt, Literal, Type, UnaryOp};
use anyhow::{bail, Result};
use std::collections::HashMap;
use syn::parse_quote;

/// Declared type of a name, attribute, or function call, supplied by the calling codegen path.
pub(crate) type DeclaredType<'a> = &'a dyn Fn(&HirExpr) -> Option<Type>;

/// Translate `spec` for `value` and adapt `arg` so the Rust prints what Python prints.
pub(crate) fn apply_format_spec(
    spec: &str,
    value: &HirExpr,
    declared: DeclaredType<'_>,
    arg: syn::Expr,
) -> Result<(String, syn::Expr)> {
    // Spec-level refusals first: they hold whatever the value is
    translate_python_format_spec(spec)?;
    let Some(kind) = proven_kind(value, declared) else {
        bail!("Unsupported f-string format spec '{spec}': the value is not provably str, int or float");
    };
    let (placeholder, adapter) = translate_for_kind_with_adapter(spec, kind)?;
    let arg = match adapter {
        SpecAdapter::SignedRadix(RadixKind::LowerHex) => {
            signed_radix(arg, parse_quote!(LowerHex), "{:x}", "0x")
        }
        SpecAdapter::SignedRadix(RadixKind::UpperHex) => {
            signed_radix(arg, parse_quote!(UpperHex), "{:X}", "0X")
        }
        SpecAdapter::SignedRadix(RadixKind::Binary) => {
            signed_radix(arg, parse_quote!(Binary), "{:b}", "0b")
        }
        SpecAdapter::SignedRadix(RadixKind::Octal) => {
            signed_radix(arg, parse_quote!(Octal), "{:o}", "0o")
        }
        // Rust ignores precision on integers, so `f` must see a float
        SpecAdapter::IntAsPythonFloat { upper } => {
            python_float(parse_quote! { (#arg).clone() as f64 }, upper)
        }
        SpecAdapter::PythonFloat { upper } => python_float(parse_quote! { (#arg).clone() }, upper),
        SpecAdapter::Direct => arg,
    };
    Ok((placeholder, arg))
}

/// Update `local_types` after executing `stmt`.
///
/// A simple `Assign` to a symbol records its concrete annotation (if non-`Unknown`)
/// or its `proven_type` under `local_types` (falling back to `fallback` for
/// non-local expressions such as `self.<field>`), removing the entry if neither
/// proves a format-spec type. Any other statement conservatively invalidates
/// every name bound anywhere inside it.
pub(crate) fn record_local_type(
    stmt: &HirStmt,
    local_types: &mut HashMap<String, Type>,
    fallback: DeclaredType<'_>,
) {
    let HirStmt::Assign { target: AssignTarget::Symbol(name), type_annotation, value } = stmt
    else {
        invalidate_bound_names_in_stmt(stmt, local_types);
        return;
    };
    let declared = |e: &HirExpr| match e {
        HirExpr::Var(v) => local_types.get(v).cloned(),
        _ => fallback(e),
    };
    let inferred = type_annotation
        .as_ref()
        .filter(|t| !matches!(t, Type::Unknown))
        .cloned()
        .or_else(|| proven_type(value, &declared));
    if let Some(ty) = inferred {
        local_types.insert(name.clone(), ty);
    } else {
        local_types.remove(name);
    }
}

/// Remove every local variable name bound by `target` from `local_types`.
pub(crate) fn invalidate_target_names(
    target: &AssignTarget,
    local_types: &mut HashMap<String, Type>,
) {
    match target {
        AssignTarget::Symbol(name) => {
            local_types.remove(name);
        }
        AssignTarget::Tuple(items) => {
            for item in items {
                invalidate_target_names(item, local_types);
            }
        }
        AssignTarget::Index { .. } | AssignTarget::Attribute { .. } => {}
    }
}

/// Conservatively invalidate every local name bound anywhere in `stmts`.
pub(crate) fn invalidate_bound_names_in_stmts(
    stmts: &[HirStmt],
    local_types: &mut HashMap<String, Type>,
) {
    for stmt in stmts {
        invalidate_bound_names_in_stmt(stmt, local_types);
    }
}

/// Conservatively invalidate every local name bound anywhere in `stmt`.
///
/// The `While` and `For` arms name every field explicitly, so a future `else`
/// clause added to either variant becomes a compile error rather than a silent
/// skip. The other arms use `..` and do not carry that guarantee.
pub(crate) fn invalidate_bound_names_in_stmt(
    stmt: &HirStmt,
    local_types: &mut HashMap<String, Type>,
) {
    match stmt {
        HirStmt::Assign { target, .. } => invalidate_target_names(target, local_types),
        HirStmt::If { then_body, else_body, .. } => {
            invalidate_bound_names_in_stmts(then_body, local_types);
            if let Some(else_stmts) = else_body {
                invalidate_bound_names_in_stmts(else_stmts, local_types);
            }
        }
        HirStmt::While { condition: _, body } => invalidate_bound_names_in_stmts(body, local_types),
        HirStmt::For { target, iter: _, body } => {
            invalidate_target_names(target, local_types);
            invalidate_bound_names_in_stmts(body, local_types);
        }
        HirStmt::With { target, body, .. } => {
            if let Some(name) = target {
                local_types.remove(name);
            }
            invalidate_bound_names_in_stmts(body, local_types);
        }
        HirStmt::Try { body, handlers, orelse, finalbody } => {
            invalidate_bound_names_in_stmts(body, local_types);
            for handler in handlers {
                if let Some(name) = &handler.name {
                    local_types.remove(name);
                }
                invalidate_bound_names_in_stmts(&handler.body, local_types);
            }
            if let Some(stmts) = orelse {
                invalidate_bound_names_in_stmts(stmts, local_types);
            }
            if let Some(stmts) = finalbody {
                invalidate_bound_names_in_stmts(stmts, local_types);
            }
        }
        HirStmt::Block(stmts) => invalidate_bound_names_in_stmts(stmts, local_types),
        HirStmt::FunctionDef { name, .. } => {
            local_types.remove(name);
        }
        HirStmt::Return(_)
        | HirStmt::Expr(_)
        | HirStmt::Raise { .. }
        | HirStmt::Break { .. }
        | HirStmt::Continue { .. }
        | HirStmt::Assert { .. }
        | HirStmt::Pass => {}
    }
}

/// Infer a provable `str`, `int`, or `float` HIR `Type` for local bindings in direct rules.
pub(crate) fn proven_type(value: &HirExpr, declared: DeclaredType<'_>) -> Option<Type> {
    match proven_kind(value, declared)? {
        SpecValueKind::Str => Some(Type::String),
        SpecValueKind::Int => Some(Type::Int),
        SpecValueKind::Float => Some(Type::Float),
    }
}

fn proven_kind(value: &HirExpr, declared: DeclaredType<'_>) -> Option<SpecValueKind> {
    match value {
        HirExpr::Literal(Literal::String(_)) => Some(SpecValueKind::Str),
        HirExpr::Literal(Literal::Int(_)) => Some(SpecValueKind::Int),
        HirExpr::Literal(Literal::Float(_)) => Some(SpecValueKind::Float),
        HirExpr::Var(_) | HirExpr::Attribute { .. } => kind_of_type(&declared(value)?),
        HirExpr::Call { func, args, .. } => call_kind(func, args, value, declared),
        HirExpr::Unary { op: UnaryOp::Neg | UnaryOp::Pos, operand } => {
            proven_kind(operand, declared).filter(|k| *k != SpecValueKind::Str)
        }
        HirExpr::Binary { op, left, right } => {
            binary_kind(*op, proven_kind(left, declared)?, proven_kind(right, declared)?)
        }
        _ => None,
    }
}

fn call_kind(
    func: &str,
    args: &[HirExpr],
    call_expr: &HirExpr,
    declared: DeclaredType<'_>,
) -> Option<SpecValueKind> {
    match func {
        "len" | "int" => Some(SpecValueKind::Int),
        "float" => Some(SpecValueKind::Float),
        "str" => Some(SpecValueKind::Str),
        "abs" if args.len() == 1 => {
            proven_kind(&args[0], declared).filter(|k| *k != SpecValueKind::Str)
        }
        _ => kind_of_type(&declared(call_expr)?),
    }
}

fn kind_of_type(ty: &Type) -> Option<SpecValueKind> {
    match ty {
        Type::String => Some(SpecValueKind::Str),
        Type::Int => Some(SpecValueKind::Int),
        Type::Float => Some(SpecValueKind::Float),
        _ => None,
    }
}

fn binary_kind(op: BinOp, left: SpecValueKind, right: SpecValueKind) -> Option<SpecValueKind> {
    use SpecValueKind::{Float, Int, Str};
    let arithmetic = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul);
    match (left, right) {
        (Str, Str) => (op == BinOp::Add).then_some(Str),
        (Str, _) | (_, Str) => None,
        _ if op == BinOp::Div => Some(Float),
        _ if !arithmetic && !matches!(op, BinOp::FloorDiv | BinOp::Mod) => None,
        (Int, Int) => Some(Int),
        _ => Some(Float),
    }
}

/// Rust prints `NaN` and ignores `+` on it, and never uppercases `inf`; Python
/// prints `nan`/`+nan`, and `NAN`/`INF` for `F`. Finite values use Rust's own
/// formatting, which matches Python for `f`/`F`.
fn python_float(arg: syn::Expr, upper: bool) -> syn::Expr {
    let (nan, inf) = if upper { ("NAN", "INF") } else { ("nan", "inf") };
    parse_quote! {
        {
            struct PyFloat(f64);
            impl std::fmt::Display for PyFloat {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    if self.0.is_finite() {
                        std::fmt::Display::fmt(&self.0, f)
                    } else {
                        let text = if self.0.is_nan() { #nan } else { #inf };
                        f.pad_integral(self.0.is_nan() || self.0 > 0.0, "", text)
                    }
                }
            }
            PyFloat(#arg)
        }
    }
}

/// Rust prints negative integers in two's complement for `x`/`X`/`b`/`o`; Python
/// prints sign and magnitude. `pad_integral` applies sign, prefix, width and fill.
/// Lossless across all signed/unsigned Rust integer primitives (no runtime panic).
fn signed_radix(arg: syn::Expr, radix: syn::Ident, digits: &str, prefix: &str) -> syn::Expr {
    parse_quote! {
        {
            struct PyRadix(bool, u128);
            impl std::fmt::#radix for PyRadix {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    let digits = format!(#digits, self.1);
                    f.pad_integral(self.0, #prefix, &digits)
                }
            }
            trait IntoPyRadix {
                fn into_py_radix(self) -> PyRadix;
            }
            macro_rules! impl_py_radix_signed {
                ($($t:ty),*) => {
                    $(impl IntoPyRadix for $t {
                        fn into_py_radix(self) -> PyRadix {
                            PyRadix(self >= 0, self.unsigned_abs() as u128)
                        }
                    })*
                };
            }
            macro_rules! impl_py_radix_unsigned {
                ($($t:ty),*) => {
                    $(impl IntoPyRadix for $t {
                        fn into_py_radix(self) -> PyRadix {
                            PyRadix(true, self as u128)
                        }
                    })*
                };
            }
            impl_py_radix_signed!(i8, i16, i32, i64, i128, isize);
            impl_py_radix_unsigned!(u8, u16, u32, u64, u128, usize);
            IntoPyRadix::into_py_radix((#arg).clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::ExceptHandler;

    fn assign(name: &str, value: HirExpr, type_annotation: Option<Type>) -> HirStmt {
        HirStmt::Assign { target: AssignTarget::Symbol(name.to_string()), value, type_annotation }
    }

    #[test]
    fn record_local_type_tracks_annotations_proven_values_and_invalidates_unknown() {
        let mut locals = HashMap::from([("keep".to_string(), Type::Int)]);
        let no_declared = |_: &HirExpr| None;

        // Concrete annotation takes precedence.
        record_local_type(
            &assign("a", HirExpr::Var("x".into()), Some(Type::Float)),
            &mut locals,
            &no_declared,
        );
        assert_eq!(locals.get("a"), Some(&Type::Float));

        // Unknown annotation falls back to proven_type.
        record_local_type(
            &assign("b", HirExpr::Literal(Literal::Int(7)), Some(Type::Unknown)),
            &mut locals,
            &no_declared,
        );
        assert_eq!(locals.get("b"), Some(&Type::Int));

        // Reading another local and falling back to an external attribute resolver.
        let with_attr = |e: &HirExpr| match e {
            HirExpr::Attribute { attr, .. } if attr == "rate" => Some(Type::Float),
            _ => None,
        };
        record_local_type(
            &assign("copy_b", HirExpr::Var("b".into()), None),
            &mut locals,
            &with_attr,
        );
        assert_eq!(locals.get("copy_b"), Some(&Type::Int));
        record_local_type(
            &assign("s", HirExpr::Literal(Literal::String("ok".into())), None),
            &mut locals,
            &with_attr,
        );
        assert_eq!(locals.get("s"), Some(&Type::String));
        record_local_type(
            &assign(
                "r",
                HirExpr::Attribute {
                    value: Box::new(HirExpr::Var("self".into())),
                    attr: "rate".into(),
                },
                None,
            ),
            &mut locals,
            &with_attr,
        );
        assert_eq!(locals.get("r"), Some(&Type::Float));

        // Rebinding to an unprovable attribute removes the previous entry and exercises fallback None.
        record_local_type(
            &assign(
                "a",
                HirExpr::Attribute {
                    value: Box::new(HirExpr::Var("self".into())),
                    attr: "other".into(),
                },
                None,
            ),
            &mut locals,
            &with_attr,
        );
        record_local_type(
            &assign(
                "s_cat",
                HirExpr::Binary {
                    op: BinOp::Add,
                    left: Box::new(HirExpr::Literal(Literal::String("a".into()))),
                    right: Box::new(HirExpr::Literal(Literal::String("b".into()))),
                },
                None,
            ),
            &mut locals,
            &with_attr,
        );
        assert_eq!(locals.get("s_cat"), Some(&Type::String));
        record_local_type(
            &assign(
                "s_mix",
                HirExpr::Binary {
                    op: BinOp::Add,
                    left: Box::new(HirExpr::Literal(Literal::String("a".into()))),
                    right: Box::new(HirExpr::Literal(Literal::Int(1))),
                },
                None,
            ),
            &mut locals,
            &with_attr,
        );
        assert!(!locals.contains_key("s_mix"));
        assert!(!locals.contains_key("a"));
        assert_eq!(locals.get("keep"), Some(&Type::Int));
    }

    #[test]
    fn invalidate_bound_names_covers_every_hir_stmt_variant() {
        // `arr` and `self` are the bases of the Index/Attribute targets below:
        // writing `arr[1] = ..` or `self.f = ..` rebinds no local, so both must survive.
        let mut locals: HashMap<String, Type> = [
            "arr",
            "self",
            "t1",
            "t2",
            "if_t",
            "if_e",
            "w",
            "fi",
            "fb",
            "wt",
            "wb",
            "tb",
            "eh",
            "eb",
            "to",
            "tf",
            "blk",
            "fn_def",
            "untouched",
        ]
        .into_iter()
        .map(|k| (k.to_string(), Type::Int))
        .collect();
        let no_declared = |_: &HirExpr| None;
        let lit = HirExpr::Literal(Literal::Int(1));

        let stmts = vec![
            HirStmt::Assign {
                target: AssignTarget::Tuple(vec![
                    AssignTarget::Symbol("t1".into()),
                    AssignTarget::Symbol("t2".into()),
                    AssignTarget::Index {
                        base: Box::new(HirExpr::Var("arr".into())),
                        index: Box::new(lit.clone()),
                    },
                    AssignTarget::Attribute {
                        value: Box::new(HirExpr::Var("self".into())),
                        attr: "f".into(),
                    },
                ]),
                value: lit.clone(),
                type_annotation: None,
            },
            HirStmt::If {
                condition: lit.clone(),
                then_body: vec![assign("if_t", lit.clone(), None)],
                else_body: Some(vec![assign("if_e", lit.clone(), None)]),
            },
            HirStmt::While { condition: lit.clone(), body: vec![assign("w", lit.clone(), None)] },
            HirStmt::For {
                target: AssignTarget::Symbol("fi".into()),
                iter: lit.clone(),
                body: vec![assign("fb", lit.clone(), None)],
            },
            HirStmt::With {
                context: lit.clone(),
                target: Some("wt".into()),
                body: vec![assign("wb", lit.clone(), None)],
                is_async: false,
            },
            HirStmt::Try {
                body: vec![assign("tb", lit.clone(), None)],
                handlers: vec![ExceptHandler {
                    exception_type: None,
                    name: Some("eh".into()),
                    body: vec![assign("eb", lit.clone(), None)],
                }],
                orelse: Some(vec![assign("to", lit.clone(), None)]),
                finalbody: Some(vec![assign("tf", lit.clone(), None)]),
            },
            HirStmt::Block(vec![assign("blk", lit.clone(), None)]),
            HirStmt::FunctionDef {
                name: "fn_def".into(),
                params: Box::new(smallvec::SmallVec::new()),
                ret_type: Type::None,
                body: vec![],
                docstring: None,
            },
            // Statements that bind no name must leave every entry in place.
            HirStmt::Return(Some(lit.clone())),
            HirStmt::Expr(lit.clone()),
            HirStmt::Raise { exception: Some(lit.clone()), cause: None },
            HirStmt::Break { label: None },
            HirStmt::Continue { label: None },
            HirStmt::Assert { test: lit.clone(), msg: None },
            HirStmt::Pass,
        ];

        for stmt in &stmts {
            record_local_type(stmt, &mut locals, &no_declared);
        }
        let mut left: Vec<&str> = locals.keys().map(String::as_str).collect();
        left.sort_unstable();
        assert_eq!(left, ["arr", "self", "untouched"]);
        assert!(locals.values().all(|t| *t == Type::Int));
    }
}
