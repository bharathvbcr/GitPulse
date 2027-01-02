// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the viewer reads, and what it does with each answer.

use std::collections::hash_map::Entry;
use std::sync::Arc;

use gpui::{prelude::*, Context};
use waylode_gpui_views::diff::word_diff::WordDiffs;
use waylode_gpui_views::explorer::backend::HighlightSpan;
use waylode_gpui_views::explorer::text::colours_by_line;
use waylode_gpui_views::kit::{Load, SurfaceEvent, ToastKind};

use super::{Around, ChangesView};
use crate::backend::{read_diff, read_files};
use crate::model::blast::{compose, MAX_SEEDS};
use crate::model::context::{HunkKey, CONTEXT_EXPAND_STEP};
use crate::model::document::{is_code, language_key, Document, SYNTAX_MAX_LINES};
use crate::model::history_rail::RailTab;
use crate::model::line_search::{find_matches, MAX_MATCHES, MAX_TIME};
use crate::model::patch_builder::parse_hunk_header_numbers;
use crate::model::selection::{context_lines, is_image_path, is_svg_path, FileAt, Selection};
use crate::reads::{read_hunk_symbols, read_images};
use crate::wire::CodeintelLayeredImpact;

const IMPACT_BUDGET: u32 = 20;
const BLAST_BUDGET: u32 = 800;
const NOT_WALKED: &str = "layered-impact fan-out capped; this seed was not walked";

impl ChangesView {
    pub(super) fn read_statuses(&mut self, cx: &mut Context<Self>) {
        self.statuses.start();
        let turn = self.status_turn.next();
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move { backend.get_status(&repo) });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if !this.status_turn.is_current(turn) {
                    return;
                }
                this.statuses.finish(answer);
                let count = this.statuses.value().map(Vec::len);
                this.history
                    .update(cx, |history, cx| history.set_uncommitted(count, cx));
                if count > Some(0) && matches!(this.readiness, Load::Idle) {
                    this.read_readiness(cx);
                }
                this.lay_out_rail(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn read_readiness(&mut self, cx: &mut Context<Self>) {
        self.readiness.start();
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move {
            let answer = backend.ai_status(&repo);
            (repo, answer)
        });
        cx.spawn(async move |this, cx| {
            let (repo, answer) = read.await;
            this.update(cx, |this, cx| {
                if this.repo == repo {
                    this.readiness.finish(answer);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Everything the selection names.
    pub(super) fn read_selection(&mut self, cx: &mut Context<Self>) {
        self.diff = Load::Idle;
        self.read_files(cx);
        self.read_diff(cx);
        self.read_impact(cx);
    }

    pub(super) fn read_files(&mut self, cx: &mut Context<Self>) {
        let turn = self.files_turn.next();
        if matches!(self.selection, Selection::Nothing | Selection::File { .. }) {
            self.files = Load::Idle;
            return self.lay_out_rail(cx);
        }
        self.files.start();
        self.lay_out_rail(cx);
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let selection = self.selection.clone();
        let read = cx.background_spawn(async move { read_files(&*backend, &repo, &selection) });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.files_turn.is_current(turn) {
                    this.files.finish(answer);
                    this.lay_out_rail(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn read_diff(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.request.take() {
            let backend = self.backend.clone();
            cx.background_spawn(async move { backend.cancel_read(&request).ok() })
                .detach();
        }
        let turn = self.diff_turn.next();
        if self.selection == Selection::Nothing {
            self.diff.finish(Ok(None));
            return self.adopt(cx);
        }
        self.diff.start();
        let request = self.fresh_id(cx);
        self.request = Some(request.clone());
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let (selection, blank) = (self.selection.clone(), self.ignore_whitespace);
        let read = cx.background_spawn(async move {
            let payload = read_diff(&*backend, &repo, &selection, blank, &request)?;
            Ok(payload.map(|payload| Arc::new(Document::build(payload))))
        });
        cx.spawn(async move |this, cx| {
            let answer: Result<Option<Arc<Document>>, String> = read.await;
            this.update(cx, |this, cx| {
                if !this.diff_turn.is_current(turn) {
                    return;
                }
                this.request = None;
                // The same text again keeps the place, the selected lines and
                // what was unfolded around them.
                let same = match (this.document(), &answer) {
                    (Some(old), Ok(Some(new))) => old.same_source(new).then(|| old.clone()),
                    _ => None,
                };
                if let Some(old) = same {
                    this.diff.finish(Ok(Some(old)));
                    cx.notify();
                    return;
                }
                let failed = answer.is_err();
                this.diff.finish(answer);
                if !failed {
                    this.adopt(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Takes in a diff with other text than the one before.
    fn adopt(&mut self, cx: &mut Context<Self>) {
        self.around = Around::default();
        self.around_turn.next();
        self.reconcile_viewed();
        self.lay_out(cx);
        self.read_symbols(cx);
        self.read_previews(cx);
        self.read_images(cx);
        self.lay_out_rail(cx);
    }

    /// Takes in other rows, of the same diff or of a new one.
    pub(super) fn lay_out(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.anchor = None;
        self.dragging = false;
        self.words = WordDiffs::default();
        self.cursor = None;
        self.reset_wrapped();
        self.read_colours(cx);
        self.run_search(cx);
        cx.notify();
    }

    pub(super) fn reset_wrapped(&mut self) {
        let split = self.split;
        let rows = self.document().map_or(0, |doc| doc.rows(split).tones.len());
        self.wrapped.reset(rows);
    }

    /// Marks hold for what was on screen when they were made. They are checked
    /// only against a diff that shows the whole of each file it names.
    fn reconcile_viewed(&mut self) {
        let Some(doc) = self.document().cloned().filter(|doc| !doc.is_partial()) else {
            return;
        };
        let whole = match &self.selection {
            Selection::Range { .. } => true,
            Selection::File { path, .. } => doc.outline.files.iter().all(|file| file.path == *path),
            _ => false,
        };
        // Without blank changes a file reads as another one.
        if whole && !self.ignore_whitespace {
            let scope = self.selection.viewed_scope(&self.repo);
            self.viewed.reconcile(&scope, doc.content_ids());
        }
    }

    pub(super) fn can_colour(&self) -> bool {
        self.document()
            .is_none_or(|doc| doc.diff.lines.len() <= SYNTAX_MAX_LINES)
    }

    /// Colours one file after the other, so that the first are there early.
    pub(super) fn read_colours(&mut self, cx: &mut Context<Self>) {
        let turn = self.colour_turn.next();
        self.colours.clear();
        self.colour_error = None;
        let Some(doc) = self.document().cloned() else {
            return;
        };
        if !self.syntax || !self.can_colour() {
            return;
        }
        let backend = self.backend.clone();
        let fallback = self.selection.path().unwrap_or_default().to_string();
        cx.spawn(async move |this, cx| {
            for at in 0..doc.outline.files.len() {
                let (doc, backend) = (doc.clone(), backend.clone());
                let fallback = fallback.clone();
                let read = cx.background_spawn(async move {
                    let section = &doc.outline.files[at];
                    let path = if section.path.is_empty() {
                        &fallback
                    } else {
                        &section.path
                    };
                    let mut lines = Vec::new();
                    for old in [true, false] {
                        let (code, rows) = doc.code_of(section, old);
                        if rows.iter().all(|row| *row == usize::MAX) {
                            continue;
                        }
                        let spans: Vec<_> = backend
                            .syntax_highlight(language_key(path), &code)?
                            .into_iter()
                            .map(|span| HighlightSpan {
                                start: span.start,
                                end: span.end,
                                kind: span.kind,
                            })
                            .collect();
                        let colours = colours_by_line(&code, &spans);
                        lines.extend(
                            rows.into_iter()
                                .zip(colours)
                                .filter(|(row, _)| *row != usize::MAX),
                        );
                    }
                    Ok::<_, String>(lines)
                });
                let answer = read.await;
                let goes_on = this.update(cx, |this, cx| {
                    if !this.colour_turn.is_current(turn) {
                        return false;
                    }
                    match answer {
                        Ok(lines) => this.colours.extend(lines),
                        Err(why) => this.colour_error = Some(why),
                    }
                    cx.notify();
                    true
                });
                if !matches!(goes_on, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    pub(super) fn run_search(&mut self, cx: &mut Context<Self>) {
        let turn = self.search.turn.next();
        let query = self.search.field.read(cx).text().to_string();
        let doc = self.document().cloned();
        let (Some(doc), true, false) = (doc, self.search.open, query.trim().is_empty()) else {
            self.search.result = Default::default();
            self.search.current = 0;
            cx.notify();
            return;
        };
        let options = self.search.options;
        let find = cx.background_spawn(async move {
            let lines = (0..doc.diff.lines.len()).map(|line| shown_text(&doc, line));
            find_matches(lines, &query, options, MAX_MATCHES, MAX_TIME)
        });
        cx.spawn(async move |this, cx| {
            let result = find.await;
            this.update(cx, |this, cx| {
                if !this.search.turn.is_current(turn) {
                    return;
                }
                let first = result.first_from(this.current_line());
                this.search.result = result;
                this.search.current = first.unwrap_or(0);
                this.show_match(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The names the hunks are in. The code map knows only some revisions, so
    /// this asks only for a diff that can match one.
    pub(super) fn read_symbols(&mut self, cx: &mut Context<Self>) {
        let turn = self.symbol_turn.next();
        self.symbols.clear();
        let Some(doc) = self.document().cloned() else {
            return;
        };
        let Some(path) = doc.single().map(|section| section.path.clone()) else {
            return;
        };
        let head = self.head_branch.clone();
        if matches!(self.selection, Selection::Nothing | Selection::Stash { .. }) {
            return;
        }
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let selection = self.selection.clone();
        let read = cx.background_spawn(async move {
            if let Selection::Range { to, .. } = &selection {
                let ends_at_head = head.as_ref() == Some(to)
                    || backend.get_head_id(&repo).is_ok_and(|head| head == *to);
                if !ends_at_head {
                    return Vec::new();
                }
            }
            let hunks: Vec<_> = doc.outline.files[0]
                .hunks
                .iter()
                .map(|hunk| parse_hunk_header_numbers(&hunk.header))
                .collect();
            read_hunk_symbols(&*backend, &repo, &path, &selection, &hunks)
        });
        cx.spawn(async move |this, cx| {
            let symbols = read.await;
            this.update(cx, |this, cx| {
                if this.symbol_turn.is_current(turn) {
                    this.symbols = symbols;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn cancel_walk(&self, token: Option<String>, cx: &mut Context<Self>) {
        if let Some(token) = token {
            let backend = self.backend.clone();
            cx.background_spawn(async move { backend.codeintel_cancel(&token).ok() })
                .detach();
        }
    }

    pub(super) fn read_impact(&mut self, cx: &mut Context<Self>) {
        let turn = self.impact.turn.next();
        let token = self.impact.token.take();
        self.cancel_walk(token, cx);
        self.impact.answer = Load::Idle;
        let Some(path) = self.selection.path().map(str::to_string) else {
            return;
        };
        self.impact.answer.start();
        let token = self.fresh_id(cx);
        self.impact.token = Some(token.clone());
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let rung = self.impact.rung.param();
        let read = cx.background_spawn(async move {
            backend.codeintel_impact_at_rung(&repo, &path, IMPACT_BUDGET, rung, &token)
        });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.impact.turn.is_current(turn) {
                    this.impact.token = None;
                    this.impact.answer.finish(answer);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Asks what the files of the rail reach, when they are other files.
    pub(super) fn read_blast(&mut self, cx: &mut Context<Self>) {
        let mut paths: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry in &self.rail.entries {
            if seen.insert(&entry.path) {
                paths.push(entry.path.clone());
            }
        }
        if paths == self.blast.paths {
            return;
        }
        let turn = self.blast.turn.next();
        let token = self.blast.token.take();
        self.cancel_walk(token, cx);
        self.blast.paths.clone_from(&paths);
        self.blast.radius = Load::Idle;
        if paths.is_empty() {
            return;
        }
        self.blast.radius.start();
        let token = self.fresh_id(cx);
        self.blast.token = Some(token.clone());
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move {
            let omitted = paths.len().saturating_sub(MAX_SEEDS);
            paths.truncate(MAX_SEEDS);
            let mut walked =
                backend.codeintel_impact_layered_many(&repo, &paths, BLAST_BUDGET, &token)?;
            walked.extend((0..omitted).map(|_| CodeintelLayeredImpact {
                reason: Some(NOT_WALKED.into()),
                ..CodeintelLayeredImpact::default()
            }));
            Ok(compose(&walked))
        });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.blast.turn.is_current(turn) {
                    this.blast.token = None;
                    this.blast.radius.finish(answer);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The path of the one file on screen.
    pub(super) fn only_path(&self) -> Option<&str> {
        let single = self.document().and_then(|doc| doc.single());
        single
            .map(|section| section.path.as_str())
            .or(self.selection.path())
    }

    /// A picture, rather than rows, can be drawn for this diff.
    fn may_be_image(&self) -> bool {
        let Some(doc) = self.document() else {
            return false;
        };
        self.only_path().is_some_and(is_image_path)
            && (doc.single().is_some_and(|section| section.binary)
                || doc.is_empty()
                || doc.outline.files.len() <= 1)
    }

    /// An SVG can be seen both as artwork and as its text.
    pub(super) fn is_text_svg(&self) -> bool {
        self.may_be_image()
            && self.only_path().is_some_and(is_svg_path)
            && self.document().is_some_and(|doc| {
                !doc.is_empty() && !doc.single().is_some_and(|section| section.binary)
            })
    }

    pub(super) fn shows_image(&self) -> bool {
        let pointers = self.document().is_some_and(|doc| doc.pointers.is_some());
        self.may_be_image()
            && !(pointers && self.lfs.raw)
            && !(self.is_text_svg() && self.svg_as_code)
    }

    pub(super) fn read_images(&mut self, cx: &mut Context<Self>) {
        let turn = self.image_turn.next();
        let Some(path) = self.only_path().map(str::to_string) else {
            return;
        };
        if !self.shows_image() {
            return;
        }
        self.images.update(cx, |images, cx| images.start(&path, cx));
        let pointers = self.document().and_then(|doc| doc.pointers.clone());
        let parents = self.files.value().map(|files| files.parents.clone());
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let selection = self.selection.clone();
        let read = cx.background_spawn(async move {
            let parents = parents.unwrap_or_default();
            read_images(
                &*backend,
                &repo,
                &path,
                &selection,
                &parents,
                pointers.as_ref(),
            )
        });
        cx.spawn(async move |this, cx| {
            let sides = read.await;
            this.update(cx, |this, cx| {
                if this.image_turn.is_current(turn) {
                    this.images.update(cx, |images, cx| images.show(sides, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Shows more of the file above or below a hunk.
    pub(super) fn expand(&mut self, key: HunkKey, above: bool, cx: &mut Context<Self>) {
        let (Some(doc), Some(at), None) = (
            self.document().cloned(),
            self.selection.new_side(),
            &self.around.reading,
        ) else {
            return;
        };
        let path = if key.0.is_empty() {
            self.selection.path().unwrap_or_default().to_string()
        } else {
            key.0.clone()
        };
        let turn = self.around_turn.next();
        self.around.reading = Some(key.clone());
        let mut files = self.around.files.clone();
        let mut asked = self.around.asked.clone();
        let more = asked.entry(key).or_default();
        if above {
            more.above += CONTEXT_EXPAND_STEP;
        } else {
            more.below += CONTEXT_EXPAND_STEP;
        }
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let fallback = self.selection.path().map(str::to_string);
        let named = path.clone();
        let read = cx.background_spawn(async move {
            if let Entry::Vacant(place) = files.entry(path.clone()) {
                let (commit, index) = match &at {
                    FileAt::Disk => (None, false),
                    FileAt::Index => (None, true),
                    FileAt::Commit(oid) => (Some(oid.as_str()), false),
                };
                let text = backend.get_file_content(&repo, &path, commit, index)?;
                let lines = context_lines(&text, &at, doc.original());
                place.insert(lines);
            }
            let doc = doc.expanded(fallback.as_deref(), &files, &asked);
            Ok::<_, String>((doc, files, asked))
        });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if !this.around_turn.is_current(turn) {
                    return;
                }
                this.around.reading = None;
                match answer {
                    Ok((doc, files, asked)) => {
                        this.around.files = files;
                        this.around.asked = asked;
                        let top = this.top_row();
                        this.diff.finish(Ok(Some(Arc::new(doc))));
                        this.lay_out(cx);
                        this.restore_top(top);
                    }
                    Err(why) => cx.emit(SurfaceEvent::error(format!(
                        "Couldn't load context for {named}: {why}"
                    ))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Opens the first file of a commit. The last one picked wins.
    pub(super) fn pick_commit(&mut self, oid: String, cx: &mut Context<Self>) {
        self.rail_state.tab = RailTab::Files;
        let turn = self.pick_turn.next();
        let open = |this: &mut Self, oid: String, first: Option<String>, cx: &mut Context<Self>| {
            let selection = Selection::Commit {
                oid,
                path: first,
                parent: None,
            };
            this.set_selection(selection, cx);
        };
        let here = matches!(&self.selection, Selection::Commit { oid: shown, parent: None, .. } if *shown == oid);
        if let Some(files) = self.files.value().filter(|_| here) {
            let first = files.files.first().map(|file| file.path.clone());
            return open(self, oid, first, cx);
        }
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let id = oid.clone();
        let read = cx.background_spawn(async move { backend.get_commit_files(&repo, &id, None) });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if !this.pick_turn.is_current(turn) {
                    return;
                }
                match answer {
                    Ok(files) => {
                        let first = files.into_iter().next().map(|file| file.path);
                        open(this, oid, first, cx);
                    }
                    Err(why) => {
                        let what = "Couldn't list the files of this commit";
                        this.emit_toast(ToastKind::Error, format!("{what}: {why}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

/// A line as it is drawn: code without its sign.
pub(super) fn shown_text(doc: &Document, line: usize) -> &str {
    if is_code(doc.diff.lines[line].kind) {
        doc.diff.body(line)
    } else {
        doc.diff.content(line)
    }
}
