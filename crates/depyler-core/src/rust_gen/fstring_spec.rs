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
use crate::hir::{BinOp, HirExpr, Literal, Type, UnaryOp};
use anyhow::{bail, Result};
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
