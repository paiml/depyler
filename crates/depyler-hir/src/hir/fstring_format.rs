//! Python PEP 3101 f-string format specification translation to Rust `std::fmt`.
//!
//! Contract: `.pmat-tickets/GH-286-fstring-format-spec.yaml`

use crate::hir::{HirExpr, Literal};
use anyhow::{bail, Result};

/// Internal HIR sentinel function name carrying a Python format specifier on an
/// f-string expression without altering `FStringPart` across existing analysis passes.
pub const FSTRING_FORMAT_SENTINEL: &str = "__depyler_fstring_format";

/// Marker stored when a Python f-string `format_spec` contains dynamic nested
/// expressions (e.g. `f"{x:.{w}f}"`), so codegen rejects it explicitly rather
/// than AST body conversion silently dropping the statement.
pub const DYNAMIC_SPEC_MARKER: &str = "{dynamic}";

/// Marker stored when a `!r`/`!s`/`!a` conversion accompanies a format spec.
pub const CONVERSION_SPEC_MARKER: &str = "{conversion}";

/// The only Python value types a format spec is translated for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecValueKind {
    Str,
    Int,
    Float,
}

/// Integer radix formatting kind for Python sign-and-magnitude wrappers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadixKind {
    LowerHex,
    UpperHex,
    Binary,
    Octal,
}

/// Argument adapter paired with a translated placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecAdapter {
    Direct,
    SignedRadix(RadixKind),
    IntAsPythonFloat { upper: bool },
    PythonFloat { upper: bool },
}

/// Translate `spec` for a value of `kind`, allowing only combinations whose
/// Rust output equals Python's, and return the paired argument adapter.
pub fn translate_for_kind_with_adapter(
    spec: &str,
    kind: SpecValueKind,
) -> Result<(String, SpecAdapter)> {
    let placeholder = translate_python_format_spec(spec)?;
    if spec.is_empty() {
        return Ok((placeholder, SpecAdapter::Direct));
    }
    let parsed = parse_python_format_spec(spec)?;
    if !kind_allows(&parsed, kind) {
        bail!("Unsupported f-string format spec '{spec}' for a {kind:?} value: Rust std::fmt would not print what Python prints");
    }
    let adapter = adapter_for_spec(&parsed, kind);
    Ok((placeholder, adapter))
}

fn adapter_for_spec(parsed: &ParsedFormatSpec, kind: SpecValueKind) -> SpecAdapter {
    match (kind, parsed.raw_ty) {
        (SpecValueKind::Int, Some('x')) => SpecAdapter::SignedRadix(RadixKind::LowerHex),
        (SpecValueKind::Int, Some('X')) => SpecAdapter::SignedRadix(RadixKind::UpperHex),
        (SpecValueKind::Int, Some('b')) => SpecAdapter::SignedRadix(RadixKind::Binary),
        (SpecValueKind::Int, Some('o')) => SpecAdapter::SignedRadix(RadixKind::Octal),
        (SpecValueKind::Int, Some(ty @ ('f' | 'F'))) => {
            SpecAdapter::IntAsPythonFloat { upper: ty == 'F' }
        }
        (SpecValueKind::Float, Some(ty @ ('f' | 'F'))) => {
            SpecAdapter::PythonFloat { upper: ty == 'F' }
        }
        _ => SpecAdapter::Direct,
    }
}

/// Translate `spec` for a value of `kind`, allowing only combinations whose
/// Rust output equals Python's.
///
/// ```
/// use depyler_hir::hir::fstring_format::{translate_for_kind, SpecValueKind};
///
/// assert_eq!(translate_for_kind(".2f", SpecValueKind::Int).unwrap(), "{:.2}");
/// assert!(translate_for_kind(">8", SpecValueKind::Float).is_err());
/// ```
pub fn translate_for_kind(spec: &str, kind: SpecValueKind) -> Result<String> {
    translate_for_kind_with_adapter(spec, kind).map(|(placeholder, _)| placeholder)
}

fn kind_allows(parsed: &ParsedFormatSpec, kind: SpecValueKind) -> bool {
    let fixed_point = matches!(parsed.raw_ty, Some('f' | 'F'));
    match kind {
        SpecValueKind::Str => {
            matches!(parsed.raw_ty, None | Some('s'))
                && !parsed.has_sign
                && !parsed.alternate
                && !parsed.zero_pad
                && parsed.align != Some('=')
        }
        SpecValueKind::Int if fixed_point => !parsed.alternate,
        SpecValueKind::Int => matches!(parsed.raw_ty, None | Some('d' | 'x' | 'X' | 'b' | 'o')),
        SpecValueKind::Float => fixed_point && !parsed.alternate,
    }
}

/// Wrap an f-string expression with its raw Python format specification.
pub fn wrap_fstring_format_spec(expr: HirExpr, format_spec: String) -> HirExpr {
    HirExpr::Call {
        func: FSTRING_FORMAT_SENTINEL.to_string(),
        args: vec![expr, HirExpr::Literal(Literal::String(format_spec))],
        kwargs: Vec::new(),
    }
}

/// Extract `(inner_expr, Some(format_spec))` if wrapped, otherwise `(expr, None)`.
pub fn unwrap_fstring_format_spec(expr: &HirExpr) -> (&HirExpr, Option<&str>) {
    let HirExpr::Call { func, args, .. } = expr else {
        return (expr, None);
    };
    if func != FSTRING_FORMAT_SENTINEL || args.len() != 2 {
        return (expr, None);
    }
    match &args[1] {
        HirExpr::Literal(Literal::String(spec)) => (&args[0], Some(spec.as_str())),
        _ => (expr, None),
    }
}

#[derive(Debug, Default)]
struct ParsedFormatSpec {
    fill: Option<char>,
    align: Option<char>,
    sign: Option<char>,
    alternate: bool,
    zero_pad: bool,
    width: String,
    precision: Option<String>,
    ty: Option<char>,
    /// Type character as written, including ones Rust needs no marker for
    raw_ty: Option<char>,
    has_sign: bool,
}

/// Translate a Python PEP 3101 format specification into a Rust `std::fmt` placeholder.
///
/// # Examples
///
/// ```
/// use depyler_hir::hir::fstring_format::translate_python_format_spec;
///
/// assert_eq!(translate_python_format_spec(".3f").unwrap(), "{:.3}");
/// assert_eq!(translate_python_format_spec("05d").unwrap(), "{:05}");
/// assert_eq!(translate_python_format_spec("#010x").unwrap(), "{:#010x}");
/// ```
pub fn translate_python_format_spec(spec: &str) -> Result<String> {
    if spec.is_empty() {
        return Ok("{}".to_string());
    }
    if spec == DYNAMIC_SPEC_MARKER {
        bail!("Unsupported dynamic f-string format specification (nested expressions in format_spec are not supported)");
    }
    if spec == CONVERSION_SPEC_MARKER {
        bail!("Unsupported f-string conversion (!r/!s/!a) combined with a format spec");
    }
    let parsed = parse_python_format_spec(spec)?;
    Ok(render_rust_placeholder(&parsed))
}

fn parse_python_format_spec(spec: &str) -> Result<ParsedFormatSpec> {
    let chars: Vec<char> = spec.chars().collect();
    let mut pos = 0;
    let mut out = ParsedFormatSpec::default();

    let (fill, align) = parse_fill_and_align(&chars, &mut pos, spec)?;
    out.fill = fill;
    out.align = align;
    out.has_sign = matches!(chars.get(pos), Some('+' | '-'));
    out.sign = parse_sign(&chars, &mut pos, spec)?;
    parse_flags(&chars, &mut pos, spec, &mut out)?;
    out.width = parse_digits(&chars, &mut pos);
    reject_grouping(&chars, pos, spec)?;
    out.precision = parse_precision(&chars, &mut pos, spec)?;
    out.raw_ty = chars.get(pos).copied();
    out.ty = parse_type(&chars, pos, spec, &mut out.precision)?;
    Ok(out)
}

fn is_align_char(ch: char) -> bool {
    matches!(ch, '<' | '>' | '^' | '=')
}

fn parse_fill_and_align(
    chars: &[char],
    pos: &mut usize,
    spec: &str,
) -> Result<(Option<char>, Option<char>)> {
    let (fill, align) = if *pos + 1 < chars.len() && is_align_char(chars[*pos + 1]) {
        let pair = (Some(chars[*pos]), Some(chars[*pos + 1]));
        *pos += 2;
        pair
    } else if *pos < chars.len() && is_align_char(chars[*pos]) {
        let pair = (None, Some(chars[*pos]));
        *pos += 1;
        pair
    } else {
        return Ok((None, None));
    };

    if matches!(fill, Some('{' | '}')) {
        bail!("Unsupported f-string format spec '{spec}': brace fill characters are not valid in Rust std::fmt");
    }
    if align == Some('=') && fill != Some('0') {
        bail!("Unsupported f-string format spec '{spec}': '=' alignment is not supported in Rust std::fmt");
    }
    Ok((fill, align))
}

fn parse_sign(chars: &[char], pos: &mut usize, spec: &str) -> Result<Option<char>> {
    match chars.get(*pos) {
        Some('+') => {
            *pos += 1;
            Ok(Some('+'))
        }
        Some('-') => {
            *pos += 1;
            Ok(None)
        }
        Some(' ') => {
            bail!("Unsupported f-string format spec '{spec}': space sign flag ' ' is not supported in Rust std::fmt")
        }
        _ => Ok(None),
    }
}

fn parse_flags(
    chars: &[char],
    pos: &mut usize,
    spec: &str,
    out: &mut ParsedFormatSpec,
) -> Result<()> {
    if chars.get(*pos) == Some(&'z') {
        bail!("Unsupported f-string format spec '{spec}': 'z' negative-zero coercion is not supported in Rust std::fmt");
    }
    if chars.get(*pos) == Some(&'#') {
        out.alternate = true;
        *pos += 1;
    }
    if chars.get(*pos) == Some(&'0') {
        if matches!(out.align, Some('<' | '>' | '^')) {
            bail!("Unsupported f-string format spec '{spec}': the '0' flag with an explicit alignment is not supported in Rust std::fmt");
        }
        out.zero_pad = true;
        *pos += 1;
    }
    Ok(())
}

fn parse_digits(chars: &[char], pos: &mut usize) -> String {
    let start = *pos;
    while *pos < chars.len() && chars[*pos].is_ascii_digit() {
        *pos += 1;
    }
    chars[start..*pos].iter().collect()
}

fn reject_grouping(chars: &[char], pos: usize, spec: &str) -> Result<()> {
    if matches!(chars.get(pos), Some(',' | '_')) {
        bail!("Unsupported f-string format spec '{spec}': grouping separators (',' / '_') are not supported in Rust std::fmt");
    }
    Ok(())
}

fn parse_precision(chars: &[char], pos: &mut usize, spec: &str) -> Result<Option<String>> {
    if chars.get(*pos) != Some(&'.') {
        return Ok(None);
    }
    *pos += 1;
    let digits = parse_digits(chars, pos);
    if digits.is_empty() {
        bail!("Invalid f-string format spec '{spec}': missing precision digits after '.'");
    }
    Ok(Some(digits))
}

fn parse_type(
    chars: &[char],
    pos: usize,
    spec: &str,
    precision: &mut Option<String>,
) -> Result<Option<char>> {
    if pos + 1 < chars.len() {
        bail!("Unsupported or invalid f-string format spec '{spec}'");
    }
    let ty = chars.get(pos).copied();
    if precision.is_some() && !matches!(ty, Some('f' | 'F' | 's' | 'e' | 'E')) {
        bail!("Unsupported f-string format spec '{spec}': precision needs an explicit type (write '.3f' for decimals or '.3s' to truncate a string); Python's untyped precision means significant digits, Rust's means decimals");
    }
    match ty {
        None | Some('d' | 's') => Ok(None),
        Some('f' | 'F') => {
            if precision.is_none() {
                *precision = Some("6".to_string());
            }
            Ok(None)
        }
        Some(ch @ ('x' | 'X' | 'b' | 'o')) => Ok(Some(ch)),
        Some('e' | 'E') => bail!("Unsupported f-string format spec '{spec}': exponent notation differs (Python prints 5.00e+00, Rust prints 5.00e0)"),
        Some(ch) => bail!("Unsupported f-string format type '{ch}' in spec '{spec}'"),
    }
}

fn render_align_prefix(parsed: &ParsedFormatSpec, body: &mut String) -> bool {
    let zero_after_sign = parsed.align == Some('=') && parsed.fill == Some('0');
    if zero_after_sign {
        return true;
    }
    let Some(align) = parsed.align else {
        return false;
    };
    if let Some(fill) = parsed.fill.filter(|&c| c != ' ') {
        body.push(fill);
    }
    body.push(align);
    false
}

fn render_rust_placeholder(parsed: &ParsedFormatSpec) -> String {
    let mut body = String::new();
    let zero_after_sign = render_align_prefix(parsed, &mut body);

    if let Some(sign) = parsed.sign {
        body.push(sign);
    }
    if parsed.alternate {
        body.push('#');
    }
    if (parsed.zero_pad || zero_after_sign) && !parsed.width.is_empty() {
        body.push('0');
    }
    body.push_str(&parsed.width);
    if let Some(prec) = &parsed.precision {
        body.push('.');
        body.push_str(prec);
    }
    if let Some(ty) = parsed.ty {
        body.push(ty);
    }

    if body.is_empty() {
        "{}".to_string()
    } else {
        format!("{{:{body}}}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_translate_float_and_int_specs() {
        assert_eq!(translate_python_format_spec("").unwrap(), "{}");
        assert_eq!(translate_python_format_spec("d").unwrap(), "{}");
        assert_eq!(translate_python_format_spec(".3f").unwrap(), "{:.3}");
        assert_eq!(translate_python_format_spec("8.2f").unwrap(), "{:8.2}");
        assert_eq!(translate_python_format_spec("f").unwrap(), "{:.6}");
        assert_eq!(translate_python_format_spec("05d").unwrap(), "{:05}");
        assert_eq!(translate_python_format_spec("x").unwrap(), "{:x}");
        assert_eq!(translate_python_format_spec("X").unwrap(), "{:X}");
        assert_eq!(translate_python_format_spec("b").unwrap(), "{:b}");
        assert_eq!(translate_python_format_spec("o").unwrap(), "{:o}");
        assert_eq!(translate_python_format_spec("#010x").unwrap(), "{:#010x}");
    }

    #[test]
    fn test_translate_alignment_fill_and_sign() {
        assert_eq!(translate_python_format_spec(">10").unwrap(), "{:>10}");
        assert_eq!(translate_python_format_spec("<10").unwrap(), "{:<10}");
        assert_eq!(translate_python_format_spec("^10").unwrap(), "{:^10}");
        assert_eq!(translate_python_format_spec(" >10").unwrap(), "{:>10}");
        assert_eq!(translate_python_format_spec("*>10").unwrap(), "{:*>10}");
        assert_eq!(translate_python_format_spec("->10").unwrap(), "{:->10}");
        assert_eq!(translate_python_format_spec("0<8").unwrap(), "{:0<8}");
        assert_eq!(translate_python_format_spec("+d").unwrap(), "{:+}");
        assert_eq!(translate_python_format_spec("-d").unwrap(), "{}");
        assert_eq!(translate_python_format_spec("+.2f").unwrap(), "{:+.2}");
        assert_eq!(translate_python_format_spec("0=+8d").unwrap(), "{:+08}");
        assert_eq!(translate_python_format_spec(".5s").unwrap(), "{:.5}");
    }

    #[test]
    fn test_reject_unsupported_specs() {
        for bad in [
            ",", "_d", ",.2f", ".1%", " d", "z.2f", "*=8d", "=8d", "g", "c", "{>5", ".", ".3",
            ">9.3", ".2e", "E", ".2x", ".1d", "<05", "*>05d",
        ] {
            assert!(
                translate_python_format_spec(bad).is_err(),
                "expected error for unsupported spec '{bad}'"
            );
        }
    }

    #[test]
    fn test_wrap_and_unwrap_roundtrip() {
        let var = HirExpr::Var("rate".to_string());
        let wrapped = wrap_fstring_format_spec(var.clone(), ".3f".to_string());
        let (inner, spec) = unwrap_fstring_format_spec(&wrapped);
        assert_eq!(inner, &var);
        assert_eq!(spec, Some(".3f"));

        let (plain_inner, plain_spec) = unwrap_fstring_format_spec(&var);
        assert_eq!(plain_inner, &var);
        assert_eq!(plain_spec, None);
    }
}
