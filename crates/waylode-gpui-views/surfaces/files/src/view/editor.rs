// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The open files: tabs in up to three groups, saving, and closing.
//!
//! A file open in two groups is one document with two panes, so a draft is
//! never in two versions.

use std::collections::{HashMap, HashSet};

use gpui::{
    div, prelude::*, px, AnyElement, App, ClipboardItem, Context, DragMoveEvent, Entity,
    EventEmitter, FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels, Point, Role,
    ScrollHandle, Window,
};
use serde::{Deserialize, Serialize};
use waylode_explorer::groups::{
    EditorGroup, EditorGroups, GroupId, Tab, TabKey, TabKind, MAX_GROUPS,
};
use waylode_explorer::{buffer::TextBuffer, formats};
use waylode_gpui_views::explorer::backend::AgentTarget;
use waylode_gpui_views::explorer::diff_pane::DiffPane;
use waylode_gpui_views::explorer::document::{Document, Loaded};
use waylode_gpui_views::explorer::editor::Beside;
use waylode_gpui_views::explorer::guards::Guards;
use waylode_gpui_views::explorer::history::short_id;
use waylode_gpui_views::explorer::margin::{Margin, Subject};
use waylode_gpui_views::explorer::settings::{EditorSettings, MarginSide};
use waylode_gpui_views::explorer::view::ExplorerCommand;
use waylode_gpui_views::kit::dialog::DialogAnswer;
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, empty, icon_button, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    icon, Destination, Dialog, DialogSpec, Icon, Load, Menu, MenuEntry, SurfaceEvent, Theme,
    ToastKind,
};

use super::actions::{Actions, Host};
use super::pane::{FilePane, PaneEvent};
use super::tree::OpenHow;
use super::version::restore_question;
use super::{ask, ask_in, file_icon, pressable};
use crate::model::agent_text::{compose_diff, safe_text, selection_ref, Patch};
use crate::model::file_ops::{describe_tray, is_at_or_under, remap, TrayOutcome};
use crate::model::file_status::{classify, ChangeKind};
use crate::model::layout::{group_widths, GROUP_MIN_WIDTH};
use crate::model::tabs::{
    discard_words, load_groups, save_groups, tabs_to_close, Close, MAX_KEPT_TABS,
};

/// The key and words the Svelte app keeps the margin under.
const MARGIN_PREF: &str = "waylode.editor.margin";
const DIVIDER_STEP: f32 = 24.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum TabCommand {
    Previous,
    Next,
    First,
    Last,
    Close,
    Menu,
    MoveLeft,
    MoveRight,
}

/// What a key does on an edge between two panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum EdgeKey {
    Less,
    More,
    Least,
    Most,
}

pub(super) fn bind_keys(cx: &mut App) {
    let bind = waylode_gpui_views::kit::bind;
    bind(
        cx,
        "FilesTab",
        vec![
            ("left", Box::new(TabCommand::Previous)),
            ("right", Box::new(TabCommand::Next)),
            ("home", Box::new(TabCommand::First)),
            ("end", Box::new(TabCommand::Last)),
            ("delete", Box::new(TabCommand::Close)),
            ("shift-f10", Box::new(TabCommand::Menu)),
            ("alt-shift-left", Box::new(TabCommand::MoveLeft)),
            ("alt-shift-right", Box::new(TabCommand::MoveRight)),
        ],
    );
    bind(
        cx,
        "FilesEdge",
        vec![
            ("left", Box::new(EdgeKey::Less)),
            ("right", Box::new(EdgeKey::More)),
            ("home", Box::new(EdgeKey::Least)),
            ("end", Box::new(EdgeKey::Most)),
        ],
    );
}

#[derive(Clone, Debug, PartialEq)]
pub enum AreaEvent {
    Surface(SurfaceEvent),
    /// The file in front changed.
    Shown(Option<String>),
    /// Show this folder or file in the tree.
    Reveal(String),
    /// A file was written: statuses and the tree are out of date.
    Saved(String),
}

struct OpenFile {
    document: Entity<Document>,
    beside: Beside,
}

enum Pane {
    File(Entity<FilePane>),
    Changes(Entity<DiffPane>),
}

enum Question {
    Close {
        group: GroupId,
        keys: Vec<TabKey>,
        pin: Option<TabKey>,
        drafts: Vec<String>,
    },
    Reload(String),
    Overwrite(String),
    SaveAs(String),
    Restore {
        path: String,
        commit: String,
        token: String,
    },
}

#[derive(Clone)]
enum MenuChoice {
    Close(Close),
    Reopen,
    Pin,
    Split,
    MoveNext,
    CopyPath,
    Reveal,
    OpenFile,
    OpenChanges,
    SendFile,
    Tray,
    SendChanges,
    Show(TabKey),
    Recipient(String),
    /// Send the waiting text to this agent.
    SendTo(String),
}

/// A tab being dragged.
#[derive(Clone)]
struct DraggedTab {
    group: GroupId,
    key: TabKey,
    name: String,
}

impl Render for DraggedTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        div()
            .px(px(10.))
            .py(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.accent)
            .bg(theme.surface)
            .text_color(theme.text)
            .child(self.name.clone())
    }
}

/// The edge after this group, and where the pointer was last.
struct DraggedDivider(usize);

pub(super) struct NoLabel;

impl Render for NoLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[derive(Serialize, Deserialize)]
struct MarginPref {
    side: String,
    #[serde(default = "yes")]
    overview: bool,
}

fn yes() -> bool {
    true
}

const SIDES: [(&str, MarginSide); 4] = [
    ("off", MarginSide::Off),
    ("changes", MarginSide::Changes),
    ("blame-strip", MarginSide::BlameStrip),
    ("blame-names", MarginSide::BlameNames),
];

pub struct EditorArea {
    host: Host,
    actions: Entity<Actions>,
    settings: Entity<EditorSettings>,
    groups: EditorGroups,
    files: HashMap<String, OpenFile>,
    panes: HashMap<(GroupId, TabKey), Pane>,
    /// The Tab stop of each group: the tab in front.
    tab_focus: HashMap<GroupId, FocusHandle>,
    strips: HashMap<GroupId, ScrollHandle>,
    /// Drafts of files that moved, for when the new path is read.
    carried: HashMap<String, String>,
    dialog: Option<(Entity<Dialog>, Question)>,
    /// What the dialog gave focus to: where the next try is typed.
    dialog_focus: Option<FocusHandle>,
    menu: Option<Entity<Menu<MenuChoice>>>,
    menu_for: Option<(GroupId, TabKey)>,
    agents: Load<Vec<AgentTarget>>,
    /// The agent the person chose, and text that waits for that choice.
    recipient: Option<String>,
    waiting: Option<String>,
    width: f32,
    /// Where a divider was taken hold of, and the widths then.
    grabbed: Option<(Pixels, f64)>,
    shown: Option<String>,
    told_limit: bool,
    focus: FocusHandle,
}

impl EventEmitter<AreaEvent> for EditorArea {}

impl Focusable for EditorArea {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        let group = self.groups.active_group();
        let pane = group.active().and_then(|key| self.pane(group.id(), key));
        match pane {
            Some(Pane::File(pane)) => pane.focus_handle(cx),
            Some(Pane::Changes(pane)) => pane.focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl EditorArea {
    pub fn new(
        host: Host,
        actions: Entity<Actions>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let kept: Option<MarginPref> = host.prefs.get(MARGIN_PREF);
        let side = kept.as_ref().and_then(|kept| {
            let side = SIDES.iter().find(|(name, _)| *name == kept.side);
            side.map(|(_, side)| *side)
        });
        let settings = EditorSettings {
            side: if host.folder {
                MarginSide::Off
            } else {
                side.unwrap_or(MarginSide::Changes)
            },
            overview: kept.is_none_or(|it| it.overview),
            ..Default::default()
        };
        let settings = cx.new(|_| settings);
        let groups = if host.folder {
            None
        } else {
            load_groups(&*host.prefs, &host.root_text())
        };
        cx.observe(&actions, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            host,
            actions,
            settings,
            groups: groups.unwrap_or_default(),
            files: HashMap::new(),
            panes: HashMap::new(),
            tab_focus: HashMap::new(),
            strips: HashMap::new(),
            carried: HashMap::new(),
            dialog: None,
            dialog_focus: None,
            menu: None,
            menu_for: None,
            agents: Load::Idle,
            recipient: None,
            waiting: None,
            width: 0.,
            grabbed: None,
            shown: None,
            told_limit: false,
            focus: cx.focus_handle().tab_stop(true),
        };
        this.sync(window, cx);
        this.read_agents(cx);
        this
    }

    // What others ask

    pub fn groups(&self) -> &EditorGroups {
        &self.groups
    }

    pub fn dialog(&self) -> Option<Entity<Dialog>> {
        self.dialog.as_ref().map(|(dialog, _)| dialog.clone())
    }

    pub fn document(&self, path: &str) -> Option<&Entity<Document>> {
        self.files.get(path).map(|it| &it.document)
    }

    fn pane(&self, group: GroupId, key: &TabKey) -> Option<&Pane> {
        self.panes.get(&(group, key.clone()))
    }

    /// The file in front, when it is not a tab of changes.
    pub fn active_file(&self) -> Option<&Entity<FilePane>> {
        let group = self.groups.active_group();
        match self.pane(group.id(), group.active()?)? {
            Pane::File(pane) => Some(pane),
            Pane::Changes(_) => None,
        }
    }

    pub fn active_path(&self) -> Option<&str> {
        Some(&self.groups.active_group().active()?.path)
    }

    pub fn is_dirty(&self, path: &str, cx: &App) -> bool {
        self.document(path).is_some_and(|it| it.read(cx).is_dirty())
    }

    /// Files with edits that are not saved.
    pub fn drafts(&self, cx: &App) -> Vec<String> {
        let mut out: Vec<String> = self.files.keys().cloned().collect();
        out.retain(|path| self.is_dirty(path, cx));
        out.sort();
        out
    }

    fn say(&self, kind: ToastKind, text: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(AreaEvent::Surface(SurfaceEvent::toast(kind, text)));
    }

    // Opening

    pub fn open(
        &mut self,
        path: &str,
        how: OpenHow,
        line: Option<usize>,
        column: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = TabKey::file(path);
        match how {
            OpenHow::Look => {
                let drafts: HashSet<String> = self.drafts(cx).into_iter().collect();
                self.groups.open_preview(key, |path| drafts.contains(path));
            }
            OpenHow::Keep | OpenHow::As(_) => self.groups.open_pinned(key),
            OpenHow::Changes => self.groups.open_pinned(TabKey::diff(path)),
            OpenHow::Side => self.open_beside(key),
        }
        self.arranged(window, cx);
        let Some(pane) = self.active_file().cloned() else {
            return;
        };
        pane.update(cx, |pane, cx| {
            if let OpenHow::As(mode) = how {
                pane.set_mode(mode, cx);
            }
            if let Some(line) = line {
                pane.go_to(line, column, window, cx);
            }
        });
    }

    /// Opens in the group to the right, making one if there is none.
    fn open_beside(&mut self, key: TabKey) {
        let from = self.groups.active_group().id();
        if self.groups.active_group().tabs().is_empty() {
            return self.groups.open_pinned(key);
        }
        match self.next_group(from) {
            Some(next) => {
                self.groups.focus(next);
                self.groups.open_pinned(key);
            }
            None => self.split_with(from, key),
        }
    }

    /// The group after this one; the first again once no more can be made.
    fn next_group(&self, id: GroupId) -> Option<GroupId> {
        let all = self.groups.groups();
        let at = all.iter().position(|it| it.id() == id)?;
        match all.get(at + 1) {
            Some(next) => Some(next.id()),
            None if all.len() >= MAX_GROUPS => Some(all[0].id()),
            None => None,
        }
    }

    /// A new group on the right that shows only this tab.
    fn split_with(&mut self, from: GroupId, key: TabKey) {
        let copied = self.groups.group(from).and_then(|it| it.active().cloned());
        let Ok(new) = self.groups.split(from) else {
            return;
        };
        self.groups.open_pinned(key.clone());
        if let Some(copied) = copied.filter(|it| *it != key) {
            self.groups.move_tab(new, &copied, from, None);
        }
        self.groups.focus(new);
    }

    pub fn open_blame(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open(path, OpenHow::Keep, None, None, window, cx);
        if let Some(pane) = self.active_file().cloned() {
            pane.update(cx, |pane, cx| pane.open_blame(cx));
        }
    }

    /// The groups changed: makes what is shown, keeps it, and tells the page.
    fn arranged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(window, cx);
        self.keep(cx);
        cx.notify();
    }

    fn keep(&mut self, cx: &mut Context<Self>) {
        if self.host.folder {
            return;
        }
        let kept = save_groups(&*self.host.prefs, &self.host.root_text(), &self.groups);
        // A list that cannot be stored still holds until the window closes.
        if kept.is_ok_and(|omitted| omitted > 0) && !self.told_limit {
            self.told_limit = true;
            let text = format!("Each editor group remembers its first {MAX_KEPT_TABS} tabs. The rest stay open until you quit.");
            self.say(ToastKind::Info, text, cx);
        }
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups: Vec<EditorGroup> = self.groups.groups().to_vec();
        let has_tab = |id: GroupId, key: &TabKey| {
            let group = groups.iter().find(|it| it.id() == id);
            group.is_some_and(|it| it.position(key).is_some())
        };
        let gone = self
            .panes
            .iter()
            .filter(|((id, key), _)| !has_tab(*id, key));
        // Keys must still lead somewhere when what had them is taken away.
        let lost_focus = gone.into_iter().any(|(_, pane)| {
            let focus = match pane {
                Pane::File(pane) => pane.focus_handle(cx),
                Pane::Changes(pane) => pane.focus_handle(cx),
            };
            focus.contains_focused(window, cx)
        });
        self.panes.retain(|(id, key), _| has_tab(*id, key));
        self.files.retain(|path, _| {
            let key = TabKey::file(path);
            groups.iter().any(|it| it.position(&key).is_some())
        });
        let ids: HashSet<GroupId> = groups.iter().map(EditorGroup::id).collect();
        self.tab_focus.retain(|id, _| ids.contains(id));
        self.strips.retain(|id, _| ids.contains(id));
        for group in &groups {
            let id = group.id();
            self.tab_focus
                .entry(id)
                .or_insert_with(|| cx.focus_handle().tab_stop(true));
            let strip = self.strips.entry(id).or_default();
            let Some(key) = group.active() else {
                continue;
            };
            if let Some(at) = group.position(key) {
                strip.scroll_to_item(at);
            }
            let place = (id, key.clone());
            if self.panes.contains_key(&place) {
                continue;
            }
            let pane = match key.kind {
                TabKind::File => Pane::File(self.new_file_pane(&key.path, window, cx)),
                TabKind::Diff => {
                    let (path, backend) = (key.path.clone(), self.host.explorer.clone());
                    Pane::Changes(cx.new(|cx| DiffPane::new(path, backend, cx)))
                }
            };
            self.panes.insert(place, pane);
        }
        if lost_focus {
            let focus = self.focus_handle(cx);
            window.focus(&focus, cx);
        }
        let shown = self.active_path().map(str::to_string);
        if shown != self.shown {
            self.shown = shown.clone();
            cx.emit(AreaEvent::Shown(shown));
        }
    }

    fn new_file_pane(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FilePane> {
        let (document, beside) = self.file(path, window, cx);
        let host = self.host.clone();
        let pane = cx.new(|cx| FilePane::new(host, document, beside, window, cx));
        cx.subscribe_in(&pane, window, |this, pane, event, window, cx| {
            let path = pane.read(cx).path().to_string();
            this.pane_event(&path, event.clone(), window, cx);
        })
        .detach();
        pane
    }

    fn file(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Document>, Beside) {
        if let Some(file) = self.files.get(path) {
            return (file.document.clone(), file.beside.clone());
        }
        let (backend, settings) = (self.host.explorer.clone(), self.settings.clone());
        let document = cx.new(|_| Document::new(path, backend.clone()));
        let subject = Subject::Working { path: path.into() };
        let margin =
            cx.new(|cx| Margin::new(subject, document.clone(), settings.clone(), backend, cx));
        let guards = cx.new(|cx| Guards::new(document.clone(), settings.clone(), cx));
        let beside = Beside {
            settings,
            margin,
            guards: Some(guards),
        };
        let of = path.to_string();
        cx.observe_in(&document, window, move |this, _, window, cx| {
            this.document_changed(&of, window, cx);
        })
        .detach();
        let file = OpenFile {
            document: document.clone(),
            beside: beside.clone(),
        };
        self.files.insert(path.into(), file);
        self.load(&document, cx);
        (document, beside)
    }

    fn document_changed(&mut self, path: &str, _: &mut Window, cx: &mut Context<Self>) {
        // A tab with a draft is not one that browsing may reuse.
        if self.is_dirty(path, cx) {
            let key = TabKey::file(path);
            let ids: Vec<GroupId> = self.groups.groups().iter().map(EditorGroup::id).collect();
            let pinned = ids.iter().filter(|id| self.groups.pin(**id, &key)).count();
            if pinned > 0 {
                self.keep(cx);
            }
        }
        cx.notify();
    }

    fn load(&mut self, document: &Entity<Document>, cx: &mut Context<Self>) {
        let load = document.update(cx, |it, _| it.begin_load());
        let path = document.read(cx).path().to_string();
        let (backend, of) = (self.host.explorer.clone(), path.clone());
        let weak = document.downgrade();
        ask(
            cx,
            move || Loaded {
                content: backend.read(&of),
                preview: formats::has_preview(&of).then(|| backend.preview(&of)),
            },
            move |this, loaded, cx| {
                let Some(document) = weak.upgrade() else {
                    return;
                };
                let used = document.update(cx, |it, cx| it.finish_load(load, loaded, cx));
                if !used {
                    return;
                }
                let Some(draft) = this.carried.remove(&path) else {
                    return;
                };
                let put = document.update(cx, |it, cx| {
                    it.edit(cx, |buffer| {
                        buffer.select_all();
                        let (range, _) = buffer.selection_utf16();
                        buffer.replace_utf16(Some(range), &draft);
                    })
                });
                if put.is_none() {
                    // It opens read-only now; the words must not be lost.
                    cx.write_to_clipboard(ClipboardItem::new_string(draft));
                    let text = format!(
                        "{path} can't be edited, so your unsaved text was copied to the clipboard."
                    );
                    this.say(ToastKind::Warning, text, cx);
                }
            },
        );
    }

    /// Reads every open file again; drafts stay and learn of a conflict.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let documents: Vec<_> = self.files.values().map(|it| it.document.clone()).collect();
        for document in documents {
            self.load(&document, cx);
        }
        for file in self.files.values() {
            file.beside.margin.update(cx, Margin::reload);
        }
        for pane in self.panes.values() {
            match pane {
                Pane::File(pane) => pane.update(cx, FilePane::refreshed),
                Pane::Changes(pane) => pane.update(cx, DiffPane::reload),
            }
        }
        self.read_agents(cx);
    }

    /// A file or folder has a new path. Its tabs and drafts go with it.
    pub fn moved(&mut self, from: &str, to: &str, window: &mut Window, cx: &mut Context<Self>) {
        for path in self.drafts(cx) {
            if !is_at_or_under(&path, from) {
                continue;
            }
            let text = self.files[&path]
                .document
                .read(cx)
                .buffer()
                .map(TextBuffer::text);
            self.carried
                .insert(remap(&path, from, to), text.unwrap_or_default());
        }
        let was_active = self.groups.active_group().id();
        let groups: Vec<EditorGroup> = self.groups.groups().to_vec();
        for group in &groups {
            let id = group.id();
            for (at, tab) in group.tabs().iter().enumerate() {
                if !is_at_or_under(&tab.key.path, from) {
                    continue;
                }
                let key = TabKey {
                    path: remap(&tab.key.path, from, to),
                    kind: tab.key.kind,
                };
                self.groups.focus(id);
                self.groups.open_pinned(key.clone());
                self.groups.close(id, &tab.key);
                self.groups.reorder(id, &key, at);
            }
            let active = group.active().map(|key| TabKey {
                path: remap(&key.path, from, to),
                kind: key.kind,
            });
            if let Some(active) = active {
                self.groups.activate(id, &active);
            }
        }
        self.groups.focus(was_active);
        self.arranged(window, cx);
    }

    /// A file or folder is gone. Tabs with a draft stay, to keep the draft.
    pub fn deleted(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let drafts = self.drafts(cx);
        let groups: Vec<EditorGroup> = self.groups.groups().to_vec();
        for group in &groups {
            let gone = |key: &TabKey| {
                is_at_or_under(&key.path, path)
                    && (key.kind == TabKind::Diff || !drafts.contains(&key.path))
            };
            let keys: Vec<TabKey> = group.tabs().iter().map(|it| it.key.clone()).collect();
            let keys: Vec<TabKey> = keys.into_iter().filter(gone).collect();
            self.groups.close_many(group.id(), &keys);
        }
        self.arranged(window, cx);
        self.refresh(cx);
    }

    // Saving

    fn save(&mut self, path: &str, overwrite: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document(path).cloned() else {
            return;
        };
        if let Some(why) = document.read(cx).read_only().map(str::to_string) {
            let why = if self.host.folder {
                "This folder is read-only. Choose Allow editing in the Explorer to save files in it."
                    .to_string()
            } else {
                why
            };
            return self.say(ToastKind::Error, format!("Not saved. {why}"), cx);
        }
        let begun = document.update(cx, |it, cx| {
            cx.notify();
            it.begin_save(overwrite)
        });
        let Some((text, base, version)) = begun else {
            return;
        };
        let (backend, path) = (self.host.explorer.clone(), path.to_string());
        let (written, of) = (text.clone(), path.clone());
        cx.spawn_in(window, async move |this, cx| {
            let answer = cx
                .background_spawn(
                    async move { backend.save(&of, &written, base.as_deref(), overwrite) },
                )
                .await;
            let note = answer.as_ref().ok().and_then(|it| it.note.clone());
            // Holding the document finishes a save whose tab has gone.
            let saved = document.update(cx, |it, cx| it.finish_save(version, &text, answer, cx));
            let _ = this.update(cx, |this, cx| {
                if let Some(note) = note {
                    this.say(ToastKind::Warning, note, cx);
                }
                if saved {
                    // What the host parses, such as a table, is of the new text.
                    this.load(&document, cx);
                    for pane in this.panes.values() {
                        if let Pane::Changes(pane) = pane {
                            pane.update(cx, DiffPane::reload);
                        }
                    }
                    this.say(ToastKind::Success, format!("Saved {path}."), cx);
                    cx.emit(AreaEvent::Saved(path));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_as(
        &mut self,
        path: String,
        to: String,
        asked: Entity<Dialog>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.document(&path).and_then(|it| {
            let text = it.read(cx).buffer().map(TextBuffer::to_saved);
            text
        });
        let Some(text) = text else {
            return;
        };
        let (host, target) = (self.host.clone(), to.clone());
        self.dialog = Some((asked, Question::SaveAs(path.clone())));
        ask_in(
            window,
            cx,
            move || host.files.write_new_file(&host.root_text(), &target, &text),
            move |this, answer, window, cx| match answer {
                Ok(done) => {
                    this.dialog = None;
                    if !done.checked {
                        let text = "This ran without a policy check: no gate was available.";
                        this.say(ToastKind::Warning, text, cx);
                    }
                    if let Some(document) = this.document(&path) {
                        document.update(cx, |it, _| it.discard());
                    }
                    let key = TabKey::file(&path);
                    let ids: Vec<_> = this.groups.groups().iter().map(EditorGroup::id).collect();
                    for id in ids {
                        this.groups.close(id, &key);
                    }
                    this.open(&to, OpenHow::Keep, None, None, window, cx);
                    cx.emit(AreaEvent::Saved(to));
                }
                Err(error) => {
                    if let Some((dialog, _)) = &this.dialog {
                        if let Some(focus) = &this.dialog_focus {
                            window.focus(focus, cx);
                        }
                        dialog.update(cx, |it, cx| it.refuse(error.message(), cx));
                    }
                }
            },
        );
    }

    /// Puts a file back as a commit has it. What Git has no copy of is named
    /// and asked about first; a draft open here stays and learns of a conflict.
    fn restore(
        &mut self,
        path: &str,
        commit: String,
        confirmed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (host, path, at) = (self.host.clone(), path.to_string(), commit.clone());
        let of = path.clone();
        ask_in(
            window,
            cx,
            move || {
                let root = host.root_text();
                host.files
                    .restore_file(&root, &at, &of, confirmed.as_deref())
            },
            move |this, answer, window, cx| match answer {
                Ok(done) => {
                    if let Some(loss) = done.output {
                        let text = restore_question(&path, &loss, &commit);
                        let spec =
                            DialogSpec::confirm("Overwrite this file?", text, "Restore file")
                                .destructive();
                        let question = Question::Restore {
                            path,
                            commit,
                            token: loss.token,
                        };
                        return this.ask_person(spec, question, window, cx);
                    }
                    if !done.checked {
                        let text = "This ran without a policy check: no gate was available.";
                        this.say(ToastKind::Warning, text, cx);
                    }
                    let text = format!("Restored {path} from {}", short_id(&commit));
                    this.say(ToastKind::Success, text, cx);
                    this.refresh(cx);
                    cx.emit(AreaEvent::Saved(path));
                }
                Err(why) => {
                    let text = format!("Couldn't restore the file: {why}");
                    this.say(ToastKind::Error, text, cx);
                }
            },
        );
    }

    // Questions

    fn ask_person(
        &mut self,
        spec: DialogSpec,
        question: Question,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog.is_some() {
            return;
        }
        let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
        self.dialog_focus = window.focused(cx);
        cx.subscribe_in(&dialog, window, |this, _, answer, window, cx| {
            this.answered(answer.clone(), window, cx);
        })
        .detach();
        self.dialog = Some((dialog, question));
        cx.notify();
    }

    fn answered(&mut self, answer: DialogAnswer, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dialog, question)) = self.dialog.take() else {
            return;
        };
        cx.notify();
        let DialogAnswer::Confirmed(text) = answer else {
            return;
        };
        match question {
            Question::Close {
                group,
                keys,
                pin,
                drafts,
            } => {
                for path in drafts {
                    if let Some(document) = self.document(&path) {
                        document.update(cx, |it, _| it.discard());
                    }
                }
                self.close_now(group, &keys, pin, window, cx);
            }
            Question::Reload(path) => self.reload_now(&path, cx),
            Question::Overwrite(path) => self.save(&path, true, window, cx),
            Question::Restore {
                path,
                commit,
                token,
            } => self.restore(&path, commit, Some(token), window, cx),
            Question::SaveAs(path) => {
                let to = text.unwrap_or_default().trim().to_string();
                if !to.is_empty() {
                    self.save_as(path, to, dialog, window, cx);
                }
            }
        }
    }

    fn discard_spec(paths: &[String]) -> DialogSpec {
        DialogSpec::confirm(
            "Discard Unsaved Edits?",
            discard_words(paths),
            "Discard Unsaved Edits",
        )
        .destructive()
    }

    pub fn close(
        &mut self,
        group: GroupId,
        close: Close,
        key: &TabKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drafts = self.drafts(cx);
        let is_dirty = |path: &str| drafts.iter().any(|it| it == path);
        let Some(of) = self.groups.group(group) else {
            return;
        };
        let keys = tabs_to_close(of, close, key, is_dirty);
        if keys.is_empty() {
            return;
        }
        // A tab of changes has no draft, even of a file that has one.
        let files: Vec<TabKey> = keys
            .iter()
            .filter(|it| it.kind == TabKind::File)
            .cloned()
            .collect();
        let lost: Vec<String> = files
            .iter()
            .map(|it| it.path.clone())
            .filter(|path| is_dirty(path) && !self.is_held_elsewhere(group, path))
            .collect();
        let pin = (close == Close::Others).then(|| key.clone());
        if lost.is_empty() {
            return self.close_now(group, &keys, pin, window, cx);
        }
        let spec = Self::discard_spec(&lost);
        let question = Question::Close {
            group,
            keys,
            pin,
            drafts: lost,
        };
        self.ask_person(spec, question, window, cx);
    }

    fn is_held_elsewhere(&self, group: GroupId, path: &str) -> bool {
        let key = TabKey::file(path);
        let others = self.groups.groups().iter().filter(|it| it.id() != group);
        others.into_iter().any(|it| it.position(&key).is_some())
    }

    fn close_now(
        &mut self,
        group: GroupId,
        keys: &[TabKey],
        pin: Option<TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.groups.close_many(group, keys);
        if let Some(pin) = pin {
            self.groups.pin(group, &pin);
        }
        self.arranged(window, cx);
        self.focus_tab(window, cx);
    }

    fn focus_tab(&self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.groups.active_group().id();
        let handle = match self.tab_focus.get(&id) {
            Some(handle) if !self.groups.active_group().tabs().is_empty() => handle.clone(),
            _ => self.focus.clone(),
        };
        window.focus(&handle, cx);
    }

    fn ask_reload(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty(path, cx) {
            let spec = Self::discard_spec(&[path.to_string()]);
            self.ask_person(spec, Question::Reload(path.into()), window, cx);
        } else {
            self.reload_now(path, cx);
        }
    }

    fn reload_now(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(document) = self.document(path).cloned() {
            document.update(cx, |it, _| it.discard());
            self.load(&document, cx);
        }
    }

    fn pane_event(
        &mut self,
        path: &str,
        event: PaneEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PaneEvent::Save => self.save(path, false, window, cx),
            PaneEvent::Overwrite => {
                let conflict = self.document(path).and_then(|it| it.read(cx).conflict());
                if conflict.is_none_or(|it| !it.actual.is_empty()) {
                    return self.save(path, true, window, cx);
                }
                let text = format!("{path} has no recorded disk version. Saving will replace whatever is on disk, including changes made since you started editing.");
                let spec =
                    DialogSpec::confirm("Overwrite Without a Known Version?", text, "Overwrite")
                        .destructive();
                self.ask_person(spec, Question::Overwrite(path.into()), window, cx);
            }
            PaneEvent::Reload => self.ask_reload(path, window, cx),
            PaneEvent::SaveAs => {
                let spec = DialogSpec::text("Save as a new file", "Path", path, "Save")
                    .message("A path in this checkout. A file that exists is not replaced.");
                self.ask_person(spec, Question::SaveAs(path.into()), window, cx);
            }
            PaneEvent::Open {
                path: to,
                line,
                column,
            } => {
                let how = if to == path {
                    OpenHow::Keep
                } else {
                    OpenHow::Look
                };
                self.open(&to, how, line, column, window, cx);
            }
            PaneEvent::Send(text) => self.send(text, window, cx),
            PaneEvent::Tray(first, last) => self.add_to_tray(path, first, last, cx),
            PaneEvent::Restore(commit) => self.restore(path, commit, None, window, cx),
            PaneEvent::OpenOutside => {
                let path = path.to_string();
                self.actions
                    .update(cx, |it, cx| it.open_outside(path, false, cx));
            }
            PaneEvent::Surface(event) => cx.emit(AreaEvent::Surface(event)),
            PaneEvent::MarginChanged => {
                let now = self.settings.read(cx);
                let side = SIDES.iter().find(|(_, side)| *side == now.side);
                let pref = MarginPref {
                    side: side.map_or("changes", |(name, _)| name).into(),
                    overview: now.overview,
                };
                // The choice still holds here when it cannot be stored.
                let _ = self.host.prefs.set(MARGIN_PREF, &pref);
            }
        }
    }

    // Agents

    fn read_agents(&mut self, cx: &mut Context<Self>) {
        if self.agents.is_loading() {
            return;
        }
        self.agents.start();
        let backend = self.host.explorer.clone();
        ask(
            cx,
            move || backend.agents(),
            |this, answer, cx| {
                this.agents.finish(answer);
                cx.notify();
            },
        );
    }

    /// Puts text in an agent's prompt: the only one, the chosen one, or the
    /// one picked from a menu.
    pub fn send(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        let backend = self.host.explorer.clone();
        // Agents come and go, so who is there is asked at each send.
        ask_in(
            window,
            cx,
            move || backend.agents(),
            move |this, answer, window, cx| {
                this.agents.finish(answer);
                if let Load::Failed { message, .. } = &this.agents {
                    let text = format!("The agents could not be read: {message}");
                    return this.say(ToastKind::Error, text, cx);
                }
                let agents = this.agents.value().cloned().unwrap_or_default();
                let chosen = agents
                    .iter()
                    .find(|it| Some(&it.id) == this.recipient.as_ref());
                match (chosen, agents.as_slice()) {
                    (_, []) => {
                        let text = "No live agent or shell session to send to: open one first.";
                        this.say(ToastKind::Warning, text, cx);
                    }
                    (Some(agent), _) | (None, [agent]) => {
                        let agent = agent.id.clone();
                        this.actions
                            .update(cx, |it, cx| it.send_text(agent, text, cx));
                    }
                    _ => {
                        this.waiting = Some(text);
                        let rows = agents
                            .iter()
                            .map(|it| {
                                MenuEntry::new(it.label.clone(), MenuChoice::SendTo(it.id.clone()))
                            })
                            .collect();
                        let at = window.mouse_position();
                        this.show_menu("Session that receives this", rows, None, at, window, cx);
                    }
                }
            },
        );
    }

    fn send_changes(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (backend, of) = (self.host.explorer.clone(), path.to_string());
        let checkout = self
            .host
            .root
            .file_name()
            .map(|it| it.to_string_lossy().into_owned());
        let path = path.to_string();
        ask_in(
            window,
            cx,
            move || backend.change_since_head(&of),
            move |this, answer, window, cx| {
                let change = match answer {
                    Ok(change) => change,
                    Err(why) => {
                        let text = format!("Couldn't read the changes: {why}");
                        return this.say(ToastKind::Error, text, cx);
                    }
                };
                let patches = [("staged", &change.staged), ("unstaged", &change.unstaged)];
                let patches = patches.map(|(source, it)| Patch {
                    source,
                    text: &it.text,
                    cut: it.truncated.as_deref(),
                });
                let out = compose_diff(&path, &checkout.unwrap_or_default(), &patches);
                if out.text.is_empty() {
                    let text = format!("{path} has no uncommitted changes to send.");
                    return this.say(ToastKind::Info, text, cx);
                }
                if out.omitted > 0 {
                    let text = format!("The diff is too long to send whole: {} lines were left out, and the text says so.", out.omitted);
                    this.say(ToastKind::Warning, text, cx);
                }
                this.send(out.text, window, cx);
            },
        );
    }

    fn add_to_tray(&mut self, path: &str, first: usize, last: usize, cx: &mut Context<Self>) {
        let (host, path) = (self.host.clone(), path.to_string());
        ask(
            cx,
            move || {
                host.files
                    .add_to_tray(&host.root_text(), &path, first, last)
            },
            |this, answer, cx| {
                let mut out = TrayOutcome::default();
                match answer {
                    Ok(true) => out.added = 1,
                    Ok(false) => out.already = 1,
                    Err(why) => out.refused.push(why),
                }
                let kind = if out.refused.is_empty() {
                    ToastKind::Success
                } else {
                    ToastKind::Error
                };
                this.say(kind, describe_tray(&out), cx);
            },
        );
    }

    // Menus

    fn show_menu(
        &mut self,
        label: &'static str,
        rows: Vec<MenuEntry<MenuChoice>>,
        of: Option<(GroupId, TabKey)>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = cx.new(|cx| Menu::open(label, rows, at, window, cx));
        cx.subscribe_in(&menu, window, |this, menu, event, window, cx| match event {
            MenuEvent::Chose(choice) => this.chose(choice.clone(), window, cx),
            MenuEvent::Closed => {
                if this.menu.as_ref() == Some(menu) {
                    this.menu = None;
                }
                cx.notify();
            }
        })
        .detach();
        self.menu = Some(menu);
        self.menu_for = of;
        cx.notify();
    }

    fn kind_of(&self, path: &str, cx: &App) -> ChangeKind {
        classify(self.actions.read(cx).status_of(path))
    }

    fn open_tab_menu(
        &mut self,
        id: GroupId,
        key: TabKey,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuChoice as C;
        let drafts = self.drafts(cx);
        let Some(group) = self.groups.group(id) else {
            return;
        };
        let Some(tab) = group.tabs().iter().find(|it| it.key == key) else {
            return;
        };
        let close = |label: &'static str, close| {
            let some = tabs_to_close(group, close, &key, |path| {
                drafts.iter().any(|it| it == path)
            });
            if some.is_empty() {
                MenuEntry::unavailable(label, "there is no such tab")
            } else {
                MenuEntry::new(label, C::Close(close))
            }
        };
        let only = |can: bool, label: &'static str, choice, why: &'static str| {
            if can {
                MenuEntry::new(label, choice)
            } else {
                MenuEntry::unavailable(label, why)
            }
        };
        let room = self.groups.groups().len() < MAX_GROUPS;
        let alone = self.groups.groups().len() == 1 && group.tabs().len() == 1;
        let mut rows = vec![
            close("Close", Close::This).icon(Icon::X),
            close("Close others", Close::Others),
            close("Close to the right", Close::Right),
            close("Close saved", Close::Saved),
            close("Close all", Close::All),
            only(
                self.groups.can_reopen(),
                "Reopen closed tab",
                C::Reopen,
                "no tab was closed",
            ),
            only(tab.preview, "Pin", C::Pin, "it is pinned").apart(),
            only(room, "Split right", C::Split, "3 groups at most"),
            only(
                !alone,
                "Move to next group",
                C::MoveNext,
                "it is the only tab",
            ),
            MenuEntry::new("Copy path", C::CopyPath)
                .icon(Icon::Copy)
                .apart(),
            MenuEntry::new("Reveal in explorer", C::Reveal),
        ];
        if !self.host.folder {
            let changed = self.kind_of(&key.path, cx) != ChangeKind::Clean;
            let why = "it has no uncommitted changes";
            rows.push(if key.kind == TabKind::Diff {
                MenuEntry::new("Open file", C::OpenFile)
            } else {
                only(changed, "Open changes", C::OpenChanges, why)
            });
            rows.push(
                MenuEntry::new("Send file to agent", C::SendFile)
                    .icon(Icon::Send)
                    .apart(),
            );
            rows.push(match self.host.files.tray_unavailable() {
                Some(why) => MenuEntry::unavailable("Add to context tray", why),
                None => MenuEntry::new("Add to context tray", C::Tray),
            });
            rows.push(only(changed, "Send diff to agent", C::SendChanges, why));
        }
        self.show_menu("Tab actions", rows, Some((id, key)), at, window, cx);
    }

    fn open_tab_list(&mut self, id: GroupId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.groups.group(id) else {
            return;
        };
        let rows = group.tabs().iter().map(|tab| {
            let label = match tab.key.kind {
                TabKind::File => tab.name().to_string(),
                TabKind::Diff => format!("{} (changes)", tab.name()),
            };
            let folder = tab.key.path.rsplit_once('/').map_or("", |(it, _)| it);
            let dirty = tab.key.kind == TabKind::File && self.is_dirty(&tab.key.path, cx);
            let hint = match (dirty, folder) {
                (true, "") => "Unsaved".to_string(),
                (true, folder) => format!("Unsaved · {folder}"),
                (false, folder) => folder.to_string(),
            };
            MenuEntry::new(label, MenuChoice::Show(tab.key.clone()))
                .hint(hint)
                .checked(Some(&tab.key) == group.active())
        });
        let rows = rows.collect();
        let of = group.active().map(|key| (id, key.clone()));
        let at = window.mouse_position();
        self.show_menu("Open tabs", rows, of, at, window, cx);
    }

    fn open_recipients(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.agents.value().cloned().unwrap_or_default();
        let rows = agents
            .into_iter()
            .map(|it| {
                let checked = Some(&it.id) == self.recipient.as_ref();
                MenuEntry::new(it.label, MenuChoice::Recipient(it.id)).checked(checked)
            })
            .collect();
        let at = window.mouse_position();
        self.show_menu("Session that receives sends", rows, None, at, window, cx);
    }

    fn chose(&mut self, choice: MenuChoice, window: &mut Window, cx: &mut Context<Self>) {
        use MenuChoice as C;
        match &choice {
            C::Recipient(id) => {
                self.recipient = Some(id.clone());
                return cx.notify();
            }
            C::SendTo(id) => {
                let (id, text) = (id.clone(), self.waiting.take().unwrap_or_default());
                return self.actions.update(cx, |it, cx| it.send_text(id, text, cx));
            }
            _ => {}
        }
        let Some((id, key)) = self.menu_for.clone() else {
            return;
        };
        let path = key.path.clone();
        match choice {
            C::Close(close) => self.close(id, close, &key, window, cx),
            C::Reopen => self.reopen(window, cx),
            C::Pin => {
                self.groups.pin(id, &key);
                self.arranged(window, cx);
            }
            C::Split => {
                self.groups.activate(id, &key);
                let _ = self.groups.split(id);
                self.arranged(window, cx);
            }
            C::MoveNext => self.move_to_next(id, &key, window, cx),
            C::CopyPath => cx.write_to_clipboard(ClipboardItem::new_string(path)),
            C::Reveal => cx.emit(AreaEvent::Reveal(path)),
            C::OpenFile => self.open(&path, OpenHow::Keep, None, None, window, cx),
            C::OpenChanges => self.open(&path, OpenHow::Changes, None, None, window, cx),
            C::SendFile => self.send(selection_ref(&safe_text(&path), None), window, cx),
            C::Tray => self
                .actions
                .update(cx, |it, cx| it.add_to_tray(vec![path], cx)),
            C::SendChanges => self.send_changes(&path, window, cx),
            C::Show(key) => self.activate(id, &key, window, cx),
            C::Recipient(_) | C::SendTo(_) => {}
        }
    }

    // Tabs

    fn activate(&mut self, id: GroupId, key: &TabKey, window: &mut Window, cx: &mut Context<Self>) {
        self.groups.activate(id, key);
        self.arranged(window, cx);
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.groups.reopen_last_closed();
        self.arranged(window, cx);
    }

    fn move_to_next(
        &mut self,
        id: GroupId,
        key: &TabKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.groups.groups().len();
        let at = self.groups.groups().iter().position(|it| it.id() == id);
        let Some(at) = at else {
            return;
        };
        if count > 1 {
            let next = self.groups.groups()[(at + 1) % count].id();
            self.groups.move_tab(id, key, next, None);
        } else if self.groups.active_group().tabs().len() > 1 {
            self.groups.activate(id, key);
            if let Ok(new) = self.groups.split(id) {
                // The copy in the new group is the one that stays. Moving it
                // onto itself from the old group leaves no closed tab behind.
                self.groups.move_tab(id, key, new, None);
            }
        }
        self.arranged(window, cx);
    }

    fn drop_tab(
        &mut self,
        tab: &DraggedTab,
        to: GroupId,
        at: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if tab.group != to {
            self.groups.move_tab(tab.group, &tab.key, to, at);
        } else if let Some(group) = self.groups.group(to) {
            let (from, count) = (group.position(&tab.key), group.tabs().len());
            let at = at.unwrap_or(count);
            // The gap it was dropped in closes by one when it leaves.
            let at = at - usize::from(from.is_some_and(|from| from < at));
            self.groups.reorder(to, &tab.key, at);
        }
        self.arranged(window, cx);
    }

    fn tab_command(
        &mut self,
        id: GroupId,
        command: TabCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.groups.group(id) else {
            return;
        };
        let Some(key) = group.active().cloned() else {
            return;
        };
        let (at, count) = (group.position(&key).unwrap_or(0), group.tabs().len());
        let go = match command {
            TabCommand::Previous => (at + count - 1) % count,
            TabCommand::Next => (at + 1) % count,
            TabCommand::First => 0,
            TabCommand::Last => count - 1,
            TabCommand::Close => return self.close(id, Close::This, &key, window, cx),
            TabCommand::Menu => {
                let bounds = self.strips.get(&id).map(ScrollHandle::bounds);
                let at = bounds.map_or(window.mouse_position(), |it| it.bottom_left());
                return self.open_tab_menu(id, key, at, window, cx);
            }
            TabCommand::MoveLeft | TabCommand::MoveRight => {
                let right = command == TabCommand::MoveRight;
                return self.move_by_key(id, &key, at, right, window, cx);
            }
        };
        let to = group.tabs()[go].key.clone();
        self.activate(id, &to, window, cx);
        self.focus_tab(window, cx);
    }

    fn move_by_key(
        &mut self,
        id: GroupId,
        key: &TabKey,
        at: usize,
        right: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all = self.groups.groups();
        let group = all.iter().position(|it| it.id() == id).unwrap_or(0);
        let count = all[group].tabs().len();
        if right && at + 1 < count {
            self.groups.reorder(id, key, at + 1);
        } else if !right && at > 0 {
            self.groups.reorder(id, key, at - 1);
        } else {
            let next = if right {
                all.get(group + 1)
            } else {
                group.checked_sub(1).and_then(|it| all.get(it))
            };
            let Some((next, count)) = next.map(|it| (it.id(), it.tabs().len())) else {
                return;
            };
            let to = if right { 0 } else { count };
            self.groups.move_tab(id, key, next, Some(to));
        }
        self.arranged(window, cx);
        self.focus_tab(window, cx);
    }

    /// Runs a key of the page; false when it is not for the editor.
    pub fn run(
        &mut self,
        command: ExplorerCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use ExplorerCommand as C;
        let id = self.groups.active_group().id();
        let key = self.groups.active_group().active().cloned();
        let pane = self.active_file().cloned();
        match command {
            C::ReopenTab => self.reopen(window, cx),
            C::NextGroup => {
                let all = self.groups.groups();
                let at = all.iter().position(|it| it.id() == id).unwrap_or(0);
                let next = all[(at + 1) % all.len()].id();
                self.groups.focus(next);
                self.arranged(window, cx);
                self.focus_tab(window, cx);
            }
            C::Save
            | C::CloseTab
            | C::NextTab
            | C::PreviousTab
            | C::MoveTabToNextGroup
            | C::SplitRight
            | C::OpenChanges => {
                let Some(key) = key else {
                    return true;
                };
                match command {
                    C::Save => self.save(&key.path, false, window, cx),
                    C::CloseTab => self.close(id, Close::This, &key, window, cx),
                    C::NextTab => self.tab_command(id, TabCommand::Next, window, cx),
                    C::PreviousTab => self.tab_command(id, TabCommand::Previous, window, cx),
                    C::MoveTabToNextGroup => self.move_to_next(id, &key, window, cx),
                    C::SplitRight => {
                        let _ = self.groups.split(id);
                        self.arranged(window, cx);
                    }
                    _ => self.open(&key.path, OpenHow::Changes, None, None, window, cx),
                }
            }
            C::ToggleTextView
            | C::SendToAgent
            | C::NextChange
            | C::PreviousChange
            | C::MarginOptions
            | C::FocusMargin
            | C::ToggleHistory
            | C::OlderVersion
            | C::NewerVersion => {
                let Some(pane) = pane else {
                    return true;
                };
                pane.update(cx, |pane, cx| match command {
                    C::ToggleTextView => {
                        use crate::model::formats::PreviewMode as Mode;
                        let to = if pane.mode() == Mode::Source {
                            Mode::Preview
                        } else {
                            Mode::Source
                        };
                        pane.set_mode(to, cx);
                    }
                    C::SendToAgent => pane.send_lines(false, cx),
                    C::NextChange => pane.step_change(true, window, cx),
                    C::PreviousChange => pane.step_change(false, window, cx),
                    C::MarginOptions => pane.open_margin_menu(window.mouse_position(), window, cx),
                    C::FocusMargin => {
                        let editor = pane.editor().clone();
                        editor.update(cx, |it, cx| it.focus_margin(window, cx));
                    }
                    C::ToggleHistory => pane.toggle_history(window, cx),
                    C::OlderVersion => pane.step_history(true, cx),
                    _ => pane.step_history(false, cx),
                });
            }
            C::Dismiss => {
                let closed = pane.is_some_and(|it| it.update(cx, |it, cx| it.dismiss(window, cx)));
                // Out of the editor, where Tab indents, to where it moves on.
                if !closed {
                    self.focus_tab(window, cx);
                }
            }
            C::FocusTree | C::FocusFilter | C::Refresh | C::NextStop | C::PreviousStop => {
                return false
            }
        }
        true
    }

    // Drawing

    fn draw_tab(
        &self,
        group: &EditorGroup,
        at: usize,
        tab: &Tab,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (id, key) = (group.id(), tab.key.clone());
        let active = group.active() == Some(&key);
        let is_diff = key.kind == TabKind::Diff;
        let dirty = !is_diff && self.is_dirty(&key.path, cx);
        let kind = self.kind_of(&key.path, cx);
        let name = tab.name().to_string();
        let title = if is_diff {
            format!("Uncommitted changes to {}", key.path)
        } else if dirty {
            format!("{} — Unsaved changes", key.path)
        } else if tab.preview {
            format!("{} (preview — double-click to pin)", key.path)
        } else {
            key.path.clone()
        };
        let word = if is_diff { "changes" } else { "file" };
        let selector = format!("tab-{word}-{}", key.path);
        let close_id = format!("tab-close-{word}-{}", key.path);
        let close_label = if is_diff {
            format!("Close {name} changes")
        } else {
            format!("Close {name}")
        };
        let place = at * 2 + usize::from(is_diff);
        let dragged = DraggedTab {
            group: id,
            key: key.clone(),
            name: name.clone(),
        };
        let focus = self.tab_focus.get(&id).filter(|_| active).cloned();
        let accent = theme.accent;
        let (k1, k2, k3, k4) = (key.clone(), key.clone(), key.clone(), key.clone());
        div()
            .id(("tab", place))
            .debug_selector(move || selector.clone())
            .role(Role::Tab)
            .aria_label(title.clone())
            .aria_selected(active)
            .tooltip(waylode_gpui_views::kit::widgets::tip(title))
            .when_some(focus, |this, focus| this.track_focus(&focus))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(7.))
            .border_1()
            .border_color(gpui::transparent_black())
            .when(active, |this| this.bg(theme.surface))
            .when(!active, |this| this.text_color(theme.muted))
            .when(tab.preview, |this| this.italic())
            .cursor_pointer()
            .hover(|style| style.bg(theme.hover))
            .focus_visible(move |style| style.border_color(accent))
            .on_drag(dragged, |tab, _, _, cx| cx.new(|_| tab.clone()))
            .drag_over::<DraggedTab>(move |style, _, _, _| style.border_color(accent))
            .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                this.drop_tab(tab, id, Some(at), window, cx);
            }))
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.activate(id, &k1, window, cx);
                    if event.click_count() > 1 {
                        this.groups.pin(id, &k1);
                        this.arranged(window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_tab_menu(id, k2.clone(), event.position, window, cx);
                }),
            )
            .on_aux_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if event.is_middle_click() {
                        this.close(id, Close::This, &k3, window, cx);
                    }
                }),
            )
            .child(icon(
                if is_diff {
                    Icon::GitCompare
                } else {
                    file_icon(&key.path)
                },
                px(13.),
                theme.muted,
            ))
            .child(div().max_w(px(180.)).truncate().child(name))
            .when(is_diff, |this| this.child(caption("changes", theme)))
            .when(dirty, |this| {
                this.child(
                    div()
                        .id("unsaved")
                        .role(Role::Image)
                        .aria_label("Unsaved changes")
                        .size(px(7.))
                        .rounded_full()
                        .bg(theme.warn),
                )
            })
            .when(!dirty && !is_diff && kind != ChangeKind::Clean, |this| {
                this.child(
                    div()
                        .id("changed")
                        .role(Role::Image)
                        .aria_label(kind.label())
                        .size(px(6.))
                        .rounded_full()
                        .bg(theme.info),
                )
            })
            .child(
                div()
                    .id("close")
                    .debug_selector(move || close_id.clone())
                    .role(Role::Button)
                    .aria_label(close_label)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(18.))
                    .rounded(px(5.))
                    .hover(|style| style.bg(theme.border))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(id, Close::This, &k4, window, cx);
                    }))
                    .child(icon(Icon::X, px(11.), theme.muted)),
            )
            .into_any_element()
    }

    fn draw_tabs(
        &self,
        group: &EditorGroup,
        hidden: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = group.id();
        let all = self.groups.groups();
        let position = all.iter().position(|it| it.id() == id).unwrap_or(0) + 1;
        let label = if all.len() > 1 {
            format!("Open files, group {position} of {}", all.len())
        } else {
            "Open files".to_string()
        };
        let strip = self.strips.get(&id).cloned().unwrap_or_default();
        let overflows = strip.max_offset().x > px(0.);
        let tabs = group.tabs().iter().enumerate();
        let tabs: Vec<_> = tabs
            .map(|(at, tab)| self.draw_tab(group, at, tab, theme, cx))
            .collect();
        let has_tabs = !tabs.is_empty();
        let many_agents = self.agents.value().is_some_and(|it| it.len() > 1);
        let split = if all.len() < MAX_GROUPS {
            icon_button(
                format!("split-{position}"),
                Icon::Columns,
                "Split editor right",
                theme,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                let _ = this.groups.split(id);
                this.arranged(window, cx);
            }))
        } else {
            let why = format!("The editor has {MAX_GROUPS} groups, the most it can show");
            disabled_button(format!("split-{position}"), "Split", why, theme)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .p(px(4.))
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("tab-strip")
                    .debug_selector(move || format!("tab-strip-{position}"))
                    .key_context("FilesTab")
                    .role(Role::TabList)
                    .aria_label(label)
                    .on_action(cx.listener(move |this, command: &TabCommand, window, cx| {
                        this.tab_command(id, *command, window, cx);
                    }))
                    .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                        this.drop_tab(tab, id, None, window, cx);
                    }))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&strip)
                    .when(!has_tabs, |this| {
                        this.child(caption("No open files", theme))
                    })
                    .children(tabs),
            )
            .when(hidden > 0, |this| {
                let count = all.len();
                this.child(
                    button(
                        "group-next",
                        format!("{position} of {count}"),
                        Tone::Neutral,
                        theme,
                    )
                    .aria_label(format!("Group {position} of {count}. Show the next group"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run(ExplorerCommand::NextGroup, window, cx);
                    })),
                )
            })
            .when(has_tabs && overflows, |this| {
                this.child(
                    icon_button(
                        format!("tab-list-{position}"),
                        Icon::ChevronDown,
                        "Show all open tabs",
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_tab_list(id, window, cx);
                    })),
                )
            })
            .when(has_tabs && many_agents, |this| {
                this.child(
                    icon_button(
                        format!("recipient-{position}"),
                        Icon::Send,
                        "Choose which session receives sends",
                        theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_recipients(window, cx);
                    })),
                )
            })
            .when(has_tabs, |this| {
                this.child(split).child(
                    icon_button(
                        format!("tab-more-{position}"),
                        Icon::Ellipsis,
                        "More actions for the open tab",
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let active = this.groups.group(id).and_then(|it| it.active().cloned());
                        if let Some(key) = active {
                            let at = window.mouse_position();
                            this.open_tab_menu(id, key, at, window, cx);
                        }
                    })),
                )
            })
    }

    fn draw_path(
        &self,
        id: GroupId,
        key: &TabKey,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let path = key.path.clone();
        let is_diff = key.kind == TabKind::Diff;
        let kind = self.kind_of(&path, cx);
        let parts: Vec<&str> = path.split('/').collect();
        let last = parts.len() - 1;
        let crumbs = parts.iter().enumerate().map(|(at, part)| {
            if at == last {
                return div().flex_none().child(part.to_string()).into_any_element();
            }
            let folder = parts[..=at].join("/");
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(
                    pressable(
                        format!("crumb-{folder}"),
                        format!("Reveal {folder}/ in the Explorer"),
                        theme,
                    )
                    .text_color(theme.muted)
                    .child(part.to_string())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(AreaEvent::Reveal(folder.clone()));
                    })),
                )
                .child(icon(Icon::ChevronRight, px(10.), theme.muted))
                .into_any_element()
        });
        let crumbs: Vec<_> = crumbs.collect();
        let pane = match self.pane(id, key) {
            Some(Pane::File(pane)) => Some(pane.clone()),
            _ => None,
        };
        let (blame, history) = pane.as_ref().map_or((false, false), |it| {
            let it = it.read(cx);
            (it.blame().is_some(), it.history().is_some())
        });
        let dirty = !is_diff && self.is_dirty(&path, cx);
        let read_only = self.host.folder && self.host.explorer.save_unavailable().is_some();
        let in_repository = !self.host.folder && !is_diff;
        let open = |path: &str| path.to_string();
        let (p1, p2, p3, p4, p5) = (
            open(&path),
            open(&path),
            open(&path),
            open(&path),
            open(&path),
        );
        toolbar(theme)
            .id("path-strip")
            .debug_selector(|| "path-strip".into())
            .child(
                div()
                    .id("path-crumbs")
                    .role(Role::Navigation)
                    .aria_label("Path to the open file")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .children(crumbs)
                    .when(kind != ChangeKind::Clean, |this| {
                        this.child(chip(kind.label(), Tone::Info, theme))
                    })
                    .when(dirty, |this| this.child(chip("Unsaved", Tone::Warn, theme))),
            )
            .child(
                icon_button("path-copy", Icon::Copy, "Copy relative path", theme).on_click(
                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(p1.clone())),
                ),
            )
            .when(read_only, |this| {
                this.child(chip("Read-only folder", Tone::Muted, theme))
            })
            .when(in_repository, |this| {
                this.child(
                    button("path-editor", "Editor", Tone::Neutral, theme)
                        .aria_label("Open in preferred editor")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let path = p2.clone();
                            this.actions
                                .update(cx, |it, cx| it.open_outside(path, true, cx));
                        })),
                )
                .child(
                    icon_button(
                        "path-default-app",
                        Icon::ExternalLink,
                        "Open in default application",
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let path = p3.clone();
                        this.actions
                            .update(cx, |it, cx| it.open_outside(path, false, cx));
                    })),
                )
                .when(kind != ChangeKind::Clean, |this| {
                    this.child(
                        icon_button("path-changes", Icon::GitCompare, "Open changes", theme)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open(&p4, OpenHow::Changes, None, None, window, cx);
                            })),
                    )
                })
                .child(
                    button("path-diff", "Diff", Tone::Neutral, theme)
                        .aria_label("View in Diff Tab")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let to = Destination::Diff {
                                repo: this.host.root.clone(),
                                commit: None,
                                path: Some(p5.clone()),
                                staged: false,
                            };
                            cx.emit(AreaEvent::Surface(SurfaceEvent::Go(to)));
                        })),
                )
                .children(pane.clone().map(|pane| {
                    toggle_chip("path-history", "History", history, theme).on_click(
                        move |_, window, cx| {
                            pane.update(cx, |it, cx| it.toggle_history(window, cx));
                        },
                    )
                }))
                .children(pane.map(|pane| {
                    toggle_chip("path-blame", "Blame", blame, theme).on_click(move |_, _, cx| {
                        pane.update(cx, |it, cx| it.toggle_blame(cx));
                    })
                }))
            })
    }

    fn draw_changes(
        &self,
        pane: &Entity<DiffPane>,
        path: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (to_open, to_send, reload) = (path.to_string(), path.to_string(), pane.clone());
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                toolbar(theme)
                    .child(caption("Uncommitted changes", theme))
                    .child(div().flex_1())
                    .child(
                        icon_button(
                            "changes-reload",
                            Icon::RefreshCw,
                            "Read the changes again",
                            theme,
                        )
                        .on_click(move |_, _, cx| reload.update(cx, DiffPane::reload)),
                    )
                    .child(
                        button("changes-open-file", "Open file", Tone::Neutral, theme).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.open(&to_open, OpenHow::Keep, None, None, window, cx);
                            }),
                        ),
                    )
                    .child(
                        button("changes-send", "Send diff to agent", Tone::Neutral, theme)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.send_changes(&to_send, window, cx);
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(pane.clone()))
            .into_any_element()
    }

    fn draw_group(
        &self,
        group: &EditorGroup,
        hidden: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = group.id();
        let key = group.active().cloned();
        let accent = theme.accent;
        let body = match key.as_ref().and_then(|key| self.pane(id, key)) {
            Some(Pane::File(pane)) => pane.clone().into_any_element(),
            Some(Pane::Changes(pane)) => {
                let path = key.as_ref().map_or("", |it| it.path.as_str());
                self.draw_changes(pane, path, theme, cx)
            }
            None => empty(
                "no-file",
                "No file opened",
                "Single-click previews a file; double-click pins it. Filter the tree with globs, /regex/, or ~fuzzy.",
                theme,
            )
            .into_any_element(),
        };
        div()
            .id("group")
            .size_full()
            .flex()
            .flex_col()
            .min_w_0()
            .min_h_0()
            // Anything done in a group makes it the active one.
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                if this.groups.active_group().id() != id {
                    this.groups.focus(id);
                    this.arranged(window, cx);
                }
            }))
            .child(self.draw_tabs(group, hidden, theme, cx))
            .children(key.as_ref().map(|key| self.draw_path(id, key, theme, cx)))
            .child(
                div()
                    .id("group-body")
                    .role(Role::TabPanel)
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .drag_over::<DraggedTab>(move |style, tab, _, _| {
                        if tab.group == id {
                            style
                        } else {
                            style.border_color(accent)
                        }
                    })
                    .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                        if tab.group != id {
                            this.drop_tab(tab, id, None, window, cx);
                        }
                    }))
                    .child(body),
            )
            .into_any_element()
    }

    fn resize(&mut self, at: usize, by: f32, cx: &mut Context<Self>) {
        if self.width <= 0. {
            return;
        }
        let shares: Vec<f64> = self
            .groups
            .groups()
            .iter()
            .map(EditorGroup::fraction)
            .collect();
        let Some(widths) = group_widths(self.width, &shares) else {
            return;
        };
        let left = (widths[at] + by)
            .max(GROUP_MIN_WIDTH)
            .min(widths[at] + widths[at + 1] - GROUP_MIN_WIDTH);
        let by = f64::from((left - widths[at]) / self.width);
        self.groups.resize(at, by);
        cx.notify();
    }

    fn draw_divider(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme.accent;
        div()
            .id(("divider", at))
            .debug_selector(move || format!("group-divider-{at}"))
            .key_context("FilesEdge")
            .role(Role::Splitter)
            .aria_label(format!("Resize editor groups {} and {}", at + 1, at + 2))
            .focusable()
            .tab_stop(true)
            .w(px(5.))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .bg(theme.border.opacity(0.5))
            .hover(move |style| style.bg(accent))
            .focus_visible(move |style| style.bg(accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let share = this.groups.groups()[at].fraction();
                    this.grabbed = Some((event.position.x, share));
                    if event.click_count > 1 {
                        let next = this.groups.groups()[at + 1].fraction();
                        this.groups.resize(at, (next - share) / 2.);
                        this.keep(cx);
                        cx.notify();
                    }
                }),
            )
            .on_drag(DraggedDivider(at), |_, _, _, cx| cx.new(|_| NoLabel))
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedDivider>, _, cx| {
                    if event.drag(cx).0 != at || this.width <= 0. {
                        return;
                    }
                    let Some((from, share)) = this.grabbed else {
                        return;
                    };
                    let wanted =
                        share + f64::from(f32::from(event.event.position.x - from) / this.width);
                    let by = wanted - this.groups.groups()[at].fraction();
                    this.resize(at, by as f32 * this.width, cx);
                }),
            )
            .on_action(cx.listener(move |this, key: &EdgeKey, _, cx| {
                let by = match key {
                    EdgeKey::Less => -DIVIDER_STEP,
                    EdgeKey::More => DIVIDER_STEP,
                    EdgeKey::Least => -this.width,
                    EdgeKey::Most => this.width,
                };
                this.resize(at, by, cx);
                this.keep(cx);
            }))
            .into_any_element()
    }
}

impl Render for EditorArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let groups: Vec<EditorGroup> = self.groups.groups().to_vec();
        let shares: Vec<f64> = groups.iter().map(EditorGroup::fraction).collect();
        let mut parts = Vec::new();
        match group_widths(self.width, &shares) {
            Some(widths) => {
                for (at, group) in groups.iter().enumerate() {
                    if at > 0 {
                        parts.push(self.draw_divider(at - 1, &theme, cx));
                    }
                    let body = self.draw_group(group, 0, &theme, cx);
                    parts.push(
                        div()
                            .id(("group-place", at))
                            .debug_selector(move || format!("group-{}", at + 1))
                            .flex_grow(widths[at])
                            .flex_shrink(1.)
                            .flex_basis(px(0.))
                            .min_w_0()
                            .h_full()
                            .child(body)
                            .into_any_element(),
                    );
                }
            }
            None => {
                let group = self.groups.active_group().clone();
                parts.push(self.draw_group(&group, groups.len() - 1, &theme, cx));
            }
        }
        let (weak, known) = (cx.weak_entity(), self.width);
        let measure = gpui::canvas(
            move |bounds, window, cx| {
                let width = f32::from(bounds.size.width);
                // A change noted while drawing would not draw again.
                if width != known {
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.width = width;
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        );
        div()
            .id("editor-area")
            .debug_selector(|| "editor-area".into())
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .min_w_0()
            .min_h_0()
            .child(measure.absolute().size_full())
            .children(parts)
            .children(self.menu.clone())
    }
}
