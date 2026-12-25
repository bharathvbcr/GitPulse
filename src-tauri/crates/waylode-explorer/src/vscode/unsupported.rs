// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What an extension declares and Waylode does not use, in plain words.

use crate::formats::clip;
use serde_json::{Map, Value};

/// Contribution points Waylode reads.
const USED: &[&str] = &["themes", "snippets", "languages"];

const CONTRIBUTIONS: &[(&str, &str)] = &[
    ("commands", "Commands"),
    ("keybindings", "Keyboard shortcuts"),
    ("menus", "Menu items"),
    ("submenus", "Menu items"),
    ("debuggers", "Debuggers"),
    ("breakpoints", "Debuggers"),
    ("grammars", "Syntax highlighting grammars"),
    ("semanticTokenTypes", "Semantic highlighting rules"),
    ("semanticTokenModifiers", "Semantic highlighting rules"),
    ("semanticTokenScopes", "Semantic highlighting rules"),
    ("iconThemes", "File icon themes"),
    ("productIconThemes", "Product icon themes"),
    ("icons", "Icons"),
    ("colors", "Extra theme colors"),
    ("views", "Side bar views"),
    ("viewsContainers", "Side bar views"),
    ("viewsWelcome", "Side bar views"),
    ("configuration", "Settings"),
    ("configurationDefaults", "Default settings"),
    ("jsonValidation", "JSON validation"),
    ("problemMatchers", "Problem matchers"),
    ("problemPatterns", "Problem matchers"),
    ("taskDefinitions", "Tasks"),
    ("terminal", "Terminal profiles"),
    ("customEditors", "Custom editors"),
    ("notebooks", "Notebook types"),
    ("notebookRenderer", "Notebook renderers"),
    ("walkthroughs", "Walkthroughs"),
    ("authentication", "Sign-in providers"),
    ("typescriptServerPlugins", "TypeScript server plugins"),
    ("chatParticipants", "Chat and AI tools"),
    ("languageModelTools", "Chat and AI tools"),
    ("languageModels", "Chat and AI tools"),
    ("mcpServerDefinitionProviders", "Chat and AI tools"),
];

/// Contribution points Waylode has no name for that are listed one by one.
const MAX_UNKNOWN: usize = 20;

fn declared(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

pub(super) fn list(package: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |text: String| {
        if !out.contains(&text) {
            out.push(text);
        }
    };
    if ["main", "browser"]
        .iter()
        .any(|key| declared(package.get(*key)))
    {
        add("Program code: Waylode never runs extension code, so features it provides will not work".into());
    }
    for (key, label) in [
        ("extensionDependencies", "Other extensions it needs"),
        ("extensionPack", "Other extensions it bundles"),
    ] {
        if let Some(ids) = package.get(key).and_then(Value::as_array) {
            let shown: Vec<&str> = ids.iter().filter_map(Value::as_str).take(10).collect();
            if !shown.is_empty() {
                let more = ids.len() - shown.len();
                let mut text = format!("{label}: {}", shown.join(", "));
                clip(&mut text, 400);
                if more > 0 {
                    text.push_str(&format!(" and {more} more"));
                }
                add(text);
            }
        }
    }
    let empty = Map::new();
    let contributes = package
        .get("contributes")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut unknown = Vec::new();
    for (key, value) in contributes {
        if USED.contains(&key.as_str()) || !declared(Some(value)) {
            continue;
        }
        match CONTRIBUTIONS.iter().find(|(name, _)| name == key) {
            Some((_, label)) => add((*label).into()),
            None => unknown.push(key),
        }
    }
    for key in unknown.iter().take(MAX_UNKNOWN) {
        let mut key = key.to_string();
        clip(&mut key, 80);
        add(format!("Something Waylode does not know: {key}"));
    }
    if unknown.len() > MAX_UNKNOWN {
        add(format!(
            "{} more parts Waylode does not know",
            unknown.len() - MAX_UNKNOWN
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(package: Value) -> Vec<String> {
        list(package.as_object().unwrap())
    }

    #[test]
    fn every_unused_part_is_named_once_and_used_parts_never() {
        let got = of(json!({
            "main": "./out/x.js", "browser": "./web.js",
            "extensionDependencies": ["a.b"],
            "contributes": {
                "themes": [{}], "snippets": [{}], "languages": [{}],
                "commands": [{}], "menus": {"x": []}, "submenus": [{}],
                "grammars": [], "madeUp": {"a": 1}
            }
        }));
        assert_eq!(got.len(), 5, "{got:?}");
        assert!(got[0].starts_with("Program code"));
        assert_eq!(got[1], "Other extensions it needs: a.b");
        assert_eq!(got[2], "Commands");
        assert_eq!(got[3], "Menu items");
        assert_eq!(got[4], "Something Waylode does not know: madeUp");
    }

    #[test]
    fn a_long_list_of_unknown_parts_is_summed_up_not_dropped() {
        let points: Map<String, Value> = (0..MAX_UNKNOWN + 4)
            .map(|i| (format!("p{i:02}"), json!([1])))
            .collect();
        let got = of(json!({ "contributes": points }));
        assert_eq!(got.last().unwrap(), "4 more parts Waylode does not know");
    }
}
