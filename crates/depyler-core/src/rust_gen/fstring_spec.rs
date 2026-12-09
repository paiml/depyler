//! The one place an f-string format spec becomes Rust, for both codegen paths.
//!
//! Allowlist: a spec is emitted only when the value is provably `str`, `int` or
//! `float`. Everything else is a transpile error.
//!
//! Contract: `.pmat-tickets/GH-286-fstring-format-spec.yaml`

use crate::hir::fstring_format::{translate_for_kind, translate_python_format_spec, SpecValueKind};
use crate::hir::{BinOp, HirExpr, Literal, Type, UnaryOp};
use anyhow::{bail, Result};
use syn::parse_quote;

/// Declared type of a name or attribute, supplied by the calling codegen path.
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
    let placeholder = translate_for_kind(spec, kind)?;
    let arg = match spec.chars().last() {
        Some('x') => signed_radix(arg, parse_quote!(LowerHex), "{:x}", "0x"),
        Some('X') => signed_radix(arg, parse_quote!(UpperHex), "{:X}", "0X"),
        Some('b') => signed_radix(arg, parse_quote!(Binary), "{:b}", "0b"),
        Some('o') => signed_radix(arg, parse_quote!(Octal), "{:o}", "0o"),
        // Rust ignores precision on integers, so `f` must see a float
        Some(ty @ ('f' | 'F')) if kind == SpecValueKind::Int => {
            python_float(parse_quote! { ((#arg).clone() as f64) }, ty == 'F')
        }
        Some(ty @ ('f' | 'F')) => python_float(parse_quote! { (#arg).clone() }, ty == 'F'),
        _ => arg,
    };
    Ok((placeholder, arg))
}

fn proven_kind(value: &HirExpr, declared: DeclaredType<'_>) -> Option<SpecValueKind> {
    match value {
        HirExpr::Literal(Literal::String(_)) => Some(SpecValueKind::Str),
        HirExpr::Literal(Literal::Int(_)) => Some(SpecValueKind::Int),
        HirExpr::Literal(Literal::Float(_)) => Some(SpecValueKind::Float),
        HirExpr::Var(_) | HirExpr::Attribute { .. } => kind_of_type(&declared(value)?),
        HirExpr::Call { func, .. } if func == "len" => Some(SpecValueKind::Int),
        HirExpr::Unary { op: UnaryOp::Neg | UnaryOp::Pos, operand } => {
            proven_kind(operand, declared).filter(|k| *k != SpecValueKind::Str)
        }
        HirExpr::Binary { op, left, right } => {
            binary_kind(*op, proven_kind(left, declared)?, proven_kind(right, declared)?)
        }
        _ => None,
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
fn signed_radix(arg: syn::Expr, radix: syn::Ident, digits: &str, prefix: &str) -> syn::Expr {
    parse_quote! {
        {
            struct PyRadix(i128);
            impl std::fmt::#radix for PyRadix {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    let digits = format!(#digits, self.0.unsigned_abs());
                    f.pad_integral(self.0 >= 0, #prefix, &digits)
                }
            }
            // qualified path: `TryFrom` is not in the pre-2021 prelude
            PyRadix(<i128 as std::convert::TryFrom<_>>::try_from((#arg).clone()).expect("integer out of range"))
        }
    }
}
