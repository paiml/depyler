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

/// Infer a provable `str`, `int`, or `float` HIR `Type` for local bindings in direct rules.
pub(crate) fn proven_type(value: &HirExpr, declared: DeclaredType<'_>) -> Option<Type> {
    match proven_kind(value, declared)? {
        SpecValueKind::Str => Some(Type::String),
        SpecValueKind::Int => Some(Type::Int),
        SpecValueKind::Float => Some(Type::Float),
    }
}

/// Result of querying a local-type table for a variable name.
pub(crate) enum LocalLookup {
    /// Variable has a provable `str`/`int`/`float` type in the local frame.
    Proven(Type),
    /// Variable was bound/invalidated locally and must NOT fall back to module constants.
    Shadowed,
    /// Variable is not bound in the local frame (caller may fall back to module constants).
    Unbound,
}

/// Abstract local-type table shared between direct-rules (`HashMap<String, Type>`)
/// and free-function codegen (`HashMap<String, Option<Type>>`, where `None` is a
/// tombstone preventing invalidated/shadowed locals from falling through to
/// `module_constant_types`).
pub(crate) trait FstringTypeMap {
    fn lookup_local(&self, name: &str) -> LocalLookup;
    fn set_proven(&mut self, name: String, ty: Type);
    fn invalidate_name(&mut self, name: &str);
}

impl FstringTypeMap for HashMap<String, Type> {
    fn lookup_local(&self, name: &str) -> LocalLookup {
        match self.get(name) {
            Some(ty) => LocalLookup::Proven(ty.clone()),
            None => LocalLookup::Unbound,
        }
    }

    fn set_proven(&mut self, name: String, ty: Type) {
        self.insert(name, ty);
    }

    fn invalidate_name(&mut self, name: &str) {
        self.remove(name);
    }
}

impl FstringTypeMap for HashMap<String, Option<Type>> {
    fn lookup_local(&self, name: &str) -> LocalLookup {
        match self.get(name) {
            Some(Some(ty)) => LocalLookup::Proven(ty.clone()),
            Some(None) => LocalLookup::Shadowed,
            None => LocalLookup::Unbound,
        }
    }

    fn set_proven(&mut self, name: String, ty: Type) {
        self.insert(name, Some(ty));
    }

    fn invalidate_name(&mut self, name: &str) {
        self.insert(name.to_string(), None);
    }
}

/// Extract identifier names from a comprehension target string (handles both
/// simple targets like `"x"` and tuple targets like `"(k, v)"`).
pub(crate) fn extract_target_ident_names(target: &str) -> Vec<String> {
    target
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty() && *s != "_")
        .map(str::to_string)
        .collect()
}

/// Update `local_types` after executing `stmt`: records proven `str`/`int`/`float`
/// assignments (or invalidates overwritten/unproven targets) and invalidates any
/// names bound inside control-flow statements.
pub(crate) fn record_local_type<M: FstringTypeMap>(
    stmt: &HirStmt,
    local_types: &mut M,
    fallback_lookup: DeclaredType<'_>,
) {
    let HirStmt::Assign { target: AssignTarget::Symbol(name), type_annotation, value } = stmt
    else {
        invalidate_bound_names_in_stmt(stmt, local_types);
        return;
    };
    let declared = |e: &HirExpr| match e {
        HirExpr::Var(v) => match local_types.lookup_local(v) {
            LocalLookup::Proven(ty) => Some(ty),
            LocalLookup::Shadowed => None,
            LocalLookup::Unbound => fallback_lookup(e),
        },
        _ => fallback_lookup(e),
    };
    let inferred = type_annotation
        .as_ref()
        .filter(|t| !matches!(t, Type::Unknown))
        .cloned()
        .or_else(|| proven_type(value, &declared));
    if let Some(ty) = inferred {
        local_types.set_proven(name.clone(), ty);
    } else {
        local_types.invalidate_name(name);
    }
}

/// Invalidate all variable names bound by `target` in `local_types`.
pub(crate) fn invalidate_target_names<M: FstringTypeMap>(
    target: &AssignTarget,
    local_types: &mut M,
) {
    match target {
        AssignTarget::Symbol(name) => {
            local_types.invalidate_name(name);
        }
        AssignTarget::Tuple(items) => {
            for item in items {
                invalidate_target_names(item, local_types);
            }
        }
        AssignTarget::Index { .. } | AssignTarget::Attribute { .. } => {}
    }
}

/// Invalidate all variable names bound anywhere inside `stmts` in `local_types`.
pub(crate) fn invalidate_bound_names_in_stmts<M: FstringTypeMap>(
    stmts: &[HirStmt],
    local_types: &mut M,
) {
    for stmt in stmts {
        invalidate_bound_names_in_stmt(stmt, local_types);
    }
}

/// Invalidate all variable names bound by `stmt` (recursively across branches,
/// loops, handlers, context managers, and nested defs) in `local_types`.
///
/// Uses exhaustive field patterns on `While` and `For` so adding an `orelse`
/// clause to `HirStmt` in the future is a compile error rather than a silent skip.
pub(crate) fn invalidate_bound_names_in_stmt<M: FstringTypeMap>(
    stmt: &HirStmt,
    local_types: &mut M,
) {
    match stmt {
        HirStmt::Assign { target, value: _, type_annotation: _ } => {
            invalidate_target_names(target, local_types);
        }
        HirStmt::If { condition: _, then_body, else_body } => {
            invalidate_bound_names_in_stmts(then_body, local_types);
            if let Some(else_stmts) = else_body {
                invalidate_bound_names_in_stmts(else_stmts, local_types);
            }
        }
        HirStmt::While { condition: _, body } => {
            invalidate_bound_names_in_stmts(body, local_types);
        }
        HirStmt::For { target, iter: _, body } => {
            invalidate_target_names(target, local_types);
            invalidate_bound_names_in_stmts(body, local_types);
        }
        HirStmt::With { context: _, target, body, is_async: _ } => {
            if let Some(name) = target {
                local_types.invalidate_name(name);
            }
            invalidate_bound_names_in_stmts(body, local_types);
        }
        HirStmt::Try { body, handlers, orelse, finalbody } => {
            invalidate_bound_names_in_stmts(body, local_types);
            for handler in handlers {
                if let Some(name) = &handler.name {
                    local_types.invalidate_name(name);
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
        HirStmt::FunctionDef { name, params: _, ret_type: _, body: _, docstring: _ } => {
            local_types.invalidate_name(name);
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
                        return std::fmt::Display::fmt(&self.0, f);
                    }
                    let text = if self.0.is_nan() { #nan } else { #inf };
                    f.pad_integral(self.0.is_nan() || self.0 > 0.0, "", text)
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
