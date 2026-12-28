//! Kotlin call extraction.
//!
//! Kotlin reached `extract_node`'s generic arm and produced declarations only —
//! 0 `Calls` edges under this port and under the Python implementation it
//! replaces. New capability, not a restored regression.
//!
//! # What the grammar makes easy, and what it does not
//!
//! `tree-sitter-kotlin-ng` gives `call_expression` **no fields at all**: the
//! callee is simply the first named child and the arguments follow. That single
//! shape absorbs most of Kotlin's surface for free — a safe call `a?.b()`, an
//! elvis-guarded `a?.b() ?: c()`, named and default arguments, a constructor
//! call with no `new` (`Person("x")`), a `suspend` call, `launch { }`,
//! `async { }` and every lambda-with-receiver block are all ordinary
//! `call_expression`s and need no arm of their own.
//!
//! Two shapes do need care, and one is a real trap:
//!
//! * **A trailing lambda applied to a call is a nested `call_expression`.**
//!   `withContext(Dispatchers.IO) { … }` parses as an outer `call_expression`
//!   whose *callee* is the inner `withContext(Dispatchers.IO)` call. Reading
//!   the outer node's callee text would record the whole inner call expression
//!   as a callee name — the SC26/SC32 defect exactly. The outer node is
//!   therefore skipped: the inner node is visited on its own and carries the
//!   edge, which is the same reasoning SC32 applied to Python curried calls.
//! * **`super.m()` is refused.** An `override fun onCreate()` calling
//!   `super.onCreate()` is the single most common shape in Android Kotlin, and
//!   recording callee `onCreate` would let same-file resolution bind it to the
//!   override itself at DETERMINISTIC confidence. That self-edge is wrong, and
//!   worse, it would make every lifecycle override appear called and so exempt
//!   from dead-code analysis.
//!
//! # Known limitation this module does not paper over
//!
//! An extension function *declaration* loses its receiver: `fun Person.extra()`
//! is emitted as `F::extra`, not `F::Person.extra`, because the emitter reads
//! the grammar's `name` field and that field holds only the bare name. That is
//! a declaration-side defect owned elsewhere. The call side here mirrors the
//! identity the emitter actually produced rather than the one it should have,
//! so calls inside an extension function join, and an extension *call*
//! (`"x".myExt()`) is recorded as a receiver-bearing call which resolves only
//! if a matching symbol exists — it is left unresolved rather than invented.

use super::jvm_dotnet::{receiver_of, record, CallSite};
use super::scope::{receiver_from, MAX_CHAIN_SEGMENTS};
use crate::model::{
    ExtractedCall, ExtractedReference, ExtractedSymbol, KotlinCallTypeArg, KotlinFnFact,
    ReceiverChain, ReceiverChainStep, ReceiverChainStepKind, ReferenceKind, ScopeReceiver,
    SymbolKind, TextRange,
};
use crate::syntax::Node;
use crate::treesitter::is_anonymous_callable;

pub(crate) fn extract_kotlin_call(
    node: Node,
    source: &str,
    file_symbol_name: &str,
    calls: &mut Vec<ExtractedCall>,
    references: &mut Vec<ExtractedReference>,
) {
    if let Some(site) = call_site(node, source) {
        record(site, source, "kotlin", file_symbol_name, calls, references);
    }
}

fn call_site<'tree>(node: Node<'tree>, source: &str) -> Option<CallSite<'tree>> {
    match node.kind() {
        "call_expression" => {
            let callee = node.named_child(0)?;
            let (name, receiver, receiver_chain) = callee_target(callee, source)?;
            Some(CallSite {
                call: node,
                name,
                receiver,
                receiver_chain,
                kind: ReferenceKind::Call,
            })
        }
        // `vm::onEvent`, `Type::method`, `this::m`: the grammar parses a bound or
        // qualified callable reference as a navigation expression whose
        // separator is the anonymous `::` token. Only that token tells it from
        // the member access `vm.onEvent`, which is not a call and records
        // nothing here.
        "navigation_expression" if has_child_kind(node, "::") => {
            let count = u32::try_from(node.named_child_count()).ok()?;
            if count < 2 {
                return None;
            }
            let name = node
                .named_child(count - 1)
                .filter(|name| name.kind() == "identifier")?;
            let target = node.named_child(0)?;
            let receiver = receiver_of(target, source, "this_expression");
            Some(CallSite {
                call: node,
                name,
                receiver,
                receiver_chain: None,
                kind: ReferenceKind::Call,
            })
        }
        // `::helper`: an unbound reference to a function or a constructor.
        "callable_reference" => {
            let count = u32::try_from(node.named_child_count()).ok()?;
            let name = node
                .named_child(count.checked_sub(1)?)
                .filter(|name| name.kind() == "identifier")?;
            let receiver = (count > 1)
                .then(|| node.named_child(0))
                .flatten()
                .and_then(|target| receiver_of(target, source, "this_expression"));
            Some(CallSite {
                call: node,
                name,
                receiver,
                receiver_chain: None,
                kind: ReferenceKind::Call,
            })
        }
        // `castOrNull<Task>(x)`: tree-sitter-kotlin-ng reads an explicit type
        // argument list as two comparisons, `(castOrNull < Task) > (x)`. The
        // shape is unambiguous — a comparison of a boolean with a parenthesised
        // expression is not code anyone writes — so the callee is the left-most
        // operand and the call is recorded.
        "binary_expression" => {
            let right = node.child_by_field_name("right")?;
            let left = node.child_by_field_name("left")?;
            if right.kind() != "parenthesized_expression"
                || left.kind() != "binary_expression"
                || !has_child_kind(node, ">")
                || !has_child_kind(left, "<")
            {
                return None;
            }
            let (name, receiver, receiver_chain) =
                callee_target(left.child_by_field_name("left")?, source)?;
            Some(CallSite {
                call: node,
                name,
                receiver,
                receiver_chain,
                kind: ReferenceKind::Call,
            })
        }
        // `a to b`, `a shl b`, and any user-declared `infix fun`.
        //
        // Recorded deliberately. An infix call *is* a function call in Kotlin —
        // `infix fun Duration.every(n: Int)` is a declaration like any other,
        // and a repository that defines its own infix DSL would otherwise see
        // every one of those functions as uncalled, which is the dead-code
        // false positive this whole work exists to remove. The cost is bounded:
        // the callee is gated as an identifier like every other, and stdlib
        // infix functions such as `to` are extension functions reached through
        // a receiver, so an unresolved one classifies as an uninferred receiver
        // rather than landing in the tier reserved for defects.
        "infix_expression" => {
            // `left op right`, exactly three named children. Anything else is
            // not the shape this claims to read, so it is refused rather than
            // guessed at.
            if node.named_child_count() != 3 {
                return None;
            }
            let name = node.named_child(1).filter(|op| op.kind() == "identifier")?;
            Some(CallSite {
                call: node,
                name,
                receiver: node.named_child(0).and_then(|left| {
                    literal_receiver(left, source).or_else(|| receiver_from(left, source))
                }),
                receiver_chain: None,
                kind: ReferenceKind::Call,
            })
        }
        _ => None,
    }
}

/// `(callee name node, receiver, receiver_chain)` for whatever stands in a
/// call's callee slot.
fn callee_target<'tree>(
    mut callee: Node<'tree>,
    source: &str,
) -> Option<(Node<'tree>, Option<String>, Option<ReceiverChain>)> {
    // The grammar binds prefix operators inside the callee slot. Unwrap them
    // without spending native stack space on repository-controlled nesting.
    while callee.kind() == "unary_expression" {
        if crate::treesitter::walk_deadline_passed() {
            return None;
        }
        callee =
            callee.named_child(u32::try_from(callee.named_child_count().checked_sub(1)?).ok()?)?;
    }
    match callee.kind() {
        "identifier" => Some((callee, None, None)),
        // `o.m()`, `a?.b()`, `obj?.deep?.call()`, `x.let { }`, `it.x()`.
        //
        // `?.` is an anonymous token in this grammar, so a safe call and a
        // plain one arrive with the same shape and neither needs its own arm.
        "navigation_expression" => {
            let count = u32::try_from(callee.named_child_count()).ok()?;
            if count < 2 {
                return None;
            }
            let target = callee.named_child(0)?;
            let name = callee.named_child(count - 1)?;
            // `super.m()` is recorded with the receiver `super` so the resolver
            // can read it against the enclosing type's supertypes. Recording
            // the bare name instead let same-file resolution bind it to the
            // override itself; refusing it left the base method uncalled.
            if target.kind() == "super_expression" {
                return Some((name, Some("super".to_string()), None));
            }
            if let Some(lit) = literal_receiver(target, source) {
                return Some((name, Some(lit), None));
            }
            let (receiver, receiver_chain) = kotlin_receiver(target, source);
            Some((name, receiver, receiver_chain))
        }
        // A trailing lambda applied to a call, or a call of a call. The inner
        // node is visited in its own right and carries the edge.
        "call_expression" => None,
        // An immediately-invoked literal has no callee identity by
        // construction. `split_call_target` would refuse it too; refusing it
        // here keeps the reason at the shape that causes it.
        kind if is_anonymous_callable(kind) || kind == "lambda_literal" => None,
        _ => None,
    }
}

/// The receiver of a Kotlin navigation call, paired with structured chain
/// metadata when the target is a chained navigation, method call, or
/// constructor expression.
fn kotlin_receiver(target: Node, source: &str) -> (Option<String>, Option<ReceiverChain>) {
    if let Some(steps) = collect_kotlin_receiver_chain(target, source) {
        let is_pure_field_chain = steps.len() >= 2
            && steps[0].kind == ReceiverChainStepKind::Root
            && steps[1..]
                .iter()
                .all(|step| step.kind == ReceiverChainStepKind::Field);
        let is_type_qualifier = is_pure_field_chain
            && steps[0].name != "this"
            && steps
                .last()
                .is_some_and(|last| last.name.starts_with(|c: char| c.is_ascii_uppercase()));
        if is_type_qualifier {
            let segments: Vec<String> = steps.into_iter().map(|step| step.name).collect();
            let receiver = segments.last().cloned();
            return (receiver, Some(ReceiverChain::type_qualifier(segments)));
        }
        let chain = ReceiverChain::value_chain(steps);
        let receiver = receiver_of(target, source, "this_expression");
        return (receiver, Some(chain));
    }
    (receiver_of(target, source, "this_expression"), None)
}

/// Collects typed steps of a Kotlin receiver chain (`navigation_expression`,
/// `call_expression`, constructor calls, leading `this` or `identifier`) in
/// root-to-leaf order, bounded to [`MAX_CHAIN_SEGMENTS`].
fn collect_kotlin_receiver_chain(mut node: Node, source: &str) -> Option<Vec<ReceiverChainStep>> {
    const MAX_WALK_ITERATIONS: usize = MAX_CHAIN_SEGMENTS * 2;
    let mut reversed = Vec::new();
    for _ in 0..MAX_WALK_ITERATIONS {
        if reversed.len() >= MAX_CHAIN_SEGMENTS {
            return None;
        }
        match node.kind() {
            "parenthesized_expression" => {
                if let Some(ty) = literal_receiver(node, source) {
                    reversed.push(ReceiverChainStep {
                        kind: ReceiverChainStepKind::Constructor,
                        name: ty,
                    });
                    reversed.reverse();
                    return Some(reversed);
                }
                if node.named_child_count() != 1 {
                    return None;
                }
                node = node.named_child(0)?;
            }
            "postfix_expression" if has_child_kind(node, "!!") => {
                node = node.named_child(0)?;
            }
            "navigation_expression" => {
                if has_child_kind(node, "::") {
                    return None;
                }
                let count = u32::try_from(node.named_child_count()).ok()?;
                if count < 2 {
                    return None;
                }
                let target = node.named_child(0)?;
                if target.kind() == "super_expression" {
                    return None;
                }
                let field = node.named_child(count - 1)?;
                if field.kind() != "identifier" {
                    return None;
                }
                let name = crate::treesitter::get_node_text(field, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Field,
                    name,
                });
                node = target;
            }
            "call_expression" => {
                let callee = node.named_child(0)?;
                match callee.kind() {
                    "navigation_expression" => {
                        if has_child_kind(callee, "::") {
                            return None;
                        }
                        let count = u32::try_from(callee.named_child_count()).ok()?;
                        if count < 2 {
                            return None;
                        }
                        let target = callee.named_child(0)?;
                        if target.kind() == "super_expression" {
                            return None;
                        }
                        let method = callee.named_child(count - 1)?;
                        if method.kind() != "identifier" {
                            return None;
                        }
                        let name = crate::treesitter::get_node_text(method, source);
                        if name.is_empty() {
                            return None;
                        }
                        reversed.push(ReceiverChainStep {
                            kind: ReceiverChainStepKind::MethodCall,
                            name,
                        });
                        node = target;
                    }
                    "identifier" => {
                        let name = crate::treesitter::get_node_text(callee, source);
                        if name.is_empty() {
                            return None;
                        }
                        let kind = if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                            ReceiverChainStepKind::Constructor
                        } else {
                            ReceiverChainStepKind::MethodCall
                        };
                        reversed.push(ReceiverChainStep { kind, name });
                        reversed.reverse();
                        return Some(reversed);
                    }
                    _ => return None,
                }
            }
            "string_literal" | "number_literal" => {
                let ty = literal_receiver(node, source)?;
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Constructor,
                    name: ty,
                });
                reversed.reverse();
                return Some(reversed);
            }
            "identifier" => {
                let name = crate::treesitter::get_node_text(node, source);
                if name.is_empty() {
                    return None;
                }
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Root,
                    name,
                });
                reversed.reverse();
                return (reversed.len() >= 2).then_some(reversed);
            }
            "this_expression" => {
                reversed.push(ReceiverChainStep {
                    kind: ReceiverChainStepKind::Root,
                    name: "this".to_string(),
                });
                reversed.reverse();
                return (reversed.len() >= 2).then_some(reversed);
            }
            _ => return None,
        }
    }
    None
}

/// Whether `node` has a direct child of exactly this kind (an anonymous token).
fn has_child_kind(node: Node, kind: &str) -> bool {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).any(|child| child.kind() == kind);
    found
}

/// The type a literal receiver has, so `"a b".slugify()` and `1 every 3` are
/// receiver-bearing calls on `String` and `Int` and join to an extension
/// function declared on that type. A literal says its own type outright.
fn literal_receiver(node: Node, source: &str) -> Option<String> {
    let text = match node.kind() {
        // `(x as? Door).hello()`: the cast says what the receiver is.
        "parenthesized_expression" => return cast_type(node, source),
        "string_literal" => return Some("String".to_string()),
        "number_literal" => crate::treesitter::get_node_text(node, source),
        _ => return None,
    };
    let kind = if text.ends_with('L') {
        "Long"
    } else if text.starts_with("0x") || text.starts_with("0X") || text.starts_with("0b") {
        "Int"
    } else if text.contains('.') || text.ends_with(['f', 'F']) {
        "Double"
    } else {
        "Int"
    };
    Some(kind.to_string())
}

/// Every `x.apply { .. }`, `x.run { .. }` and `with(x) { .. }` lambda in the
/// file, with the written expression its `this` is, alongside the byte spans of
/// every `lambda_literal` in the file.
///
/// Walked once with an explicit stack: the tree is repository-controlled and a
/// recursive walk would spend native stack on its depth.
pub(crate) fn scope_receivers_and_lambdas(
    root: Node,
    source: &str,
) -> (Vec<ScopeReceiver>, Vec<TextRange>) {
    let mut found = Vec::new();
    let mut lambdas = Vec::new();
    let mut worklist = vec![root];
    while let Some(node) = worklist.pop() {
        if crate::treesitter::walk_deadline_passed() {
            break;
        }
        // A charged statement's lambdas are not lambdas of the file.
        if crate::treesitter::in_charged_region(node) {
            continue;
        }
        match node.kind() {
            "call_expression" => {
                if let Some(scope) = scope_function_lambda(node, source) {
                    found.push(scope);
                }
            }
            "lambda_literal" => {
                lambdas.push(TextRange {
                    start_byte: node.start_byte(),
                    end_byte: node.end_byte(),
                });
            }
            _ => {}
        }
        let mut cursor = node.walk();
        worklist.extend(node.named_children(&mut cursor));
    }
    found.sort_by_key(|scope| (scope.body_start, scope.body_end));
    lambdas.sort_by_key(|range| (range.start_byte, range.end_byte));
    (found, lambdas)
}

/// Extract structured typing facts for Kotlin functions: type-parameter lists
/// (`fun <reified T> ...`), `Class<T>` parameter bindings, and parameter types
/// of trailing function-type parameters (`(File) -> T?`).
pub(crate) fn fn_facts(symbols: &[ExtractedSymbol], root: Node, source: &str) -> Vec<KotlinFnFact> {
    let mut out = Vec::new();
    for sym in symbols {
        if crate::treesitter::walk_deadline_passed() {
            break;
        }
        if !matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
            continue;
        }
        let start = sym.span.start_byte;
        let end = sym.span.end_byte;
        if end <= start || end > source.len() {
            continue;
        }
        let Some(node) = root.descendant_for_byte_range(start, end) else {
            continue;
        };
        if node.kind() != "function_declaration" {
            continue;
        }
        if crate::treesitter::in_charged_region(node) {
            continue;
        }
        let mut type_params = Vec::new();
        let mut class_type_params = Vec::new();
        let mut lambda_param_types = Vec::new();

        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "type_parameters" => {
                    let mut tp_cur = child.walk();
                    for tp in child.named_children(&mut tp_cur) {
                        if tp.kind() == "type_parameter" {
                            let mut inner = tp.walk();
                            let found = tp
                                .named_children(&mut inner)
                                .find(|n| n.kind() == "identifier");
                            if let Some(ident) = found {
                                let name = crate::treesitter::get_node_text(ident, source);
                                if !name.is_empty() {
                                    type_params.push(name);
                                }
                            }
                        }
                    }
                }
                "function_value_parameters" => {
                    let mut p_cur = child.walk();
                    let params: Vec<Node> = child
                        .named_children(&mut p_cur)
                        .filter(|n| n.kind() == "parameter")
                        .collect();
                    for (idx, param) in params.iter().enumerate() {
                        if let Some(ty_node) = kotlin_param_type_node(*param) {
                            if let Some(tp_name) =
                                kotlin_class_type_param(ty_node, source, &type_params)
                            {
                                class_type_params.push((idx, tp_name));
                            }
                        }
                    }
                    if let Some(last_param) = params.last() {
                        if let Some(ty_node) = kotlin_param_type_node(*last_param) {
                            lambda_param_types = kotlin_function_type_params(ty_node, source);
                        }
                    }
                }
                _ => {}
            }
        }

        if !type_params.is_empty()
            || !class_type_params.is_empty()
            || !lambda_param_types.is_empty()
        {
            out.push(KotlinFnFact {
                symbol: sym.qualified_name.clone(),
                type_params,
                class_type_params,
                lambda_param_types,
            });
        }
    }
    out.sort();
    out.dedup();
    out
}

fn kotlin_param_type_node(param: Node) -> Option<Node> {
    let mut cursor = param.walk();
    let found = param.named_children(&mut cursor).find(|child| {
        matches!(
            child.kind(),
            "user_type" | "nullable_type" | "function_type" | "parenthesized_type"
        )
    });
    found
}

/// If `ty` is `Class<T>` or `KClass<T>` where `T` is in `type_params`, return `Some(T)`.
fn kotlin_class_type_param(ty: Node, source: &str, type_params: &[String]) -> Option<String> {
    let user_ty = if ty.kind() == "nullable_type" {
        ty.named_child(0)?
    } else {
        ty
    };
    if user_ty.kind() != "user_type" {
        return None;
    }
    let mut cursor = user_ty.walk();
    let mut base_name = None;
    let mut type_args = None;
    for child in user_ty.named_children(&mut cursor) {
        match child.kind() {
            "identifier" => base_name = Some(crate::treesitter::get_node_text(child, source)),
            "type_arguments" => type_args = Some(child),
            _ => {}
        }
    }
    if !matches!(base_name.as_deref(), Some("Class" | "KClass")) {
        return None;
    }
    let args = type_args?;
    let mut a_cur = args.walk();
    let projections: Vec<Node> = args
        .named_children(&mut a_cur)
        .filter(|n| n.kind() == "type_projection")
        .collect();
    if projections.len() != 1 {
        return None;
    }
    let arg_name = kotlin_user_type_bare_name(projections[0], source)?;
    type_params
        .iter()
        .any(|tp| tp == &arg_name)
        .then_some(arg_name)
}

/// Extract parameter types from a Kotlin `function_type` like `(File) -> T?`.
fn kotlin_function_type_params(mut ty: Node, source: &str) -> Vec<Option<String>> {
    while matches!(ty.kind(), "nullable_type" | "parenthesized_type") {
        let Some(inner) = ty.named_child(0) else {
            return Vec::new();
        };
        ty = inner;
    }
    if ty.kind() != "function_type" {
        return Vec::new();
    }
    let mut cursor = ty.walk();
    let Some(params_node) = ty
        .named_children(&mut cursor)
        .find(|child| child.kind() == "function_type_parameters")
    else {
        return Vec::new();
    };
    let mut p_cur = params_node.walk();
    let mut out = Vec::new();
    for child in params_node.named_children(&mut p_cur) {
        let ty_node = if child.kind() == "parameter" {
            kotlin_param_type_node(child)
        } else {
            Some(child)
        };
        out.push(ty_node.and_then(|n| kotlin_user_type_bare_name(n, source)));
    }
    out
}

fn kotlin_user_type_bare_name(node: Node, source: &str) -> Option<String> {
    let mut current = node;
    for _ in 0..4 {
        match current.kind() {
            "type_projection" | "parenthesized_type" => {
                let mut cur = current.walk();
                current = current
                    .named_children(&mut cur)
                    .find(|n| n.kind() != "type_projection_modifiers")?;
            }
            "user_type" => {
                let mut cur = current.walk();
                let name = current
                    .named_children(&mut cur)
                    .filter(|n| n.kind() == "identifier")
                    .last()?;
                let text = crate::treesitter::get_node_text(name, source);
                return (!text.is_empty()).then_some(text);
            }
            "identifier" => {
                let text = crate::treesitter::get_node_text(current, source);
                return (!text.is_empty()).then_some(text);
            }
            _ => return None,
        }
    }
    None
}

/// Extract explicit type arguments (`zqMock<ZqRepo>()`) and `T::class.java` /
/// `T::class` arguments (`zqEntry(ZqRepo::class.java)`) at Kotlin call sites.
pub(crate) fn call_type_args(root: Node, source: &str) -> Vec<KotlinCallTypeArg> {
    let mut out = Vec::new();
    let mut worklist = vec![root];
    while let Some(node) = worklist.pop() {
        if crate::treesitter::walk_deadline_passed() {
            break;
        }
        if crate::treesitter::in_charged_region(node) {
            continue;
        }
        match node.kind() {
            "call_expression" => {
                let mut type_args = Vec::new();
                let mut class_arg_types = Vec::new();
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    match child.kind() {
                        "type_arguments" => {
                            collect_kotlin_type_args(child, source, &mut type_args);
                        }
                        "call_suffix" => {
                            let mut s_cur = child.walk();
                            for sub in child.named_children(&mut s_cur) {
                                match sub.kind() {
                                    "type_arguments" => {
                                        collect_kotlin_type_args(sub, source, &mut type_args);
                                    }
                                    "value_arguments" => {
                                        collect_kotlin_class_args(
                                            sub,
                                            source,
                                            &mut class_arg_types,
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                        "value_arguments" => {
                            collect_kotlin_class_args(child, source, &mut class_arg_types);
                        }
                        _ => {}
                    }
                }
                if !type_args.is_empty() || !class_arg_types.is_empty() {
                    out.push(KotlinCallTypeArg {
                        start_byte: node.start_byte(),
                        type_args,
                        class_arg_types,
                    });
                }
            }
            // `castOrNull<Task>(x)` parsed as `(castOrNull < Task) > (x)`
            "binary_expression" => {
                if let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) {
                    if right.kind() == "parenthesized_expression"
                        && left.kind() == "binary_expression"
                        && has_child_kind(node, ">")
                        && has_child_kind(left, "<")
                    {
                        if let Some(ty_arg) = left
                            .child_by_field_name("right")
                            .and_then(|n| kotlin_user_type_bare_name(n, source))
                        {
                            out.push(KotlinCallTypeArg {
                                start_byte: node.start_byte(),
                                type_args: vec![ty_arg],
                                class_arg_types: Vec::new(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        worklist.extend(node.named_children(&mut cursor));
    }
    out.sort();
    out.dedup();
    out
}

fn collect_kotlin_type_args(node: Node, source: &str, out: &mut Vec<String>) {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "type_projection" {
            if let Some(name) = kotlin_user_type_bare_name(child, source) {
                out.push(name);
            }
        }
    }
}

fn collect_kotlin_class_args(value_args: Node, source: &str, out: &mut Vec<(usize, String)>) {
    let mut cursor = value_args.walk();
    for (idx, arg) in value_args
        .named_children(&mut cursor)
        .filter(|n| n.kind() == "value_argument")
        .enumerate()
    {
        let mut a_cur = arg.walk();
        if let Some(expr) = arg.named_children(&mut a_cur).last() {
            if let Some(class_ty) = kotlin_class_literal_type(expr, source) {
                out.push((idx, class_ty));
            }
        }
    }
}

/// Extract `ZqRepo` from `ZqRepo::class.java` or `ZqRepo::class`.
fn kotlin_class_literal_type(expr: Node, source: &str) -> Option<String> {
    let text = crate::treesitter::get_node_text(expr, source);
    let trimmed = text.trim();
    let prefix = trimmed
        .strip_suffix("::class.java")
        .or_else(|| trimmed.strip_suffix("::class"))?
        .trim();
    let bare = prefix.rsplit('.').next()?.trim();
    (!bare.is_empty()
        && bare.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && bare.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then(|| bare.to_string())
}

fn scope_function_lambda(call: Node, source: &str) -> Option<ScopeReceiver> {
    let callee = call.named_child(0)?;
    let lambda = call
        .named_child(1)
        .filter(|node| node.kind() == "annotated_lambda")?
        .named_child(0)
        .filter(|node| node.kind() == "lambda_literal")?;
    let receiver = match callee.kind() {
        // `x.apply { }` / `x.run { }`
        "navigation_expression" if callee.named_child_count() == 2 => {
            let function = callee.named_child(1)?;
            if !matches!(
                crate::treesitter::get_node_text(function, source).as_str(),
                "apply" | "run"
            ) {
                return None;
            }
            receiver_from(callee.named_child(0)?, source)?
        }
        // `with(x) { }`
        "call_expression" => {
            let function = callee.named_child(0)?;
            if function.kind() != "identifier"
                || crate::treesitter::get_node_text(function, source) != "with"
            {
                return None;
            }
            let arguments = callee.named_child(1)?;
            if arguments.named_child_count() != 1 {
                return None;
            }
            receiver_from(arguments.named_child(0)?.named_child(0)?, source)?
        }
        _ => return None,
    };
    Some(ScopeReceiver {
        body_start: lambda.start_byte(),
        body_end: lambda.end_byte(),
        receiver,
    })
}

/// The type a parenthesised `as`/`as?` cast names: `Door` in `(x as? Door)`.
fn cast_type(parenthesized: Node, source: &str) -> Option<String> {
    let cast = parenthesized.named_child(0).filter(|inner| {
        inner.kind() == "as_expression" && parenthesized.named_child_count() == 1
    })?;
    let ty = cast.child_by_field_name("right")?;
    if ty.kind() != "user_type" {
        return None;
    }
    let mut cursor = ty.walk();
    let name = ty
        .named_children(&mut cursor)
        .filter(|child| child.kind() == "identifier")
        .last()?;
    Some(crate::treesitter::get_node_text(name, source))
}
