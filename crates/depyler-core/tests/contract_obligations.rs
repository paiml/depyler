//! Executable falsification tests backing `contracts/*.yaml` (TIER2-DIET-CD-PV-001).

use depyler_core::DepylerPipeline;
use quote::ToTokens;
use std::path::Path;

/// The signature of the top-level free function `name` in the emitted Rust, as
/// (parameter name, parameter type) pairs plus the return type. Parsing the item is
/// required: the generated preamble already contains `fn add`, `i64`, `f64`, `bool`
/// and `String`, so substring checks on the whole output cannot fail.
fn signature(rust: &str, name: &str) -> (Vec<(String, String)>, String) {
    let file = syn::parse_file(rust).expect("emitted Rust must parse");
    let sig = file
        .items
        .into_iter()
        .find_map(|item| match item {
            syn::Item::Fn(f) if f.sig.ident == name => Some(f.sig),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no top-level `fn {name}` in:\n{rust}"));
    let text = |t: &dyn ToTokens| t.to_token_stream().to_string().replace(' ', "");
    let params = sig
        .inputs
        .iter()
        .map(|arg| match arg {
            syn::FnArg::Typed(p) => (text(&p.pat), text(&p.ty)),
            syn::FnArg::Receiver(_) => panic!("free function `{name}` has a receiver"),
        })
        .collect();
    let ret = match &sig.output {
        syn::ReturnType::Default => String::new(),
        syn::ReturnType::Type(_, ty) => text(ty),
    };
    (params, ret)
}

#[test]
fn falsify_det_001_transpiler_determinism() {
    let src = "def add(a: int, b: int) -> int:\n    return a + b\n";
    let pipeline = DepylerPipeline::new();
    let out1 = pipeline.transpile(src).expect("first transpile succeeds");
    let out2 = pipeline.transpile(src).expect("second transpile succeeds");
    assert_eq!(out1, out2, "transpilation must be byte-identical across runs");
    let (params, _) = signature(&out1, "add");
    let names: Vec<&str> = params.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "b"], "got:\n{out1}");
}

#[test]
fn falsify_typ_001_primitive_type_mapping() {
    let src =
        "def describe(n: int, ratio: float, flag: bool, label: str) -> bool:\n    return flag\n";
    let out = DepylerPipeline::new()
        .transpile(src)
        .expect("primitive-annotated function must transpile without panicking");
    let (params, ret) = signature(&out, "describe");
    let [(_, n), (_, ratio), (_, flag), (_, label)] = params.as_slice() else {
        panic!("expected four parameters, got {params:?}");
    };
    assert!(n == "i32" || n == "i64", "int must map to i32/i64, got `{n}`");
    assert_eq!(ratio, "f64", "float must map to f64");
    assert_eq!(flag, "bool", "bool parameter must map to bool");
    assert!(
        label == "String" || label == "&str" || (label.starts_with("&'") && label.ends_with("str")),
        "str must map to String or &str, got `{label}`"
    );
    assert_eq!(ret, "bool", "bool return must map to bool");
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
    assert!(
        readme.contains("depyler transpile"),
        "README.md must document the `depyler transpile` command"
    );
    let manifest: toml::Table = toml::from_str(&cargo_toml).expect("Cargo.toml must be TOML");
    let members =
        manifest["workspace"]["members"].as_array().expect("workspace.members must be an array");
    assert!(
        members.iter().any(|m| m.as_str() == Some("crates/depyler")),
        "Cargo.toml workspace.members must list exactly `crates/depyler`, got {members:?}"
    );
}
