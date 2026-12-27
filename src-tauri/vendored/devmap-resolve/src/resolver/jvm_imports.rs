//! The JVM import lists behind [`Resolver::resolve_name`] ranks 4 and 6
//! (`docs/devmap/design/jvm-scope-import-model.md`, section 3.3).
//!
//! `ExtractedImport` is lossy for the JVM: a Java `import static a.B.c` drops
//! the member from `module_specifier` (carrying it in `imported_names` since
//! extract-v98 M1), and only `raw_import` still carries the keyword and the
//! alias. So the lists are built per file into the two shapes the ranks read:
//!
//! - an **explicit** import binds one local name to one dotted path
//!   (`import a.b.C`, `import a.b.C as D`, `import a.Util.go`,
//!   `import static a.B.c`);
//! - a **star** import names a source whose members become candidates
//!   (`import a.b.*`, `import static a.B.*`, `import a.Outer.*`).
//!
//! The extractor's own specifier and alias answer every form but a Java static
//! import, which is parsed from the source text token by token (any whitespace
//! or comment between the words), and a Kotlin backticked name, which is
//! unquoted. Scala has no package fact until V1, so its imports are not read.

use super::*;

/// One explicit import: the dotted path it names and, if renamed, the alias.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct ExplicitImport {
    pub path: String,
    pub alias: Option<String>,
    /// A Java `import static`: it brings a member into scope, which a bare
    /// method call can name, where a type import (`import a.B`) cannot.
    pub is_static: bool,
}

impl ExplicitImport {
    /// The name the import binds: its alias, else the last segment of its path.
    pub fn local(&self) -> &str {
        self.alias
            .as_deref()
            .unwrap_or_else(|| self.path.rsplit('.').next().unwrap_or(&self.path))
    }

    /// Whether the import renames what it names, hiding the declared name from
    /// a star import of the same package (Kotlin).
    pub fn renames(&self) -> bool {
        self.alias
            .as_deref()
            .is_some_and(|alias| self.path.rsplit('.').next() != Some(alias))
    }
}

/// A star import: its source without the trailing `.*`, and whether it is a
/// Java `import static`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct StarImport {
    pub source: String,
    pub is_static: bool,
}

/// One file's imports.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct FileImports {
    pub explicit: Vec<ExplicitImport>,
    pub stars: Vec<StarImport>,
    /// A Java `import static` whose payload carries no member (`imported_names`
    /// empty): written by an extractor that predates extract-v98 M1. What it
    /// names is unknown, so the Java route verdict abstains for the whole file
    /// rather than read the absence as "this file imports no member".
    pub unreadable_static: bool,
}

/// What one import statement says, before it is filed as explicit or star.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ParsedImport {
    /// The dotted path, without a trailing `.*` or backticks.
    pub path: String,
    pub star: bool,
    pub is_static: bool,
    pub alias: Option<String>,
}

/// Drop `/* ... */` and `// ...` comments, replacing each with a space.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("/*") {
            rest = after.find("*/").map_or("", |end| &after[end + 2..]);
            out.push(' ');
        } else if let Some(after) = rest.strip_prefix("//") {
            rest = after.find('\n').map_or("", |end| &after[end..]);
            out.push(' ');
        } else {
            let next = rest
                .char_indices()
                .skip(1)
                .find(|&(at, _)| rest[at..].starts_with("/*") || rest[at..].starts_with("//"))
                .map_or(rest.len(), |(at, _)| at);
            out.push_str(&rest[..next]);
            rest = &rest[next..];
        }
    }
    out
}

/// A name with its Kotlin backticks removed.
fn unquoted(name: &str) -> String {
    name.chars().filter(|&c| c != '`').collect()
}

/// Parse a Kotlin or Java import statement from its source text, token by
/// token. `None` for a shape that is not an import of a dotted path.
pub(super) fn parse_jvm_import(raw: &str) -> Option<ParsedImport> {
    let text = without_comments(raw);
    let mut tokens = text.split_whitespace().peekable();
    if tokens.next()? != "import" {
        return None;
    }
    let is_static = tokens.next_if(|&token| token == "static").is_some();
    let rest: Vec<&str> = tokens.collect();
    let rest = rest.join(" ");
    let rest = rest.trim().trim_end_matches(';').trim();
    let (path, alias) = match rest.split_once(" as ") {
        Some((path, alias)) => (path.trim(), Some(unquoted(alias.trim()))),
        None => (rest, None),
    };
    let (path, star) = match path.strip_suffix(".*") {
        Some(source) => (source, true),
        None => (path, false),
    };
    let path = unquoted(path);
    let valid = !path.is_empty()
        && path
            .split('.')
            .all(|segment| !segment.is_empty() && !segment.contains(char::is_whitespace));
    if !valid || (star && alias.is_some()) {
        return None;
    }
    Some(ParsedImport {
        path,
        star,
        is_static,
        alias: alias.filter(|alias| !alias.is_empty()),
    })
}

impl Resolver {
    /// File `ext`'s imports under its path; the tables are cleared by
    /// `index_extractions` before any file is added.
    pub(super) fn index_jvm_imports(&mut self, ext: &Extraction, file: &Arc<str>) {
        let mut imports = FileImports::default();
        for import in &ext.imports {
            // The extractor's own fields answer a plain import. A Java static
            // import is answered by `imported_names` (extract-v98 M1: the
            // member, or `*`); a payload without it is read as unreadable. A
            // Kotlin import with backticks or an alias is answered by the
            // source text, as before.
            let raw = import.raw_import.as_str();
            let java = ext.language == "java";
            let parsed = if java && raw.contains("static") {
                match parse_jvm_import(raw) {
                    Some(statement) if statement.is_static => {
                        match (import.imported_names.as_slice(), statement.star) {
                            ([star], true) if star == "*" => Some(ParsedImport {
                                path: statement.path,
                                star: true,
                                is_static: true,
                                alias: None,
                            }),
                            ([member], false) if !member.is_empty() && member != "*" => {
                                // The specifier holds the class; the member is
                                // the import's last segment.
                                Some(ParsedImport {
                                    path: format!("{}.{member}", import.module_specifier),
                                    star: false,
                                    is_static: true,
                                    alias: None,
                                })
                            }
                            _ => {
                                imports.unreadable_static = true;
                                None
                            }
                        }
                    }
                    Some(statement) => Some(statement),
                    // A secret file keeps the statement only up to its first
                    // comment. The extractor's own fields still say the rest.
                    None => {
                        let specifier = import.module_specifier.as_str();
                        let said = match import.imported_names.as_slice() {
                            [star] if star == "*" => format!("import static {specifier}"),
                            [member] => format!("import static {specifier}.{member}"),
                            _ => String::new(),
                        };
                        let parsed = parse_jvm_import(&said);
                        imports.unreadable_static |= parsed.is_none();
                        parsed
                    }
                }
            } else if !java && (raw.contains("static") || raw.contains('`')) {
                parse_jvm_import(raw)
            } else {
                let specifier = import.module_specifier.as_str();
                let (path, star) = match specifier.strip_suffix(".*") {
                    Some(source) => (source, true),
                    None => (specifier, false),
                };
                (!path.is_empty()).then(|| ParsedImport {
                    path: path.to_string(),
                    star,
                    is_static: false,
                    alias: import.alias.clone().filter(|alias| !alias.is_empty()),
                })
            };
            let Some(parsed) = parsed else {
                continue;
            };
            if parsed.star {
                imports.stars.push(StarImport {
                    source: parsed.path,
                    is_static: parsed.is_static,
                });
            } else {
                imports.explicit.push(ExplicitImport {
                    path: parsed.path,
                    alias: parsed.alias,
                    is_static: parsed.is_static,
                });
            }
        }
        if !imports.explicit.is_empty() || !imports.stars.is_empty() || imports.unreadable_static {
            self.jvm_imports.insert(file.clone(), imports);
        }
    }
}
