//! What the index keeps of a file whose contents are credentials.
//!
//! DevCouncil's write gate refuses every path in `policy.SecretPathPatterns`,
//! and its read gate refuses to show their bytes, because a value that enters
//! a model's context cannot be redacted afterwards. The index used to be a way
//! round both: `devmap literals AKIA` returned the key from `credentials/`, and
//! `devmap ask --evidence` printed `secrets/` source verbatim, and both values
//! sat at rest in the store, which is copied between worktrees.
//!
//! A secret file is still indexed — its symbols, calls and edges are structure,
//! and a caller asking where `load_prod_database_password` lives deserves the
//! answer — but every *value* it writes is replaced here, once, before the
//! extraction reaches the cache, the store or any query. Readers that show
//! source text from disk ask [`is_secret_path`] themselves and mark what they
//! withheld with [`WITHHELD_SECRET_PATH`].

use std::borrow::Cow;

use crate::model::Extraction;
use crate::quoted::{redact_string_contents, withhold_string_contents, PASSES};

/// The `withheld` marker a query answer carries for an item whose value or
/// source span was not shown because its file is a secret path.
pub const WITHHELD_SECRET_PATH: &str = "secret_path";

/// What a literal of an ordinary file is stored as when it was cut at a length:
/// a credential that was cut has lost the shape it is known by.
pub(crate) const WITHHELD_CUT_LITERAL: &str = "<withheld: cut>";

/// What a string literal in a secret file is stored and reported as.
///
/// A constant rather than a dropped row, so `devmap literals` can still say
/// that a secret file writes a literal at that line, and nothing about what.
pub const WITHHELD_LITERAL_VALUE: &str = "<withheld: secret_path>";

/// Whether `path` is one of `policy.SecretPathPatterns`. See
/// [`dc_glob::is_secret_path`], which owns the list and its Go parity check.
pub fn is_secret_path(path: &str) -> bool {
    dc_glob::is_secret_path(path)
}

/// The text the index may keep, or show, for a string literal `value` written
/// in `path`.
///
/// A secret file's literal is [`WITHHELD_LITERAL_VALUE`], whatever it says.
/// Anywhere else a literal keeps its text unless it carries a credential shape
/// `dc-redact` recognises — an AWS key id in `config/settings.py` is as much a
/// credential as one under `credentials/` — and then it keeps that shape's
/// identifying prefix and length and nothing more, the rendering every secret
/// gate in the harness reports. One owner, asked by the extractor before a
/// value is stored and by `literals` before one is shown, so a store written
/// before this rule answers the same way a fresh one does.
pub fn literal_value_for<'a>(path: &str, value: &'a str) -> Cow<'a, str> {
    kept_literal_value(is_secret_path(path), value)
}

/// [`literal_value_for`] with the path already classified, so a file's
/// literals ask about its path once rather than once each.
fn kept_literal_value(secret: bool, value: &str) -> Cow<'_, str> {
    if secret {
        Cow::Borrowed(WITHHELD_LITERAL_VALUE)
    } else if dc_redact::contains_secret(value) {
        Cow::Owned(dc_redact::redact_secrets(value))
    } else {
        Cow::Borrowed(value)
    }
}

/// What a text of an extraction is, which decides how much of it is kept.
#[derive(Clone, Copy)]
enum Text {
    /// Which file this is about, or a fixed word of the index. Kept.
    Identity,
    /// A string literal's value, or a text made from one.
    Value,
    /// A path the code is wired by, the key of an object, or the index's own
    /// words. It is structure even in a secret file, and loses only a
    /// credential shape.
    Path,
    /// What code is called. It is kept like a path, unless it is written as an
    /// expression with a string literal in it: a computed method name.
    Name,
    /// The module an import names. It is kept like a path, unless it is written
    /// as an expression: `require(connect("..").path)`.
    Specifier,
    /// A whole import statement. It is [`Text::Source`] where the resolver reads
    /// it. A secret file in any other language keeps the module's name instead:
    /// what else such a statement says can be a value, with or without quotes.
    Statement,
    /// Why code counts as used, in the index's own words. Where it quotes code,
    /// it is source text.
    Reason,
    /// The verb of a route or of a client call. It is read from a string, which
    /// can say anything, so a secret file keeps only the words of [`VERBS`].
    Verb,
    /// Text kept as the source wrote it. The rule holds inside its string
    /// literals, and what is outside them is structure.
    Source,
    /// A field [`kind_of`] doesn't name. A secret file keeps nothing of it.
    Unlisted,
}

/// The verbs a route or a client call can state. `ANY` stands for one that is
/// not known.
const VERBS: [&str; 10] = [
    "ANY", "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT",
];

/// What a secret file keeps of `verb`.
pub(crate) fn known_verb(verb: &str) -> &str {
    if verb.is_empty() || VERBS.contains(&verb) {
        verb
    } else {
        VERBS[0]
    }
}

/// The languages whose import statements the resolver reads: Rust's `mod`,
/// `pub` and `super`, and the `static` and the backticks of the JVM's.
const READS_IMPORTS: &[&str] = &["java", "kotlin", "rust"];

const QUOTES: [char; 3] = ['"', '\'', '`'];

/// What the text at `field` is, somewhere under the extraction's `list`.
///
/// `field` is the name of a field or of an enum's variant. Every one that can
/// hold a text is named here, and `every_text_of_the_model_is_listed` fails for
/// one that is not. Until it is, a secret file keeps nothing of it.
fn kind_of(list: &str, field: &str) -> Text {
    match (list, field) {
        ("literals" | "go_binary_hints", "value") | ("http_client_calls", "url") => Text::Value,
        ("js_objects" | "structural_shapes", "value" | "key" | "properties" | "parts")
        | ("js_objects", "name" | "alias_of" | "Inline" | "Opaque" | "Spread")
        | (
            "structural_shapes",
            "name" | "context_name" | "type_name" | "members" | "member" | "base" | "callee"
            | "expr" | "init" | "Call" | "Object" | "Ident",
        ) => Text::Path,
        (
            "go_facts",
            "Addr" | "Alias" | "Array" | "Assert" | "Chan" | "Composite" | "Defined" | "Expr"
            | "Ident" | "Index" | "Map" | "Ptr" | "Recv" | "Selector" | "Slice" | "Star" | "Type"
            | "arg0" | "args" | "embeds" | "fun" | "over" | "params" | "pkg" | "recv" | "results"
            | "source" | "targs" | "ty",
        ) => Text::Source,
        (_, field) => match field {
            "file_path" | "language" | "content_hash" | "declaration_hash" | "kind" => {
                Text::Identity
            }
            // The index's own words.
            "engine" | "parse_outcome" | "grammar" | "requested_language" | "kernel_language"
            | "access_mode" | "receiver_kind" | "receiver_dom_type" | "dom_type" | "block_kind"
            | "source_kind" | "framework" => Text::Identity,
            "reason" | "diagnostics" => Text::Path,
            "details" => Text::Reason,
            "command_literal" | "docstring" => Text::Value,
            "path_pattern" | "asset_path" => Text::Path,
            "http_method" | "verb" => Text::Verb,
            "module_specifier" => Text::Specifier,
            "raw_import" => Text::Statement,
            // A symbol's name is written in many fields and joined on across
            // them, so all of them follow one rule.
            "name"
            | "qualified_name"
            | "callee_name"
            | "exported_name"
            | "local_name"
            | "handler_name"
            | "interface_name"
            | "type_name"
            | "method_name"
            | "owner_name"
            | "owner_qualified_name"
            | "enclosing_name"
            | "enclosing_qualified_name"
            | "companion_name"
            | "fixture_name"
            | "param_names"
            | "imported_names"
            | "local_names"
            | "go_member_names"
            | "caller_symbol"
            | "parent_symbol"
            | "enclosing_symbol"
            | "target_symbol"
            | "symbol"
            | "function_qname"
            | "target_qname"
            | "scope"
            | "scope_locals"
            | "owner" => Text::Name,
            // Types, receivers and the like, as the source writes them.
            "signature"
            | "return_type"
            | "php_namespace"
            | "go_package"
            | "jvm_package"
            | "csharp_project_root"
            | "alias"
            | "alias_target"
            | "receiver_expr"
            | "receiver"
            | "segments"
            | "assigned_to"
            | "qualifier"
            | "expression"
            | "type_params"
            | "class_type_params"
            | "lambda_param_types"
            | "type_args"
            | "class_arg_types"
            | "payload_type"
            | "target"
            | "targets"
            | "target_path"
            | "method"
            | "item_macros"
            | "restricted_visibility"
            | "defined"
            | "macro_use_mods"
            | "declares"
            | "module"
            | "trait_path"
            | "rust_inline_modules"
            | "rust_deref_targets"
            | "rust_blanket_impl_params"
            | "declared_type"
            | "initializer"
            | "held_by"
            | "element_of"
            | "holds"
            | "invokes"
            | "plain_arguments"
            | "lambda_param_of"
            | "name_prefix"
            | "private_members"
            | "interface_static_methods"
            | "tu_private_statics"
            | "spelling"
            | "supertype"
            | "enclosing_namespace"
            | "path"
            | "attribute"
            | "callee"
            | "elements"
            | "local"
            | "call"
            | "command_expr" => Text::Source,
            _ => Text::Unlisted,
        },
    }
}

/// How one file's texts are kept: by whether its path is a secret one, and by
/// the language its expressions are written in.
struct Rule<'a> {
    secret: bool,
    path: &'a str,
    language: &'a str,
}

/// Whether `text` has a credential shape that is not a long name made of words.
///
/// Some shapes are a short prefix and a length, which a name can meet:
/// `r8_receiver_with_import_of_same_named_class_in_same_file`. A random token
/// of that length has a digit or a capital letter in it.
fn holds_credential(text: &str) -> bool {
    if !dc_redact::contains_secret(text) {
        return false;
    }
    let part_of_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut rest = String::with_capacity(text.len());
    for run in text.split_inclusive(|c| !part_of_name(c)) {
        let name = run.trim_end_matches(|c| !part_of_name(c));
        let words = name
            .bytes()
            .skip(3)
            .all(|b| b.is_ascii_lowercase() || b == b'_');
        if words && dc_redact::contains_secret(name) {
            rest.push('x');
            rest.push_str(&run[name.len()..]);
        } else {
            rest.push_str(run);
        }
    }
    dc_redact::contains_secret(&rest)
}

/// A sentence of the index with the code it quotes replaced. A value can look
/// like a name, so what it looks like doesn't matter. Such code can hold the
/// quotes the sentence puts around it, so all from the first quote to the last
/// one is taken for it.
fn withhold_quoted_code(text: &str) -> Cow<'_, str> {
    let Some(first) = text.find(QUOTES) else {
        return Cow::Borrowed(text);
    };
    let last = text.rfind(QUOTES).filter(|last| *last > first);
    let code = &text[first + 1..last.unwrap_or(text.len())];
    if code == WITHHELD_LITERAL_VALUE {
        return Cow::Borrowed(text);
    }
    let after = last.map_or("", |last| &text[last..]);
    Cow::Owned(format!(
        "{}{WITHHELD_LITERAL_VALUE}{after}",
        &text[..=first]
    ))
}

/// Whether the module an import names is written as an expression and not as
/// the one word it is otherwise.
fn is_expression(specifier: &str) -> bool {
    specifier.contains(QUOTES)
        || specifier.contains(char::is_whitespace)
        || (specifier.contains("/*") && specifier.contains("*/"))
}

impl Rule<'_> {
    /// What is kept of `text`, or `None` for all of it. Judging that again
    /// changes nothing.
    fn kept(&self, kind: Text, text: &str) -> Option<String> {
        self.settled(text, |text| self.judged(kind, text))
    }

    fn settled(&self, text: &str, judge: impl Fn(&str) -> Option<String>) -> Option<String> {
        let mut now = None;
        for _ in 0..PASSES {
            match judge(now.as_deref().unwrap_or(text)) {
                Some(next) => now = Some(next),
                None => return now,
            }
        }
        let all = if self.secret {
            WITHHELD_LITERAL_VALUE
        } else {
            WITHHELD_CUT_LITERAL
        };
        Some(all.to_string())
    }

    fn judged(&self, kind: Text, text: &str) -> Option<String> {
        // A qualified name starts with the file's path, which can hold a quote.
        if let (Text::Name, Some(name)) = (&kind, text.strip_prefix(self.path)) {
            if !name.is_empty() && !self.path.is_empty() {
                let kept = self.kept(Text::Name, name)?;
                return Some(format!("{}{kept}", self.path));
            }
        }
        let kind = match kind {
            Text::Name if text.contains(['(', '[']) && text.contains(QUOTES) => Text::Source,
            Text::Reason if !self.secret => Text::Source,
            Text::Statement if !self.secret || READS_IMPORTS.contains(&self.language) => {
                Text::Source
            }
            // What is left of an expression may start inside one of its literals,
            // and nothing then tells the outside from the inside.
            Text::Specifier | Text::Statement
                if self.secret
                    && !READS_IMPORTS.contains(&self.language)
                    && text.contains(QUOTES) =>
            {
                Text::Unlisted
            }
            Text::Specifier | Text::Statement if is_expression(text) => Text::Source,
            Text::Unlisted | Text::Verb if !self.secret => Text::Source,
            kind => kind,
        };
        let kept = match kind {
            Text::Identity => return None,
            Text::Value | Text::Unlisted => kept_literal_value(self.secret, text),
            Text::Source if self.secret => withhold_string_contents(self.language, text),
            Text::Source => redact_string_contents(self.language, text),
            Text::Reason => withhold_quoted_code(text),
            Text::Verb => Cow::Borrowed(known_verb(text)),
            Text::Name | Text::Path | Text::Specifier | Text::Statement => Cow::Borrowed(text),
        };
        let kept = if holds_credential(&kept) {
            Cow::Owned(dc_redact::redact_secrets(&kept))
        } else {
            kept
        };
        (kept != text).then(|| kept.into_owned())
    }

    /// Applies the rule to every text under `value`. Returns whether one changed.
    fn texts(&self, list: &str, field: &str, value: &mut serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(text) => {
                let kept = self.kept(kind_of(list, field), text);
                kept.map(|kept| *text = kept).is_some()
            }
            serde_json::Value::Array(items) => items.iter_mut().fold(false, |changed, item| {
                self.texts(list, field, item) | changed
            }),
            serde_json::Value::Object(fields) => {
                fields.iter_mut().fold(false, |changed, (key, item)| {
                    let list = if list.is_empty() { key.as_str() } else { list };
                    self.texts(list, key, item) | changed
                })
            }
            _ => false,
        }
    }

    /// Applies the rule to an extraction as stored. Returns whether it changed.
    ///
    /// The references made from string text (a selector string, an
    /// identifier-shaped literal read as a runtime entry name) have the literal
    /// as their `name`, so they follow it: dropped from a secret file, and
    /// dropped elsewhere when the name carries a credential shape. A secret file
    /// also loses its docstrings, which are its own prose.
    fn extraction(&self, payload: &mut serde_json::Value) -> bool {
        let mut changed = false;
        // A decorator's line is any line that starts like one, also inside a
        // string or a comment, so nothing in it is known to be code.
        for note in rows(payload, "wiring").filter(|_| self.secret) {
            if note.get("kind").and_then(|kind| kind.as_str()) != Some("FrameworkDecorator") {
                continue;
            }
            if let Some(line) = note.get_mut("details") {
                if line.as_str() != Some(WITHHELD_LITERAL_VALUE) {
                    *line = serde_json::Value::from(WITHHELD_LITERAL_VALUE);
                    changed = true;
                }
            }
        }
        if self.secret && !READS_IMPORTS.contains(&self.language) {
            for import in rows(payload, "imports") {
                let specifier = import.get("module_specifier").and_then(|s| s.as_str());
                let kept = specifier.map(|specifier| {
                    let kept = self.kept(Text::Specifier, specifier);
                    kept.unwrap_or_else(|| specifier.to_string())
                });
                let kept = serde_json::Value::from(kept.unwrap_or_default());
                if let Some(raw) = import.get_mut("raw_import").filter(|raw| **raw != kept) {
                    *raw = kept;
                    changed = true;
                }
            }
        }
        if let Some(references) = payload.get_mut("references").and_then(|v| v.as_array_mut()) {
            let before = references.len();
            references.retain(|reference| {
                let text = |field| reference.get(field).and_then(|value| value.as_str());
                !matches!(text("kind"), Some("EntryName" | "Selector"))
                    || !(self.secret || text("name").is_some_and(dc_redact::contains_secret))
            });
            changed |= references.len() != before;
        }
        let names: Vec<String> = rows(payload, "symbols")
            .filter_map(|symbol| {
                let name = symbol.get("name")?.as_str()?;
                let kept = self.kept(kind_of("symbols", "name"), name);
                Some(kept.unwrap_or_else(|| name.to_string()))
            })
            .collect();
        for site in rows(payload, "dynamic_dispatch") {
            // The prefix of a method this file declares is a name the index
            // holds anyway. Without its prefix the site stays, as one that can
            // call anything.
            let keep = site
                .get("name_prefix")
                .and_then(|prefix| prefix.as_str())
                .is_none_or(|prefix| {
                    self.kept(kind_of("dynamic_dispatch", "name_prefix"), prefix)
                        .is_none()
                        && (!self.secret
                            || prefix.is_empty()
                            || names.iter().any(|name| name.starts_with(prefix)))
                });
            if let (false, Some(site)) = (keep, site.as_object_mut()) {
                site.remove("name_prefix");
                site.remove("name_is_literal");
                changed = true;
            }
        }
        if self.secret {
            for symbol in rows(payload, "symbols") {
                if let Some(docstring) = symbol.get_mut("docstring").filter(|d| !d.is_null()) {
                    *docstring = serde_json::Value::Null;
                    changed = true;
                }
            }
        }
        self.texts("", "", payload) | changed
    }
}

/// Replaces the credential values an extraction carries.
///
/// Every text in it is decided by [`kind_of`], over the extraction as it is
/// stored, and one that isn't named there is withheld, so none can be forgotten. Symbols, spans, calls and references
/// are kept: they say where code is, not what a credential is.
///
/// `source` is the file's text where the caller has it. Without a credential
/// shape in the source or in a literal, an ordinary file has nothing to redact,
/// and only that is checked.
pub fn withhold_secret_values(extraction: &mut Extraction, source: Option<&str>) {
    let secret = is_secret_path(&extraction.file_path);
    let shaped = || {
        // No credential is as short as most lines are.
        let holds = |line: &str| line.len() >= 8 && dc_redact::contains_secret(line);
        source.is_some_and(|source| source.lines().any(holds))
            || extraction
                .literals
                .iter()
                .any(|literal| dc_redact::contains_secret(&literal.value))
    };
    if !secret && !shaped() {
        return;
    }
    // The file's own text, which no durable copy keeps.
    let source_code = extraction.source_code.take();
    let (path, language) = (extraction.file_path.clone(), extraction.language.clone());
    let rule = Rule {
        secret,
        path: &path,
        language: &language,
    };
    let mut stored = serde_json::to_value(&*extraction).expect("an extraction is stored as JSON");
    if rule.extraction(&mut stored) {
        let before = std::mem::replace(
            extraction,
            serde_json::from_value(stored).expect("an extraction is read back from JSON"),
        );
        // The one field that is only kept in memory. No symbol is dropped.
        for (symbol, before) in extraction.symbols.iter_mut().zip(before.symbols) {
            symbol.declaration_hash = before.declaration_hash;
        }
    }
    extraction.source_code = source_code;
}

/// The rows of `payload` under `name`, or none.
fn rows<'a>(
    payload: &'a mut serde_json::Value,
    name: &str,
) -> impl Iterator<Item = &'a mut serde_json::Value> {
    payload
        .get_mut(name)
        .and_then(|rows| rows.as_array_mut())
        .into_iter()
        .flatten()
}

/// [`withhold_secret_values`] for a secret file's payload as stored JSON.
///
/// For the store's own scrub of payload rows written before values were
/// withheld, which may come from an older payload schema this build cannot
/// deserialize into an [`Extraction`]. Returns whether anything changed. A file
/// that is not a secret path is left untouched: its literals' credential shapes
/// are redacted when the file is next extracted, and at query time until then.
pub fn withhold_secret_values_json(path: &str, payload: &mut serde_json::Value) -> bool {
    is_secret_path(path) && withhold_values_json(path, payload)
}

/// [`withhold_secret_values_json`] whatever `path` says: every file is taken
/// for a secret one, for a copy of the index that is to hold no literals.
pub fn withhold_values_json(path: &str, payload: &mut serde_json::Value) -> bool {
    let language = payload
        .get("language")
        .and_then(|language| language.as_str())
        .unwrap_or_default()
        .to_string();
    Rule {
        secret: true,
        path,
        language: &language,
    }
    .extraction(payload)
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::model::ReferenceKind;

    /// Values in the shapes the audit planted: an AWS key id, a GitHub token,
    /// a Slack bot token, and a bare password no vendor shape describes.
    const PLANTED: &[&str] = &[
        "AKIAIOSFODNN7EXAMPLQ",
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
        "xoxb-123456789012-abcdefghijkl",
        "hunter2",
    ];

    const SOURCE: &str = r#"AWS_KEY = "AKIAIOSFODNN7EXAMPLQ"
GH_TOKEN = "ghp_abcdefghijklmnopqrstuvwxyz0123456789"


def load_prod_database_password():
    """The production password is hunter2."""
    return "hunter2"


def slack():
    return "xoxb-123456789012-abcdefghijkl"
"#;

    fn carries_planted(text: &str) -> Option<&'static str> {
        PLANTED.iter().copied().find(|value| text.contains(value))
    }

    #[test]
    fn a_secret_file_is_indexed_with_every_value_withheld() {
        for path in [
            "secrets/db.py",
            "credentials/aws.py",
            "deploy/secrets/db.py",
        ] {
            let extraction = crate::extract_file(path, SOURCE);
            assert!(
                extraction
                    .symbols
                    .iter()
                    .any(|symbol| symbol.name == "load_prod_database_password"),
                "{path}: the structure is still indexed"
            );
            assert!(!extraction.literals.is_empty(), "{path}: sites are kept");
            for literal in &extraction.literals {
                assert_eq!(literal.value, WITHHELD_LITERAL_VALUE, "{path}");
            }
            assert!(extraction.symbols.iter().all(|s| s.docstring.is_none()));
            assert!(!extraction.references.iter().any(|reference| matches!(
                reference.kind,
                ReferenceKind::EntryName | ReferenceKind::Selector
            )));
            let mut durable = extraction.for_durable_store();
            durable.source_code = None;
            let stored = serde_json::to_string(&durable).unwrap();
            assert_eq!(carries_planted(&stored), None, "{path}: {stored}");
        }
    }

    #[test]
    fn an_ordinary_file_keeps_its_literals_but_not_credential_shapes() {
        let extraction = crate::extract_file("config/settings.py", SOURCE);
        let values: Vec<&str> = extraction
            .literals
            .iter()
            .map(|l| l.value.as_str())
            .collect();
        assert!(
            values.contains(&"hunter2"),
            "a plain string is kept: {values:?}"
        );
        let mut durable = extraction.for_durable_store();
        durable.source_code = None;
        let stored = serde_json::to_string(&durable).unwrap();
        for shaped in &PLANTED[..3] {
            assert!(!stored.contains(shaped), "{shaped} survived: {stored}");
        }
        assert!(
            values
                .iter()
                .any(|value| value.starts_with("AKIA") && value.contains("chars")),
            "the redaction keeps the identifying prefix: {values:?}"
        );
    }

    /// An extraction that never passed through `extract_file` — a cache row
    /// written before values were withheld — is withheld on its way to disk.
    #[test]
    fn a_durable_copy_is_withheld_whatever_produced_the_extraction() {
        let mut raw = crate::extract_file("src/db.py", SOURCE);
        raw.file_path = "secrets/db.py".to_string();
        assert!(raw.literals.iter().any(|l| l.value == "hunter2"));
        let durable = raw.for_durable_store();
        assert!(durable
            .literals
            .iter()
            .all(|l| l.value == WITHHELD_LITERAL_VALUE));
    }

    /// The JSON form the store's scrub applies to old payload rows says what
    /// the struct form says, for every field either one touches.
    #[test]
    fn the_json_scrub_agrees_with_the_struct_scrub() {
        let mut raw = crate::extract_file("src/db.py", SOURCE);
        raw.file_path = "secrets/db.py".to_string();
        // A stored payload never carries the source text.
        raw.source_code = None;
        let mut json = serde_json::to_value(&raw).unwrap();
        assert!(withhold_secret_values_json(&raw.file_path, &mut json));
        assert!(
            !withhold_secret_values_json(&raw.file_path, &mut json),
            "idempotent"
        );
        withhold_secret_values(&mut raw, None);
        let structured = serde_json::to_value(&raw).unwrap();
        let empty = serde_json::Value::Array(Vec::new());
        for field in ["literals", "symbols", "references"] {
            assert_eq!(
                json.get(field).unwrap_or(&empty),
                structured.get(field).unwrap_or(&empty),
                "{field}"
            );
        }
        assert_eq!(carries_planted(&json.to_string()), None);

        let mut ordinary = serde_json::to_value(crate::extract_file("src/db.py", SOURCE)).unwrap();
        assert!(!withhold_secret_values_json("src/db.py", &mut ordinary));
    }

    /// The literal rule holds for expressions kept as source text.
    #[test]
    fn expression_text_follows_the_literal_rule() {
        let source = r#"
pub fn show() {
    println!("{}", connect("hunter2").status);
    let host = "hunter2".to_string().len();
    let plain = pool.first.status;
    println!("{}", pool.second.status);
}
"#;
        let mut raw = crate::extract_file("src/db.rs", source);
        let holds = |extraction: &Extraction| {
            extraction
                .references
                .iter()
                .filter_map(|r| r.receiver_expr.as_deref())
                .any(|receiver| receiver.contains("hunter2"))
        };
        assert!(holds(&raw), "premise: the macro read keeps its receiver");
        raw.file_path = "secrets/db.rs".to_string();
        raw.source_code = None;
        let mut json = serde_json::to_value(&raw).unwrap();
        assert!(withhold_secret_values_json(&raw.file_path, &mut json));
        assert!(!withhold_secret_values_json(&raw.file_path, &mut json));
        withhold_secret_values(&mut raw, None);
        let structured = serde_json::to_value(&raw).unwrap();
        for field in ["calls", "references", "local_bindings"] {
            assert_eq!(json.get(field), structured.get(field), "{field}");
        }
        assert_eq!(carries_planted(&json.to_string()), None);
        assert!(
            raw.references
                .iter()
                .any(|r| r.receiver_expr.as_deref() == Some("pool.second")),
            "a receiver that quotes nothing is structure and stays"
        );

        let shaped = source.replace("hunter2", PLANTED[0]);
        let mut ordinary = crate::extract_file("src/db.rs", &shaped).for_durable_store();
        ordinary.source_code = None;
        let stored = serde_json::to_string(&ordinary).unwrap();
        assert!(
            !stored.contains(PLANTED[0]),
            "a credential shape is redacted"
        );
    }

    /// Every place in `value` whose text holds `needle`, as `path = text`.
    fn holding(value: &serde_json::Value, at: &str, needle: &str, found: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) if text.contains(needle) => {
                found.push(format!("{at} = {text}"));
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    holding(item, &format!("{at}[]"), needle, found);
                }
            }
            serde_json::Value::Object(fields) => {
                for (key, item) in fields {
                    if key.contains(needle) {
                        found.push(format!("{at} key {key}"));
                    }
                    holding(item, &format!("{at}.{key}"), needle, found);
                }
            }
            _ => {}
        }
    }

    /// Ways to write a string where the index keeps more than the literal row.
    /// `~` stands for the value.
    const WRITTEN: &[(&str, &str)] = &[
        ("java", "class C { void f() { var a = open(\"~\").run(); new K(\"~\").go(); g(open(\"~\").size); } }"),
        ("java", "class C { @Named(\"~\") String k = \"~\"; String s = open(\"~\").text(); }"),
        ("kt", "fun f(x: String = \"~\") { val a = open(\"~\").run(); m[\"~\"].go(); open(\"\"\"~\"\"\").run() }"),
        ("cs", "class C { [Named(\"~\")] void F(string x = \"~\") { var a = Open(\"~\").Run(); m[@\"~\"].Go(); new K($\"{x}~\").Go(); } }"),
        ("php", "<?php function f($x = '~') { $a = open('~')->run(); $m[\"~\"]->go(); K::of('~')->go(); }"),
        ("rb", "def f(x = '~')\n  a = open('~').run(1)\n  m[:k]['~'].go(1)\n  open(%q(~)).run(1)\n  send('~')\nend\n"),
        ("swift", "func f(x: String = \"~\") { let a = open(\"~\").run(); m[\"~\"]!.go(); open(#\"~\"#).run() }"),
        ("lua", "function f() local a = open('~'):run() m['~']:go() open([[~]]):run() end"),
        ("dart", "void f({String x = '~'}) { var a = open('~').run(); m['~'].go(); }"),
        ("scala", "object O { def f(x: String = \"~\") = { new K(\"~\").run(); m(\"~\").go() } }"),
        ("py", "def f(o, x='~'):\n    a = open('~').run()\n    o['~'].go()\n    getattr(o, '~')()\n    b = f'{o}~'.strip()\n    return open('~').size\n"),
        ("py", "class K:\n    kind: str = '~'\n    def g(self):\n        return getattr(self, '~')()\nT = {'~': 1}\n"),
        ("py", "import subprocess\n@mark('~')\ndef f():\n    subprocess.run(['~', 'x'])\n    subprocess.run('~')\n"),
        ("ts", "export function f(x = '~') { const a = open('~').run(); m['~'].go(); return open(`~`).size; }"),
        ("ts", "type T = '~' | 'b'; export function f(x: '~'): '~' { const y: '~' = '~'; return y; }"),
        ("ts", "app.get('/x', auth('~'), (req, res) => {}); fetch('https://h.example/?k=~');"),
        ("ts", "export const o = { k: '~', f: open('~').run }; export const p = open('~').make();"),
        ("js", "const cp = require('child_process'); cp.execSync('~'); cp.spawn('~', []); open('~').run();"),
        ("rs", "fn f() { let a = open(\"~\").run(); m[\"~\"].go(); println!(\"{}\", open(\"~\").size); \"~\".len(); }"),
        ("rs", "fn f() { let b = K::new(\"~\").run(); vec![open(r#\"~\"#).size]; Command::new(\"~\").spawn(); }"),
        ("go", "package p\nconst K = \"~\"\nfunc f() { a := open(\"~\").Run(); m[\"~\"].Go(); exec.Command(\"~\").Run(); open(`~`).Go(); _ = a }"),
        ("cpp", "void f(const char* x = \"~\") { auto a = open(\"~\").run(); m[\"~\"].go(); open(R\"(~)\").run(); }"),
        ("c", "#define K \"~\"\nvoid f(void) { open(\"~\")->run(1); }"),
        ("py", "@app.route('/x', key='~')\ndef f():\n    return 1\n"),
        ("cs", "class C { void F() { Open(@\"C:\\\", \"~\").Run(); } }"),
        ("ts", "function f() { open(/\"/, '~').run(); open(/* don't */ \"it's ~\").run(); }"),
        ("ts", "export * from './x'; export const s: Writable<'~'> = writable<'~'>('~');"),
        ("svelte", "<script lang=\"ts\">\nimport { writable } from 'svelte/store';\nconst s = writable<'~' | 'b'>('~');\nlet a = open('~').run();\n</script>\n<p>{$s}</p>\n"),
        ("cpp", "void f() { g<'x'>(\"~\"); auto a = h<K>(\"~\").run(); }"),
        ("kt", "typealias T = K\nfun g() { listOf<K>(open(\"~\")).map { it.run(\"~\") } }"),
        ("php", "<?php function f() { open(<<<EOT\n~\nEOT)->run(); }"),
        ("rb", "def f\n  open(<<~EOS\n    ~\n  EOS\n  ).run(1)\nend\n"),
        ("kt", "fun f() { with(open(\"~\")) { run() }; open(\"~\").apply { go() }; open(\"~\").let { it.run() } }"),
        ("ts", "open('~').create({ run() {}, get: () => 1 }); reg(open('~'), { go() {} });"),
        ("ts", "class K { [open('~').id]() {} }"),
        ("py", "@reg.a['~']\ndef f(x=Depends(open('~'))):\n    return x\n"),
        ("rs", "fn f() { let v = json!({ \"body\": r#\"{\"password\":\"moon.~\"}\"#, \"b\": r\"C:\\\", \"c\": \"~.x\" }); }"),
        ("rs", "fn f() { emit!({ r#\"a \"k.~(1)\" b\"# => 1 }); }"),
        ("ts", "function f(/* ~ */ x: number, // ~\n y: string) { open(/* ~ */ x).run(); }"),
        ("py", "def f(x,  # ~\n      y):\n    return open(x,  # ~\n      y).run()\n"),
        ("rs", "fn f(x: u8 /* ~ */) { open(x /* ~ */).run(); }"),
        ("ts", "class K { @dec() [open('~').id]() { this.x(); } }"),
        ("py", "@app.get(x)  # ~\ndef f():\n    return g()\n"),
        ("py", "import pytest\n@pytest.fixture\ndef one():\n    return open('~')\n@pytest.mark.parametrize('one', ['~'])\ndef test_one(one):\n    return one.x\n"),
        ("nix", "{ f }: (f ''~'').y z\n"),
        ("mk", "deploy: TOKEN = ~\n\techo ~\n"),
        ("hs", "f = open \"~\" 1 -- ~\n"),
        ("sh", "f() { K='~' run \"~\"; }\n"),
        ("ts", "\"~\".concat({ toString() { return x; } });\nsql`~`.run({ go() {} });"),
    ];

    /// The same for import statements, which say more than the module they name.
    const IMPORTS: &[(&str, &str)] = &[
        (
            "tf",
            "module \"db\" {\n  source = \"./db\"\n  password = \"~\"\n}\n",
        ),
        ("sh", "source ./env.sh ~\n"),
        ("ps1", ". ./env.ps1 ~\nImport-Module Db -ArgumentList ~\n"),
        ("r", "source(\"db.R\", \"~\")\nlibrary(db, \"~\")\n"),
        (
            "py",
            "import runpy\nrunpy.run_path(\"t.py\", init_globals={\"TOKEN\": \"~\"})\n",
        ),
        ("py", "from a import (  # ~\n    b)\nimport c  # ~\n"),
        ("js", "const a = require(connect('~').path);\n"),
        ("js", "const a = require(b /* ~ */ + c);\n"),
        ("js", "const a = require(\"a\" + connect(\"~\") + \"b\");\nimport('a' + '~' + 'b');\n"),
        (
            "ts",
            "import { a /* ~ */ } from './a';\nexport { b /* ~ */ } from './b';\n",
        ),
        ("rb", "require 'a' # ~\nrequire_relative('b') if ENV['~']\n"),
        ("php", "<?php use A\\B /* ~ */; require 'c.php' . '~';\n"),
        ("js", "import(/* ~ */ \"./a\");\nrequire(//~\n './b');\n"),
        ("java", "import /* ~ */ a.B;\nclass C {}\n"),
        ("java", "import static /* ~ */ a.B.c;\nclass C {}\n"),
        ("kt", "import a.b /* ~ */ as c\nclass C\n"),
        ("scala", "import a.b /* ~ */\nclass C\n"),
        ("swift", "import /* ~ */ Db\n"),
        ("cs", "using /* ~ */ A.B;\nclass C {}\n"),
        ("go", "package p\nimport ( a \"b/a\" /* ~ */ )\n"),
        ("c", "#include \"a.h\" /* ~ */\n"),
        ("rs", "#[cfg(feature = \"~\")]\nmod a;\n#[cfg_attr(x, doc = \"~\")]\nmod d; // ~\nuse /* ~ */ b::c; // ~\n"),
        ("lua", "local a = require('a' --[[ ~ ]])\n"),
        ("dart", "import 'a.dart' /* ~ */ as a;\n"),
        ("nix", "{ a = import ./a.nix \"~\"; }\n"),
        ("proto", "syntax = \"proto3\";\nimport \"a.proto\"; // ~\n"),
        ("sol", "import {A /* ~ */} from \"./a.sol\";\n"),
        ("erl", "-module(a).\n-include(\"a.hrl\"). % ~\n"),
    ];

    /// No text of a secret file's string literals is left anywhere in its
    /// extraction, and no credential shape in an ordinary file's. The whole
    /// document is searched, so a field added later is covered.
    #[test]
    fn no_field_keeps_what_a_string_literal_says() {
        let plain = ["zebra", "moon", "417"].join("-");
        let named = ["zebra", "moon", "417"].join("_");
        let shaped = PLANTED[0];
        let mut found = Vec::new();
        for (extension, written) in WRITTEN.iter().chain(IMPORTS) {
            for (path, value) in [
                (format!("secrets/a.{extension}"), plain.as_str()),
                (format!("secrets/a.{extension}"), named.as_str()),
                (format!("src/a.{extension}"), shaped),
            ] {
                let source = written.replace('~', value);
                let mut kept = crate::extract_file(&path, &source).for_durable_store();
                kept.source_code = None;
                let json = serde_json::to_value(&kept).unwrap();
                holding(&json, &path, value, &mut found);

                // The JSON form, over the extraction as it was before the rule.
                let mut raw = crate::extract_file_unfiltered(
                    &path,
                    &source,
                    std::time::Duration::from_secs(30),
                );
                raw.source_code = None;
                let mut scrubbed = serde_json::to_value(&raw).unwrap();
                if withhold_secret_values_json(&path, &mut scrubbed) {
                    assert!(!withhold_secret_values_json(&path, &mut scrubbed), "{path}");
                    withhold_secret_values(&mut raw, None);
                    let raw = serde_json::to_value(&raw).unwrap();
                    assert_eq!(scrubbed, raw, "{path}: {source}");
                }
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// A whole import statement holds what it says beside the module's name: a
    /// premise of the samples above. The module itself stays known in a secret
    /// file, and so does what the resolver reads of a statement.
    #[test]
    fn an_import_keeps_its_module_and_loses_the_rest() {
        let limit = std::time::Duration::from_secs(30);
        let mut held = std::collections::BTreeSet::new();
        for (extension, written) in IMPORTS {
            let path = format!("secrets/a.{extension}");
            let source = written.replace('~', PLANTED[3]);
            let raw = crate::extract_file_unfiltered(&path, &source, limit);
            let kept = crate::extract_file(&path, &source);
            assert_eq!(raw.imports.len(), kept.imports.len());
            for (raw, kept) in raw.imports.iter().zip(&kept.imports) {
                if raw.raw_import.contains(PLANTED[3]) {
                    held.insert(*extension);
                }
                if !is_expression(&raw.module_specifier) {
                    assert_eq!(raw.module_specifier, kept.module_specifier, "{path}");
                }
                assert_eq!(raw.imported_names, kept.imported_names, "{path}");
                if !READS_IMPORTS.contains(&kept_language(extension)) {
                    assert_eq!(kept.raw_import, kept.module_specifier, "{path}");
                }
            }
        }
        for extension in ["tf", "sh", "ps1", "r", "py", "js", "ts"] {
            assert!(held.contains(extension), "premise: {extension}, {held:?}");
        }

        let json = |extraction: &Extraction| serde_json::to_value(&extraction.imports).unwrap();
        let source = "#[cfg(test)]\npub(crate) mod log;\npub use super::a::B;\nuse c::d;\n";
        let raw = crate::extract_file_unfiltered("secrets/a.rs", source, limit);
        let kept = crate::extract_file("secrets/a.rs", source);
        assert!(raw.imports.len() >= 3, "premise");
        assert_eq!(json(&raw), json(&kept));
        let source = "import static a.B.c;\nimport a.D;\nclass C {}\n";
        let raw = crate::extract_file_unfiltered("secrets/a.java", source, limit);
        let kept = crate::extract_file("secrets/a.java", source);
        assert_eq!(raw.imports.len(), 2, "premise");
        assert_eq!(json(&raw), json(&kept));
    }

    /// A comment inside a statement or a receiver cuts nothing off in an
    /// ordinary file, also not in one that holds a credential shape.
    #[test]
    fn an_ordinary_file_keeps_the_text_after_a_comment() {
        let shape = PLANTED[0];
        let source = format!("import(/* why */ \"./a\");\nconst k = \"{shape}\";\n");
        let js = crate::extract_file("src/a.js", &source);
        assert_eq!(js.imports.len(), 1);
        assert_eq!(js.imports[0].module_specifier, "./a");
        assert_eq!(js.imports[0].raw_import, "import(/* why */ \"./a\")");
        let source = format!("use a::{{ // why\n    b}};\nconst K: &str = \"{shape}\";\n");
        let rust = crate::extract_file("src/a.rs", &source);
        assert!(
            rust.imports[0].raw_import.contains("b}"),
            "{:?}",
            rust.imports
        );
        let source = format!(
            "import static /* why */ a.B.c;\nclass C {{ String k = \"{shape}\"; void f() {{ g(/* x */ y).z(); }} }}\n"
        );
        let java = crate::extract_file("src/C.java", &source);
        assert_eq!(java.imports[0].raw_import, "import static /* why */ a.B.c;");
        let call = java.calls.iter().find(|call| call.callee_name == "z");
        assert_eq!(
            call.and_then(|call| call.receiver_expr.as_deref()),
            Some("g(/* x */ y)")
        );

        let js = crate::extract_file("secrets/a.js", "import(/* why */ \"./a\");\n");
        assert_eq!(js.imports[0].module_specifier, "./a");
    }

    /// What is stored of a text is the same however often the rule sees it: a
    /// scrub or a rebuild of a clean store finds nothing to change.
    #[test]
    fn a_kept_text_is_kept_by_the_next_pass() {
        let token = PLANTED[0];
        let quoted = format!("connect(\"{token}\").x");
        let named = format!("called as `{token}`");
        let texts = [
            "a//b",
            "df[[1]]",
            "a b/* c */",
            "x['a'](\"b\")",
            "@app.get('/users')\\n\\",
            "@app.route('/a')\"b\"",
            "@Get('/x', \"y\")",
            quoted.as_str(),
            named.as_str(),
            token,
            WITHHELD_LITERAL_VALUE,
            "<withheld: cut> hunter2",
        ];
        let kinds = [
            Text::Identity,
            Text::Value,
            Text::Path,
            Text::Name,
            Text::Specifier,
            Text::Statement,
            Text::Reason,
            Text::Verb,
            Text::Source,
            Text::Unlisted,
        ];
        for (withheld, language, text) in [true, false].into_iter().flat_map(|withheld| {
            ["java", "rust", "typescript", "python", "scala", "r"]
                .into_iter()
                .flat_map(move |language| texts.map(|text| (withheld, language, text)))
        }) {
            let rule = Rule {
                secret: withheld,
                path: "secrets/a",
                language,
            };
            for kind in kinds {
                if let Some(kept) = rule.kept(kind, text) {
                    assert_eq!(
                        rule.kept(kind, &kept),
                        None,
                        "{withheld} {language}: {text}"
                    );
                }
            }
        }
    }

    /// A Rust test can hold a Python file, whose quotes are lifetimes to Rust.
    #[test]
    fn a_decorator_quoted_in_another_language_loses_its_values() {
        // A file's wiring holds its first decorator only.
        for line in [
            "@app.get('~')\\n\\",
            "@app.get('/x', name='~')\\n\\",
            "@app.get(name='~', other=1)\\n\\",
            "@app.get(\\\"~\\\")\\n\\",
            "@app.route('/x', \\\"~\\\")\\n\\",
        ] {
            let source = format!("const S: &str = \"\\n\\\n{line}\ndef a(): pass\\n\";\n");
            let source = source.replace('~', PLANTED[3]);
            let extraction = crate::extract_file("secrets/a.rs", &source);
            let mut json = serde_json::to_value(extraction).unwrap();
            json["source_code"] = serde_json::Value::Null;
            let wired = json["wiring"].to_string();
            assert!(wired.contains("FrameworkDecorator"), "premise: {json}");
            assert!(!json.to_string().contains(PLANTED[3]), "{json}");
            assert!(!withhold_secret_values_json("secrets/a.rs", &mut json));
        }
    }

    /// A verb is read from a string, and any word can stand there.
    #[test]
    fn a_verb_in_a_secret_file_is_one_or_unknown() {
        let sources = [
            (
                "py",
                "from flask import Flask\n@app.route('/x', methods=['~', 'put'])\ndef f(): pass\n",
                "routes",
                "http_method",
                ["ANY", "PUT"],
            ),
            (
                "js",
                "async function f() {\n  await fetch('/api/x', { method: '~' });\n  await fetch('/api/y', { method: 'put' });\n}\n",
                "http_client_calls",
                "verb",
                ["ANY", "PUT"],
            ),
        ];
        for (extension, source, list, field, kept) in sources {
            let source = source.replace('~', PLANTED[3]);
            let verbs = |path: &str| {
                let extraction = crate::extract_file(&format!("{path}.{extension}"), &source);
                let mut json = serde_json::to_value(extraction).unwrap();
                json["source_code"] = serde_json::Value::Null;
                let rows = json[list].as_array().unwrap();
                let verbs: Vec<String> = rows
                    .iter()
                    .map(|row| row[field].as_str().unwrap().to_string())
                    .collect();
                (verbs, json.to_string().to_lowercase())
            };
            let value = PLANTED[3].to_uppercase();
            let (ordinary, _) = verbs("src/a");
            assert_eq!(ordinary, [value.as_str(), "PUT"], "premise");
            let (secret, json) = verbs("secrets/a");
            assert_eq!(secret, kept);
            assert!(!json.contains(PLANTED[3]), "{json}");
        }
    }

    /// A line inside a string or a comment can start like a decorator, and then
    /// say a value without any quotes.
    #[test]
    fn a_line_that_looks_like_a_decorator_keeps_nothing() {
        for line in [
            "@task the password is ~",
            "@app.get(~)",
            "@app.get('/x', ~)",
            "@task",
        ] {
            for (extension, written) in [
                ("py", "NOTE = \"\"\"\n#\n\"\"\"\n"),
                ("rs", "const NOTE: &str = \"\n#\n\";\n"),
                ("rs", "/*\n#\n*/\nfn f() {}\n"),
                ("ts", "export const note = `\n#\n`;\n"),
            ] {
                let source = written.replace('#', line).replace('~', PLANTED[3]);
                let path = format!("secrets/a.{extension}");
                let limit = std::time::Duration::from_secs(30);
                let raw = crate::extract_file_unfiltered(&path, &source, limit);
                // What an older build stored is held to the same rule.
                for extraction in [raw, crate::extract_file(&path, &source)] {
                    let mut json = serde_json::to_value(extraction).unwrap();
                    json["source_code"] = serde_json::Value::Null;
                    withhold_secret_values_json(&path, &mut json);
                    let notes = json["wiring"].as_array().unwrap();
                    let note = notes
                        .iter()
                        .find(|note| note["kind"] == "FrameworkDecorator");
                    let note = note.unwrap_or_else(|| panic!("premise: {json}"));
                    assert_eq!(note["details"], WITHHELD_LITERAL_VALUE, "{path}: {line}");
                    assert!(!json.to_string().contains(PLANTED[3]), "{path}: {json}");
                    assert!(!withhold_secret_values_json(&path, &mut json));
                }
            }
        }
    }

    fn kept_language(extension: &str) -> &'static str {
        match extension {
            "java" => "java",
            "kt" => "kotlin",
            "rs" => "rust",
            _ => "",
        }
    }

    /// The items of the model's source: for each struct and enum, what it holds
    /// as (field or variant, type), and for an enum, whether it can be a word.
    /// What this reader can't read is held as a field of the type `Unread`.
    type Items = std::collections::BTreeMap<String, (Vec<(String, String)>, bool)>;

    fn items_of(source: &str) -> Items {
        let mut items = Items::new();
        let (mut current, mut snake) = (None::<(String, bool)>, false);
        let (mut attribute, mut renamed) = (false, false);
        for line in source.lines() {
            let line = line.split("//").next().unwrap_or_default();
            let item = ["pub struct ", "pub enum "]
                .iter()
                .find_map(|start| line.strip_prefix(start));
            if let Some(name) = item.and_then(|rest| rest.strip_suffix(" {")) {
                let entry = items.entry(name.to_string()).or_default();
                if renamed {
                    entry.0.push((name.to_string(), "Unread".to_string()));
                }
                current = Some((name.to_string(), snake));
                continue;
            }
            let text = line.trim();
            attribute |= text.starts_with('#');
            if attribute {
                attribute = !text.ends_with(']');
                let snake_case = text.contains("rename_all = \"snake_case\"");
                let other = [
                    "rename",
                    "flatten",
                    "untagged",
                    "tag = ",
                    "(serialize_with",
                    "(with = ",
                    " with = ",
                ];
                let other = !snake_case && other.iter().any(|name| text.contains(name));
                match &current {
                    Some((item, _)) if other => {
                        let entry = items.get_mut(item).unwrap();
                        entry.0.push((text.to_string(), "Unread".to_string()));
                    }
                    Some(_) => {}
                    None => (snake, renamed) = (snake | snake_case, renamed | other),
                }
                continue;
            }
            if line == "}" {
                current = None;
            }
            let Some((item, snake_case)) = &current else {
                if !text.is_empty() {
                    (snake, renamed) = (false, false);
                }
                continue;
            };
            let entry = items.get_mut(item).unwrap();
            // `Variant { a: A, b: B },` holds its fields on the same line.
            let (head, body) = text.split_once(" {").unwrap_or(("", text));
            let body = body.trim_matches([' ', ',', '{', '}']);
            let word =
                |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_');
            let cased = |name: &str| {
                let mut out = String::new();
                for c in name.chars() {
                    if *snake_case && c.is_uppercase() && !out.is_empty() {
                        out.push('_');
                    }
                    out.push(if *snake_case {
                        c.to_ascii_lowercase()
                    } else {
                        c
                    });
                }
                out
            };
            if let Some((name, of)) = body.split_once('(').filter(|(name, _)| word(name)) {
                entry.0.push((cased(name), of.to_string()));
            } else if head.is_empty() && !body.contains(':') {
                entry.1 |= word(body);
            } else {
                let parts: Vec<&str> = if head.is_empty() {
                    vec![body]
                } else {
                    body.split(", ").collect()
                };
                for part in parts.into_iter().filter(|part| !part.is_empty()) {
                    let (name, of) = part.split_once(": ").unwrap_or((part, "Unread"));
                    let name = name.rsplit(' ').next().unwrap_or(name);
                    entry.0.push((name.to_string(), of.to_string()));
                }
            }
        }
        items
    }

    /// Every field that can hold a text, wherever it is nested, is named by
    /// [`kind_of`]. This reads the model's source, so a field added later fails
    /// here before a secret file loses it. So does one whose type or spelling in
    /// the stored form this can't tell: a word it missed would be withheld, and
    /// the extraction could not be read back.
    #[test]
    fn every_text_of_the_model_is_listed() {
        let mut items = items_of(include_str!("model.rs"));
        items.append(&mut items_of(include_str!("gofacts.rs")));
        let words = |of: &str| -> Vec<String> {
            of.split(|c: char| !c.is_alphanumeric() && c != '_')
                .map(str::to_string)
                .collect()
        };
        // Types that hold no text, or only what is written beside them.
        let plain = [
            "String",
            "Option",
            "Vec",
            "Box",
            "JvmModifiers",
            "SHINGLE_SKETCH_LEN",
        ];
        let (mut seen, mut missing) = (std::collections::BTreeSet::new(), Vec::new());
        let (mut unread, mut texts) = (Vec::new(), 0);
        let mut open: Vec<(String, String)> = Vec::new();
        for (field, of) in &items["Extraction"].0 {
            open.push((field.clone(), format!("{field}: {of}")));
        }
        while let Some((list, entry)) = open.pop() {
            if !seen.insert((list.clone(), entry.clone())) {
                continue;
            }
            let (field, of) = entry.split_once(": ").unwrap();
            for word in words(of) {
                let item = items.get(&word);
                let text = word == "String" || item.is_some_and(|item| item.1);
                let named = word.starts_with(char::is_uppercase);
                if named && item.is_none() && !plain.contains(&word.as_str()) {
                    unread.push(format!("{list}: {entry}"));
                }
                // The source itself, which is never stored.
                if text && field != "source_code" {
                    texts += 1;
                    if matches!(kind_of(&list, field), Text::Unlisted) {
                        missing.push(format!("{list}: {field}"));
                    }
                }
                for (field, of) in item.into_iter().flat_map(|item| &item.0) {
                    open.push((list.clone(), format!("{field}: {of}")));
                }
            }
        }
        missing.sort();
        missing.dedup();
        assert!(unread.is_empty(), "can't tell what these hold: {unread:#?}");
        assert!(missing.is_empty(), "name these in kind_of: {missing:#?}");
        assert!(texts > 150, "the model's source was not read: {texts}");
    }

    /// What the reading of the model's source above can't tell is not passed over.
    #[test]
    fn a_field_the_reader_of_the_model_cannot_tell_is_reported() {
        let unread = |source: &str| {
            let items = items_of(source);
            items
                .values()
                .flat_map(|item| &item.0)
                .any(|(_, of)| of == "Unread")
        };
        let field =
            |attribute: &str| format!("pub struct A {{\n    {attribute}\n    pub b: B,\n}}\n");
        assert!(!unread(&field(
            "#[serde(default, skip_serializing_if = \"x\")]"
        )));
        assert!(!unread(&field(
            "#[serde(\n        default,\n        deserialize_with = \"x\"\n    )]"
        )));
        for attribute in [
            "rename = \"c\"",
            "flatten",
            "with = \"x\"",
            "serialize_with = \"x\"",
        ] {
            assert!(
                unread(&field(&format!("#[serde({attribute})]"))),
                "{attribute}"
            );
        }
        assert!(unread("pub struct A {\n    pub b:\n        B,\n}\n"));
        let of =
            |case: &str| format!("#[serde(rename_all = \"{case}\")]\npub enum A {{\n    B,\n}}\n");
        assert!(!unread(&of("snake_case")) && unread(&of("kebab-case")));
        let next = format!("{}\npub struct C {{\n    pub d: D,\n}}\n", of("snake_case"));
        assert_eq!(items_of(&next)["C"].0, [("d".to_string(), "D".to_string())]);
    }

    /// A field nobody has named is withheld whatever it is called and wherever
    /// it is added.
    #[test]
    fn a_field_nobody_named_is_withheld_at_every_depth() {
        fn plant(value: &mut serde_json::Value, planted: &mut usize) {
            match value {
                serde_json::Value::Array(items) => {
                    items.iter_mut().for_each(|item| plant(item, planted));
                }
                serde_json::Value::Object(fields) => {
                    fields.values_mut().for_each(|item| plant(item, planted));
                    for name in ["", "_name", "_names", "_symbol", "_qname", "_kind", "_path"] {
                        fields.insert(format!("made_up{name}"), PLANTED[3].into());
                    }
                    fields.insert("made_ups".to_string(), serde_json::json!([[PLANTED[3], 1]]));
                    *planted += 1;
                }
                _ => {}
            }
        }
        let (mut found, mut planted) = (Vec::new(), 0);
        for (extension, written) in WRITTEN.iter().chain(IMPORTS) {
            let path = format!("secrets/a.{extension}");
            let source = written.replace('~', "x");
            let limit = std::time::Duration::from_secs(30);
            let mut raw = crate::extract_file_unfiltered(&path, &source, limit);
            raw.source_code = None;
            let mut json = serde_json::to_value(&raw).unwrap();
            plant(&mut json, &mut planted);
            assert!(withhold_secret_values_json(&path, &mut json));
            holding(&json, &path, PLANTED[3], &mut found);
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
        assert!(planted > 500, "{planted}");
    }

    #[test]
    fn a_reason_keeps_no_code_it_quotes() {
        let w = WITHHELD_LITERAL_VALUE;
        for (reason, kept) in [
            ("passed to `app.use` — it runs", "passed to `#` — it runs"),
            (
                "decorated by `~`, a parameter",
                "decorated by `#`, a parameter",
            ),
            ("test harness invokes it", "test harness invokes it"),
            (
                "passed to `f(\"~\").g` — it runs",
                "passed to `#` — it runs",
            ),
            (
                "passed to `sql`~`.run` — it runs",
                "passed to `#` — it runs",
            ),
            ("the module's `f('~')`", "the module'#`"),
            ("its line is `f(~", "its line is `#"),
        ] {
            let kept = kept.replace('#', w);
            let once = withhold_quoted_code(&reason.replace('~', PLANTED[3])).into_owned();
            assert_eq!(once, kept);
            assert_eq!(withhold_quoted_code(&once), once);
        }
    }

    /// A symbol is named alike in every field that names it, whatever its name or
    /// its file's path is made of, so a caller still finds its symbol.
    #[test]
    fn a_symbol_keeps_one_name_in_every_field() {
        let (mut checked, mut pytest) = (0, 0);
        for (extension, written) in WRITTEN {
            let source = written.replace('~', PLANTED[0]);
            for directory in ["secrets/it's (a) \"b", "secrets/a b", "src/it's"] {
                let path = format!("{directory}/a.{extension}");
                let limit = std::time::Duration::from_secs(30);
                let raw = crate::extract_file_unfiltered(&path, &source, limit);
                let kept = crate::extract_file(&path, &source);
                let known = |extraction: &Extraction, name: &str| {
                    extraction.symbols.iter().any(|s| s.qualified_name == name)
                };
                let callers = raw.calls.iter().zip(&kept.calls);
                let callers = callers.map(|(a, b)| (&a.caller_symbol, &b.caller_symbol));
                let parents = raw.symbols.iter().zip(&kept.symbols);
                for (a, b) in
                    callers.chain(parents.map(|(a, b)| (&a.parent_symbol, &b.parent_symbol)))
                {
                    if let (Some(a), Some(b)) = (a, b) {
                        assert_eq!(known(&raw, a), known(&kept, b), "{path}: {a} => {b}");
                        checked += usize::from(known(&raw, a));
                    }
                }
                for (a, b) in raw.wiring.iter().zip(&kept.wiring) {
                    let (a, b) = (&a.target_symbol, &b.target_symbol);
                    assert_eq!(known(&raw, a), known(&kept, b), "{path}: {a} => {b}");
                }
                let facts = |extraction: &Extraction| -> Vec<String> {
                    let facts = extraction.py_facts.iter().flat_map(|facts| {
                        let fixtures = facts.pytest_fixtures.iter().map(|f| &f.function_qname);
                        let cases = facts.pytest_parametrize.iter().map(|p| &p.target_qname);
                        let returns = facts.return_shapes.iter().map(|r| &r.function_qname);
                        fixtures.chain(cases).chain(returns)
                    });
                    facts.cloned().collect()
                };
                for (a, b) in facts(&raw).iter().zip(&facts(&kept)) {
                    assert_eq!(known(&raw, a), known(&kept, b), "{path}: {a} => {b}");
                    pytest += usize::from(known(&raw, a));
                }
                let hashes = |extraction: &Extraction| -> Vec<_> {
                    extraction
                        .symbols
                        .iter()
                        .map(|s| s.declaration_hash)
                        .collect()
                };
                assert_eq!(hashes(&raw), hashes(&kept), "{path}");
                assert_eq!(raw.symbols.len(), kept.symbols.len());
            }
        }
        assert!(checked > 100 && pytest > 5, "{checked} {pytest}");
    }

    /// A long name can have the length and the prefix of a token.
    #[test]
    fn a_name_made_of_words_is_not_a_credential() {
        let name = "r8_receiver_with_import_of_same_named_class_in_same_file";
        assert!(dc_redact::contains_secret(name), "premise");
        let source = format!(
            "const K: &str = \"{}\";\nfn {name}() {{ open(K).run(); }}\nfn g() {{ {name}(); }}\n",
            PLANTED[1]
        );
        let kept = crate::extract_file("src/a.rs", &source);
        assert!(kept.symbols.iter().any(|s| s.name == name));
        assert!(kept.calls.iter().any(|c| c.callee_name == name));
        let caller = format!("src/a.rs::{name}");
        assert!(kept
            .calls
            .iter()
            .any(|c| c.caller_symbol.as_deref() == Some(&caller)));

        let token = ["r8", "_", "Q7xK2mNp4RsTuVw3Yz8Ab5Cd9Ef1Gh6Jk0LmN"].concat();
        assert!(holds_credential(&token) && holds_credential(&format!("{name} {token}")));
    }

    /// The key of an object names its member, in a secret file too, but a key
    /// that has a credential shape is redacted.
    #[test]
    fn an_object_key_is_a_name_unless_it_is_shaped_like_a_credential() {
        let written = "function g() { return { '~': f(), h: { '~': k } }; }\nexport const o = { '~': g, i: { '~': 1 } };\nuse({ '~': g });\nconst m = await import('~');";
        for path in ["secrets/a.ts", "src/a.ts"] {
            let source = written.replace('~', PLANTED[0]);
            let mut kept = crate::extract_file(path, &source);
            kept.source_code = None;
            let mut found = Vec::new();
            holding(
                &serde_json::to_value(&kept).unwrap(),
                path,
                PLANTED[0],
                &mut found,
            );
            assert!(found.is_empty(), "{}", found.join("\n"));
        }
        let kept = crate::extract_file("secrets/a.ts", &written.replace('~', "a-key"));
        assert!(serde_json::to_string(&kept.js_objects)
            .unwrap()
            .contains("a-key"));
    }

    /// A value the length bound cuts in half has lost its shape, and is
    /// withheld for having been cut.
    #[test]
    fn a_cut_expression_keeps_no_part_of_the_literal_it_ends_in() {
        let head = &PLANTED[1][..12];
        for pad in 0..70 {
            let source = format!(
                "class C {{ void f() {{ open({}, \"{}\").run(); }} }}",
                "x".repeat(pad + 1),
                PLANTED[1]
            );
            let mut kept = crate::extract_file("src/a.java", &source);
            kept.source_code = None;
            let mut found = Vec::new();
            holding(&serde_json::to_value(&kept).unwrap(), "", head, &mut found);
            assert!(found.is_empty(), "{found:?}");
        }
    }

    /// A made-up password, assembled at run time so that no credential-shaped
    /// literal is committed. It avoids the words `dc-redact` reads as a
    /// placeholder, so an ordinary file's URL is redacted for its shape.
    fn url_password() -> String {
        ["q7", "Rw", "zK", "39", "vL", "tB", "x4", "Hn"].concat()
    }

    /// A client that writes `password` as a query value and as URL userinfo.
    fn url_source(password: &str) -> String {
        let user_info = ["svc", ":", password, "@"].concat();
        let query = ["pass", "word=", password].concat();
        format!(
            "export async function load() {{\n  await fetch('/api/items?{query}');\n  await fetch('https://{user_info}db.internal/api/items');\n}}\n"
        )
    }

    /// An HTTP client call's URL is a value the file writes: a secret file's
    /// is withheld, and a credential shape in any file's is redacted, in the
    /// extraction, its durable copy and the store's JSON scrub alike.
    #[test]
    fn http_client_call_urls_are_withheld_like_literals() {
        let password = url_password();
        let source = url_source(&password);

        let secret = crate::extract_file("secrets/client.ts", &source);
        assert_eq!(
            secret.http_client_calls.len(),
            2,
            "the call sites are still indexed"
        );
        for site in &secret.http_client_calls {
            assert_eq!(site.url, WITHHELD_LITERAL_VALUE);
        }
        let mut durable = secret.for_durable_store();
        durable.source_code = None;
        let stored = serde_json::to_string(&durable).unwrap();
        assert!(!stored.contains(&password), "{stored}");

        // A payload written before URLs were withheld.
        let mut raw = crate::extract_file("src/client.ts", &source);
        raw.file_path = "secrets/client.ts".to_string();
        raw.source_code = None;
        for site in &mut raw.http_client_calls {
            site.url = format!("/api/items?key={password}");
        }
        let mut json = serde_json::to_value(&raw).unwrap();
        assert!(withhold_secret_values_json(&raw.file_path, &mut json));
        assert!(!withhold_secret_values_json(&raw.file_path, &mut json));
        withhold_secret_values(&mut raw, None);
        assert_eq!(
            json["http_client_calls"],
            serde_json::to_value(&raw).unwrap()["http_client_calls"]
        );
        assert!(!json.to_string().contains(&password), "{json}");

        let ordinary = crate::extract_file("src/client.ts", &source);
        let urls: Vec<&str> = ordinary
            .http_client_calls
            .iter()
            .map(|site| site.url.as_str())
            .collect();
        assert_eq!(urls.len(), 2, "{urls:?}");
        assert!(!urls.iter().any(|url| url.contains(&password)), "{urls:?}");
        assert!(
            urls.iter().any(|url| url.starts_with("/api/items?")),
            "the route path is kept: {urls:?}"
        );

        let plain = crate::extract_file("src/client.ts", "fetch('/api/items?page=2');\n");
        assert_eq!(plain.http_client_calls[0].url, "/api/items?page=2");
    }

    #[test]
    fn an_ordinary_file_redacts_single_line_and_escaped_pem_literals() {
        let ec_head = concat!("-----BEGIN EC PRIVATE", " KEY-----");
        let ec_end = concat!("-----END EC PRIVATE", " KEY-----");
        let rsa_head = concat!("-----BEGIN RSA PRIVATE", " KEY-----");
        let rsa_end = concat!("-----END RSA PRIVATE", " KEY-----");
        let body1 = "MHcCAQEEISecretInlinePemBody0123456789abcdef==";
        let body2 = "MIIEowIBAAKCAQEASecretEscapedPemBody987654321==";
        let src = format!(
            "INLINE_KEY = \"{ec_head} {body1} {ec_end}\"\nESCAPED_KEY = \"{rsa_head}\\n{body2}\\n{rsa_end}\\n\"\nPLAIN = \"not-a-secret\"\n"
        );
        let extraction = crate::extract_file("config/settings.py", &src);
        let mut durable = extraction.for_durable_store();
        durable.source_code = None;
        let stored = serde_json::to_string(&durable).unwrap();
        for leaked in [body1, body2, ec_end, rsa_end] {
            assert!(!stored.contains(leaked), "leaked {leaked} in {stored}");
        }
        assert!(
            extraction
                .literals
                .iter()
                .any(|l| l.value == "not-a-secret"),
            "ordinary literal should remain intact: {:?}",
            extraction.literals
        );
    }
}
