// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Turns `package.json` and the files it names into contributions.
//!
//! One unreadable file costs the extension that file, with a line in
//! `not_supported` saying so. Only a manifest that cannot be identified
//! refuses the whole extension.

use super::files::{resolve, Files};
use super::{
    is_valid_id, jsonc, unsupported, ExtensionContributions, ExtensionLanguage, ExtensionSnippet,
    ExtensionTheme,
};
use crate::formats::clip;
use serde_json::{Map, Value};

const MAX_THEMES: usize = 64;
const MAX_LANGUAGES: usize = 200;
const MAX_SNIPPET_FILES: usize = 100;
const MAX_SNIPPETS: usize = 5_000;
const MAX_SNIPPET_BODY_BYTES: usize = 20_000;
/// Languages one snippet file is given to. Every snippet carries the list, so
/// it multiplies.
const MAX_SNIPPET_LANGUAGES: usize = 50;
/// Items kept in any one short list (extensions, prefixes, brackets).
const MAX_ITEMS: usize = 200;
const MAX_NAME_CHARS: usize = 200;
/// `MAX_VSCODE_JSON_BYTES` in `src/lib/ui/appearance/vscodeTheme.ts`: the
/// importer refuses a longer theme, so carrying one would only fail later.
const MAX_THEME_BYTES: usize = 512 * 1024;
const MAX_INCLUDE_DEPTH: usize = 8;
/// JSON values held at once, by a theme with everything it includes, by the
/// manifest with its translations, and by any other file. The largest real
/// manifests hold about a third of this.
const MAX_THEME_VALUES: usize = 100_000;
const MAX_MANIFEST_VALUES: usize = 150_000;
const MAX_FILE_VALUES: usize = 150_000;
/// Problems listed one by one before the rest are counted.
const MAX_PROBLEMS: usize = 40;

type Object = Map<String, Value>;

struct Reader<'r, 'a> {
    files: &'r mut Files<'a>,
    names: Object,
    problems: Vec<String>,
}

pub(super) fn read(files: &mut Files) -> Result<ExtensionContributions, String> {
    let raw = files
        .read("package.json")?
        .ok_or("This is not a VS Code extension: it has no package.json.")?;
    let mut left = MAX_MANIFEST_VALUES;
    let package =
        jsonc::parse(&raw, &mut left).map_err(|e| format!("The extension's package.json {e}."))?;
    drop(raw);
    let package = package
        .as_object()
        .ok_or("The extension's package.json is not an object.")?;
    let required = |key: &str| {
        package
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("The extension's package.json has no \"{key}\"."))
    };
    let name = required("name")?;
    let id = format!("{}.{name}", required("publisher")?).to_ascii_lowercase();
    if !is_valid_id(&id) {
        return Err(
            "The extension's publisher or name has characters Waylode does not accept.".into(),
        );
    }
    let mut version = required("version")?.to_string();
    clip(&mut version, 64);

    let mut reader = Reader {
        files,
        names: Object::new(),
        problems: Vec::new(),
    };
    if let Some(Value::Object(names)) = reader.json("package.nls.json", false, left) {
        reader.names = names;
    }
    let contributes = package.get("contributes");
    let themes = reader.themes(contributes);
    let snippets = reader.snippets(contributes);
    let languages = reader.languages(contributes);
    let display_name = reader
        .text(package.get("displayName"), MAX_NAME_CHARS)
        .unwrap_or_else(|| name.to_string());
    let description = reader
        .text(package.get("description"), 2_000)
        .unwrap_or_default();

    let mut not_supported = unsupported::list(package);
    let more = reader.problems.len().saturating_sub(MAX_PROBLEMS);
    not_supported.extend(reader.problems.into_iter().take(MAX_PROBLEMS));
    if more > 0 {
        not_supported.push(format!("{more} more parts that could not be read"));
    }
    Ok(ExtensionContributions {
        id,
        display_name,
        version,
        description,
        themes,
        snippets,
        languages,
        not_supported,
    })
}

fn string<'v>(object: &'v Value, key: &str) -> Option<&'v str> {
    object.get(key)?.as_str()
}

/// The strings of a value that may be one string or a list of them.
fn strings(value: Option<&Value>) -> Vec<&str> {
    match value {
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn pair(value: &Value) -> Option<(String, String)> {
    let [open, close] = value.as_array()?.as_slice() else {
        return None;
    };
    short_pair(open.as_str()?, close.as_str()?)
}

fn short_pair(open: &str, close: &str) -> Option<(String, String)> {
    let fits = |text: &str| !text.is_empty() && text.len() <= 64;
    (fits(open) && fits(close)).then(|| (open.into(), close.into()))
}

/// Records that `label` lost everything past `max`.
fn cap<T>(items: &mut Vec<T>, max: usize, label: &str, problems: &mut Vec<String>) {
    if items.len() > max {
        problems.push(format!(
            "Only the first {max} of {} {label} are used",
            items.len()
        ));
        items.truncate(max);
    }
}

impl Reader<'_, '_> {
    fn problem(&mut self, mut text: String) {
        clip(&mut text, 400);
        if !self.problems.contains(&text) {
            self.problems.push(text);
        }
    }

    /// One JSONC file of at most `values` values, or a recorded problem.
    fn json(&mut self, path: &str, required: bool, mut values: usize) -> Option<Value> {
        let problem = match self.files.read(path) {
            Ok(Some(raw)) => match jsonc::parse(&raw, &mut values) {
                Ok(value) => return Some(value),
                Err(e) => format!("{path}: the file {e}"),
            },
            Ok(None) if !required => return None,
            Ok(None) => format!("{path}: the file is missing"),
            Err(e) => format!("{path}: {e}"),
        };
        self.problem(problem);
        None
    }

    /// The file named by `path` in a contribution, resolved from the root.
    fn target(&mut self, item: &Value, key: &str, what: &str) -> Option<String> {
        let written = string(item, key)?;
        let path = resolve("", written);
        if path.is_none() {
            self.problem(format!(
                "{what} at \"{written}\": the path leaves the extension"
            ));
        }
        path
    }

    /// A display string with its `%key%` placeholder replaced from
    /// `package.nls.json`, where a value is a string or `{ message }`.
    fn text(&self, value: Option<&Value>, max: usize) -> Option<String> {
        let raw = value?.as_str()?;
        let named = raw
            .strip_prefix('%')
            .and_then(|rest| rest.strip_suffix('%'))
            .and_then(|key| self.names.get(key))
            .and_then(|value| value.as_str().or_else(|| string(value, "message")));
        let mut text = named.unwrap_or(raw).to_string();
        clip(&mut text, max);
        (!text.is_empty()).then_some(text)
    }

    fn items<'v>(
        &mut self,
        contributes: Option<&'v Value>,
        key: &str,
        max: usize,
        label: &str,
    ) -> Vec<&'v Value> {
        let list = contributes
            .and_then(|c| c.get(key))
            .and_then(Value::as_array);
        let mut items: Vec<&Value> = list.into_iter().flatten().collect();
        cap(&mut items, max, label, &mut self.problems);
        items
    }

    fn themes(&mut self, contributes: Option<&Value>) -> Vec<ExtensionTheme> {
        let mut themes = Vec::new();
        for item in self.items(contributes, "themes", MAX_THEMES, "color themes") {
            let label = self
                .text(item.get("label").or_else(|| item.get("id")), MAX_NAME_CHARS)
                .unwrap_or_else(|| "Unnamed theme".into());
            let Some(path) = self.target(item, "path", "Color theme") else {
                continue;
            };
            let theme = match self.theme(&path) {
                Ok(theme) => theme,
                Err(e) => {
                    self.problem(format!("Color theme \"{label}\": {e}"));
                    continue;
                }
            };
            let json = Value::Object(theme).to_string();
            if json.len() > MAX_THEME_BYTES {
                self.problem(format!(
                    "Color theme \"{label}\": it is larger than {} KB",
                    MAX_THEME_BYTES / 1024
                ));
                continue;
            }
            themes.push(ExtensionTheme {
                label,
                appearance: match string(item, "uiTheme") {
                    Some("vs" | "hc-light") => "light",
                    _ => "dark",
                }
                .into(),
                json,
            });
        }
        themes
    }

    /// A theme file over the ones it includes: the file's own colors win, and
    /// its token rules follow the included ones, which is VS Code's order.
    /// Folded as it goes, so only the result and one file are held.
    fn theme(&mut self, path: &str) -> Result<Object, String> {
        let mut left = MAX_THEME_VALUES;
        let (mut theme, mut include) = self.theme_file(path, &mut left)?;
        let mut depth = 1;
        while let Some(path) = include {
            // A cycle never ends by itself, so the depth cap ends it too.
            if depth >= MAX_INCLUDE_DEPTH {
                return Err(format!(
                    "it includes other files more than {MAX_INCLUDE_DEPTH} deep"
                ));
            }
            depth += 1;
            let (base, next) = self.theme_file(&path, &mut left)?;
            put_under(&mut theme, base);
            include = next;
        }
        Ok(theme)
    }

    /// One theme file, and the file it includes.
    fn theme_file(
        &mut self,
        path: &str,
        left: &mut usize,
    ) -> Result<(Object, Option<String>), String> {
        if path.to_ascii_lowercase().ends_with(".tmtheme") {
            return Err("the older .tmTheme format is not read".into());
        }
        let raw = self
            .files
            .read(path)?
            .ok_or_else(|| format!("{path} is missing"))?;
        let Value::Object(mut theme) =
            jsonc::parse(&raw, left).map_err(|e| format!("{path} {e}"))?
        else {
            return Err(format!("{path} is not a theme"));
        };
        if theme.get("tokenColors").is_some_and(Value::is_string) {
            theme.remove("tokenColors");
            self.problem(format!("{path}: token colors in a separate .tmTheme file"));
        }
        let Some(include) = theme.remove("include") else {
            return Ok((theme, None));
        };
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let base = include
            .as_str()
            .and_then(|target| resolve(folder, target))
            .ok_or("it includes a file outside the extension")?;
        Ok((theme, Some(base)))
    }

    fn snippets(&mut self, contributes: Option<&Value>) -> Vec<ExtensionSnippet> {
        // One file is often declared once per language: read it once and give
        // its snippets all of them. `None` is every language.
        let mut sources: Vec<(String, Option<Vec<String>>)> = Vec::new();
        for item in self.items(contributes, "snippets", MAX_SNIPPET_FILES, "snippet files") {
            let Some(path) = self.target(item, "path", "Snippet file") else {
                continue;
            };
            let language = string(item, "language").map(str::to_string);
            if language.as_ref().is_some_and(|id| id.len() > 100) {
                self.problem(format!("{path}: the language name is too long"));
                continue;
            }
            match sources.iter_mut().find(|(known, _)| *known == path) {
                None => sources.push((path, language.map(|l| vec![l]))),
                Some((_, languages)) => match (languages, language) {
                    (Some(all), Some(language)) => {
                        if !all.contains(&language) {
                            all.push(language);
                        }
                    }
                    (languages, _) => *languages = None,
                },
            }
        }

        let mut snippets = Vec::new();
        let (mut unusable, mut cut) = (0usize, 0usize);
        for (path, mut languages) in sources {
            if let Some(all) = &mut languages {
                let label = format!("languages of {path}");
                cap(all, MAX_SNIPPET_LANGUAGES, &label, &mut self.problems);
            }
            let Some(value) = self.json(&path, true, MAX_FILE_VALUES) else {
                continue;
            };
            let Value::Object(file) = value else {
                self.problem(format!("{path}: the file is not a list of snippets"));
                continue;
            };
            for (name, snippet) in &file {
                match read_snippet(name, snippet, languages.as_deref()) {
                    None => unusable += 1,
                    Some(_) if snippets.len() >= MAX_SNIPPETS => cut += 1,
                    Some(snippet) => snippets.push(snippet),
                }
            }
        }
        if unusable > 0 {
            self.problem(format!(
                "{unusable} snippets without a usable prefix and body"
            ));
        }
        if cut > 0 {
            self.problem(format!("{cut} snippets past the first {MAX_SNIPPETS}"));
        }
        snippets
    }

    fn languages(&mut self, contributes: Option<&Value>) -> Vec<ExtensionLanguage> {
        let mut languages: Vec<ExtensionLanguage> = Vec::new();
        for item in self.items(contributes, "languages", MAX_LANGUAGES, "languages") {
            let Some(id) = string(item, "id").filter(|id| !id.is_empty() && id.len() <= 100) else {
                continue;
            };
            let mut language = ExtensionLanguage {
                id: id.into(),
                extensions: self.short_list(item, "extensions", id),
                filenames: self.short_list(item, "filenames", id),
                line_comment: None,
                block_comment: None,
                brackets: Vec::new(),
                auto_closing_pairs: Vec::new(),
            };
            if item.get("filenamePatterns").is_some() || item.get("firstLine").is_some() {
                self.problem("Language detection by file name pattern or first line".into());
            }
            if item.get("configuration").is_some() {
                if let Some(path) = self.target(item, "configuration", "Language settings") {
                    if let Some(config) = self.json(&path, true, MAX_FILE_VALUES) {
                        self.configure(&mut language, &config);
                    }
                }
            }
            // A manifest may split one language over several entries.
            match languages.iter_mut().find(|known| known.id == language.id) {
                None => languages.push(language),
                Some(known) => {
                    for (list, cut) in merge(known, language) {
                        if cut {
                            self.problem(format!(
                                "Only the first {MAX_ITEMS} {list} for {id} are used"
                            ));
                        }
                    }
                }
            }
        }
        languages
    }

    fn short_list(&mut self, item: &Value, key: &str, language: &str) -> Vec<String> {
        let mut list: Vec<String> = strings(item.get(key))
            .into_iter()
            .filter(|text| !text.is_empty() && text.len() <= 255)
            .map(str::to_string)
            .collect();
        let label = format!("{key} for {language}");
        cap(&mut list, MAX_ITEMS, &label, &mut self.problems);
        list
    }

    fn configure(&mut self, language: &mut ExtensionLanguage, config: &Value) {
        let comments = config.get("comments");
        // Newer files write `{ comment, noIndent }` instead of a string.
        language.line_comment = comments
            .and_then(|c| c.get("lineComment"))
            .and_then(|line| line.as_str().or_else(|| string(line, "comment")))
            .filter(|text| !text.is_empty() && text.len() <= 64)
            .map(str::to_string);
        language.block_comment = comments.and_then(|c| c.get("blockComment")).and_then(pair);

        let list = |key: &str| {
            config
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        language.brackets = list("brackets").filter_map(pair).collect();
        language.auto_closing_pairs = list("autoClosingPairs")
            .filter_map(|item| {
                pair(item).or_else(|| short_pair(string(item, "open")?, string(item, "close")?))
            })
            .collect();
        for (pairs, label) in [
            (&mut language.brackets, "brackets"),
            (&mut language.auto_closing_pairs, "auto-closing pairs"),
        ] {
            let label = format!("{label} for {}", language.id);
            cap(pairs, MAX_ITEMS, &label, &mut self.problems);
        }
        let unused = [
            "surroundingPairs",
            "colorizedBracketPairs",
            "folding",
            "indentationRules",
            "onEnterRules",
            "wordPattern",
        ];
        if unused.iter().any(|key| config.get(*key).is_some()) {
            self.problem(
                "Language rules for indentation, folding, words and surrounding pairs".into(),
            );
        }
    }
}

/// Adds what `base` has and `theme`, which includes it, does not.
fn put_under(theme: &mut Object, base: Object) {
    for (key, value) in base {
        match (theme.get_mut(&key), value) {
            (Some(Value::Object(over)), Value::Object(under))
                if key == "colors" || key == "semanticTokenColors" =>
            {
                for (name, color) in under {
                    over.entry(name).or_insert(color);
                }
            }
            (Some(Value::Array(over)), Value::Array(mut under)) if key == "tokenColors" => {
                under.append(over);
                *over = under;
            }
            (Some(_), _) => {}
            (None, value) => {
                theme.insert(key, value);
            }
        }
    }
}

/// Adds a later entry of the same language, and says of each list whether items
/// past `MAX_ITEMS` were left out of it.
fn merge(known: &mut ExtensionLanguage, more: ExtensionLanguage) -> [(&'static str, bool); 2] {
    // The list searched never passes the limit, so this stays cheap.
    let add = |into: &mut Vec<String>, from: Vec<String>| {
        let mut cut = false;
        for item in from {
            if into.contains(&item) {
                continue;
            }
            if into.len() < MAX_ITEMS {
                into.push(item);
            } else {
                cut = true;
            }
        }
        cut
    };
    let cut = [
        ("extensions", add(&mut known.extensions, more.extensions)),
        ("filenames", add(&mut known.filenames, more.filenames)),
    ];
    known.line_comment = more.line_comment.or(known.line_comment.take());
    known.block_comment = more.block_comment.or(known.block_comment.take());
    if !more.brackets.is_empty() {
        known.brackets = more.brackets;
    }
    if !more.auto_closing_pairs.is_empty() {
        known.auto_closing_pairs = more.auto_closing_pairs;
    }
    cut
}

/// `None` when nothing could be inserted from it: no prefix, no body, or more of
/// either than a real snippet has.
fn read_snippet(
    name: &str,
    snippet: &Value,
    languages: Option<&[String]>,
) -> Option<ExtensionSnippet> {
    let short = |text: &str| !text.is_empty() && text.len() <= 255;
    let prefixes: Vec<String> = strings(snippet.get("prefix"))
        .into_iter()
        .filter(|prefix| short(prefix))
        .map(str::to_string)
        .collect();
    let body = strings(snippet.get("body")).join("\n");
    if prefixes.is_empty() || body.is_empty() || body.len() > MAX_SNIPPET_BODY_BYTES {
        return None;
    }
    let mut name = name.to_string();
    clip(&mut name, MAX_NAME_CHARS);
    let mut description = strings(snippet.get("description")).join("\n");
    clip(&mut description, 2_000);
    let scope: Vec<String> = string(snippet, "scope")
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|language| short(language))
        .map(str::to_string)
        .collect();
    if prefixes.len() > MAX_ITEMS || scope.len() > MAX_ITEMS {
        return None;
    }
    Some(ExtensionSnippet {
        name,
        prefixes,
        body,
        description,
        languages: if scope.is_empty() {
            languages.map(<[String]>::to_vec).unwrap_or_default()
        } else {
            scope
        },
    })
}

#[cfg(test)]
mod tests {
    use super::super::{read_folder, read_vsix};
    use super::*;
    use crate::formats::testzip;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn folder(files: &[(&str, Value)]) -> BTreeMap<String, Vec<u8>> {
        files
            .iter()
            .map(|(name, content)| {
                let bytes = match content {
                    Value::String(raw) => raw.clone().into_bytes(),
                    other => other.to_string().into_bytes(),
                };
                (name.to_string(), bytes)
            })
            .collect()
    }

    fn with(contributes: Value, files: &[(&str, Value)]) -> ExtensionContributions {
        let mut all = folder(files);
        let package = json!({"publisher": "Acme", "name": "Pack", "version": "1.2.3",
            "contributes": contributes});
        all.insert("package.json".into(), package.to_string().into_bytes());
        read_folder(&all).unwrap()
    }

    #[test]
    fn a_packed_extension_reads_like_the_same_folder() {
        let package = json!({
            "publisher": "Acme", "name": "Night", "version": "1.0.0",
            "displayName": "%title%", "description": "%about%", "main": "./out/main.js",
            "contributes": {"themes": [
                {"label": "%dark%", "uiTheme": "vs-dark", "path": "./themes/dark.json"},
                {"label": "Day", "uiTheme": "vs", "path": "themes/day.json"}]}
        })
        .to_string();
        let nls = r#"{"title": "Night Pack", "about": {"message": "Dark", "comment": ["x"]}}"#;
        let dark = "{ // comment\n \"colors\": {\"editor.background\": \"#000\",}, }";
        let entries: [(&str, &[u8]); 5] = [
            ("extension/package.json", package.as_bytes()),
            ("extension/package.nls.json", nls.as_bytes()),
            ("extension/themes/dark.json", dark.as_bytes()),
            ("extension/themes/day.json", b"{}"),
            ("extension/out/main.js", b"process.exit()"),
        ];
        let packed = read_vsix(&testzip::build(&entries)).unwrap();
        assert_eq!(packed.id, "acme.night");
        assert_eq!(packed.display_name, "Night Pack");
        assert_eq!(packed.description, "Dark");
        // A placeholder with no translation stays visible as written.
        assert_eq!(packed.themes[0].label, "%dark%");
        assert_eq!(packed.themes[0].appearance, "dark");
        assert_eq!(packed.themes[1].appearance, "light");
        assert_eq!(
            packed.themes[0].json,
            r##"{"colors":{"editor.background":"#000"}}"##
        );
        assert_eq!(packed.not_supported.len(), 1);
        assert!(packed.not_supported[0].starts_with("Program code"));
        assert!(!serde_json::to_string(&packed)
            .unwrap()
            .contains("process.exit"));

        let unpacked: BTreeMap<String, Vec<u8>> = entries
            .iter()
            .map(|(name, content)| {
                (
                    name.strip_prefix("extension/").unwrap().into(),
                    content.to_vec(),
                )
            })
            .collect();
        assert_eq!(read_folder(&unpacked).unwrap(), packed);
    }

    #[test]
    fn a_manifest_without_a_safe_identity_is_refused() {
        for package in [
            json!({"name": "x", "version": "1"}),
            json!({"publisher": "a", "name": "../../x", "version": "1"}),
            json!({"publisher": "a", "name": "b.c", "version": "1"}),
            json!({"publisher": "", "name": "b", "version": "1"}),
            json!([]),
        ] {
            assert!(
                read_folder(&folder(&[("package.json", package.clone())])).is_err(),
                "{package}"
            );
        }
        assert!(read_folder(&BTreeMap::new())
            .unwrap_err()
            .contains("package.json"));
        assert!(read_vsix(b"not a zip").is_err());
    }

    #[test]
    fn an_included_theme_is_the_base_of_the_one_that_includes_it() {
        let got = with(
            json!({"themes": [{"label": "T", "uiTheme": "hc-light", "path": "themes/a.json"}]}),
            &[
                (
                    "themes/a.json",
                    json!({"include": "./base/b.json",
                    "colors": {"x": "#1"}, "tokenColors": [{"n": 2}]}),
                ),
                (
                    "themes/base/b.json",
                    json!({"include": "../../c.json",
                    "type": "light", "colors": {"x": "#0", "y": "#0"}, "tokenColors": [{"n": 1}]}),
                ),
                ("c.json", json!({"colors": {"z": "#9"}})),
            ],
        );
        assert_eq!(got.themes[0].appearance, "light");
        let theme: Value = serde_json::from_str(&got.themes[0].json).unwrap();
        assert_eq!(
            theme,
            json!({"type": "light", "colors": {"x": "#1", "y": "#0", "z": "#9"},
                "tokenColors": [{"n": 1}, {"n": 2}]})
        );
    }

    #[test]
    fn include_loops_escapes_and_missing_files_cost_only_that_theme() {
        let theme = |path: &str| json!({"label": path, "path": path});
        let got = with(
            json!({"themes": [theme("loop.json"), theme("out.json"), theme("gone.json"),
                theme("old.tmTheme"), theme("../up.json"), theme("ok.json")]}),
            &[
                ("loop.json", json!({"include": "loop.json"})),
                ("out.json", json!({"include": "../../secret.json"})),
                ("ok.json", json!({})),
            ],
        );
        assert_eq!(got.themes.len(), 1);
        let all = got.not_supported.join("\n");
        for part in [
            "deep",
            "outside the extension",
            "gone.json is missing",
            "tmTheme",
            "leaves the extension",
        ] {
            assert!(all.contains(part), "{part} not in {all}");
        }
    }

    #[test]
    fn snippets_take_every_written_form() {
        let got = with(
            json!({"snippets": [
                {"language": "javascript", "path": "./s.json"},
                {"language": "typescript", "path": "s.json"},
                {"path": "all.code-snippets"}]}),
            &[
                ("s.json", json!("{ // jsonc\n\"Log\": {\"prefix\": [\"log\", \"cl\"], \"body\": [\"console.log($1);\", \"$0\"], \"description\": [\"a\", \"b\"]}, \"None\": {\"body\": \"x\"}, }")),
                ("all.code-snippets", json!({
                    "Any": {"prefix": "any", "body": "x"},
                    "Scoped": {"prefix": "sc", "body": "y", "scope": "rust, go"}})),
            ],
        );
        assert_eq!(got.snippets.len(), 3);
        let log = &got.snippets[0];
        assert_eq!(log.prefixes, ["log", "cl"]);
        assert_eq!(log.body, "console.log($1);\n$0");
        assert_eq!(log.description, "a\nb");
        assert_eq!(log.languages, ["javascript", "typescript"]);
        assert!(got.snippets[1].languages.is_empty());
        assert_eq!(got.snippets[2].languages, ["rust", "go"]);
        assert!(got.not_supported[0].starts_with("1 snippets without"));
    }

    #[test]
    fn languages_merge_and_read_both_pair_forms() {
        let got = with(
            json!({"languages": [
                {"id": "toy", "extensions": [".toy"], "configuration": "./lang.json"},
                {"id": "toy", "extensions": [".toy", ".ty"], "filenames": ["Toyfile"]},
                {"id": "nu", "configuration": "nu.json", "firstLine": "^#!"}]}),
            &[
                (
                    "lang.json",
                    json!({
                    "comments": {"lineComment": "//", "blockComment": ["/*", "*/"]},
                    "brackets": [["{", "}"], ["only-one"]],
                    "autoClosingPairs": [["(", ")"], {"open": "\"", "close": "\"", "notIn": ["string"]}],
                    "wordPattern": "x"}),
                ),
                (
                    "nu.json",
                    json!({"comments": {"lineComment": {"comment": "#", "noIndent": true}}}),
                ),
            ],
        );
        assert_eq!(got.languages.len(), 2);
        let toy = &got.languages[0];
        assert_eq!(toy.extensions, [".toy", ".ty"]);
        assert_eq!(toy.filenames, ["Toyfile"]);
        assert_eq!(toy.line_comment.as_deref(), Some("//"));
        assert_eq!(toy.block_comment, Some(("/*".into(), "*/".into())));
        assert_eq!(toy.brackets, [("{".into(), "}".into())]);
        assert_eq!(
            toy.auto_closing_pairs,
            [("(".into(), ")".into()), ("\"".into(), "\"".into())]
        );
        assert_eq!(got.languages[1].line_comment.as_deref(), Some("#"));
        assert_eq!(got.not_supported.len(), 2, "{:?}", got.not_supported);
    }

    #[test]
    fn the_item_limit_holds_for_a_language_split_over_entries() {
        let entries: Vec<Value> = (0..MAX_LANGUAGES)
            .map(|n| {
                let list: Vec<String> = (0..MAX_ITEMS).map(|i| format!(".e{n}-{i}")).collect();
                json!({"id": "x", "extensions": list, "filenames": list})
            })
            .collect();
        let got = with(json!({ "languages": entries }), &[]);
        assert_eq!(got.languages.len(), 1);
        assert_eq!(got.languages[0].extensions.len(), MAX_ITEMS);
        assert_eq!(got.languages[0].filenames.len(), MAX_ITEMS);
        assert_eq!(
            got.not_supported,
            [
                "Only the first 200 extensions for x are used",
                "Only the first 200 filenames for x are used"
            ]
        );
    }

    #[test]
    fn a_theme_chain_has_one_limit_on_the_values_it_holds() {
        let rules = |count: usize| vec![json!({"n": 1}); count];
        let chain = |count: usize| {
            with(
                json!({"themes": [{"label": "T", "path": "a.json"}]}),
                &[
                    (
                        "a.json",
                        json!({"include": "b.json", "tokenColors": rules(count)}),
                    ),
                    ("b.json", json!({"tokenColors": rules(count)})),
                ],
            )
        };
        assert_eq!(chain(1_000).themes.len(), 1);
        let got = chain(30_000);
        assert!(got.themes.is_empty());
        assert_eq!(
            got.not_supported,
            ["Color theme \"T\": b.json holds too many values to read"]
        );
    }

    #[test]
    fn caps_are_reported_and_wrong_types_never_panic() {
        let themes: Vec<Value> = (0..MAX_THEMES + 1)
            .map(|_| json!({"path": "t.json"}))
            .collect();
        let many: Object = (0..MAX_SNIPPETS + 2)
            .map(|i| (format!("s{i}"), json!({"prefix": "p", "body": "b"})))
            .collect();
        let got = with(
            json!({"themes": themes, "snippets": [{"path": "s.json"}]}),
            &[("t.json", json!({})), ("s.json", Value::Object(many))],
        );
        assert_eq!(
            (got.themes.len(), got.snippets.len()),
            (MAX_THEMES, MAX_SNIPPETS)
        );
        let all = got.not_supported.join("\n");
        assert!(
            all.contains("Only the first 64 of 65 color themes"),
            "{all}"
        );
        assert!(all.contains("2 snippets past"), "{all}");

        for odd in [
            json!(null),
            json!(1),
            json!("x"),
            json!([1, null, "x", [], {}]),
            json!({"a": 1}),
        ] {
            with(
                json!({"themes": odd, "snippets": odd, "languages": odd, "commands": odd}),
                &[],
            );
            with(odd, &[]);
        }
    }

    /// One long language name copied into every snippet would turn a small file
    /// into gigabytes.
    #[test]
    fn a_language_list_cannot_multiply_into_a_memory_bomb() {
        let mut items: Vec<Value> = (0..MAX_SNIPPET_LANGUAGES + 10)
            .map(|i| json!({"language": format!("l{i}"), "path": "s.json"}))
            .collect();
        items.push(json!({"language": "x".repeat(1_000_000), "path": "t.json"}));
        let file = json!({"a": {"prefix": "p", "body": "b"}});
        let got = with(
            json!({ "snippets": items }),
            &[("s.json", file.clone()), ("t.json", file)],
        );
        assert_eq!(got.snippets.len(), 1);
        assert_eq!(got.snippets[0].languages.len(), MAX_SNIPPET_LANGUAGES);
        assert_eq!(got.not_supported.len(), 2, "{:?}", got.not_supported);
    }

    #[test]
    fn a_damaged_archive_never_panics() {
        let package = br#"{"publisher":"a","name":"b","version":"1","contributes":{"themes":[{"path":"t"}]}}"#;
        let zip = testzip::build(&[("extension/package.json", package), ("extension/t", b"{}")]);
        assert!(read_vsix(&zip).is_ok());
        for at in 0..zip.len() {
            let _ = read_vsix(&zip[..at]);
            for value in [0, 0x7f, 0xff] {
                let mut bad = zip.clone();
                bad[at] = value;
                let _ = read_vsix(&bad);
            }
        }
    }
}
