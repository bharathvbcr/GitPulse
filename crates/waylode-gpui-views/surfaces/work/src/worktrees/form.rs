// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Making a worktree, and looking at the repository's hooks before they run.

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, Entity, Subscription, Window};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, code, heading, icon_button, notice, row_id, segment, segments,
    Tone,
};
use waylode_gpui_views::kit::{
    Icon, Load, MenuEntry, SurfaceEvent, TextField, TextFieldEvent, Theme,
};

use super::model::{create_notices, existing_branches, sparse_paths};
use super::view::WorktreesView;
use crate::text::{failure as couldnt, with_unseen_shown};
use crate::ui::{button_if, lines, open_menu, run};
use crate::wire::{AddWorktree, AiGeneration, WorktreeHooksPreview};

/// What to bring along into a new folder. A fork takes these from the form too.
#[derive(Clone, Copy)]
pub(super) struct Setup {
    pub caches: bool,
    pub seed_map: bool,
    pub link_map: bool,
    pub hooks: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            caches: true,
            seed_map: true,
            link_map: false,
            hooks: false,
        }
    }
}

pub(super) struct CreateForm {
    path: Entity<TextField>,
    branch: Entity<TextField>,
    start: Entity<TextField>,
    sparse: Entity<TextField>,
    /// Check out a branch that exists, instead of making one or detaching.
    use_existing: bool,
    existing: Option<String>,
    pub setup: Setup,
    hooks: Load<Option<WorktreeHooksPreview>>,
    hooks_turn: Turn,
    approving: bool,
    creating: bool,
    idea: Load<AiGeneration>,
    /// The suggested name, which can be changed before it is used.
    idea_name: Entity<TextField>,
    naming: bool,
    _listen: [Subscription; 1],
}

impl CreateForm {
    fn new(cx: &mut Context<WorktreesView>) -> Self {
        let mut field = |id: &'static str, label: &'static str, hint: &'static str| {
            cx.new(|cx| TextField::new(id, label, cx).placeholder(hint).monospace())
        };
        let path = field(
            "worktree-path",
            "Worktree path",
            "/absolute/path for the worktree",
        );
        let branch = field(
            "worktree-branch",
            "New branch name",
            "new branch (optional)",
        );
        let start = field("worktree-start", "Start point", "start point");
        let sparse = field(
            "worktree-sparse",
            "Sparse checkout paths",
            "sparse paths, comma-separated (optional, e.g. src/auth)",
        );
        let idea_name = field("worktree-idea-name", "Suggested branch name", "");
        // The Add button waits for a path.
        let listen = cx.subscribe(&path, |_, _, _: &TextFieldEvent, cx| cx.notify());
        Self {
            path,
            branch,
            start,
            sparse,
            use_existing: false,
            existing: None,
            setup: Setup::default(),
            hooks: Load::Idle,
            hooks_turn: Turn::default(),
            approving: false,
            creating: false,
            idea: Load::Idle,
            idea_name,
            naming: false,
            _listen: [listen],
        }
    }

    pub fn fields(&self) -> [&Entity<TextField>; 5] {
        [
            &self.path,
            &self.branch,
            &self.start,
            &self.sparse,
            &self.idea_name,
        ]
    }
}

impl WorktreesView {
    pub(super) fn toggle_form(&mut self, cx: &mut Context<Self>) {
        if self.form.as_ref().is_some_and(|form| form.creating) {
            return;
        }
        self.form = match self.form {
            Some(_) => None,
            None => Some(CreateForm::new(cx)),
        };
        cx.notify();
    }

    fn edit(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut CreateForm)) {
        if let Some(form) = &mut self.form {
            edit(form);
            cx.notify();
        }
    }

    /// Hooks run shell commands from a file the working tree controls, so they
    /// are off until asked for, and then shown.
    fn read_hooks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.form else { return };
        let turn = form.hooks_turn.next();
        form.hooks = Load::Idle;
        if !form.setup.hooks {
            return cx.notify();
        }
        form.hooks.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.preview_worktree_hooks(&repo),
            move |view, preview, _, _| {
                let form = view
                    .form
                    .as_mut()
                    .filter(|form| form.hooks_turn.is_current(turn));
                if let Some(form) = form {
                    form.hooks.finish(preview);
                }
            },
        );
        cx.notify();
    }

    fn approve_hooks(&mut self, content: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut().filter(|form| !form.approving) else {
            return;
        };
        form.approving = true;
        let turn = form.hooks_turn.next();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.approve_worktree_hooks(&repo, &content),
            move |view, done, window, cx| {
                let form = view
                    .form
                    .as_mut()
                    .filter(|form| form.hooks_turn.is_current(turn));
                let Some(form) = form else { return };
                form.approving = false;
                match done {
                    Ok(()) => view.read_hooks(window, cx),
                    Err(error) => view.failed(couldnt("approve", "the hooks", &error), cx),
                }
            },
        );
        cx.notify();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut().filter(|form| !form.creating) else {
            return;
        };
        let text = |field: &Entity<TextField>| field.read(cx).text().trim().to_string();
        let path = text(&form.path);
        let (branch, base) = if form.use_existing {
            (String::new(), form.existing.clone().unwrap_or_default())
        } else {
            (text(&form.branch), text(&form.start))
        };
        if path.is_empty() || (form.use_existing && base.is_empty()) {
            return;
        }
        let some = |text: String| Some(text).filter(|text| !text.is_empty());
        let request = AddWorktree {
            target_path: path,
            detach: !form.use_existing && branch.is_empty(),
            new_branch: some(branch),
            start_point: some(base),
            sparse_paths: sparse_paths(form.sparse.read(cx).text().as_ref()),
            ..form.setup.request()
        };
        form.creating = true;
        self.problem = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.add_worktree(&repo, &request),
            |view, done, window, cx| {
                if let Some(form) = &mut view.form {
                    form.creating = false;
                }
                match done {
                    Ok(done) => {
                        view.say(create_notices(&done.output), cx);
                        view.form = None;
                        view.changed(window, cx);
                    }
                    Err(error) => view.failed(couldnt("create", "the worktree", &error), cx),
                }
            },
        );
        cx.notify();
    }

    /// Asks the model for a name for the work in progress.
    fn suggest_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(form), Some(ai)) = (&mut self.form, self.ai.clone()) else {
            return;
        };
        if form.idea.is_loading() {
            return;
        }
        form.idea = Load::Idle;
        form.idea.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                backend.suggest_branch_name(&repo, ai.base_url.as_deref(), ai.model.as_deref())
            },
            |view, idea, _, cx| {
                // A form that was closed and opened again did not ask.
                let Some(form) = view.form.as_mut().filter(|form| form.idea.is_loading()) else {
                    return;
                };
                if let Ok(idea) = &idea {
                    form.idea_name
                        .update(cx, |name, cx| name.set_text(idea.text.trim(), cx));
                }
                form.idea.finish(idea);
            },
        );
        cx.notify();
    }

    fn use_name(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let name = form.idea_name.read(cx).text();
        form.branch
            .update(cx, |branch, cx| branch.set_text(&name, cx));
    }

    /// Makes the branch alone, in the repository the name was asked for.
    fn create_named(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_mut().filter(|form| !form.naming) else {
            return;
        };
        let name = form.idea_name.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        form.naming = true;
        let repo = self.host.repo.clone();
        let asked = name.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.create_branch(&repo, &asked, None),
            move |view, done, window, cx| {
                if let Some(form) = &mut view.form {
                    form.naming = false;
                    if done.is_ok() {
                        form.idea = Load::Idle;
                    }
                }
                match done {
                    Ok(_) => {
                        let text = format!("Created branch {}", with_unseen_shown(&name));
                        cx.emit(SurfaceEvent::success(text));
                        view.changed(window, cx);
                    }
                    Err(error) => view.failed(couldnt("create", "the branch", &error), cx),
                }
            },
        );
        cx.notify();
    }

    fn draw_idea(&self, form: &CreateForm, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let asking = form.idea.is_loading();
        let label = if asking {
            "Thinking\u{2026}"
        } else {
            "Suggest a name"
        };
        let ask = button_if(
            "worktree-idea",
            label,
            Tone::Neutral,
            asking.then_some("A name is being suggested."),
            theme,
            cx.listener(|view, _, window, cx| view.suggest_name(window, cx)),
        );
        let idea = match &form.idea {
            Load::Ready(idea) => Some(idea),
            _ => None,
        };
        let naming = form.naming.then_some("The branch is being created.");
        let named = idea.map(|_| {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .child(div().flex_1().min_w_0().child(form.idea_name.clone()))
                .child(
                    button("worktree-idea-use", "Use", Tone::Neutral, theme)
                        .on_click(cx.listener(|view, _, _, cx| view.use_name(cx))),
                )
                .child(button_if(
                    "worktree-idea-create",
                    "Create",
                    Tone::Neutral,
                    naming,
                    theme,
                    cx.listener(|view, _, window, cx| view.create_named(window, cx)),
                ))
        });
        let warnings = idea.map_or(&[][..], |idea| idea.warnings.as_slice());
        let warnings = warnings.iter().enumerate().map(|(at, text)| {
            notice(
                row_id("worktree-idea-warning", at),
                with_unseen_shown(text),
                Tone::Warn,
                theme,
            )
        });
        let failed = form.idea.error().map(|why| {
            let text = with_unseen_shown(&couldnt("suggest", "a branch name", why));
            notice("worktree-idea-failed", text, Tone::Danger, theme)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(ask)
                    .children(named),
            )
            .children(failed)
            .children(warnings)
            .into_any_element()
    }

    fn pick_existing(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.form.as_ref().and_then(|form| form.existing.clone());
        let choices = existing_branches(&self.around.branches, self.list());
        let rows = choices.into_iter().map(|one| match one.held_by {
            Some(by) => MenuEntry::unavailable(one.name, format!("checked out in {by}")),
            None => MenuEntry::new(one.name.clone(), one.name.clone())
                .checked(chosen.as_ref() == Some(&one.name)),
        });
        let rows = rows.collect();
        let at = event.position();
        open_menu(
            self,
            "Branch to check out",
            rows,
            at,
            window,
            cx,
            |view, name, _, cx| {
                view.edit(cx, |form| form.existing = Some(name));
            },
        );
    }

    fn draw_hooks(&self, form: &CreateForm, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let text = |text: &str| caption(text.to_string(), theme);
        let out = div()
            .id("worktree-hooks-consent")
            .debug_selector(|| "worktree-hooks-consent".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(8.))
            .bg(theme.bg);
        if let Some(why) = form.hooks.error() {
            let why = couldnt("read", "the hooks file", why);
            return out
                .child(notice("worktree-hooks-failed", why, Tone::Danger, theme))
                .into_any_element();
        }
        let preview = match form.hooks.value() {
            None => {
                return out
                    .child(text("Reading the hooks file\u{2026}"))
                    .into_any_element()
            }
            Some(None) => {
                return out
                    .child(text("This repository has no hooks file."))
                    .into_any_element()
            }
            Some(Some(preview)) => preview,
        };
        let content = preview.content.clone();
        let approve = (!preview.approved).then(|| {
            let busy = form.approving.then_some("The approval is being saved.");
            div().flex().child(button_if(
                "worktree-hooks-approve",
                "Approve these hooks",
                Tone::Primary,
                busy,
                theme,
                cx.listener(move |view, _, window, cx| {
                    view.approve_hooks(content.clone(), window, cx)
                }),
            ))
        });
        let state = if preview.approved {
            "Approved. Editing the file asks again."
        } else {
            "Not approved: nothing runs until you approve exactly this text."
        };
        let what = format!("{} runs these as shell commands in the new worktree, when merging, and before a worktree is removed:", preview.file);
        // What is approved has to be all there, with nothing that hides itself.
        let shown = with_unseen_shown(&preview.content);
        out.child(text(&what))
            .child(
                div()
                    .id("worktree-hooks-text")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .child(code("").child(lines(&shown)).text_size(TEXT_META)),
            )
            .child(text(state))
            .children(approve)
            .into_any_element()
    }

    pub(super) fn draw_form(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.form else {
            return div().into_any_element();
        };
        let what = segments("worktree-what", "What the worktree checks out", theme)
            .child(
                segment("worktree-new", "New branch", !form.use_existing, theme).on_click(
                    cx.listener(|view, _, _, cx| view.edit(cx, |f| f.use_existing = false)),
                ),
            )
            .child(
                segment(
                    "worktree-existing",
                    "Existing branch",
                    form.use_existing,
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| view.edit(cx, |f| f.use_existing = true))),
            );
        let branch = if form.use_existing {
            let label = form
                .existing
                .clone()
                .unwrap_or_else(|| "Choose a branch\u{2026}".into());
            div().flex().child(
                button("worktree-existing-branch", label, Tone::Neutral, theme)
                    .aria_description("Branch to check out")
                    .on_click(
                        cx.listener(|view, event, window, cx| {
                            view.pick_existing(event, window, cx)
                        }),
                    ),
            )
        } else {
            let half = |field: &Entity<TextField>| div().flex_1().min_w_0().child(field.clone());
            div()
                .flex()
                .gap(px(8.))
                .child(half(&form.branch))
                .child(half(&form.start))
        };
        let offered = self.ai.is_some() && !form.use_existing;
        let idea = offered.then(|| self.draw_idea(form, theme, cx));
        let setup = form.setup;
        let checks = [
            (
                "worktree-caches",
                "Share build caches (reflink / clonefile)",
                setup.caches,
            ),
            (
                "worktree-seed",
                "Seed the code map index (copy-on-write clone, then built here)",
                setup.seed_map,
            ),
            (
                "worktree-link",
                "Link to the main code map instead of copying it (Waylode only)",
                setup.link_map,
            ),
            (
                "worktree-hooks",
                "Run repository hooks (.gitpulse/hooks)",
                setup.hooks,
            ),
        ];
        let checks: Vec<AnyElement> = checks
            .into_iter()
            .map(|(id, label, on)| {
                let press = cx.listener(move |view, _, window, cx| {
                    view.edit(cx, |form| {
                        let setup = &mut form.setup;
                        let flag = match id {
                            "worktree-caches" => &mut setup.caches,
                            "worktree-seed" => &mut setup.seed_map,
                            "worktree-link" => &mut setup.link_map,
                            _ => &mut setup.hooks,
                        };
                        *flag = !*flag;
                    });
                    if id == "worktree-hooks" {
                        view.read_hooks(window, cx);
                    }
                });
                checkbox(id, label, Some(on), theme)
                    .on_click(press)
                    .into_any_element()
            })
            .collect();
        let why = if form.creating {
            Some("The worktree is being created.")
        } else if form.path.read(cx).text().trim().is_empty() {
            Some("Name a folder for the worktree first.")
        } else if form.use_existing && form.existing.is_none() {
            Some("Choose a branch first.")
        } else {
            None
        };
        let hint = if form.use_existing {
            "A branch can be checked out in one worktree at a time."
        } else {
            "No branch name creates a detached checkout."
        };
        let link_note = "Only Waylode reads the link; the code map tool that agents run does not, and builds a full index beside it.";
        let close = icon_button("worktree-form-close", Icon::X, "Close", theme)
            .on_click(cx.listener(|view, _, _, cx| view.toggle_form(cx)));
        card(theme)
            .id("worktree-form")
            .debug_selector(|| "worktree-form".into())
            .p(px(14.))
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(heading("Create worktree", 3, theme).flex_1())
                    .child(close),
            )
            .child(form.path.clone())
            .child(div().flex().child(what))
            .child(branch)
            .children(idea)
            .child(form.sparse.clone())
            .children(checks)
            .children(setup.link_map.then(|| caption(link_note, theme)))
            .children(setup.hooks.then(|| self.draw_hooks(form, theme, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(caption(hint, theme).flex_1())
                    .child(button_if(
                        "worktree-add",
                        if form.creating {
                            "Adding\u{2026}"
                        } else {
                            "Add"
                        },
                        Tone::Primary,
                        why,
                        theme,
                        cx.listener(|view, _, window, cx| view.create(window, cx)),
                    )),
            )
            .into_any_element()
    }
}

impl Setup {
    pub fn request(self) -> AddWorktree {
        AddWorktree {
            cow_caches: self.caches,
            run_hooks: self.hooks,
            zero_copy_devmap: Some(self.link_map),
            seed_devmap: Some(self.seed_map),
            ..Default::default()
        }
    }
}
