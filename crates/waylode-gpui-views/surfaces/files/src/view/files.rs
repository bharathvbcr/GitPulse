// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Code page: the files on the left, the editor, and the live pulse.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, DragMoveEvent, Entity, EventEmitter,
    FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels, Role, Window,
};
use waylode_gpui_views::explorer::view::ExplorerCommand;
use waylode_gpui_views::kit::widgets::{button, icon_button, notice, surface, toggle_chip, Tone};
use waylode_gpui_views::kit::{Icon, Prefs, SurfaceEvent, Theme, ToastKind};

use super::actions::{ActionEvent, Actions, Host};
use super::ask_in;
use super::editor::{AreaEvent, EdgeKey, EditorArea, NoLabel};
use super::pulse::{Pulse, PulseEvent};
use super::tree::{OpenHow, TreeEvent, TreePanel};
use crate::backend::FilesBackend;
use crate::model::layout::{
    clamp_tree_width, pane_layout, KeptWidth, LayoutMode, PaneLayout, SidePane, Wanted,
    EDITOR_MIN_WIDTH, GUTTERS, PULSE_WIDTH, TREE_MIN_WIDTH, TREE_PREF, TREE_STEP, TREE_WIDTH,
};
use crate::model::search::Rail;

const PULSE_PREF: &str = "gitpulse.explorer.livePulse";

/// Keys of the whole page, besides those of the explorer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum FilesCommand {
    ToggleTree,
    TogglePulse,
    Find,
    GoToLine,
    SearchContents,
    SendReference,
    SendLines,
    AddToTray,
    OpenInEditor,
}

pub(super) fn bind_keys(cx: &mut App) {
    use waylode_gpui_views::kit::bind;
    use FilesCommand as C;
    // These follow the explorer's own, so they win where both have one.
    bind(
        cx,
        "Explorer",
        vec![
            ("secondary-b", Box::new(C::ToggleTree)),
            ("secondary-shift-d", Box::new(C::TogglePulse)),
            ("secondary-f", Box::new(C::Find)),
            ("secondary-g", Box::new(C::GoToLine)),
            ("secondary-shift-f", Box::new(C::SearchContents)),
            ("secondary-l", Box::new(C::SendReference)),
            ("secondary-shift-l", Box::new(C::SendLines)),
            ("alt-secondary-l", Box::new(C::AddToTray)),
            ("alt-shift-t", Box::new(ExplorerCommand::ReopenTab)),
            ("alt-shift-g", Box::new(ExplorerCommand::NextGroup)),
        ],
    );
    // A letter alone is typed where there is text to type in.
    for context in ["FilesTree", "FilesView", "FilesTab"] {
        bind(cx, context, vec![("o", Box::new(C::OpenInEditor))]);
    }
}

/// One folder with everything that belongs to it. The repository's stays while
/// another folder is browsed, with its drafts.
#[derive(Clone)]
struct Place {
    host: Host,
    actions: Entity<Actions>,
    tree: Entity<TreePanel>,
    area: Entity<EditorArea>,
}

pub struct FilesView {
    files: Arc<dyn FilesBackend>,
    prefs: Arc<dyn Prefs>,
    repository: Place,
    folder: Option<Place>,
    pulse: Entity<Pulse>,
    show_tree: bool,
    show_pulse: bool,
    preferred: SidePane,
    compact: Option<SidePane>,
    width: f32,
    tree_width: f32,
    grabbed: Option<(Pixels, f32)>,
    /// The host is asking whether a folder may be edited.
    asking: bool,
    focus: FocusHandle,
}

impl EventEmitter<SurfaceEvent> for FilesView {}

impl Focusable for FilesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

struct DraggedEdge;

impl FilesView {
    pub fn new(
        files: Arc<dyn FilesBackend>,
        prefs: Arc<dyn Prefs>,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let host = Host::new(root, false, files.clone(), prefs.clone());
        let repository = Self::place(host, window, cx);
        let pulse = cx.new(|cx| Pulse::new(repository.actions.clone(), cx));
        cx.subscribe_in(&pulse, window, |this, _, event, window, cx| match event {
            PulseEvent::Open(path) => this.open_file(path, None, window, cx),
            PulseEvent::Blame(path) => this.open_blame(path, window, cx),
            PulseEvent::Hide => this.toggle(SidePane::Pulse, cx),
            PulseEvent::Surface(event) => cx.emit(event.clone()),
        })
        .detach();
        // A button that goes once it has worked takes the focus with it. Keys
        // then go on from what was around it.
        cx.on_focus_lost(window, |this, window, cx| {
            let around = window.focus_lost_restore_target(cx);
            if let Some(around) = around.filter(|it| this.focus.contains(it, window)) {
                window.focus(&around, cx);
            }
        })
        .detach();
        let shown = repository.area.read(cx).active_path().map(str::to_string);
        repository
            .tree
            .update(cx, |it, cx| it.show_open_file(shown.as_deref(), cx));
        pulse.update(cx, |it, cx| it.show(shown, cx));
        let kept: Option<KeptWidth> = prefs.get(TREE_PREF);
        Self {
            files,
            show_pulse: prefs.get(PULSE_PREF).unwrap_or(true),
            prefs,
            repository,
            folder: None,
            pulse,
            show_tree: true,
            preferred: SidePane::Tree,
            compact: None,
            width: 0.,
            tree_width: kept.map_or(TREE_WIDTH, |it| clamp_tree_width(it.width, 0., 0.)),
            grabbed: None,
            asking: false,
            focus: cx.focus_handle(),
        }
    }

    fn place(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Place {
        let actions = cx.new(|cx| Actions::new(host.clone(), cx));
        let tree = cx.new(|cx| TreePanel::new(actions.clone(), window, cx));
        let area = cx.new(|cx| EditorArea::new(host.clone(), actions.clone(), window, cx));
        cx.observe(&actions, |_, _, cx| cx.notify()).detach();
        cx.observe(&area, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&actions, window, |this, from, event, window, cx| {
            this.action_event(from, event.clone(), window, cx);
        })
        .detach();
        cx.subscribe_in(&tree, window, |this, _, event, window, cx| {
            this.tree_event(event.clone(), window, cx);
        })
        .detach();
        cx.subscribe_in(&area, window, |this, from, event, window, cx| {
            this.area_event(from, event.clone(), window, cx);
        })
        .detach();
        Place {
            host,
            actions,
            tree,
            area,
        }
    }

    fn current(&self) -> &Place {
        self.folder.as_ref().unwrap_or(&self.repository)
    }

    pub fn area(&self) -> &Entity<EditorArea> {
        &self.current().area
    }

    pub fn tree(&self) -> &Entity<TreePanel> {
        &self.current().tree
    }

    pub fn actions(&self) -> &Entity<Actions> {
        &self.current().actions
    }

    /// The folder that is browsed instead of the repository.
    pub fn browsed(&self) -> Option<&Path> {
        self.folder.as_ref().map(|it| it.host.root.as_path())
    }

    // What the app around it asks

    fn open(
        &mut self,
        path: &str,
        how: OpenHow,
        line: Option<usize>,
        column: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compact = None;
        self.area().clone().update(cx, |it, cx| {
            it.open(path, how, line, column, window, cx);
        });
        cx.notify();
    }

    /// Shows a file of the repository.
    pub fn open_file(
        &mut self,
        path: &str,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.may_leave_folder(cx) {
            return;
        }
        self.folder = None;
        self.open(path, OpenHow::Look, line, None, window, cx);
    }

    pub fn open_blame(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_leave_folder(cx) {
            return;
        }
        self.folder = None;
        self.compact = None;
        let area = self.repository.area.clone();
        area.update(cx, |it, cx| it.open_blame(path, window, cx));
        cx.notify();
    }

    /// Marks a file an agent has just written.
    pub fn note_agent_edit(&mut self, path: &str, agent: &str, at: i64, cx: &mut Context<Self>) {
        self.repository.tree.update(cx, |it, cx| {
            it.edits.record(path, agent, at);
            cx.notify();
        });
        self.pulse.update(cx, |it, cx| {
            it.edits.record(path, agent, at);
            cx.notify();
        });
    }

    /// Something outside this page changed the files, or the person asked.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let place = self.current().clone();
        place.actions.update(cx, Actions::refresh);
        place.area.update(cx, EditorArea::refresh);
        self.pulse.update(cx, Pulse::read_file);
    }

    /// Files with edits that are not saved, for the question before quitting.
    pub fn drafts(&self, cx: &App) -> Vec<String> {
        let mut out = self.repository.area.read(cx).drafts(cx);
        if let Some(folder) = &self.folder {
            out.extend(folder.area.read(cx).drafts(cx));
        }
        out
    }

    // What the parts say

    fn action_event(
        &mut self,
        from: &Entity<Actions>,
        event: ActionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = match &self.folder {
            Some(folder) if folder.actions == *from => folder.clone(),
            _ => self.repository.clone(),
        };
        match event {
            ActionEvent::Surface(event) => cx.emit(event),
            ActionEvent::Created(path) => {
                place.area.update(cx, |it, cx| {
                    it.open(&path, OpenHow::Keep, None, None, window, cx);
                });
            }
            ActionEvent::Moved { from, to } => {
                place.tree.update(cx, |it, cx| it.moved(&from, &to, cx));
                place
                    .area
                    .update(cx, |it, cx| it.moved(&from, &to, window, cx));
            }
            ActionEvent::Deleted(path) => {
                place
                    .area
                    .update(cx, |it, cx| it.deleted(&path, window, cx));
            }
            ActionEvent::Changed => place.area.update(cx, EditorArea::refresh),
        }
    }

    fn area_event(
        &mut self,
        from: &Entity<EditorArea>,
        event: AreaEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = match &self.folder {
            Some(folder) if folder.area == *from => folder.clone(),
            _ => self.repository.clone(),
        };
        match event {
            AreaEvent::Surface(event) => cx.emit(event),
            AreaEvent::Shown(path) => {
                place
                    .tree
                    .update(cx, |it, cx| it.show_open_file(path.as_deref(), cx));
                if !place.host.folder {
                    self.pulse.update(cx, |it, cx| it.show(path, cx));
                }
            }
            AreaEvent::Reveal(path) => {
                if !self.layout().tree {
                    self.toggle(SidePane::Tree, cx);
                }
                place.tree.update(cx, |it, cx| {
                    it.set_rail(Rail::Files, window, cx);
                    it.reveal_folder(&path, cx);
                });
            }
            AreaEvent::Saved(_) => {
                place.actions.update(cx, Actions::refresh);
                if !place.host.folder {
                    cx.emit(SurfaceEvent::RepositoryChanged(place.host.root));
                }
            }
        }
        cx.notify();
    }

    fn tree_event(&mut self, event: TreeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TreeEvent::Open {
                path,
                how,
                line,
                column,
            } => self.open(&path, how, line, column, window, cx),
            TreeEvent::Blame(path) => self.open_blame(&path, window, cx),
            TreeEvent::Browse {
                folder,
                file,
                line,
                column,
            } => self.browse(PathBuf::from(folder), file, line, column, window, cx),
            TreeEvent::Back => self.leave_folder(window, cx),
            TreeEvent::AllowEdits => self.allow_edits(window, cx),
            TreeEvent::Surface(event) => cx.emit(event),
        }
    }

    // Another folder

    fn browse(
        &mut self,
        folder: PathBuf,
        file: Option<String>,
        line: Option<usize>,
        column: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if folder == self.repository.host.root {
            if !self.may_leave_folder(cx) {
                return;
            }
            self.folder = None;
        } else if self.browsed() != Some(&folder) {
            if !self.may_leave_folder(cx) {
                return;
            }
            let host = Host::new(folder, true, self.files.clone(), self.prefs.clone());
            let writable = host.explorer.save_unavailable().is_none();
            let place = Self::place(host, window, cx);
            place.tree.update(cx, |it, _| it.folder_writable = writable);
            self.folder = Some(place);
        }
        if let Some(file) = file {
            self.open(&file, OpenHow::Look, line, column, window, cx);
        }
        cx.notify();
    }

    /// A folder's editor goes when it is left, so a draft there must not be lost.
    fn may_leave_folder(&self, cx: &mut Context<Self>) -> bool {
        let Some(folder) = &self.folder else {
            return true;
        };
        let drafts = folder.area.read(cx).drafts(cx);
        if drafts.is_empty() {
            return true;
        }
        let text = format!(
            "Save or close the edited files of this folder first: {}.",
            drafts.join(", ")
        );
        cx.emit(SurfaceEvent::toast(ToastKind::Warning, text));
        false
    }

    fn leave_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_leave_folder(cx) {
            self.folder = None;
            let focus = self.repository.tree.focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    fn allow_edits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone().filter(|_| !self.asking) else {
            return;
        };
        self.asking = true;
        let (files, root) = (self.files.clone(), folder.host.root_text());
        ask_in(
            window,
            cx,
            move || files.allow_folder_edits(&root),
            move |this, answer, window, cx| {
                this.asking = false;
                // The person may have gone elsewhere while the host asked.
                if this.folder.as_ref().map(|it| &it.tree) != Some(&folder.tree) {
                    return;
                }
                match answer {
                    Ok(true) => this.reopen_writable(&folder, window, cx),
                    Ok(false) => {}
                    Err(why) => folder.tree.update(cx, |it, cx| {
                        it.folder_problem = Some(format!("Couldn't allow editing: {why}"));
                        cx.notify();
                    }),
                }
            },
        );
    }

    /// The folder again, now with a host that saves, and its tabs.
    fn reopen_writable(&mut self, old: &Place, window: &mut Window, cx: &mut Context<Self>) {
        let root = old.host.root.clone();
        let host = Host::new(root, true, self.files.clone(), self.prefs.clone());
        let place = Self::place(host, window, cx);
        place.tree.update(cx, |it, _| it.folder_writable = true);
        let active = old.area.read(cx).active_path().map(str::to_string);
        let groups = old.area.read(cx).groups().groups().to_vec();
        place.area.update(cx, |it, cx| {
            for tab in groups.iter().flat_map(|it| it.tabs()) {
                it.open(&tab.key.path, OpenHow::Keep, None, None, window, cx);
            }
            if let Some(active) = &active {
                it.open(active, OpenHow::Keep, None, None, window, cx);
            }
        });
        self.folder = Some(place);
        cx.notify();
    }

    // Layout

    pub fn layout(&self) -> PaneLayout {
        pane_layout(Wanted {
            width: self.width,
            tree: self.show_tree,
            pulse: self.show_pulse,
            preferred: self.preferred,
            compact: self.compact,
        })
    }

    pub fn toggle(&mut self, side: SidePane, cx: &mut Context<Self>) {
        let layout = self.layout();
        let (wanted, visible) = match side {
            SidePane::Tree => (self.show_tree, layout.tree),
            SidePane::Pulse => (self.show_pulse, layout.pulse),
        };
        self.preferred = side;
        let show = if !visible {
            self.compact = Some(side);
            true
        } else if layout.mode == LayoutMode::Compact {
            self.compact = None;
            wanted
        } else {
            false
        };
        match side {
            SidePane::Tree => self.show_tree = show,
            SidePane::Pulse => {
                self.show_pulse = show;
                // The choice still holds here when it cannot be stored.
                let _ = self.prefs.set(PULSE_PREF, &show);
            }
        }
        cx.notify();
    }

    fn reserve(&self) -> f32 {
        let pulse = if self.layout().pulse {
            PULSE_WIDTH + GUTTERS
        } else {
            0.
        };
        EDITOR_MIN_WIDTH + GUTTERS + pulse
    }

    fn set_tree_width(&mut self, width: f32, keep: bool, cx: &mut Context<Self>) {
        self.tree_width = clamp_tree_width(width, self.width, self.reserve());
        if keep {
            let width = self.tree_width;
            // The width still holds here when it cannot be stored.
            let _ = self.prefs.set(TREE_PREF, &KeptWidth { width });
        }
        cx.notify();
    }

    // Keys

    fn explorer_command(
        &mut self,
        command: &ExplorerCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let area = self.area().clone();
        if area.update(cx, |it, cx| it.run(*command, window, cx)) {
            return;
        }
        match command {
            ExplorerCommand::FocusTree => {
                self.show(SidePane::Tree, cx);
                let focus = self.tree().focus_handle(cx);
                window.focus(&focus, cx);
            }
            ExplorerCommand::FocusFilter => {
                self.show(SidePane::Tree, cx);
                self.tree()
                    .clone()
                    .update(cx, |it, cx| it.focus_field(window, cx));
            }
            ExplorerCommand::Refresh => self.refresh(cx),
            ExplorerCommand::NextStop => window.focus_next(cx),
            ExplorerCommand::PreviousStop => window.focus_prev(cx),
            _ => {}
        }
    }

    fn show(&mut self, side: SidePane, cx: &mut Context<Self>) {
        let layout = self.layout();
        let visible = match side {
            SidePane::Tree => layout.tree,
            SidePane::Pulse => layout.pulse,
        };
        if !visible {
            self.toggle(side, cx);
        }
    }

    fn command(&mut self, command: &FilesCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            FilesCommand::ToggleTree => return self.toggle(SidePane::Tree, cx),
            FilesCommand::TogglePulse => return self.toggle(SidePane::Pulse, cx),
            FilesCommand::SearchContents => {
                self.show(SidePane::Tree, cx);
                self.tree().clone().update(cx, |it, cx| {
                    it.set_rail(Rail::Search, window, cx);
                    it.focus_field(window, cx);
                });
                return;
            }
            _ => {}
        }
        let Some(pane) = self.area().read(cx).active_file().cloned() else {
            return;
        };
        match command {
            FilesCommand::OpenInEditor => {
                let path = pane.read(cx).path().to_string();
                if !self.current().host.folder {
                    self.actions()
                        .clone()
                        .update(cx, |it, cx| it.open_outside(path, true, cx));
                }
            }
            FilesCommand::Find => pane.update(cx, |it, cx| it.open_find(false, window, cx)),
            FilesCommand::GoToLine => pane.update(cx, |it, cx| it.open_find(true, window, cx)),
            FilesCommand::SendReference => pane.update(cx, |it, cx| it.send_reference(cx)),
            FilesCommand::SendLines => pane.update(cx, |it, cx| it.send_lines(false, cx)),
            FilesCommand::AddToTray => pane.update(cx, |it, cx| it.add_to_tray(cx)),
            FilesCommand::ToggleTree | FilesCommand::TogglePulse | FilesCommand::SearchContents => {
            }
        }
    }

    // Drawing

    fn draw_edge(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme.accent;
        div()
            .id("tree-edge")
            .debug_selector(|| "tree-edge".into())
            .key_context("FilesEdge")
            .role(Role::Splitter)
            .aria_label("Resize the file tree")
            .focusable()
            .tab_stop(true)
            .w(px(5.))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .hover(move |style| style.bg(accent))
            .focus_visible(move |style| style.bg(accent))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.grabbed = Some((event.position.x, this.tree_width));
                    if event.click_count > 1 {
                        this.set_tree_width(TREE_WIDTH, true, cx);
                    }
                }),
            )
            .on_drag(DraggedEdge, |_, _, _, cx| cx.new(|_| NoLabel))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DraggedEdge>, _, cx| {
                    if let Some((from, width)) = this.grabbed {
                        let by = f32::from(event.event.position.x - from);
                        this.set_tree_width(width + by, true, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, key: &EdgeKey, _, cx| {
                let width = match key {
                    EdgeKey::Less => this.tree_width - TREE_STEP,
                    EdgeKey::More => this.tree_width + TREE_STEP,
                    EdgeKey::Least => TREE_MIN_WIDTH,
                    EdgeKey::Most => f32::MAX,
                };
                this.set_tree_width(width, true, cx);
            }))
            .into_any_element()
    }

    fn draw_undo(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let actions = self.actions().clone();
        let text = actions.read(cx).undo_note()?.to_string();
        let dismiss = actions.clone();
        Some(
            notice("files-undo", text, Tone::Info, theme)
                .child(
                    button("files-undo-run", "Undo", Tone::Primary, theme)
                        .on_click(move |_, _, cx| actions.update(cx, Actions::undo_discard)),
                )
                .child(
                    icon_button("files-undo-dismiss", Icon::X, "Dismiss", theme)
                        .on_click(move |_, _, cx| dismiss.update(cx, Actions::dismiss_undo)),
                )
                .into_any_element(),
        )
    }
}

impl Render for FilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let layout = self.layout();
        let place = self.current().clone();
        let width = clamp_tree_width(self.tree_width, self.width, self.reserve());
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
        let compact = layout.mode == LayoutMode::Compact;
        let dialog = place.actions.read(cx).dialog();
        let dialog = dialog.or_else(|| place.area.read(cx).dialog());
        surface("files", "Code", &theme)
            .key_context("Surface Explorer")
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::explorer_command))
            .on_action(cx.listener(Self::command))
            .relative()
            .child(measure.absolute().size_full())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .px(px(8.))
                    .py(px(4.))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        toggle_chip("toggle-tree", "Explorer", layout.tree, &theme).on_click(
                            cx.listener(|this, _, _, cx| this.toggle(SidePane::Tree, cx)),
                        ),
                    )
                    .child(div().flex_1())
                    .child(
                        toggle_chip("toggle-pulse", "Live pulse", layout.pulse, &theme).on_click(
                            cx.listener(|this, _, _, cx| this.toggle(SidePane::Pulse, cx)),
                        ),
                    ),
            )
            .children(self.draw_undo(&theme, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .when(layout.tree, |this| {
                        this.child(
                            div()
                                .h_full()
                                .min_w_0()
                                .map(|this| {
                                    if compact {
                                        this.flex_1()
                                    } else {
                                        this.w(px(width)).flex_none()
                                    }
                                })
                                .child(place.tree.clone()),
                        )
                    })
                    .when(layout.tree && !compact, |this| {
                        this.child(self.draw_edge(&theme, cx))
                    })
                    .when(layout.editor, |this| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .border_l_1()
                                .border_color(theme.border)
                                .child(place.area.clone()),
                        )
                    })
                    .when(layout.pulse, |this| {
                        this.child(
                            div()
                                .h_full()
                                .border_l_1()
                                .border_color(theme.border)
                                .map(|this| {
                                    if compact {
                                        this.flex_1()
                                    } else {
                                        this.w(px(PULSE_WIDTH)).flex_none()
                                    }
                                })
                                .child(self.pulse.clone()),
                        )
                    }),
            )
            .children(dialog)
    }
}
