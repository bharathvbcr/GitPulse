// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Asking a coding agent in a new terminal to commit the changes.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    Subscription, Task, Window,
};
use waylode_gpui_views::kit::dialog::{float, frame, Cancel};
use waylode_gpui_views::kit::widgets::{
    button, caption, code, disclosure, icon_button, notice, segment, segments, Tone,
};
use waylode_gpui_views::kit::{Destination, Icon, TextField, TextFieldEvent, Theme};

use super::hands::Hands;
use super::merge::Closed;
use super::parts::{dialog_head, disabled_button, labelled};
use super::repo::{Repo, NO_REPOSITORY};
use crate::model::agent::{cli, command, prompt, sdk, Agent, CLEAN, CONFLICTS};
use crate::wire::FileStatus;

const COPIED: Duration = Duration::from_millis(1800);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Preview {
    Prompt,
    Cli,
    Sdk,
}

/// Why an agent cannot be asked now.
pub fn blocked(repo: &Repo) -> Option<&'static str> {
    if repo.path().is_none() {
        Some(NO_REPOSITORY)
    } else if repo.conflicted() > 0 {
        Some(CONFLICTS)
    } else if repo.status_list().is_empty() {
        Some(CLEAN)
    } else {
        None
    }
}

pub struct AgentPanel {
    hands: Hands,
    note: Entity<TextField>,
    only_staged: bool,
    agent: Agent,
    preview: Preview,
    details: bool,
    copied: Option<Task<()>>,
    focus: FocusHandle,
    _watch: Vec<Subscription>,
}

impl EventEmitter<Closed> for AgentPanel {}

impl Focusable for AgentPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AgentPanel {
    pub fn new(hands: Hands, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let note = cx.new(|cx| {
            TextField::new("agent-note", "Note (optional)", cx)
                .placeholder("e.g. Focus on UI fix, follow conventional commit…")
        });
        window.focus(&note.focus_handle(cx), cx);
        let watch = vec![
            cx.observe(&hands.repo, |_, _, cx| cx.notify()),
            cx.subscribe(&note, |_, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }),
        ];
        Self {
            hands,
            note,
            only_staged: true,
            agent: Agent::default(),
            preview: Preview::Prompt,
            details: false,
            copied: None,
            focus: cx.focus_handle(),
            _watch: watch,
        }
    }

    /// Staged and changed files, when there are both to choose from.
    fn scopes(&self, cx: &App) -> Option<(usize, usize)> {
        let files = self.hands.repo.read(cx).status_list();
        let staged = files.iter().filter(|file| file.is_staged).count();
        (staged > 0 && staged < files.len()).then_some((staged, files.len()))
    }

    fn text(&self, cx: &App) -> String {
        let repo = self.hands.repo.read(cx);
        let only_staged = self.only_staged && self.scopes(cx).is_some();
        let files: Vec<&FileStatus> = repo
            .status_list()
            .iter()
            .filter(|file| !only_staged || file.is_staged)
            .collect();
        let note = self.note.read(cx).text();
        prompt(repo.path().unwrap_or_default(), &files, &note, only_staged)
    }

    fn shown(&self, cx: &App) -> String {
        let text = self.text(cx);
        let repo = self.hands.repo.read(cx).path().unwrap_or_default();
        match self.preview {
            Preview::Prompt => text,
            Preview::Cli => cli(self.agent, &text, repo),
            Preview::Sdk => sdk(self.agent, &text, repo),
        }
    }

    fn launch(&mut self, agent: Agent, cx: &mut Context<Self>) {
        let repo = self.hands.repo.read(cx);
        let Some(path) = repo.path().filter(|_| blocked(repo).is_none()) else {
            return;
        };
        let to = Destination::NewTerminal {
            cwd: path.into(),
            command: Some(command(agent, &self.text(cx))),
        };
        self.hands.go(to, cx);
        cx.emit(Closed);
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.shown(cx)));
        self.copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            // An error here means that the panel closed.
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

impl Render for AgentPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let why = blocked(self.hands.repo.read(cx));
        let close = icon_button("agent-close", Icon::X, "Close", &theme)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(Closed)));
        let scope = self.scopes(cx).map(|(staged, all)| {
            let choice = |id, label: String, on: bool, cx: &mut Context<Self>| {
                segment(id, label, self.only_staged == on, &theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.only_staged = on;
                        cx.notify();
                    },
                ))
            };
            labelled(
                "Scope",
                segments("agent-scope", "Scope", &theme)
                    .child(choice(
                        "agent-scope-staged",
                        format!("Staged ({staged})"),
                        true,
                        cx,
                    ))
                    .child(choice(
                        "agent-scope-all",
                        format!("All changes ({all})"),
                        false,
                        cx,
                    )),
                &theme,
            )
        });
        let ask = [
            (
                "agent-antigravity",
                "Ask Antigravity (agy)",
                Agent::Antigravity,
            ),
            ("agent-claude", "Ask Claude Code", Agent::Claude),
        ]
        .map(|(id, label, agent)| match why {
            Some(why) => disabled_button(id, label, why, &theme),
            None => {
                let tone = if agent == Agent::Antigravity {
                    Tone::Primary
                } else {
                    Tone::Neutral
                };
                button(id, label, tone, &theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.launch(agent, cx)))
            }
        });
        let details = self.details.then(|| {
            let tabs = [
                ("agent-preview-prompt", "Prompt", Preview::Prompt),
                ("agent-preview-cli", "CLI command", Preview::Cli),
                ("agent-preview-sdk", "Python SDK", Preview::Sdk),
            ]
            .map(|(id, label, preview)| {
                segment(id, label, self.preview == preview, &theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.preview = preview;
                        cx.notify();
                    },
                ))
            });
            let agents = [
                ("agent-for-antigravity", "Antigravity", Agent::Antigravity),
                ("agent-for-claude", "Claude", Agent::Claude),
            ]
            .map(|(id, label, agent)| {
                segment(id, label, self.agent == agent, &theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.agent = agent;
                        cx.notify();
                    },
                ))
            });
            let label = if self.copied.is_some() {
                "Copied"
            } else {
                "Copy"
            };
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .min_h_0()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(segments("agent-preview", "Preview", &theme).children(tabs))
                        .children((self.preview != Preview::Prompt).then(|| {
                            segments("agent-for", "Agent of the preview", &theme).children(agents)
                        }))
                        .child(
                            button("agent-copy", label, Tone::Neutral, &theme)
                                .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                        ),
                )
                .child(
                    div()
                        .id("agent-text")
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .p(px(8.))
                        .rounded(px(8.))
                        .bg(theme.bg)
                        .child(code(self.shown(cx))),
                )
        });
        let view = cx.entity();
        let content = frame(
            "agent-panel",
            "Ask coding agent to commit",
            px(460.),
            &theme,
        )
        .track_focus(&self.focus)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(Closed)))
        .child(dialog_head("Ask agent to commit", close))
        .children(scope)
        .child(labelled("Note (optional)", self.note.clone(), &theme))
        .child(div().flex().gap(px(8.)).children(ask))
        .children(why.map(|why| notice("agent-blocked", why, Tone::Info, &theme)))
        .child(caption(
            "The agent opens in a new terminal, in this checkout.",
            &theme,
        ))
        .child(
            disclosure("agent-details", "CLI & developer SDK", self.details, &theme).on_click(
                cx.listener(|this, _, _, cx| {
                    this.details = !this.details;
                    cx.notify();
                }),
            ),
        )
        .children(details);
        float(content, window, move |_, cx| {
            view.update(cx, |_, cx| cx.emit(Closed));
        })
    }
}
