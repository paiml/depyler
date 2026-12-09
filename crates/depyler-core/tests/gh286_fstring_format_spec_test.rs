//! GH-286: Python f-string format specifications must be translated to Rust `std::fmt`
//! rather than silently dropped to bare `{}`.

use depyler_core::ast_bridge::AstBridge;
use depyler_core::rust_gen::generate_rust_file;
use depyler_core::type_mapper::TypeMapper;
use rustpython_parser::{parse, Mode};
use std::process::Command;

fn try_transpile(python_code: &str) -> Result<String, String> {
    let ast = parse(python_code, Mode::Module, "<test>").map_err(|e| e.to_string())?;
    let (module, _) = AstBridge::new()
        .with_source(python_code.to_string())
        .python_to_hir(ast)
        .map_err(|e| e.to_string())?;
    let tm = TypeMapper::default();
    let (result, _) = generate_rust_file(&module, &tm).map_err(|e| e.to_string())?;
    Ok(result)
}

fn transpile(python_code: &str) -> String {
    try_transpile(python_code).expect("transpile should succeed")
}

#[test]
fn test_gh286_float_precision_3f() {
    let code = transpile(
        "def fmt(rate: float) -> str:\n    return f\"{rate:.3f}\"\n\
         def fmt_w(x: float) -> str:\n    return f\"{x:8.2f}\"\n\
         def fmt_default_f(x: float) -> str:\n    return f\"{x:f}\"\n",
    );
    assert!(code.contains("{:.3}"), "expected {{:.3}} in:\n{code}");
    assert!(code.contains("{:8.2}"), "expected {{:8.2}} in:\n{code}");
    assert!(code.contains("{:.6}"), "expected {{:.6}} for bare :f in:\n{code}");
}

#[test]
fn test_gh286_integer_bases() {
    let code =
        transpile("def bases(n: int) -> str:\n    return f\"{n:x} {n:X} {n:b} {n:o} {n:d}\"\n");
    assert!(
        code.contains("{:x} {:X} {:b} {:o} {}"),
        "expected hex/HEX/bin/oct/dec placeholders in:\n{code}"
    );
}

#[test]
fn test_gh286_zero_padding() {
    let code = transpile(
        "def padded(n: int, x: float) -> str:\n    return f\"{n:05d} {n:08x} {x:08.2f}\"\n",
    );
    assert!(code.contains("{:05} {:08x} {:08.2}"), "expected zero-padded placeholders in:\n{code}");
}

#[test]
fn test_gh286_alignment_width_and_fill() {
    let code = transpile(
        "def aligned(s: str) -> str:\n    return f\"{s:>10}|{s:<10}|{s:^10}|{s:*>10}|{s:->10}\"\n",
    );
    assert!(
        code.contains("{:>10}|{:<10}|{:^10}|{:*>10}|{:->10}"),
        "expected aligned/filled placeholders (without -> corruption) in:\n{code}"
    );
}

#[test]
fn test_gh286_sign_and_alternate_form() {
    let code = transpile(
        "def signs(n: int, x: float) -> str:\n    return f\"{n:+d} {x:+.2f} {n:#x} {n:#X} {n:#b} {n:#o} {n:#010x}\"\n",
    );
    assert!(
        code.contains("{:+} {:+.2} {:#x} {:#X} {:#b} {:#o} {:#010x}"),
        "expected sign and alternate-form placeholders in:\n{code}"
    );
}

#[test]
fn test_gh286_string_specs() {
    let code = transpile("def text(s: str) -> str:\n    return f\"{s:.5s} {s:>8s}\"\n");
    assert!(code.contains("{:.5} {:>8}"), "expected string placeholders in:\n{code}");
}

#[test]
fn test_gh286_plain_fstring_unchanged() {
    let code = transpile(
        "def plain(name: str, count: int) -> str:\n    return f\"Hello {name}, count={count}\"\n",
    );
    assert!(
        code.contains("format!(\"Hello {}, count={}\", name, count)"),
        "plain f-string must remain unchanged:\n{code}"
    );
}

#[test]
fn test_gh286_class_method_direct_rules() {
    let code = transpile(
        "class Report:\n    def __init__(self, rate: float):\n        self.rate = rate\n\n    def render(self, n: int) -> str:\n        return f\"{self.rate:.3f} ({n:04d})\"\n",
    );
    assert!(
        code.contains("{:.3} ({:04})"),
        "expected class method f-string format spec in:\n{code}"
    );
}

#[test]
fn test_gh286_unsupported_specs_fail_explicitly() {
    for (label, py) in [
        ("comma grouping", "def f(n: int) -> str:\n    return f\"{n:,}\"\n"),
        ("underscore grouping", "def f(n: int) -> str:\n    return f\"{n:_d}\"\n"),
        ("percentage", "def f(x: float) -> str:\n    return f\"{x:.1%}\"\n"),
        ("space sign", "def f(n: int) -> str:\n    return f\"{n: d}\"\n"),
        ("dynamic width", "def f(x: float, w: int) -> str:\n    return f\"{x:.{w}f}\"\n"),
    ] {
        let res = try_transpile(py);
        assert!(
            res.is_err(),
            "unsupported spec ({label}) must fail explicitly rather than silently dropping, got:\n{}",
            res.unwrap_or_default()
        );
    }
}

#[test]
fn test_gh286_generated_rust_compiles_and_matches_python() {
    let py = r#"
def fmt_all(rate: float, n: int, s: str) -> str:
    return f"{rate:.3f}|{n:05d}|{n:#x}|{n:X}|{n:b}|{n:o}|{s:>6}|{s:->6}|{n:+d}"
"#;
    let rust_code = transpile(py);

    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("gh286_test.rs");
    let bin_path = dir.path().join("gh286_bin");

    let harness = format!(
        "mod generated {{\n{rust_code}\n}}\n\nfn main() {{\n    let out = generated::fmt_all(0.5, 42, \"hi\".into());\n    assert_eq!(out, \"0.500|00042|0x2a|2A|101010|52|    hi|----hi|+42\");\n}}\n"
    );
    std::fs::write(&src_path, &harness).expect("write rs");

    let compile = Command::new("rustc")
        .args(["--edition", "2021", "-D", "warnings"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    assert!(
        compile.status.success(),
        "generated Rust failed to compile:\n{}\n--- code ---\n{}",
        String::from_utf8_lossy(&compile.stderr),
        harness
    );

    let run = Command::new(&bin_path).output().expect("run compiled binary");
    assert!(
        run.status.success(),
        "compiled binary assertion failed:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// Compile `python` and run `main_body` against the generated module.
fn run_generated(python: &str, main_body: &str) {
    let rust_code = transpile(python);
    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("gh286_run.rs");
    let bin_path = dir.path().join("gh286_run_bin");
    let harness = format!("mod generated {{\n{rust_code}\n}}\n\nfn main() {{\n{main_body}\n}}\n");
    std::fs::write(&src_path, &harness).expect("write rs");
    let compile = Command::new("rustc")
        .args(["--edition", "2021", "-D", "warnings"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    assert!(
        compile.status.success(),
        "generated Rust failed to compile:\n{}\n--- code ---\n{harness}",
        String::from_utf8_lossy(&compile.stderr),
    );
    let run = Command::new(&bin_path).output().expect("run compiled binary");
    assert!(
        run.status.success(),
        "output differs from Python:\n{}\n--- code ---\n{harness}",
        String::from_utf8_lossy(&run.stderr),
    );
}

#[test]
fn test_gh286_signed_radix_matches_python() {
    let py = "def radix(n: int) -> str:\n    return f\"{n:x}|{n:#X}|{n:#010x}|{n:08b}|{n:>6o}|{n:+x}\"\n";
    let code = transpile(py);
    assert!(
        !code.contains("integer out of range") && !code.contains(".expect("),
        "signed_radix must be panic-free without runtime .expect():\n{code}"
    );
    run_generated(
        py,
        "    assert_eq!(generated::radix(-42), \"-2a|-0X2A|-0x000002a|-0101010|   -52|-2a\");\n    assert_eq!(generated::radix(42), \"2a|0X2A|0x0000002a|00101010|    52|+2a\");\n    assert_eq!(generated::radix(i32::MIN), \"-80000000|-0X80000000|-0x80000000|-10000000000000000000000000000000|-20000000000|-80000000\");",
    );
}

#[test]
fn test_gh286_class_method_signed_radix() {
    run_generated(
        "class R:\n    def __init__(self, v: int):\n        self.v = v\n\n    def render(self, n: int) -> str:\n        return f\"{n:x}|{n:#X}|{self.v:08b}\"\n",
        "    assert_eq!(generated::R::new(-5).render(-42), \"-2a|-0X2A|-0000101\");\n    assert_eq!(generated::R::new(5).render(42), \"2a|0X2A|00000101\");",
    );
}

#[test]
fn test_gh286_fixed_point_on_int_matches_python() {
    run_generated(
        "def fixed(n: int) -> str:\n    return f\"{n:.2f}\"\n",
        "    assert_eq!(generated::fixed(-5), \"-5.00\");",
    );
}

#[test]
fn test_gh286_specs_rust_cannot_reproduce_are_refused() {
    for (label, py, needle) in [
        ("precision without type", "def f(x: float) -> str:\n    return f\"{x:.3}\"\n", ".3f"),
        (
            "width and precision without type",
            "def f(x: float) -> str:\n    return f\"{x:>9.3}\"\n",
            ".3f",
        ),
        ("exponent", "def f(x: float) -> str:\n    return f\"{x:.2e}\"\n", "exponent"),
        ("upper exponent", "def f(x: float) -> str:\n    return f\"{x:E}\"\n", "exponent"),
        ("hex precision", "def f(n: int) -> str:\n    return f\"{n:.2x}\"\n", "precision"),
        (
            "path spec",
            "from pathlib import Path\n\ndef f(p: Path) -> str:\n    return f\"{p:>20}\"\n",
            "str, int or float",
        ),
    ] {
        match try_transpile(py) {
            Ok(code) => panic!("{label} must be refused, got:\n{code}"),
            Err(e) => assert!(e.contains(needle), "{label}: error lacks '{needle}': {e}"),
        }
    }
}

#[test]
fn test_gh286_computed_numbers_with_fixed_point_match_python() {
    run_generated(
        "def helper() -> float:\n    return 2.5\n\ndef calc(n: int, x: float) -> str:\n    return f\"{n * 2:.2f}|{3:.1f}|{-n:.1f}|{n + x:.2f}|{len('ab'):.1f}|{n / 2:.2f}|{n // 2:.1f}|{n % 3:F}|{n - 7:+05d}|{helper():.2f}|{abs(n):.1f}\"\n",
        "    assert_eq!(generated::calc(5, 0.5), \"10.00|3.0|-5.0|5.50|2.0|2.50|2.0|2.000000|-0002|2.50|5.0\");\n    assert_eq!(generated::calc(-7, 0.5), \"-14.00|3.0|7.0|-6.50|2.0|-3.50|-4.0|2.000000|-0014|2.50|7.0\");",
    );
}

/// Expected strings are Python 3 output of the same f-string for each value.
#[test]
fn test_gh286_non_finite_floats_match_python() {
    run_generated(
        "def g(x: float) -> str:\n    return f\"{x:.2f}|{x:+.2f}|{x:08.2f}|{x:*^9.2f}|{x:F}|{x:+08.2F}\"\n",
        "    assert_eq!(generated::g(f64::NAN), \"nan|+nan|00000nan|***nan***|NAN|+0000NAN\");\n    \
         assert_eq!(generated::g(-f64::NAN), \"nan|+nan|00000nan|***nan***|NAN|+0000NAN\");\n    \
         assert_eq!(generated::g(f64::INFINITY), \"inf|+inf|00000inf|***inf***|INF|+0000INF\");\n    \
         assert_eq!(generated::g(f64::NEG_INFINITY), \"-inf|-inf|-0000inf|**-inf***|-INF|-0000INF\");\n    \
         assert_eq!(generated::g(-3.14159), \"-3.14|-3.14|-0003.14|**-3.14**|-3.141590|-0003.14\");\n    \
         assert_eq!(generated::g(2.5), \"2.50|+2.50|00002.50|**2.50***|2.500000|+0002.50\");",
    );
}

#[test]
fn test_gh286_class_method_fixed_point_on_int_matches_python() {
    run_generated(
        "class R:\n    def __init__(self, v: int):\n        self.v = v\n\n    def render(self, n: int) -> str:\n        return f\"{n:.2f}|{self.v:.1f}|{n * 2:.2f}\"\n",
        "    assert_eq!(generated::R::new(3).render(5), \"5.00|3.0|10.00\");",
    );
}

#[test]
fn test_gh286_class_method_local_variable_matches_python() {
    run_generated(
        "class R:\n    def __init__(self, v: int):\n        self.v = v\n\n    def render(self) -> str:\n        total = 1.5\n        scaled = self.v * 2\n        return f\"{total:.2f}|{scaled:.1f}\"\n",
        "    assert_eq!(generated::R::new(3).render(), \"1.50|6.0\");",
    );
}

#[test]
fn test_gh286_literal_braces_print_and_dce_with_spec() {
    run_generated(
        "def fmt_braces(y: float) -> str:\n    local_rate = y * 2.0\n    return f\"{{x}} {local_rate:.2f}\"\n\nclass B:\n    def __init__(self, v: int):\n        self.v = v\n\n    def show(self) -> str:\n        return f\"{{k}} {self.v:04d}\"\n\ndef emit_print(rate: float) -> None:\n    print(f\"rate={rate:.2f}\")\n",
        "    assert_eq!(generated::fmt_braces(1.57), \"{x} 3.14\");\n    assert_eq!(generated::B::new(7).show(), \"{k} 0007\");\n    generated::emit_print(0.25);",
    );
    let code = transpile("def emit_print(rate: float) -> None:\n    print(f\"rate={rate:.2f}\")\n");
    assert!(
        !code.contains("__depyler_fstring_format"),
        "sentinel must never leak into generated Rust:\n{code}"
    );
}

#[test]
fn test_gh286_literal_only_fstring_with_braces() {
    run_generated(
        "def lit_braces() -> str:\n    return f\"{{x}}\"\n\nclass L:\n    def __init__(self, v: int):\n        self.v = v\n\n    def lit(self) -> str:\n        return f\"{{x}}\"\n",
        "    assert_eq!(generated::lit_braces(), \"{x}\");\n    assert_eq!(generated::L::new(1).lit(), \"{x}\");",
    );
}

#[test]
fn test_gh286_class_method_rebinding_invalidates_local_type() {
    for (label, py) in [
        (
            "if branch rebinding",
            "class R:\n    def render(self, flag: bool) -> str:\n        total = 1.5\n        if flag:\n            total = \"abc\"\n        return f\"{total:.2f}\"\n",
        ),
        (
            "if branch rebinding used inside same branch",
            "class R:\n    def render(self, flag: bool) -> str:\n        total = 1.5\n        if flag:\n            total = \"abc\"\n            return f\"{total:.2f}\"\n        return \"\"\n",
        ),
        (
            "else branch rebinding used inside else branch",
            "class R:\n    def render(self, flag: bool) -> str:\n        total = 1.5\n        if flag:\n            return \"\"\n        else:\n            total = \"abc\"\n            return f\"{total:.2f}\"\n",
        ),
        (
            "try body rebinding used inside try body",
            "class R:\n    def render(self) -> str:\n        total = 1.5\n        try:\n            total = \"abc\"\n            return f\"{total:.2f}\"\n        except Exception:\n            return \"\"\n",
        ),
        (
            "with target rebinding used inside with body",
            "class R:\n    def render(self, ctx) -> str:\n        total = 1.5\n        with ctx as total:\n            return f\"{total:.2f}\"\n",
        ),
        (
            "for target rebinding after loop",
            "from typing import List\n\nclass R:\n    def render(self, names: List[str]) -> str:\n        total = 1.5\n        for total in names:\n            pass\n        return f\"{total:.2f}\"\n",
        ),
        (
            "for target rebinding inside loop",
            "from typing import List\n\nclass R:\n    def render(self, names: List[str]) -> str:\n        total = 1.5\n        for total in names:\n            return f\"{total:.2f}\"\n        return \"\"\n",
        ),
        (
            "while body rebinding",
            "class R:\n    def render(self, flag: bool) -> str:\n        total = 1.5\n        while flag:\n            total = \"abc\"\n            break\n        return f\"{total:.2f}\"\n",
        ),
        (
            "tuple unpack rebinding",
            "class R:\n    def render(self, pair) -> str:\n        total = 1.5\n        total, other = pair\n        return f\"{total:.2f}\"\n",
        ),
    ] {
        match try_transpile(py) {
            Ok(code) => panic!("{label} must be refused, got:\n{code}"),
            Err(e) => assert!(
                e.contains("Unsupported f-string"),
                "{label}: refused for an unrelated reason: {e}"
            ),
        }
    }
}

#[test]
fn test_gh286_free_function_rebinding_invalidates_local_type() {
    for (label, py) in [
        (
            "free-fn sequential rebinding to str",
            "def fmt() -> str:\n    total = 1.5\n    total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn sequential rebinding to unproven",
            "def fmt(x) -> str:\n    total = 1.5\n    total = x\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn if-branch rebinding",
            "def fmt(flag: bool) -> str:\n    total = 1.5\n    if flag:\n        total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn else-branch rebinding",
            "def fmt(flag: bool) -> str:\n    total = 1.5\n    if flag:\n        pass\n    else:\n        total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn while-loop rebinding",
            "def fmt(flag: bool) -> str:\n    total = 1.5\n    while flag:\n        total = \"abc\"\n        break\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn while-loop body uses pre-loop var rebound in same loop",
            "def fmt(flag: bool) -> str:\n    total = 1.5\n    out = \"\"\n    while flag:\n        out = f\"{total:.2f}\"\n        total = \"abc\"\n        break\n    return out\n",
        ),
        (
            "free-fn for-loop target rebinding",
            "def fmt(xs) -> str:\n    total = 1.5\n    for total in xs:\n        pass\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn for-loop body rebinding",
            "def fmt(xs) -> str:\n    total = 1.5\n    for _ in xs:\n        total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn try-body rebinding",
            "def fmt() -> str:\n    total = 1.5\n    try:\n        total = \"abc\"\n    except Exception:\n        pass\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn tuple unpack rebinding",
            "def fmt(pair) -> str:\n    total = 1.5\n    total, other = pair\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn shadowed module constant invalidated by branch",
            "RATE = 1.5\ndef fmt(flag: bool) -> str:\n    RATE = 2.0\n    if flag:\n        RATE = \"abc\"\n    return f\"{RATE:.2f}\"\n",
        ),
        (
            "free-fn with-target rebinding inside body",
            "def fmt(ctx) -> str:\n    total = 1.5\n    with ctx as total:\n        return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn except-handler target rebinding",
            "def fmt() -> str:\n    total = 1.5\n    try:\n        pass\n    except Exception as total:\n        return f\"{total:.2f}\"\n    return \"\"\n",
        ),
        (
            "free-fn self-referential rebinding to str then float spec",
            "def fmt() -> str:\n    total = 1.5\n    total = f\"{total:.2f}\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn nested def reading outer typed local",
            "def outer() -> str:\n    total = 1.5\n    def inner(x: int) -> str:\n        return f\"{total:.2f}\"\n    return inner(1)\n",
        ),
        (
            "free-fn nested def shadowing outer typed local",
            "def outer() -> str:\n    total = 1.5\n    def total() -> int:\n        return 1\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn with-no-target body rebinding",
            "def fmt(ctx) -> str:\n    total = 1.5\n    with ctx:\n        total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn except-handler body rebinding",
            "def fmt() -> str:\n    total = 1.5\n    try:\n        pass\n    except Exception:\n        total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn finally reading var rebound in try body",
            "def fmt() -> str:\n    total = 1.5\n    out = \"\"\n    try:\n        total = \"abc\"\n    finally:\n        out = f\"{total:.2f}\"\n    return out\n",
        ),
        (
            "free-fn try-else orelse rebinding",
            "def fmt() -> str:\n    total = 1.5\n    try:\n        pass\n    except Exception:\n        pass\n    else:\n        total = \"abc\"\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn branch-only shadowing of module constant",
            "RATE = 1.5\ndef fmt(flag: bool) -> str:\n    if flag:\n        RATE = \"abc\"\n    return f\"{RATE:.2f}\"\n",
        ),
        (
            "free-fn lambda parameter shadowing module constant",
            "RATE = 1.5\ndef fmt():\n    return lambda RATE: f\"{RATE:.2f}\"\n",
        ),
        (
            "free-fn list comprehension target shadowing module constant",
            "RATE = 1.5\ndef fmt(xs):\n    return [f\"{RATE:.2f}\" for RATE in xs]\n",
        ),
        (
            "free-fn set comprehension target shadowing module constant",
            "RATE = 1.5\ndef fmt(xs):\n    return {f\"{RATE:.2f}\" for RATE in xs}\n",
        ),
        (
            "free-fn dict comprehension target shadowing module constant",
            "RATE = 1.5\ndef fmt(xs):\n    return {RATE: f\"{RATE:.2f}\" for RATE in xs}\n",
        ),
        (
            "free-fn generator expression target shadowing module constant",
            "RATE = 1.5\ndef fmt(xs):\n    return list(f\"{RATE:.2f}\" for RATE in xs)\n",
        ),
        (
            "free-fn conservative same-type loop accumulation pinned fail-closed",
            "def fmt(xs: list[float]) -> str:\n    total = 0.0\n    for x in xs:\n        total = total + x\n    return f\"{total:.2f}\"\n",
        ),
        (
            "free-fn chained assignment block rebinding to str",
            "def fmt() -> str:\n    a = b = 1.5\n    a = b = \"abc\"\n    return f\"{a:.2f}\"\n",
        ),
    ] {
        match try_transpile(py) {
            Ok(code) => panic!("{label} must be refused, got:\n{code}"),
            Err(e) => assert!(
                e.contains("Unsupported f-string"),
                "{label}: refused for an unrelated reason: {e}"
            ),
        }
    }

    // Positive controls (each transpiled independently so format assertions cannot cross-match):
    // 1. Branch-local rebinding does NOT leak from `then` into `else`, and unshadowed module
    //    constants remain usable.
    let else_isolated = transpile(
        r#"
RATE = 1.5

def fmt_else_isolated(flag: bool) -> str:
    total = RATE
    if flag:
        total = "abc"
        return total
    else:
        return f"{total:.2f}|{RATE:.1f}"
"#,
    );
    assert!(
        else_isolated.contains("{:.2}"),
        "else branch must preserve pre-if float type: {else_isolated}"
    );
    assert!(
        else_isolated.contains("{:.1}"),
        "unshadowed module constant must remain usable: {else_isolated}"
    );

    let method_copies = transpile(
        r#"
class LocalFromParamAndField:
    def __init__(self, rate: float):
        self.rate = rate

    def render(self, x: float) -> str:
        copy_x = x
        copy_r = self.rate
        return f"{copy_x:.2f}|{copy_r:.3f}"
"#,
    );
    assert!(
        method_copies.contains("{:.2}") && method_copies.contains("{:.3}"),
        "method local copies from param and self.field must preserve types: {method_copies}"
    );

    // 2. Self-referential assignment evaluates RHS under pre-assignment float type.
    let self_rebind = transpile(
        r#"
def fmt_self_rebind() -> str:
    total = 1.5
    total = f"{total:.3f}"
    return total
"#,
    );
    assert!(
        self_rebind.contains("{:.3}"),
        "RHS of self-rebind must see pre-assignment float type: {self_rebind}"
    );

    // 3. Variables first bound and formatted entirely inside the same `if`, `for`, or `while`
    //    body continue to work (pre-invalidation does not break body-local fresh bindings).
    let loop_and_branch_locals = transpile(
        r#"
def fmt_body_locals(flag: bool, xs: list[int]) -> str:
    out = ""
    if flag:
        b = 2.5
        out = f"{b:.2f}"
    for _ in xs:
        t = 1.5
        out = f"{t:.3f}"
    while flag:
        w = 3.5
        out = f"{w:.4f}"
        break
    return out
"#,
    );
    assert!(
        loop_and_branch_locals.contains("{:.2}")
            && loop_and_branch_locals.contains("{:.3}")
            && loop_and_branch_locals.contains("{:.4}"),
        "body-local fresh bindings in if/for/while must remain accepted: {loop_and_branch_locals}"
    );

    // 4. Nested def with its own typed param, `with` without target preserving outer locals,
    //    chained assignment (`HirStmt::Block`), and async helper/main functions.
    let nested_and_with = transpile(
        r#"
def outer(ctx) -> str:
    keep = 2.5
    a = b = 3.5
    def inner(n: int) -> str:
        return f"{n:05d}"
    with ctx:
        other = "x"
    return f"{keep:.2f}|{a:.1f}|{b:.1f}"
"#,
    );
    assert!(nested_and_with.contains("{:05}"), "nested fn param spec must work: {nested_and_with}");
    assert!(
        nested_and_with.contains("{:.2}") && nested_and_with.contains("{:.1}"),
        "untouched outer locals and chained assignments must remain proven: {nested_and_with}"
    );

    let async_fns = transpile(
        r#"
async def helper(x: float) -> str:
    return f"{x:.2f}"

async def main() -> str:
    y = 1.5
    return f"{y:.4f}"
"#,
    );
    assert!(async_fns.contains("{:.2}") && async_fns.contains("{:.4}"), "async fns: {async_fns}");
}

#[test]
fn test_gh286_differential_against_python3() {
    let py_funcs = r#"
def fmt_all(rate: float, n: int, s: str) -> str:
    return f"{rate:.3f}|{n:05d}|{n:#x}|{n:X}|{n:b}|{n:o}|{s:>6}|{s:->6}|{n:+d}"

def radix(n: int) -> str:
    return f"{n:x}|{n:#X}|{n:#010x}|{n:08b}|{n:>6o}|{n:+x}"

def helper() -> float:
    return 2.5

def calc(n: int, x: float) -> str:
    return f"{n * 2:.2f}|{3:.1f}|{-n:.1f}|{n + x:.2f}|{len('ab'):.1f}|{n / 2:.2f}|{n // 2:.1f}|{n % 3:F}|{n - 7:+05d}|{helper():.2f}|{abs(n):.1f}"

def non_finite(x: float) -> str:
    return f"{x:.2f}|{x:+.2f}|{x:08.2f}|{x:*^9.2f}|{x:F}|{x:+08.2F}"

def lit_braces() -> str:
    return f"{{x}}"
"#;
    let py_driver = format!(
        "{py_funcs}\n\
         print(fmt_all(0.5, 42, 'hi'))\n\
         print(radix(-42))\n\
         print(radix(42))\n\
         print(calc(5, 0.5))\n\
         print(calc(-7, 0.5))\n\
         print(non_finite(float('nan')))\n\
         print(non_finite(-float('nan')))\n\
         print(non_finite(float('inf')))\n\
         print(non_finite(float('-inf')))\n\
         print(non_finite(-3.14159))\n\
         print(non_finite(2.5))\n\
         print(lit_braces())\n"
    );
    let py_out = Command::new("python3")
        .args(["-I", "-c", &py_driver])
        .output()
        .expect("invoke python3 -I for differential ground truth");
    assert!(
        py_out.status.success(),
        "python3 -I failed:\n{}",
        String::from_utf8_lossy(&py_out.stderr)
    );
    let expected = String::from_utf8(py_out.stdout).expect("utf8 python3 stdout");

    let rust_code = transpile(py_funcs);
    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("gh286_diff.rs");
    let bin_path = dir.path().join("gh286_diff_bin");
    let harness = format!(
        "mod generated {{\n{rust_code}\n}}\n\nfn main() {{\n\
         println!(\"{{}}\", generated::fmt_all(0.5, 42, \"hi\".into()));\n\
         println!(\"{{}}\", generated::radix(-42));\n\
         println!(\"{{}}\", generated::radix(42));\n\
         println!(\"{{}}\", generated::calc(5, 0.5));\n\
         println!(\"{{}}\", generated::calc(-7, 0.5));\n\
         println!(\"{{}}\", generated::non_finite(f64::NAN));\n\
         println!(\"{{}}\", generated::non_finite(-f64::NAN));\n\
         println!(\"{{}}\", generated::non_finite(f64::INFINITY));\n\
         println!(\"{{}}\", generated::non_finite(f64::NEG_INFINITY));\n\
         println!(\"{{}}\", generated::non_finite(-3.14159));\n\
         println!(\"{{}}\", generated::non_finite(2.5));\n\
         println!(\"{{}}\", generated::lit_braces());\n\
         }}\n"
    );
    std::fs::write(&src_path, &harness).expect("write rs");
    let compile = Command::new("rustc")
        .args(["--edition", "2021", "-D", "warnings"])
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    assert!(
        compile.status.success(),
        "generated Rust failed to compile:\n{}\n--- code ---\n{harness}",
        String::from_utf8_lossy(&compile.stderr),
    );
    let run = Command::new(&bin_path).output().expect("run compiled binary");
    assert!(
        run.status.success(),
        "compiled binary failed:\n{}",
        String::from_utf8_lossy(&run.stderr),
    );
    let actual = String::from_utf8(run.stdout).expect("utf8 rust stdout");
    assert_eq!(actual, expected, "transpiled Rust output diverged from python3 -I");
}

#[test]
fn test_gh286_unproven_or_disallowed_values_are_refused() {
    let func = |params: &str, body: &str| {
        format!("from typing import Optional, List\nfrom pathlib import Path\n\ndef f({params}) -> str:\n    return f\"{body}\"\n")
    };
    let method = |params: &str, body: &str| {
        format!("class R:\n    def __init__(self, on: bool):\n        self.on = on\n\n    def render(self, {params}) -> str:\n        return f\"{body}\"\n")
    };
    for (label, py) in [
        ("bool width", func("b: bool", "{b:>5}")),
        ("bool precision", func("b: bool", "{b:.3f}")),
        ("bool literal", func("", "{True:>5}")),
        ("unannotated", func("v", "{v:>5}")),
        ("optional", func("v: Optional[float]", "{v:.2f}")),
        ("list", func("v: List[int]", "{v:>5}")),
        ("path", func("v: Path", "{v:>20}")),
        ("subscript", func("v: List[int]", "{v[0]:.2f}")),
        ("method call", func("v: str", "{v.upper():>5}")),
        ("float without type", func("v: float", "{v:>8}")),
        ("float as hex", func("v: float", "{v:x}")),
        ("int as str", func("v: int", "{v:s}")),
        ("str with sign", func("v: str", "{v:+}")),
        ("str zero flag", func("v: str", "{v:05}")),
        ("str as float", func("v: str", "{v:.2f}")),
        ("alternate float", func("v: float", "{v:#.0f}")),
        ("repr with spec", func("v: str", "{v!r:>8}")),
        ("str conversion with spec", func("v: int", "{v!s:>8}")),
        ("ascii conversion with spec", func("v: str", "{v!a:>8}")),
        ("class bool field", method("", "{self.on:>5}")),
        ("class unknown param", method("v", "{v:>5}")),
        ("class repr", method("v: str", "{v!r:>8}")),
    ] {
        match try_transpile(&py) {
            Ok(code) => panic!("{label} must be refused, got:\n{code}"),
            Err(e) => assert!(
                e.contains("Unsupported f-string"),
                "{label}: refused for an unrelated reason: {e}"
            ),
        }
    }
    // The same shapes with a provable value type are accepted, so the
    // refusals above come from the value type, not from the harness.
    for (label, py) in [
        ("int width", func("b: int", "{b:>5}")),
        ("str width", func("v: str", "{v:>8}")),
        ("float fixed", func("v: float", "{v:.2f}")),
        ("class int field", method("n: int", "{n:>5}")),
    ] {
        if let Err(e) = try_transpile(&py) {
            panic!("{label} must transpile: {e}");
        }
    }
}
