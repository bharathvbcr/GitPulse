// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a surface asks its questions and keeps what can still be undone. Each
//! root view has one, draws it, and passes its events on.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as Poller, Poll, Waker};

use gpui::{
    div, prelude::*, px, Context, Entity, EventEmitter, SharedString, Subscription, Window,
};
use waylode_gpui_views::kit::widgets::{button, icon_button, notice, row_id, Tone};
use waylode_gpui_views::kit::{Dialog, DialogAnswer, DialogSpec, Icon, SurfaceEvent, Theme};

use super::hands::Hands;
use super::repo::{Repo, Switched};
use crate::model::refs::BranchUndo;
use crate::wire::{PushRequest, ShownFindings};

/// What the history view should show. The window answers it: no
/// [`Destination`](waylode_gpui_views::kit::Destination) says these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryRequest {
    /// Only the commits of this branch or tag; `None` shows all again.
    Filter(Option<String>),
    /// The difference between two refs.
    Compare { from: String, to: String },
    /// Everything a stash entry holds.
    Stash { oid: String },
}

/// The other half of [`answer`].
struct Slot {
    answer: Option<DialogAnswer>,
    waker: Option<Waker>,
}

struct Sender(Arc<Mutex<Slot>>);

/// Ends with what the person chose.
pub struct Answer(Arc<Mutex<Slot>>);

fn answer() -> (Sender, Answer) {
    let slot = Arc::new(Mutex::new(Slot {
        answer: None,
        waker: None,
    }));
    (Sender(slot.clone()), Answer(slot))
}

impl Sender {
    fn send(&self, answer: DialogAnswer) {
        let mut slot = self.0.lock().unwrap_or_else(|broken| broken.into_inner());
        slot.answer.get_or_insert(answer);
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
    }
}

impl Drop for Sender {
    /// A question that goes away unanswered was not agreed to.
    fn drop(&mut self) {
        self.send(DialogAnswer::Cancelled);
    }
}

impl Future for Answer {
    type Output = DialogAnswer;

    fn poll(self: Pin<&mut Self>, poller: &mut Poller<'_>) -> Poll<DialogAnswer> {
        let mut slot = self.0.lock().unwrap_or_else(|broken| broken.into_inner());
        match slot.answer.take() {
            Some(answer) => Poll::Ready(answer),
            None => {
                slot.waker = Some(poller.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// What the button of a notice does. `path` is where it was offered.
#[derive(Clone, Debug)]
pub enum Remedy {
    RestoreBranches {
        path: String,
        undo: BranchUndo,
    },
    MoveBack {
        path: String,
        branch: String,
        tip: String,
    },
    UndoDiscard {
        path: String,
        oid: String,
    },
    PushAnyway {
        path: String,
        request: PushRequest,
    },
    PushTagAnyway {
        path: String,
        remote: String,
        tag: String,
        shown: ShownFindings,
    },
}

impl Remedy {
    fn label(&self) -> &'static str {
        match self {
            Self::PushAnyway { .. } | Self::PushTagAnyway { .. } => "Push anyway",
            _ => "Undo",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Notice {
    id: u64,
    pub text: String,
    pub tone: Tone,
    pub remedy: Remedy,
}

/// Older notices go: each holds the way back from something destructive, so
/// there is room for a few.
const NOTICES: usize = 5;

pub struct Desk {
    repo: Entity<Repo>,
    dialog: Option<(Entity<Dialog>, Sender, Subscription)>,
    notices: Vec<Notice>,
    last: u64,
    /// The notice whose button was pressed.
    working: Option<u64>,
    _switched: Subscription,
}

impl EventEmitter<SurfaceEvent> for Desk {}
impl EventEmitter<HistoryRequest> for Desk {}

impl Desk {
    pub fn new(repo: Entity<Repo>, cx: &mut Context<Self>) -> Self {
        let switched = cx.subscribe(&repo, |this, _, _: &Switched, cx| {
            this.dialog = None;
            cx.notify();
        });
        Self {
            repo,
            dialog: None,
            notices: Vec::new(),
            last: 0,
            working: None,
            _switched: switched,
        }
    }

    /// Asks over the window. A question that was open is cancelled.
    pub fn ask(&mut self, spec: DialogSpec, window: &mut Window, cx: &mut Context<Self>) -> Answer {
        let (sender, answer) = answer();
        self.dialog = None;
        let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
        let listen = cx.subscribe(&dialog, |this, _, answer: &DialogAnswer, cx| {
            if let Some((_, sender, _)) = this.dialog.take() {
                sender.send(answer.clone());
                cx.notify();
            }
        });
        self.dialog = Some((dialog, sender, listen));
        cx.notify();
        answer
    }

    pub fn offer(
        &mut self,
        text: impl Into<String>,
        tone: Tone,
        remedy: Remedy,
        cx: &mut Context<Self>,
    ) {
        self.last += 1;
        self.notices.push(Notice {
            id: self.last,
            text: text.into(),
            tone,
            remedy,
        });
        let over = self.notices.len().saturating_sub(NOTICES);
        self.notices.drain(..over);
        cx.notify();
    }

    fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.notices.retain(|notice| notice.id != id);
        cx.notify();
    }

    fn remedy(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let notice = self.notices.iter().find(|notice| notice.id == id);
        let Some(remedy) = notice
            .filter(|_| self.working.is_none())
            .map(|notice| notice.remedy.clone())
        else {
            return;
        };
        self.working = Some(id);
        cx.notify();
        let hands = Hands {
            repo: self.repo.clone(),
            desk: cx.entity(),
        };
        cx.spawn_in(window, async move |this, cx| {
            let left = hands.remedy(remedy, cx).await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match left {
                    None => this.dismiss(id, cx),
                    // It did not work, or not wholly: the rest can be tried again.
                    Some(left) => {
                        for notice in this.notices.iter_mut().filter(|notice| notice.id == id) {
                            notice.remedy = left.clone();
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let rows = self.notices.iter().map(|one| {
            let id = one.id;
            let working = self.working == Some(id);
            let label = if working {
                "Working…"
            } else {
                one.remedy.label()
            };
            notice(
                row_id("notice", id),
                SharedString::from(one.text.clone()),
                one.tone,
                &theme,
            )
            .child(
                button(row_id("notice-action", id), label, Tone::Neutral, &theme)
                    .on_click(cx.listener(move |this, _, window, cx| this.remedy(id, window, cx))),
            )
            .child(
                icon_button(row_id("notice-dismiss", id), Icon::X, "Dismiss", &theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.dismiss(id, cx))),
            )
        });
        let notices = (!self.notices.is_empty()).then(|| {
            div()
                .id("notices")
                .flex()
                .flex_col()
                .gap(px(4.))
                .p(px(6.))
                .max_h(px(220.))
                .overflow_y_scroll()
                .children(rows)
        });
        div()
            .flex_none()
            .children(notices)
            .children(self.dialog.as_ref().map(|(dialog, ..)| dialog.clone()))
    }
}
