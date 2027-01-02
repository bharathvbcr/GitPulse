// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Releases, and the form that pushes the tag of the next one.

use std::rc::Rc;

use gpui::{div, prelude::*, px, Context, Div, Entity, EventEmitter, Subscription, Window};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, empty, notice, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{TextField, TextFieldEvent, Theme};

use super::desk::{field_text, hear, press, Desk, Link, Seat, Word};
use super::parts::{column, line, page_button, panel, section_title};
use crate::backend::{Publish, SignTag};
use crate::model::actions::with_verdict;
use crate::model::lists::filter_releases;
use crate::model::releases::{release_date, suggested_tag};
use crate::model::runs::{run_state_label, Question};
use crate::model::text::failure;
use crate::wire::{ReleaseInfo, ShownFindings, WorkflowRunInfo};

#[derive(Clone, Default, PartialEq)]
pub struct Listed {
    pub releases: Rc<Vec<ReleaseInfo>>,
    pub truncated: bool,
    pub error: Option<String>,
    /// The newest runs, to see whether the last tag was built.
    pub runs: Vec<WorkflowRunInfo>,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
}

fn date_of(release: &ReleaseInfo) -> String {
    let at = if release.published_at.is_empty() {
        &release.created_at
    } else {
        &release.published_at
    };
    if at.is_empty() {
        String::new()
    } else {
        release_date(at)
    }
}

pub struct ReleasesView {
    desk: Desk<Self>,
    listed: Listed,
    all: bool,
    form: bool,
    /// Files with changes that are not committed, or why they are not known.
    dirty: Option<Result<usize, String>>,
    tags_error: Option<String>,
    tag: Entity<TextField>,
    message: Entity<TextField>,
    key: Entity<TextField>,
    tag_edited: bool,
    message_edited: bool,
    /// Ignores what the form itself writes into its fields.
    writing: bool,
    sign: bool,
    ready: bool,
    publishing: bool,
    error: Option<String>,
    shown: Option<ShownFindings>,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for ReleasesView {}

impl Seat for ReleasesView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl ReleasesView {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tag = cx.new(|cx| {
            TextField::new("release-tag", "Release tag", cx)
                .placeholder("v1.2.3")
                .monospace()
        });
        let message = cx.new(|cx| {
            TextField::new("release-message", "Release message", cx).placeholder("Release message")
        });
        let key = cx.new(|cx| {
            TextField::new("release-key", "Signing key", cx)
                .placeholder("Signing key ID or path (optional)")
                .monospace()
        });
        let heard = vec![
            cx.subscribe(&tag, |this: &mut Self, _, event, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    if !this.writing {
                        this.tag_edited = true;
                        this.follow_tag(cx);
                    }
                    cx.notify();
                }
            }),
            cx.subscribe(&message, |this: &mut Self, _, event, _| {
                if matches!(event, TextFieldEvent::Changed) && !this.writing {
                    this.message_edited = true;
                }
            }),
            hear(&key, window, cx, |_: &mut Self, _, _| {}, |_, _, _| {}),
        ];
        Self {
            desk: Desk::new(link),
            listed: Listed::default(),
            all: false,
            form: false,
            dirty: None,
            tags_error: None,
            tag,
            message,
            key,
            tag_edited: false,
            message_edited: false,
            writing: false,
            sign: false,
            ready: false,
            publishing: false,
            error: None,
            shown: None,
            _heard: heard,
        }
    }

    pub fn set(&mut self, listed: Listed, cx: &mut Context<Self>) {
        if self.listed != listed {
            self.listed = listed;
            cx.notify();
        }
    }

    /// The fields tell of a change after this view is done, so the mark that
    /// ignores it is taken off later too.
    fn write(&mut self, field: Entity<TextField>, text: &str, cx: &mut Context<Self>) {
        self.writing = true;
        field.update(cx, |field, cx| field.set_text(text, cx));
        let view = cx.entity();
        cx.defer(move |cx| view.update(cx, |this, _| this.writing = false));
    }

    fn follow_tag(&mut self, cx: &mut Context<Self>) {
        if !self.message_edited {
            let text = format!("Release {}", field_text(&self.tag, cx).trim());
            self.write(self.message.clone(), &text, cx);
        }
    }

    fn toggle_form(&mut self, cx: &mut Context<Self>) {
        self.form = !self.form;
        cx.notify();
        if !self.form {
            return;
        }
        self.dirty = None;
        self.read(
            cx,
            |link| {
                let (b, repo) = (&link.backend, &link.repo);
                (b.tags(repo), b.status(repo))
            },
            |this, (tags, status), cx| {
                this.dirty = Some(status.map(|files| files.len()));
                match tags {
                    Ok(list) => {
                        this.tags_error = list
                            .truncated
                            .then(|| "Not every tag was read, so check the suggestion.".into());
                        if !this.tag_edited {
                            let names: Vec<String> =
                                list.tags.into_iter().map(|tag| tag.name).collect();
                            let next = suggested_tag(&names);
                            this.write(this.tag.clone(), &next, cx);
                            if !this.message_edited {
                                let text = format!("Release {next}");
                                this.write(this.message.clone(), &text, cx);
                            }
                        }
                    }
                    Err(why) => this.tags_error = Some(failure("read", "the tags", &why)),
                }
            },
        );
    }

    fn hold(&self, cx: &Context<Self>) -> Option<&'static str> {
        if self.publishing {
            Some("The tag is being pushed")
        } else if field_text(&self.tag, cx).trim().is_empty() {
            Some("Name the release tag")
        } else if !self.ready {
            Some("Confirm that the working tree is ready")
        } else {
            None
        }
    }

    fn publish(&mut self, shown: Option<ShownFindings>, cx: &mut Context<Self>) {
        if self.hold(cx).is_some() {
            return;
        }
        let tag = field_text(&self.tag, cx).trim().to_string();
        let message = match field_text(&self.message, cx).trim() {
            "" => format!("Release {tag}"),
            message => message.to_string(),
        };
        let key = field_text(&self.key, cx).trim().to_string();
        let sign = self.sign.then(|| SignTag {
            key: (!key.is_empty()).then_some(key),
        });
        self.publishing = true;
        self.error = None;
        self.shown = None;
        self.read(
            cx,
            move |link| {
                let (shown, sign) = (shown.as_ref(), sign.as_ref());
                link.backend
                    .publish_release(&link.repo, &tag, &message, shown, sign)
                    .map_err(|why| failure("publish", "the release", &why))
            },
            |this, answer, cx| {
                this.publishing = false;
                match answer {
                    Ok(Publish::Done(done)) => {
                        this.ready = false;
                        this.sign = false;
                        this.form = false;
                        this.tag_edited = false;
                        this.message_edited = false;
                        let (tag, remote) = (&done.output.tag, &done.output.remote);
                        let pushed = format!("Pushed {tag} to {remote}");
                        cx.emit(Word::Changed(format!(
                            "{}; the release workflow can now build the app.",
                            with_verdict(&pushed, &done.policy)
                        )));
                    }
                    Ok(Publish::Blocked { message, shown }) => {
                        this.error = Some(message);
                        this.shown = Some(shown);
                    }
                    Err(why) => this.error = Some(why),
                }
            },
        );
        cx.notify();
    }

    fn publish_anyway(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.shown.clone() else {
            return;
        };
        let question = Question {
            title: format!("Publish {} anyway?", field_text(&self.tag, cx).trim()),
            message: "Push the tag without the secret scan's approval. Anything credential-shaped in the commits it sends becomes public history.".into(),
            confirm: "Publish anyway".into(),
            destructive: true,
        };
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if yes {
                this.publish(Some(shown), cx);
            }
        });
    }

    fn release(
        &self,
        at: usize,
        release: &ReleaseInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let named = if release.tag_name.is_empty() {
            &release.name
        } else {
            &release.tag_name
        };
        let date = date_of(release);
        panel(theme)
            .flex_row()
            .items_start()
            .child(
                column()
                    .gap(px(2.))
                    .flex_1()
                    .child(
                        line()
                            .when(!release.tag_name.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_color(theme.accent)
                                        .child(release.tag_name.clone()),
                                )
                            })
                            .when(
                                !release.name.is_empty() && release.name != release.tag_name,
                                |this| this.child(release.name.clone()),
                            )
                            .when(release.is_latest, |this| {
                                this.child(chip("latest", Tone::Ok, theme))
                            })
                            .when(release.is_prerelease, |this| {
                                this.child(chip("pre-release", Tone::Warn, theme))
                            })
                            .when(release.is_draft, |this| {
                                this.child(chip("draft", Tone::Neutral, theme))
                            }),
                    )
                    .when(!date.is_empty(), |this| this.child(caption(date, theme))),
            )
            .children(page_button(
                format!("release-open-{at}"),
                format!("Open release {named} on GitHub"),
                &release.url,
                theme,
                cx,
            ))
    }

    fn list(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (out, listed) = (column(), &self.listed.releases);
        if let Some(why) = &self.listed.error {
            let text = format!("Release listing unavailable: {why}");
            return out.child(notice("releases-failed", text, Tone::Muted, theme));
        }
        if listed.is_empty() {
            return out.child(empty("releases-empty", "No releases found", "", theme));
        }
        let shown = filter_releases(listed, !self.all);
        if shown.is_empty() {
            let hint = format!(
                "{} releases are loaded, none of them marked latest.",
                listed.len()
            );
            return out
                .child(empty(
                    "releases-none",
                    "No latest release found",
                    hint,
                    theme,
                ))
                .child(line().justify_center().child(
                    button("releases-all", "Show all releases", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.all = true;
                            cx.notify();
                        }),
                    ),
                ));
        }
        let rows = shown.iter().enumerate();
        out.children(rows.map(|(at, release)| self.release(at, release, theme, cx)))
            .when(self.listed.truncated, |this| {
                this.child(div().text_color(theme.warn).child(format!(
                    "Showing {} releases; more releases exist.",
                    listed.len()
                )))
            })
    }

    fn publish_form(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let dirty = match &self.dirty {
            None => "reading the working tree".to_string(),
            Some(Err(why)) => failure("read", "the working tree", why),
            Some(Ok(0)) => "no uncommitted files".to_string(),
            Some(Ok(1)) => "1 uncommitted file".to_string(),
            Some(Ok(count)) => format!("{count} uncommitted files"),
        };
        let name = |name: &Option<String>, none: &str| name.clone().unwrap_or(none.into());
        let (sign, ready) = (self.sign, self.ready);
        let hold = self.hold(cx);
        let label = if self.publishing {
            "Pushing…"
        } else {
            "Push release tag"
        };
        panel(theme)
            .child(caption(
                format!(
                    "On {}, default branch {}, {dirty}.",
                    name(&self.listed.branch, "no branch"),
                    name(&self.listed.default_branch, "unknown")
                ),
                theme,
            ))
            .children(
                self.tags_error
                    .clone()
                    .map(|why| notice("release-tags", why, Tone::Warn, theme)),
            )
            .child(self.tag.clone())
            .child(self.message.clone())
            .child(
                checkbox("release-sign", "Sign tag", Some(sign), theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.sign = !sign;
                        cx.notify();
                    },
                )),
            )
            .child(caption(
                "Sign the release tag with Git's configured GPG or SSH key.",
                theme,
            ))
            .when(sign, |this| this.child(self.key.clone()))
            .child(
                checkbox(
                    "release-ready",
                    "I confirm the working tree is ready.",
                    Some(ready),
                    theme,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ready = !ready;
                    cx.notify();
                })),
            )
            .child(caption("Waylode will still require a clean, fully synchronized default branch and will refuse duplicate remote tags.", theme))
            .children(
                self.error
                    .clone()
                    .map(|why| notice("release-failed", why, Tone::Danger, theme)),
            )
            .when(self.shown.is_some(), |this| {
                this.child(press(
                    "release-anyway",
                    "Publish anyway",
                    Tone::Danger,
                    hold,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.publish_anyway(window, cx),
                ))
            })
            .child(press(
                "release-push",
                label,
                Tone::Primary,
                hold,
                theme,
                cx,
                |this: &mut Self, _, cx| this.publish(None, cx),
            ))
    }
}

impl Render for ReleasesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let listed = self.listed.releases.clone();
        let latest = listed.iter().find(|r| r.is_latest).or(listed.first());
        let latest = match latest {
            None if self.listed.error.is_some() => String::new(),
            None => "No release has been published yet.".to_string(),
            Some(release) => match date_of(release).as_str() {
                "" => format!("Latest release {}.", release.tag_name),
                date => format!("Latest release {}, {date}.", release.tag_name),
            },
        };
        let recent = self.listed.runs.iter().take(3).map(|run| {
            let title = if run.title.is_empty() {
                &run.name
            } else {
                &run.title
            };
            div()
                .flex()
                .gap(px(6.))
                .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                .child(chip(run_state_label(run), Tone::Neutral, theme))
        });
        column()
            .id("releases")
            .debug_selector(|| "releases".into())
            .gap(px(8.))
            .child(
                line()
                    .child(section_title("Releases"))
                    .when(!listed.is_empty(), |this| {
                        this.child(chip(listed.len().to_string(), Tone::Neutral, theme))
                            .child(div().flex_1())
                            .child(
                                toggle_chip("releases-latest", "latest only", !self.all, theme)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.all = !this.all;
                                        cx.notify();
                                    })),
                            )
                    }),
            )
            .child(self.list(theme, cx))
            .child(
                line().child(caption(latest, theme).flex_1()).child(
                    button("release-form", "Push release tag…", Tone::Neutral, theme)
                        .aria_expanded(self.form)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_form(cx))),
                ),
            )
            .when(!self.listed.runs.is_empty(), |this| {
                this.child(caption("Recent workflow activity", theme))
                    .children(recent)
            })
            .when(self.form, |this| this.child(self.publish_form(theme, cx)))
            .children(self.desk.draw())
    }
}
