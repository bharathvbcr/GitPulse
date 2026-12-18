#[test]
fn evidence_size_keeps_an_escape_bound_for_hostile_names() {
    assert_eq!(super::escaped_evidence_bytes("defs/ordinary.rs"), 16);
    for value in (0u8..=127)
        .map(|byte| char::from(byte).to_string())
        .chain(["é", "\u{85}", "\u{200d}", "\u{2028}", "😀"].map(str::to_owned))
    {
        let debug_bytes = format!("{value:?}").len() - 2;
        assert!(super::escaped_evidence_bytes(&value) >= debug_bytes as u64);
    }
    assert_eq!(super::escaped_evidence_bytes("\"\\\n\0"), 24);
}

#[test]
fn parent_dir_splits_on_either_separator() {
    use super::Resolver;
    assert_eq!(Resolver::parent_dir("a/b.go"), "a");
    assert_eq!(Resolver::parent_dir("a\\b.go"), "a");
    assert_eq!(Resolver::parent_dir("a\\b\\c.go"), "a/b");
    assert_eq!(Resolver::parent_dir("a/b\\c.go"), "a/b");
    assert_eq!(Resolver::parent_dir("b.go"), ".");
    assert_eq!(Resolver::parent_dir("\\b.go"), "/");
}

#[cfg(feature = "parse")]
use super::*;
#[cfg(feature = "parse")]
use devmap_extract::extract_file;

#[test]
#[cfg(feature = "parse")]
fn relative_js_import_uses_parent_dir_not_filename() {
    let a = extract_file("pkg/a.js", "import './b'\nexport function fromA() {}\n");
    let b = extract_file("pkg/b.js", "export function fromB() {}\n");
    let mut resolver = Resolver::new();
    resolver.index_extractions(&[a.clone(), b.clone()]);
    let result = resolver.resolve_all(&[a, b]).unwrap();
    assert!(
        result.edges.iter().any(|e| {
            e.edge_kind == EdgeKind::Imports
                && e.source_file == "pkg/a.js"
                && e.target_file == "pkg/b.js"
        }),
        "expected import edge pkg/a.js -> pkg/b.js, got {:?}",
        result.edges
    );
}

#[cfg(feature = "parse")]
fn resolve_one(path: &str, source: &str) -> (devmap_extract::model::Extraction, ResolutionResult) {
    let extraction = extract_file(path, source);
    let mut resolver = Resolver::new();
    resolver.index_extractions(std::slice::from_ref(&extraction));
    let result = resolver
        .resolve_all(std::slice::from_ref(&extraction))
        .expect("resolution budget");
    (extraction, result)
}

#[cfg(feature = "parse")]
fn call_targets(result: &ResolutionResult, source_suffix: &str) -> Vec<(String, String)> {
    result
        .edges
        .iter()
        .filter(|edge| {
            edge.edge_kind == EdgeKind::Calls && edge.source_symbol.ends_with(source_suffix)
        })
        .filter_map(|edge| {
            let kind = edge.resolution.as_ref()?.kind().label().to_string();
            Some((edge.target_symbol.clone(), kind))
        })
        .collect()
}

/// `self::helper()` inside an impl is the module path. `self.helper()` is the
/// method. Both names exist, so binding the path as ReceiverType is the bug.
#[test]
#[cfg(feature = "parse")]
fn self_path_inside_an_impl_binds_the_free_function() {
    let source = "\
fn helper() {}\n\
struct S;\n\
impl S {\n\
    fn helper(&self) {}\n\
    fn run(&self) {\n\
        self::helper();\n\
        self.helper();\n\
        let named = self::helper;\n\
    }\n\
}\n\
fn outside() { self::helper(); }\n\
";
    let (extraction, result) = resolve_one("src/s.rs", source);
    let path_receivers: Vec<_> = extraction
        .calls
        .iter()
        .filter(|call| call.callee_name == "helper")
        .map(|call| call.receiver_expr.as_deref())
        .collect();
    assert!(
        path_receivers.contains(&Some("self::")),
        "the path call must not be stored as the value self; got {path_receivers:?}"
    );
    assert!(
        path_receivers.contains(&Some("self")),
        "the field call must stay the value self; got {path_receivers:?}"
    );

    let from_run = call_targets(&result, "::S.run");
    assert!(
        from_run
            .iter()
            .any(|(target, kind)| { target == "src/s.rs::helper" && kind == "SameFile" }),
        "self::helper() must name the free function; got {from_run:?}"
    );
    assert!(
        from_run
            .iter()
            .any(|(target, kind)| { target == "src/s.rs::S.helper" && kind == "ReceiverType" }),
        "self.helper() must stay the method; got {from_run:?}"
    );
    assert!(
        !from_run.iter().any(|(target, kind)| {
            target == "src/s.rs::S.helper" && kind != "ReceiverType"
                || target == "src/s.rs::helper" && kind == "ReceiverType"
        }),
        "the path must not be a ReceiverType edge onto the method; got {from_run:?}"
    );

    let named = result.edges.iter().any(|edge| {
        edge.edge_kind == EdgeKind::References
            && edge.source_symbol.ends_with("::S.run")
            && edge.target_symbol == "src/s.rs::helper"
            && edge
                .resolution
                .as_ref()
                .is_some_and(|resolution| resolution.kind().label() == "SameFile")
    });
    assert!(
        named,
        "a self::helper value must reference the free function; got {:?}",
        result
            .edges
            .iter()
            .filter(|edge| edge.edge_kind == EdgeKind::References)
            .map(|edge| format!("{} -> {}", edge.source_symbol, edge.target_symbol))
            .collect::<Vec<_>>()
    );

    let from_outside = call_targets(&result, "::outside");
    assert!(
        from_outside
            .iter()
            .any(|(target, kind)| { target == "src/s.rs::helper" && kind == "SameFile" }),
        "self::helper() outside an impl must keep naming the free function; got {from_outside:?}"
    );
}

/// No method of the same name. The old value-self guard skipped the path and
/// left the free function with no caller.
#[test]
#[cfg(feature = "parse")]
fn self_path_inside_an_impl_binds_the_free_function_when_no_method_exists() {
    let source = "\
fn helper() {}\n\
struct S;\n\
impl S {\n\
    fn run(&self) { self::helper(); }\n\
}\n\
";
    let (_, result) = resolve_one("src/s.rs", source);
    let from_run = call_targets(&result, "::S.run");
    assert!(
        from_run
            .iter()
            .any(|(target, kind)| { target == "src/s.rs::helper" && kind == "SameFile" }),
        "a path with no method homonym must still name the free function; got {from_run:?}"
    );
}

/// A method and no free function. The path must not invent a ReceiverType edge.
#[test]
#[cfg(feature = "parse")]
fn self_path_does_not_bind_a_method_when_the_module_has_no_function() {
    let source = "\
struct S;\n\
impl S {\n\
    fn helper(&self) {}\n\
    fn run(&self) { self::helper(); }\n\
}\n\
";
    let (_, result) = resolve_one("src/s.rs", source);
    let from_run = call_targets(&result, "::S.run");
    assert!(
        from_run
            .iter()
            .all(|(target, kind)| { !(target.ends_with("helper") && kind == "ReceiverType") }),
        "self::helper() is not the method; got {from_run:?}"
    );
}

/// The same four facts on a non-ascii path and a non-ascii free function, and
/// on a trait impl, which is still inside a type.
#[test]
#[cfg(feature = "parse")]
fn self_path_on_a_unicode_file_and_a_trait_impl_stays_the_free_function() {
    let source = "\
fn 帮助() {}\n\
fn helper() {}\n\
trait T { fn run(&self); }\n\
struct S;\n\
impl T for S {\n\
    fn run(&self) {\n\
        self::帮助();\n\
        self::helper();\n\
        let named = self::helper;\n\
        let named_unicode = self::帮助;\n\
    }\n\
}\n\
";
    let (extraction, result) = resolve_one("src/配置.rs", source);
    assert!(
        extraction.references.iter().any(|reference| {
            reference.kind == ReferenceKind::Name
                && reference.name == "帮助"
                && reference.receiver_expr.as_deref() == Some("self::")
        }),
        "self::帮助 must emit a Name reference; references: {:?}",
        extraction
            .references
            .iter()
            .map(|r| (&r.name, r.kind, r.receiver_expr.as_deref()))
            .collect::<Vec<_>>()
    );
    assert!(
        extraction.calls.iter().any(|call| {
            call.callee_name == "帮助" && call.receiver_expr.as_deref() == Some("self::")
        }),
        "unicode path call must keep the module spelling; calls: {:?}",
        extraction
            .calls
            .iter()
            .map(|call| (call.callee_name.as_str(), call.receiver_expr.as_deref()))
            .collect::<Vec<_>>()
    );
    let from_run = call_targets(&result, "::S.run");
    assert!(
        from_run
            .iter()
            .any(|(target, kind)| { target == "src/配置.rs::帮助" && kind == "SameFile" }),
        "trait-impl self:: path must name the free function; got {from_run:?}"
    );
    assert!(
        result.edges.iter().any(|edge| {
            edge.edge_kind == EdgeKind::References
                && edge.target_symbol == "src/配置.rs::帮助"
                && edge
                    .resolution
                    .as_ref()
                    .is_some_and(|resolution| resolution.kind().label() == "SameFile")
        }),
        "a self::帮助 value in a unicode path must name the free function; edges {:?}",
        result
            .edges
            .iter()
            .filter(|edge| edge.edge_kind == EdgeKind::References)
            .map(|edge| format!("{} -> {}", edge.source_symbol, edge.target_symbol))
            .collect::<Vec<_>>()
    );
    assert!(
        result.edges.iter().any(|edge| {
            edge.edge_kind == EdgeKind::References
                && edge.target_symbol == "src/配置.rs::helper"
                && edge
                    .resolution
                    .as_ref()
                    .is_some_and(|resolution| resolution.kind().label() == "SameFile")
        }),
        "a self::helper value in a unicode path must name the free function; edges {:?}",
        result
            .edges
            .iter()
            .filter(|edge| edge.edge_kind == EdgeKind::References)
            .map(|edge| format!("{} -> {}", edge.source_symbol, edge.target_symbol))
            .collect::<Vec<_>>()
    );
}

/// `self::helper()` written in an inline module is still a path. The module
/// is flattened into the file, and the only `helper` here is a method, so the
/// path must stay unresolved rather than becoming that method.
#[test]
#[cfg(feature = "parse")]
fn self_path_inside_an_inline_module_does_not_bind_a_method() {
    let source = "\
struct S;\n\
impl S {\n\
    fn helper(&self) {}\n\
}\n\
mod child {\n\
    fn run() { self::helper(); }\n\
}\n\
";
    let (extraction, result) = resolve_one("src/s.rs", source);
    assert!(
        extraction.calls.iter().any(|call| {
            call.callee_name == "helper" && call.receiver_expr.as_deref() == Some("self::")
        }),
        "inline-module path must keep the module spelling; calls {:?}",
        extraction
            .calls
            .iter()
            .map(|call| (call.callee_name.as_str(), call.receiver_expr.as_deref()))
            .collect::<Vec<_>>()
    );
    let bound: Vec<_> = result
        .edges
        .iter()
        .filter(|edge| edge.edge_kind == EdgeKind::Calls && edge.target_symbol.ends_with("helper"))
        .map(|edge| {
            format!(
                "{} -> {} {}",
                edge.source_symbol,
                edge.target_symbol,
                edge.resolution
                    .as_ref()
                    .map(|resolution| resolution.kind().label())
                    .unwrap_or("none")
            )
        })
        .collect();
    assert!(
        bound.is_empty(),
        "self::helper() in a module is not the method; got {bound:?}"
    );
}

/// `super::helper()` inside a method that is itself inside `mod tests` is
/// absorbed to this file's module. That must name the free function, not the
/// method of the same name on the enclosing type.
#[test]
#[cfg(feature = "parse")]
fn absorbed_super_inside_a_nested_method_binds_the_free_function() {
    let source = "\
fn helper() {}\n\
struct S;\n\
impl S { fn helper(&self) {} }\n\
mod tests {\n\
    impl S {\n\
        fn run(&self) { super::helper(); }\n\
    }\n\
}\n\
";
    let (extraction, result) = resolve_one("src/s.rs", source);
    assert!(
        extraction.calls.iter().any(|call| {
            call.callee_name == "helper" && call.receiver_expr.as_deref() == Some("self::")
        }),
        "absorbed super must be the module spelling; calls {:?}",
        extraction
            .calls
            .iter()
            .map(|call| (call.callee_name.as_str(), call.receiver_expr.as_deref()))
            .collect::<Vec<_>>()
    );
    let from_run = call_targets(&result, "::S.run");
    assert!(
        from_run
            .iter()
            .any(|(target, kind)| { target == "src/s.rs::helper" && kind == "SameFile" }),
        "super::helper() inside the nested method must name the free function; got {from_run:?}"
    );
    assert!(
        from_run
            .iter()
            .all(|(target, kind)| { !(target.ends_with("S.helper") && kind == "ReceiverType") }),
        "super::helper() must not bind the method; got {from_run:?}"
    );
}

#[cfg(feature = "parse")]
fn resolve_files(files: &[(&str, &str)]) -> ResolutionResult {
    let extractions: Vec<_> = files
        .iter()
        .map(|(path, source)| extract_file(path, source))
        .collect();
    let mut resolver = Resolver::new();
    resolver.index_extractions(&extractions);
    resolver
        .resolve_all(&extractions)
        .expect("resolution budget")
}

#[test]
#[cfg(feature = "parse")]
fn rust_receiver_rejects_cross_crate_private_method_and_private_type() {
    let result = resolve_files(&[
        (
            "crate_a/src/lib.rs",
            "\
pub struct Service;\n\
impl Service {\n\
    fn secret(&self) {}\n\
}\n\
struct PrivateBox;\n\
impl PrivateBox {\n\
    pub fn open(&self) {}\n\
}\n\
",
        ),
        (
            "crate_b/src/lib.rs",
            "\
pub fn caller(svc: &Service, bx: &PrivateBox) {\n\
    svc.secret();\n\
    bx.open();\n\
}\n\
",
        ),
    ]);
    let from_caller = call_targets(&result, "::caller");
    assert!(
        from_caller.is_empty(),
        "cross-crate private method or private type must not bind; got {from_caller:?}"
    );
}

#[test]
#[cfg(feature = "parse")]
fn rust_receiver_rejects_std_process_command_against_public_namesake() {
    let result = resolve_files(&[
        (
            "crate_a/src/lib.rs",
            "\
pub struct Command;\n\
impl Command {\n\
    pub fn new(_: &str) -> Self { Command }\n\
    pub fn arg(&mut self, _: &str) -> &mut Self { self }\n\
}\n\
",
        ),
        (
            "crate_b/src/lib.rs",
            "\
pub fn qualified_param(cmd: &mut std::process::Command) {\n\
    cmd.arg(\"-la\");\n\
}\n\
pub fn qualified_ctor() {\n\
    let mut cmd = std::process::Command::new(\"ls\");\n\
    cmd.arg(\"-la\");\n\
}\n\
",
        ),
        (
            "crate_c/src/lib.rs",
            "\
use std::process::Command;\n\
pub fn imported_param(cmd: &mut Command) {\n\
    cmd.arg(\"-la\");\n\
}\n\
pub fn imported_ctor() {\n\
    let mut cmd = Command::new(\"ls\");\n\
    cmd.arg(\"-la\");\n\
}\n\
",
        ),
    ]);
    for caller in [
        "::qualified_param",
        "::qualified_ctor",
        "::imported_param",
        "::imported_ctor",
    ] {
        let targets = call_targets(&result, caller);
        assert!(
            targets
                .iter()
                .all(|(target, _)| !target.ends_with("Command.arg")),
            "std::process::Command in {caller} must not bind to in-repo Command.arg; got {targets:?}"
        );
    }
}

#[test]
#[cfg(feature = "parse")]
fn rust_receiver_allows_same_crate_pub_crate_method_call() {
    let result = resolve_files(&[
        ("crate_a/src/lib.rs", "mod inner;\nmod caller;\n"),
        (
            "crate_a/src/inner.rs",
            "\
pub(crate) struct Worker;\n\
impl Worker {\n\
    pub(crate) fn run(&self) {}\n\
}\n\
",
        ),
        (
            "crate_a/src/caller.rs",
            "\
use crate::inner::Worker;\n\
pub(crate) fn invoke(w: &Worker) {\n\
    w.run();\n\
}\n\
",
        ),
    ]);
    let from_invoke = call_targets(&result, "::invoke");
    assert!(
        from_invoke.iter().any(|(target, kind)| {
            target == "crate_a/src/inner.rs::Worker.run" && kind == "ReceiverType"
        }),
        "same-crate pub(crate) method call must bind as ReceiverType; got {from_invoke:?}"
    );
}

#[test]
#[cfg(feature = "parse")]
fn rust_receiver_allows_valid_cross_crate_pub_method_call() {
    let result = resolve_files(&[
        (
            "crate_a/src/lib.rs",
            "\
pub struct Client;\n\
impl Client {\n\
    pub fn send(&self) {}\n\
}\n\
",
        ),
        (
            "crate_b/src/lib.rs",
            "\
pub fn dispatch(c: &Client) {\n\
    c.send();\n\
}\n\
",
        ),
    ]);
    let from_dispatch = call_targets(&result, "::dispatch");
    assert!(
        from_dispatch.iter().any(|(target, kind)| {
            target == "crate_a/src/lib.rs::Client.send" && kind == "ReceiverType"
        }),
        "valid cross-crate pub method call must bind as ReceiverType; got {from_dispatch:?}"
    );
}

#[test]
#[cfg(feature = "parse")]
fn rust_receiver_resolves_cfg_duplicate_method_identities_in_same_file() {
    let result = resolve_files(&[
        (
            "crate_a/src/lib.rs",
            "\
pub struct Runner;\n\
impl Runner {\n\
    #[cfg(unix)]\n\
    pub fn run(&self) {}\n\
    #[cfg(windows)]\n\
    pub fn run(&self) {}\n\
}\n\
",
        ),
        (
            "crate_b/src/lib.rs",
            "\
pub fn invoke(r: &Runner) {\n\
    r.run();\n\
}\n\
",
        ),
    ]);
    let from_invoke = call_targets(&result, "::invoke");
    assert!(
        from_invoke.iter().any(|(target, kind)| {
            target == "crate_a/src/lib.rs::Runner.run" && kind == "ReceiverType"
        }),
        "cfg-duplicated visible method in same file must bind to canonical identity; got {from_invoke:?}"
    );
}

#[test]
#[cfg(feature = "parse")]
fn rust_receiver_allows_cross_crate_pub_trait_and_trait_impl_methods() {
    let result = resolve_files(&[
        (
            "crate_a/src/lib.rs",
            "\
pub trait Speak {\n\
    fn speak(&self);\n\
}\n\
pub struct Dog;\n\
impl Speak for Dog {\n\
    fn speak(&self) {}\n\
}\n\
trait HiddenTrait {\n\
    fn whisper(&self);\n\
}\n\
struct HiddenDog;\n\
impl Speak for HiddenDog {\n\
    fn speak(&self) {}\n\
}\n\
",
        ),
        (
            "crate_b/src/lib.rs",
            "\
pub fn call_dyn(s: &dyn Speak) {\n\
    s.speak();\n\
}\n\
pub fn call_dog(d: &Dog) {\n\
    d.speak();\n\
}\n\
pub fn call_hidden_trait(h: &dyn HiddenTrait) {\n\
    h.whisper();\n\
}\n\
pub fn call_hidden_dog(h: &HiddenDog) {\n\
    h.speak();\n\
}\n\
",
        ),
    ]);
    let from_dyn = call_targets(&result, "::call_dyn");
    assert!(
        from_dyn.iter().any(|(target, kind)| {
            target == "crate_a/src/lib.rs::Speak.speak" && kind == "ReceiverType"
        }),
        "cross-crate pub trait method must bind as ReceiverType; got {from_dyn:?}"
    );
    let from_dog = call_targets(&result, "::call_dog");
    assert!(
        from_dog.iter().any(|(target, kind)| {
            target == "crate_a/src/lib.rs::Dog.speak" && kind == "ReceiverType"
        }),
        "cross-crate trait-impl method on pub struct must bind as ReceiverType; got {from_dog:?}"
    );
    let from_hidden_trait = call_targets(&result, "::call_hidden_trait");
    assert!(
        from_hidden_trait
            .iter()
            .all(|(target, _)| target != "crate_a/src/lib.rs::HiddenTrait.whisper"),
        "cross-crate private trait method must not bind; got {from_hidden_trait:?}"
    );
    let from_hidden_dog = call_targets(&result, "::call_hidden_dog");
    assert!(
        from_hidden_dog
            .iter()
            .all(|(target, _)| target != "crate_a/src/lib.rs::HiddenDog.speak"),
        "cross-crate trait-impl method on private struct must not bind; got {from_hidden_dog:?}"
    );
}
