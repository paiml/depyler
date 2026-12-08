//! Pairs a translated f-string placeholder with the argument it needs to match Python.
//!
//! Contract: `.pmat-tickets/GH-286-fstring-format-spec.yaml`

use crate::hir::fstring_format::translate_python_format_spec;
use anyhow::Result;
use syn::parse_quote;

/// Translate `spec` and adapt `arg` so the emitted Rust prints what Python prints.
pub(crate) fn apply_format_spec(spec: &str, arg: syn::Expr) -> Result<(String, syn::Expr)> {
    let placeholder = translate_python_format_spec(spec)?;
    let arg = match spec.chars().last() {
        Some('x') => signed_radix(arg, parse_quote!(LowerHex), "{:x}", "0x"),
        Some('X') => signed_radix(arg, parse_quote!(UpperHex), "{:X}", "0X"),
        Some('b') => signed_radix(arg, parse_quote!(Binary), "{:b}", "0b"),
        Some('o') => signed_radix(arg, parse_quote!(Octal), "{:o}", "0o"),
        _ => arg,
    };
    Ok((placeholder, arg))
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
