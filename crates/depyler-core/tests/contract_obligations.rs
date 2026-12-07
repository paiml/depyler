//! Executable falsification tests backing `contracts/*.yaml` (TIER2-DIET-CD-PV-001).

use depyler_core::DepylerPipeline;
use std::path::Path;

#[test]
fn falsify_det_001_transpiler_determinism() {
    let src = "def add(a: int, b: int) -> int:\n    return a + b\n";
    let pipeline = DepylerPipeline::new();
    let out1 = pipeline.transpile(src).expect("first transpile succeeds");
    let out2 = pipeline.transpile(src).expect("second transpile succeeds");
    assert_eq!(out1, out2, "transpilation must be byte-identical across runs");
    assert!(
        out1.contains("fn add"),
        "emitted Rust must preserve declared function name `add`, got:\n{out1}"
    );
}

#[test]
fn falsify_typ_001_primitive_type_mapping() {
    let src =
        "def describe(n: int, ratio: float, flag: bool, label: str) -> bool:\n    return flag\n";
    let out = DepylerPipeline::new()
        .transpile(src)
        .expect("primitive-annotated function must transpile without panicking");
    assert!(out.contains("fn describe"), "got:\n{out}");
    assert!(
        out.contains("i32") || out.contains("i64"),
        "int annotation must map to concrete Rust integer type, got:\n{out}"
    );
    assert!(out.contains("f64"), "float must map to f64, got:\n{out}");
    assert!(out.contains("bool"), "bool must map to bool, got:\n{out}");
    assert!(
        out.contains("String") || out.contains("&str"),
        "str must map to String or &str, got:\n{out}"
    );
}

#[test]
fn falsify_readme_001_readme_matches_workspace() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root two levels above depyler-core");
    let readme = std::fs::read_to_string(workspace_root.join("README.md"))
        .expect("root README.md must exist and be readable");
    let cargo_toml = std::fs::read_to_string(workspace_root.join("Cargo.toml"))
        .expect("root Cargo.toml must exist and be readable");
    assert!(!readme.trim().is_empty(), "README.md must not be empty");
    assert!(readme.contains("depyler"), "README.md must reference the `depyler` binary");
    assert!(
        cargo_toml.contains("crates/depyler"),
        "Cargo.toml workspace must include `crates/depyler`"
    );
}
