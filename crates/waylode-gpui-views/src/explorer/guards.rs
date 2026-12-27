// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Language checks of one open file, run once typing pauses.
//!
//! A report's offsets belong to the exact text it was made from, so it carries
//! that text: marks and fixes are used only while the editor still holds it.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::{prelude::*, Context, Entity, Subscription, Task};
use waylode_explorer::buffer::TextBuffer;
use waylode_explorer::guards::{self, GuardFinding, GuardReport};
use waylode_explorer::margin::{guard_lines, Severity};

use super::document::Document;
use super::settings::EditorSettings;

/// Typing pauses this long before the text is checked.
pub const GUARD_DELAY: Duration = Duration::from_millis(350);

type Check = fn(&str, &str) -> GuardReport;

/// The files `waylode_explorer::guards` has rules for, so that others get no
/// strip. A test holds this to the crate's own answer.
pub fn has_guards(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    if matches!(name.as_str(), "makefile" | "gnumakefile") {
        return true;
    }
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension {
        "go" | "py" | "pyi" | "pyw" | "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "c" | "h"
        | "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "sh" | "bash" | "zsh" | "yaml" | "yml" | "mk" => {
            true
        }
        // Read as JSON with comments by the tools they belong to.
        "json" => {
            !(["tsconfig", "jsconfig", "devcontainer"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || path.contains(".vscode/"))
        }
        _ => false,
    }
}

/// What a check found, and the text it looked at.
pub struct Checked {
    text: String,
    version: u64,
    pub findings: Vec<GuardFinding>,
    /// Only the first findings were kept.
    pub truncated: bool,
    /// Why the text was not checked.
    pub skipped: Option<String>,
    /// The check itself broke, which must not look like a clean file.
    pub failed: Option<String>,
    lines: BTreeMap<usize, Severity>,
}

impl Checked {
    pub fn text(&self) -> &str {
        &self.text
    }
}

pub struct Guards {
    document: Entity<Document>,
    settings: Entity<EditorSettings>,
    check: Check,
    /// The text last sent to be checked, by its version.
    asked: Option<u64>,
    checked: Option<Checked>,
    task: Option<Task<()>>,
    _changed: [Subscription; 2],
}

impl Guards {
    pub fn new(
        document: Entity<Document>,
        settings: Entity<EditorSettings>,
        cx: &mut Context<Self>,
    ) -> Self {
        let _changed = [
            cx.observe(&document, |this, _, cx| this.follow(cx)),
            cx.observe(&settings, |this, _, cx| this.follow(cx)),
        ];
        let mut this = Self {
            document,
            settings,
            check: guards::check,
            asked: None,
            checked: None,
            task: None,
            _changed,
        };
        this.follow(cx);
        this
    }

    /// Whether this file is checked at all: it has rules, can be edited, and
    /// is shown as text.
    pub fn applies(&self, cx: &gpui::App) -> bool {
        let document = self.document.read(cx);
        has_guards(document.path())
            && document.buffer().is_some()
            && document.read_only().is_none()
            && document.visible_preview().is_none()
    }

    pub fn is_on(&self, cx: &gpui::App) -> bool {
        self.settings.read(cx).checks
    }

    /// The last report. Its list still says something after an edit; its
    /// places do not, see [`Self::current`].
    pub fn checked(&self) -> Option<&Checked> {
        self.checked.as_ref()
    }

    /// The last report, if the editor still holds the text it is about.
    pub fn current(&self, cx: &gpui::App) -> Option<&Checked> {
        let version = self.document.read(cx).version();
        self.checked.as_ref().filter(|it| it.version == version)
    }

    /// The worst finding on each line; empty while the places would be stale.
    pub fn lines(&self, cx: &gpui::App) -> BTreeMap<usize, Severity> {
        self.current(cx)
            .map(|checked| checked.lines.clone())
            .unwrap_or_default()
    }

    pub fn set_on(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.update(cx, |settings, cx| {
            settings.checks = on;
            cx.notify();
        });
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if !(self.is_on(cx) && self.applies(cx)) {
            self.task = None;
            self.asked = None;
            if self.checked.take().is_some() {
                cx.notify();
            }
            return;
        }
        let version = self.document.read(cx).version();
        if self.asked == Some(version) {
            return;
        }
        self.asked = Some(version);
        let check = self.check;
        // Replacing the task drops the check of older text.
        self.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GUARD_DELAY).await;
            let text = this.read_with(cx, |this, cx| {
                let document = this.document.read(cx);
                let text = document.buffer().map(TextBuffer::text);
                text.map(|text| (document.path().to_string(), text))
            });
            let Ok(Some((path, text))) = text else { return };
            let checked = cx
                .background_spawn(async move {
                    let report = std::panic::catch_unwind(|| check(&path, &text));
                    let failed = report
                        .is_err()
                        .then(|| "the check stopped unexpectedly".to_string());
                    let report = report.unwrap_or_default();
                    Checked {
                        lines: guard_lines(&report.findings),
                        text,
                        version,
                        findings: report.findings,
                        truncated: report.truncated,
                        skipped: report.skipped,
                        failed,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.asked == Some(version) {
                    this.checked = Some(checked);
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub fn check_with(&mut self, check: Check, cx: &mut Context<Self>) {
        self.check = check;
        self.asked = None;
        self.follow(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_appears_exactly_where_there_are_rules() {
        // Too much text is refused only for a language that has rules.
        let long = "x".repeat(guards::MAX_GUARD_BYTES + 1);
        for path in [
            "a.go",
            "A.GO",
            "a.py",
            "a.pyi",
            "a.pyw",
            "a.js",
            "a.mjs",
            "a.cjs",
            "a.ts",
            "a.mts",
            "a.cts",
            "a.tsx",
            "a.jsx",
            "a.c",
            "a.h",
            "a.cc",
            "a.cpp",
            "a.cxx",
            "a.hpp",
            "a.hxx",
            "a.sh",
            "a.bash",
            "a.zsh",
            "a.yaml",
            "a.yml",
            "x/Makefile",
            "GNUmakefile",
            "rules.mk",
            "a.json",
            "tsconfig.json",
            "jsconfig.base.json",
            "devcontainer.json",
            ".vscode/settings.json",
            "a.rs",
            "a.md",
            "a.java",
            "a.toml",
            "go",
            "Dockerfile",
        ] {
            let known = guards::check(path, &long).skipped.is_some();
            assert_eq!(has_guards(path), known, "{path}");
        }
    }
}
