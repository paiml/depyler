//! GH-303: True division on an int local must not truncate to i32,
//! and for-loop target rebinding of an outer local must update the outer binding.

use depyler_core::DepylerPipeline;
use std::process::Command;

fn transpile_pipeline(python_code: &str) -> String {
    DepylerPipeline::new().transpile(python_code).expect("transpile should succeed")
}

fn run_generated(python: &str, main_body: &str) {
    let rust_code = transpile_pipeline(python);
    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("gh303_run.rs");
    let bin_path = dir.path().join("gh303_run_bin");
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
fn test_gh303_truediv_on_int_local_matches_python() {
    let py = "def h() -> str:\n    n = 3\n    n = n / 2\n    return f\"{n:.2f}\"\n";
    run_generated(py, "    assert_eq!(generated::h().expect(\"ok\"), \"1.50\");");
}

#[test]
fn test_gh303_truediv_variants_match_python() {
    let py = "\
def div_branch(flag: bool) -> str:
    n = 3
    if flag:
        n = n / 2
    return f\"{n:.2f}\"

def div_loop() -> str:
    n = 9
    for _ in range(2):
        n = n / 2
    return f\"{n:.2f}\"

def div_param(n: int) -> str:
    n = n / 2
    return f\"{n:.2f}\"

def div_fresh(x: int) -> str:
    m = x / 2
    return f\"{m:.2f}\"
";
    run_generated(
        py,
        "    assert_eq!(generated::div_branch(true).expect(\"ok\"), \"1.50\");\n\
             assert_eq!(generated::div_branch(false).expect(\"ok\"), \"3.00\");\n\
             assert_eq!(generated::div_loop().expect(\"ok\"), \"2.25\");\n\
             assert_eq!(generated::div_param(3).expect(\"ok\"), \"1.50\");\n\
             assert_eq!(generated::div_fresh(3).expect(\"ok\"), \"1.50\");",
    );
}

#[test]
fn test_gh303_param_rebind_in_branch_and_loop_matches_python() {
    let py = "\
def div_param_branch(n: int, flag: bool) -> str:
    if flag:
        n = n / 2
    return f\"{n:.2f}\"

def div_param_else(n: int, flag: bool) -> str:
    if flag:
        n = n / 2
    else:
        return f\"{n:.2f}\"
    return f\"{n:.2f}\"

def div_param_loop(n: int, k: int) -> str:
    for _ in range(k):
        n = n / 2
    return f\"{n:.2f}\"

def div_param_while(n: int) -> str:
    while n > 2:
        n = n / 2
    return f\"{n:.2f}\"

def div_param_then_int(n: int, k: int) -> str:
    n = n / 2
    n = k
    return f\"{n:.2f}\"

def div_param_then_len(n: int, xs: list[int]) -> str:
    n = n / 2
    n = len(xs)
    return f\"{n:.2f}\"
";
    run_generated(
        py,
        "    assert_eq!(generated::div_param_branch(3, true).expect(\"ok\"), \"1.50\");\n\
             assert_eq!(generated::div_param_branch(3, false).expect(\"ok\"), \"3.00\");\n\
             assert_eq!(generated::div_param_else(3, true).expect(\"ok\"), \"1.50\");\n\
             assert_eq!(generated::div_param_else(3, false).expect(\"ok\"), \"3.00\");\n\
             assert_eq!(generated::div_param_loop(9, 2).expect(\"ok\"), \"2.25\");\n\
             assert_eq!(generated::div_param_while(12).expect(\"ok\"), \"1.50\");\n\
             assert_eq!(generated::div_param_then_int(3, 5).expect(\"ok\"), \"5.00\");\n\
             assert_eq!(generated::div_param_then_len(3, &vec![1, 2, 3]).expect(\"ok\"), \"3.00\");",
    );
}

#[test]
fn test_gh303_param_rebind_expr_and_try_traversal() {
    let py = "\
def div_param_ifexpr(n: int, flag: bool) -> float:
    n = n / 2
    return n if flag else 0.0

def div_param_list_index(n: int) -> float:
    n = n / 2
    vals = [n]
    idx = 0
    return vals[idx]

def div_param_method(n: int) -> str:
    n = n / 2
    return f\"{n:.2f}\".upper()

def div_param_try(n: int) -> str:
    n = n / 2
    res = \"err\"
    try:
        res = f\"{n:.2f}\"
    except Exception:
        pass
    return res
";
    run_generated(
        py,
        "    assert_eq!(generated::div_param_ifexpr(3, true).expect(\"ok\"), 1.5);\n\
             assert_eq!(generated::div_param_ifexpr(3, false).expect(\"ok\"), 0.0);\n\
             assert_eq!(generated::div_param_list_index(3).expect(\"ok\"), 1.5);\n\
             assert_eq!(generated::div_param_method(3).expect(\"ok\"), \"1.50\");\n\
             assert_eq!(generated::div_param_try(3).expect(\"ok\"), \"1.50\");",
    );
}
