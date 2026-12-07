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
fn test_gh286_scientific_and_string_specs() {
    let code = transpile(
        "def sci(x: float, s: str) -> str:\n    return f\"{x:.2e} {x:.2E} {s:.5s} {s:>8s}\"\n",
    );
    assert!(
        code.contains("{:.2e} {:.2E} {:.5} {:>8}"),
        "expected scientific and string placeholders in:\n{code}"
    );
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
        "#[allow(warnings)]\nmod generated {{\n{rust_code}\n}}\n\nfn main() {{\n    let out = generated::fmt_all(0.5, 42, \"hi\".into());\n    assert_eq!(out, \"0.500|00042|0x2a|2A|101010|52|    hi|----hi|+42\");\n}}\n"
    );
    std::fs::write(&src_path, &harness).expect("write rs");

    let compile = Command::new("rustc")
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
