// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a person can do to the repository, from the first question to the last
//! word about it. Every step names the repository it began in, so a switch in
//! between stops it.

use gpui::{App, AsyncWindowContext, Entity, Window};
use waylode_gpui_views::kit::format::short_hash;
use waylode_gpui_views::kit::widgets::Tone;
use waylode_gpui_views::kit::{Destination, DialogAnswer, DialogSpec, SurfaceEvent, ToastKind};

use super::desk::{Desk, HistoryRequest, Remedy};
use super::repo::{Repo, ALREADY_RUNNING, NO_REPOSITORY};
use crate::backend::Backend;
use crate::model::refs::{
    can_delete_remote, commit_label, force_delete_message, full_ref, local_name, plan_force_push,
    signature_label, suggested_name, trackable, BranchUndo, DeletedTip, UndoResult,
};
use crate::model::remotes::{check_prune_tags, prune_tags_consequence, AUTOSTASH_KEPT};
use crate::model::text::{failure, failure_line};
use crate::model::{files, stash};
use crate::wire::*;

#[derive(Clone)]
pub struct Hands {
    pub repo: Entity<Repo>,
    pub desk: Entity<Desk>,
}

type Cx = AsyncWindowContext;

impl Hands {
    /// Runs one of the methods below to its end.
    pub fn run(
        &self,
        window: &mut Window,
        cx: &mut App,
        what: impl AsyncFnOnce(Hands, &mut Cx) + 'static,
    ) {
        let hands = self.clone();
        window
            .spawn(cx, async move |cx| what(hands, cx).await)
            .detach();
    }

    pub fn say(&self, kind: ToastKind, text: impl Into<String>, cx: &mut impl gpui::AppContext) {
        let event = SurfaceEvent::toast(kind, text);
        self.desk.update(cx, |_, cx| cx.emit(event));
    }

    pub fn go(&self, to: Destination, cx: &mut App) {
        self.desk.update(cx, |_, cx| cx.emit(SurfaceEvent::Go(to)));
    }

    pub fn history(&self, request: HistoryRequest, cx: &mut App) {
        self.desk.update(cx, |_, cx| cx.emit(request));
    }

    pub fn copy(&self, text: &str, cx: &mut App) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_string()));
        self.say(ToastKind::Success, format!("Copied {text}"), cx);
    }

    /// Says what failed. Whether it worked.
    fn report<T>(&self, answer: Result<T, String>, headline: &str, cx: &mut Cx) -> Option<T> {
        match answer {
            Ok(value) => Some(value),
            Err(why) => {
                if why != ALREADY_RUNNING {
                    self.say(ToastKind::Error, failure_line(headline, &why), cx);
                }
                None
            }
        }
    }

    fn here(&self, cx: &mut Cx) -> Option<String> {
        let path = self
            .repo
            .read_with(cx, |repo, _| repo.path().map(str::to_string));
        if path.is_none() {
            self.say(ToastKind::Warning, NO_REPOSITORY, cx);
        }
        path
    }

    pub async fn act<T: Send + 'static>(
        &self,
        path: &str,
        what: impl Into<String>,
        change: impl FnOnce(&dyn Backend, &str) -> Result<T, String> + Send + 'static,
        cx: &mut Cx,
    ) -> Result<T, String> {
        let done = self
            .repo
            .update(cx, |repo, cx| repo.act(path, what, change, cx))
            .await;
        if done.is_ok() {
            let changed = SurfaceEvent::RepositoryChanged(path.into());
            self.desk.update(cx, |_, cx| cx.emit(changed));
        }
        done
    }

    /// [`Self::act`] for a command that answers with its policy decision.
    async fn guarded<T: Send + 'static>(
        &self,
        path: &str,
        what: impl Into<String>,
        headline: &str,
        change: impl FnOnce(&dyn Backend, &str) -> Result<Guarded<T>, String> + Send + 'static,
        cx: &mut Cx,
    ) -> Option<T> {
        let answer = self.act(path, what, change, cx).await;
        self.report(answer, headline, cx).map(|done| done.output)
    }

    pub async fn ask(&self, spec: DialogSpec, cx: &mut Cx) -> DialogAnswer {
        let asked = self
            .desk
            .update_in(cx, |desk, window, cx| desk.ask(spec, window, cx));
        match asked {
            Ok(answer) => answer.await,
            Err(_) => DialogAnswer::Cancelled,
        }
    }

    pub async fn confirm(&self, spec: DialogSpec, cx: &mut Cx) -> bool {
        matches!(self.ask(spec, cx).await, DialogAnswer::Confirmed(_))
    }

    async fn ask_text(&self, spec: DialogSpec, cx: &mut Cx) -> Option<String> {
        match self.ask(spec, cx).await {
            DialogAnswer::Confirmed(Some(text)) => {
                Some(text.trim().to_string()).filter(|text| !text.is_empty())
            }
            _ => None,
        }
    }

    fn offer(&self, text: String, tone: Tone, remedy: Remedy, cx: &mut Cx) {
        self.desk
            .update(cx, |desk, cx| desk.offer(text, tone, remedy, cx));
    }

    // Remotes.

    /// What a remote answered. One that was stopped did not fail.
    fn remote_answer(
        &self,
        answer: Result<Outcome<String>, String>,
        name: &str,
        headline: &str,
        cx: &mut Cx,
    ) -> Option<String> {
        match self.report(answer, headline, cx)? {
            Outcome::Done(done) => Some(done.output),
            Outcome::Refused(Refusal::Cancelled(why)) => {
                let text = if why.is_empty() {
                    format!("{name} cancelled.")
                } else {
                    why
                };
                self.say(ToastKind::Info, text, cx);
                None
            }
            Outcome::Refused(refusal) => {
                let text = failure_line(headline, refusal.message());
                self.say(ToastKind::Error, text, cx);
                None
            }
        }
    }

    pub async fn fetch(
        &self,
        remote: Option<String>,
        options: Option<FetchOptions>,
        cx: &mut Cx,
    ) -> bool {
        let Some(path) = self.here(cx) else {
            return false;
        };
        let answer = self
            .act(
                &path,
                "fetch",
                move |b, r| b.fetch(r, remote.as_deref(), options.as_ref()),
                cx,
            )
            .await;
        self.remote_answer(answer, "Fetch", "Couldn't fetch", cx)
            .is_some()
    }

    pub async fn pull(&self, request: PullRequest, cx: &mut Cx) -> bool {
        let Some(path) = self.here(cx) else {
            return false;
        };
        let what = if request.rebase == Some(true) {
            "pull-rebase"
        } else {
            "pull"
        };
        let answer = self
            .act(&path, what, move |b, r| b.pull(r, &request), cx)
            .await;
        let said = self.remote_answer(answer, "Pull", "Couldn't pull", cx);
        if said
            .as_ref()
            .is_some_and(|said| said.contains(AUTOSTASH_KEPT))
        {
            self.say(ToastKind::Warning, AUTOSTASH_KEPT, cx);
        }
        said.is_some()
    }

    pub async fn push(&self, request: PushRequest, headline: &str, cx: &mut Cx) -> bool {
        match self.here(cx) {
            Some(path) => self.push_from(path, request, headline, cx).await,
            None => false,
        }
    }

    async fn push_from(
        &self,
        path: String,
        request: PushRequest,
        headline: &str,
        cx: &mut Cx,
    ) -> bool {
        let what = if request.force == Some(true) {
            "push-force"
        } else {
            "push"
        };
        let sent = request.clone();
        let answer = self
            .act(&path, what, move |b, r| b.push(r, &sent), cx)
            .await;
        if let Ok(Outcome::Refused(Refusal::SecretScan { message, shown })) = answer {
            let request = PushRequest {
                shown_findings: Some(shown),
                ..request
            };
            self.offer(
                message,
                Tone::Danger,
                Remedy::PushAnyway { path, request },
                cx,
            );
            return false;
        }
        self.remote_answer(answer, "Push", headline, cx).is_some()
    }

    /// Pushes one branch. Where Git would not say where it goes, the place is
    /// shown and asked about.
    pub async fn push_branch(&self, name: String, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let plain = PushRequest {
            branch: Some(name.clone()),
            force: Some(false),
            ..Default::default()
        };
        let branch = name.clone();
        let refused = self
            .repo
            .update(cx, |repo, cx| {
                repo.ask(move |b, r| b.push_destination(r, &branch, true, None), cx)
            })
            .await
            .err();
        let Some(refused) = refused else {
            self.push_from(path, plain, "Couldn't push", cx).await;
            return;
        };
        let branch = name.clone();
        let to = self
            .repo
            .update(cx, |repo, cx| {
                repo.ask(move |b, r| b.push_destination(r, &branch, false, None), cx)
            })
            .await;
        // Without a place to show, the push itself says what is wrong.
        let Ok(to) = to else {
            self.push_from(path, plain, "Couldn't push", cx).await;
            return;
        };
        let question = DialogSpec::confirm(
            format!("Push {name}?"),
            format!(
                "{refused}\n\nOr push it from here: Waylode then pushes {name} to {} ({}).",
                to.remote, to.url
            ),
            format!("Push to {}", to.remote),
        );
        if self.confirm(question, cx).await {
            let request = PushRequest {
                remote: Some(to.remote.clone()),
                confirmed: Some(to),
                ..plain
            };
            self.push_from(path, request, "Couldn't push", cx).await;
        }
    }

    pub async fn force_push(&self, branch: Option<BranchInfo>, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let plan = match plan_force_push(branch.as_ref()) {
            Ok(plan) => plan,
            Err(why) => return self.say(ToastKind::Info, why, cx),
        };
        if !self.confirm(plan.question(), cx).await {
            return;
        }
        let request = PushRequest {
            remote: Some(plan.remote),
            branch: Some(plan.branch),
            force: Some(true),
            ..Default::default()
        };
        self.push_from(path, request, "Couldn't force push the branch", cx)
            .await;
    }

    pub async fn stop_remote(&self, cx: &mut Cx) {
        let stopped = self
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.cancel_hooks(r, true), cx))
            .await;
        match stopped {
            Ok(0) => self.say(
                ToastKind::Info,
                "There is nothing to stop: it has not started, or has just finished.",
                cx,
            ),
            Ok(_) => {}
            Err(why) => self.say(
                ToastKind::Error,
                failure("stop", "the remote operation", &why),
                cx,
            ),
        }
    }

    /// Makes a change to the remotes, once the person agreed to one that
    /// takes something away. Whether it was made.
    pub async fn change_remote(&self, change: RemoteChange, cx: &mut Cx) -> bool {
        let Some(path) = self.here(cx) else {
            return false;
        };
        if change.is_destructive() {
            let name = change.name();
            let (title, go) = match &change {
                RemoteChange::Remove { .. } => (format!("Remove {name}?"), "Remove"),
                RemoteChange::Prune { .. } => (format!("Prune {name}?"), "Prune"),
                RemoteChange::ClearPushUrl { .. } => {
                    (format!("Clear the push URL of {name}?"), "Clear push URL")
                }
                _ => (format!("Change the URL of {name}?"), "Apply URL"),
            };
            let mut message = change.consequence();
            if let RemoteChange::SetUrl { url, .. } = &change {
                message.push_str(&format!("\n\n{url}"));
            }
            let question = DialogSpec::confirm(title, message, go).destructive();
            if !self.confirm(question, cx).await {
                return false;
            }
        }
        let headline = "Couldn't change the remote";
        let make = move |b: &dyn Backend, r: &str| b.change_remote(r, &change);
        self.guarded(&path, "remote", headline, make, cx)
            .await
            .is_some()
    }

    /// Fetches with `--prune-tags`, after the tags it deletes were shown.
    pub async fn fetch_prune_tags(
        &self,
        remote: String,
        mut options: FetchOptions,
        cx: &mut Cx,
    ) -> bool {
        let from = remote.clone();
        let preview = self
            .repo
            .update(cx, |repo, cx| {
                repo.ask(
                    move |b, r| b.prune_tags_preview(r, &from).and_then(check_prune_tags),
                    cx,
                )
            })
            .await;
        let Some(preview) = self.report(preview, "Couldn't list the tags to delete", cx) else {
            return false;
        };
        if preview.total > 0 {
            let question = DialogSpec::confirm(
                "Fetch and delete tags?",
                prune_tags_consequence(&preview),
                "Fetch and delete tags",
            )
            .destructive();
            if !self.confirm(question, cx).await {
                return false;
            }
        }
        options.confirmed_prune_tags = Some(preview.token);
        self.fetch(Some(remote), Some(options), cx).await
    }

    // Stashes.

    /// Whether the changes were set aside.
    pub async fn save_stash(
        &self,
        message: Option<String>,
        options: StashSaveOptions,
        cx: &mut Cx,
    ) -> bool {
        let Some(path) = self.here(cx) else {
            return false;
        };
        let staged_only = options.staged_only;
        let change =
            move |b: &dyn Backend, r: &str| b.stash_save(r, message.as_deref(), Some(&options));
        let headline = "Couldn't stash the changes";
        let said = self.guarded(&path, "stash", headline, change, cx).await;
        if let Some(said) = said.as_ref().filter(|said| staged_only && !said.is_empty()) {
            self.say(ToastKind::Info, said.clone(), cx);
        }
        said.is_some()
    }

    /// Applies, removes or branches from an entry. Whether it was done.
    pub async fn act_on_stash(
        &self,
        entry: StashEntry,
        action: StashAction,
        restore_index: bool,
        branch_name: Option<String>,
        cx: &mut Cx,
    ) -> bool {
        let Some(path) = self.here(cx) else {
            return false;
        };
        if action.is_destructive() {
            let question = DialogSpec::confirm(
                format!("{} this stash?", action.label()),
                format!(
                    "{}\n{}\n\n{}",
                    stash::title(&entry),
                    stash::subtitle(&entry),
                    action.consequence()
                ),
                action.label(),
            )
            .destructive();
            if !self.confirm(question, cx).await {
                return false;
            }
        }
        let request = StashRequest {
            action,
            index: entry.index,
            expected_oid: entry.oid,
            restore_index: (restore_index && action != StashAction::Drop).then_some(true),
            branch_name,
        };
        let change = move |b: &dyn Backend, r: &str| b.stash_action(r, &request);
        let answer = self.act(&path, "stash", change, cx).await;
        let headline = "Couldn't change the stash";
        match self.report(answer, headline, cx) {
            Some(Outcome::Done(_)) => true,
            Some(Outcome::Refused(Refusal::StaleStash(_))) => {
                self.say(ToastKind::Error, stash::STALE, cx);
                false
            }
            Some(Outcome::Refused(refusal)) => {
                let text = failure_line(headline, refusal.message());
                self.say(ToastKind::Error, text, cx);
                false
            }
            None => false,
        }
    }

    pub async fn clear_stashes(&self, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let shown: Vec<String> = self.repo.read_with(cx, |repo, _| {
            repo.stash_entries()
                .iter()
                .map(|entry| entry.oid.clone())
                .collect()
        });
        let question = DialogSpec::confirm(
            "Clear all stashes",
            stash::clear_question(shown.len()),
            "Clear all",
        )
        .destructive();
        if !self.confirm(question, cx).await {
            return;
        }
        // The host refuses when the list is not the one that was shown.
        let change = move |b: &dyn Backend, r: &str| b.stash_clear(r, &shown);
        let headline = "Couldn't clear the stashes";
        if let Some(done) = self.guarded(&path, "stash", headline, change, cx).await {
            self.say(ToastKind::Success, stash::cleared(&done), cx);
        }
    }

    pub async fn bring_back(&self, reference: String, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let change = move |b: &dyn Backend, r: &str| b.stash_bring_back(r, &reference);
        let headline = "Couldn't bring the stashes back";
        if let Some(done) = self.guarded(&path, "stash", headline, change, cx).await {
            self.say(ToastKind::Success, stash::brought_back(&done), cx);
        }
    }

    // Files.

    pub async fn stash(&self, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        self.guarded(
            &path,
            "stash",
            "Couldn't stash the changes",
            |b, r| b.stash_save(r, None, None),
            cx,
        )
        .await;
    }

    /// Stages or unstages files. One with a conflict has to be looked at by
    /// itself: staging it says that it is resolved.
    pub async fn move_files(&self, list: Vec<FileStatus>, action: IndexAction, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let (headline, what) = match action {
            IndexAction::Stage => ("Couldn't stage the files", "stage"),
            IndexAction::Unstage => ("Couldn't unstage the files", "unstage"),
        };
        if action == IndexAction::Stage && list.iter().any(|file| file.is_conflicted) {
            let why =
                "Some of these files have conflicts. Resolve them, then stage each resolved file explicitly.";
            self.say(ToastKind::Error, failure_line(headline, why), cx);
            return;
        }
        let paths = files::index_paths(&list);
        self.guarded(
            &path,
            what,
            headline,
            move |b, r| b.change_index(r, &paths, action),
            cx,
        )
        .await;
    }

    pub async fn move_file(&self, file: FileStatus, action: IndexAction, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let name = file.path.clone();
        match action {
            IndexAction::Stage => {
                let what = format!("stage {name}");
                let change = move |b: &dyn Backend, r: &str| b.stage_file(r, &name);
                self.guarded(&path, what, "Couldn't stage the file", change, cx)
                    .await;
            }
            IndexAction::Unstage => {
                let what = format!("unstage {name}");
                let paths = files::index_paths([&file]);
                let change = move |b: &dyn Backend, r: &str| {
                    if paths.len() > 1 {
                        let done = b.change_index(r, &paths, IndexAction::Unstage)?;
                        Ok(Guarded {
                            policy: done.policy,
                            output: (),
                        })
                    } else {
                        b.unstage_file(r, &name)
                    }
                };
                self.guarded(&path, what, "Couldn't unstage the file", change, cx)
                    .await;
            }
        }
    }

    pub async fn discard(&self, file: String, cx: &mut Cx) {
        const HEADLINE: &str = "Couldn't discard the changes";
        let Some(path) = self.here(cx) else { return };
        let name = file.clone();
        let plan = self
            .repo
            .update(cx, |repo, cx| {
                repo.ask(move |b, r| b.preview_discard(r, false, Some(&name)), cx)
            })
            .await;
        let Some(plan) = self.report(plan, HEADLINE, cx) else {
            return;
        };
        if plan.files.is_empty() {
            if plan.left.is_empty() {
                let text = format!("Nothing to discard in {file}.");
                return self.say(ToastKind::Info, text, cx);
            }
            let question = files::unsaved_discard_question(&file, &plan.left);
            if self.confirm(question.spec(), cx).await {
                let change = move |b: &dyn Backend, r: &str| b.discard_changes(r, &file);
                self.guarded(&path, "discard", HEADLINE, change, cx).await;
            }
            return;
        }
        if !self
            .confirm(files::discard_question(&plan).spec(), cx)
            .await
        {
            return;
        }
        let shown: Vec<ShownFile> = plan
            .files
            .into_iter()
            .map(|file| ShownFile {
                path: file.path,
                token: file.token,
            })
            .collect();
        let change = move |b: &dyn Backend, r: &str| b.discard_batch(r, &shown);
        let Some(done) = self.guarded(&path, "discard", HEADLINE, change, cx).await else {
            return;
        };
        let text = files::discarded(&done);
        match done.stash_oid.clone() {
            Some(oid) => self.offer(text, Tone::Ok, Remedy::UndoDiscard { path, oid }, cx),
            None => self.say(ToastKind::Success, text, cx),
        }
        if let Some(text) = files::discard_warning(&done) {
            self.say(ToastKind::Warning, text, cx);
        }
    }

    pub async fn ignore(&self, pattern: String, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let line = pattern.clone();
        let added = self
            .guarded(
                &path,
                "ignore",
                "Couldn't add to .gitignore",
                move |b, r| b.add_to_gitignore(r, &line),
                cx,
            )
            .await;
        match added {
            Some(true) => {
                self.say(
                    ToastKind::Success,
                    format!("Added {pattern} to .gitignore"),
                    cx,
                );
            }
            Some(false) => {
                let text = format!("{pattern} is already in .gitignore");
                self.say(ToastKind::Info, text, cx);
            }
            None => {}
        }
    }

    /// Asks for the approval that the host then confirms in its own window.
    pub async fn extend_trust(&self, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let identity = self
            .repo
            .read_with(cx, |repo, _| repo.trust.value().map(|t| t.identity.clone()));
        let Some(identity) = identity else { return };
        let answer = self
            .act(
                &path,
                "trust",
                move |b, r| b.grant_repository_trust(r, &identity),
                cx,
            )
            .await;
        self.report(answer, "Couldn't trust the repository", cx);
    }

    // Branches.

    pub async fn checkout(&self, name: String, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let change = move |b: &dyn Backend, r: &str| b.checkout(r, &name);
        self.guarded(
            &path,
            "checkout",
            "Couldn't check out the branch",
            change,
            cx,
        )
        .await;
    }

    pub async fn checkout_detached(&self, revision: String, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let change = move |b: &dyn Backend, r: &str| b.checkout_detached(r, &revision);
        self.guarded(&path, "checkout", "Couldn't check out the tag", change, cx)
            .await;
    }

    /// Whether the branch is there now.
    pub async fn create_branch(&self, name: String, orphan: bool, cx: &mut Cx) -> bool {
        let Some(path) = self.here(cx) else {
            return false;
        };
        if !orphan {
            let change = move |b: &dyn Backend, r: &str| b.create_branch(r, &name, None);
            return self
                .guarded(&path, "branch", "Couldn't create the branch", change, cx)
                .await
                .is_some();
        }
        let question = DialogSpec::confirm(
            "Create orphan branch?",
            format!("Create and switch to orphan branch \"{name}\"? Tracked files will be cleared from the working tree and index for a new root commit."),
            "Create orphan",
        )
        .destructive();
        if !self.confirm(question, cx).await {
            return false;
        }
        let change = move |b: &dyn Backend, r: &str| b.create_orphan(r, &name);
        self.guarded(
            &path,
            "branch",
            "Couldn't create the orphan branch",
            change,
            cx,
        )
        .await
        .is_some()
    }

    pub async fn suggest_name(&self, cx: &mut Cx) -> Option<String> {
        let answer = self
            .repo
            .update(cx, |repo, cx| {
                repo.ask(|b, r| b.suggest_branch_name(r, None, None), cx)
            })
            .await;
        let answer = self.report(answer, "Couldn't suggest a name", cx)?;
        let name = suggested_name(&answer.text);
        if name.is_none() {
            self.say(ToastKind::Info, "No name was suggested.", cx);
        }
        name
    }

    pub async fn rename(&self, branch: BranchInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let old = branch.name;
        let spec = DialogSpec::text("Rename branch", "New branch name", old.clone(), "Rename")
            .message(old.clone());
        let Some(new) = self.ask_text(spec, cx).await.filter(|new| *new != old) else {
            return;
        };
        let change = move |b: &dyn Backend, r: &str| b.rename_branch(r, &old, &new);
        self.guarded(&path, "branch", "Couldn't rename the branch", change, cx)
            .await;
    }

    pub async fn delete_branch(&self, branch: BranchInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let name = branch.name.clone();
        let question =
            DialogSpec::confirm("Delete branch", format!("Delete branch {name}?"), "Delete")
                .destructive();
        if !self.confirm(question, cx).await {
            return;
        }
        let gone = name.clone();
        let change = move |b: &dyn Backend, r: &str| b.delete_branch(r, &gone, false);
        let mut done = format!("Deleted branch \"{name}\"");
        if let Err(why) = self.act(&path, "branch", change, cx).await {
            let Some(message) = force_delete_message(&why, &branch) else {
                self.report::<()>(Err(why), "Couldn't delete the branch", cx);
                return;
            };
            let question =
                DialogSpec::confirm("Force-delete branch", message, "Force delete").destructive();
            if !self.confirm(question, cx).await {
                return;
            }
            let gone = name.clone();
            let change = move |b: &dyn Backend, r: &str| b.delete_branch(r, &gone, true);
            let headline = "Couldn't force-delete the branch";
            let forced = self.guarded(&path, "branch", headline, change, cx).await;
            if forced.is_none() {
                return;
            }
            done = format!("Force deleted branch \"{name}\"");
        }
        let tip = branch.tip_commit_id;
        if tip.is_empty() {
            return self.say(ToastKind::Success, done, cx);
        }
        let undo = BranchUndo::new(vec![DeletedTip { name, tip }]);
        self.offer(done, Tone::Ok, Remedy::RestoreBranches { path, undo }, cx);
    }

    pub async fn choose_upstream(&self, branch: BranchInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let remotes: Vec<BranchInfo> = self.repo.read_with(cx, |repo, _| {
            trackable(repo.branch_list()).into_iter().cloned().collect()
        });
        let Some(first) = remotes.first().map(|branch| branch.name.clone()) else {
            return self.say(
                ToastKind::Info,
                "No remote branches to track. Fetch first, or push this branch to publish it.",
                cx,
            );
        };
        let now = branch
            .upstream
            .as_ref()
            .filter(|upstream| remotes.iter().any(|remote| remote.name == **upstream));
        let twin = remotes
            .iter()
            .find(|remote| local_name(remote) == branch.name)
            .map(|remote| &remote.name);
        let initial = now.or(twin).cloned().unwrap_or_default();
        let names: Vec<String> = remotes.iter().map(|remote| remote.name.clone()).collect();
        let name = branch.name.clone();
        let spec = DialogSpec::text("Set upstream", "Remote branch", initial, "Set upstream")
            .message(format!(
                "Remote branch \"{name}\" pulls from and is compared with."
            ))
            .validate(move |text| match text.trim() {
                "" => Some(format!("Enter a remote branch, such as {first}.")),
                text if names.iter().any(|name| name == text) => None,
                text => Some(format!(
                    "No remote branch named \"{text}\" has been fetched."
                )),
            });
        let Some(chosen) = self.ask_text(spec, cx).await else {
            return;
        };
        let Some(remote) = remotes.iter().find(|remote| remote.name == chosen) else {
            return;
        };
        let (local, upstream) = (name.clone(), full_ref(remote));
        let change = move |b: &dyn Backend, r: &str| b.set_upstream(r, &local, Some(&upstream));
        let headline = "Couldn't set the upstream";
        if self
            .guarded(&path, "branch", headline, change, cx)
            .await
            .is_some()
        {
            self.say(
                ToastKind::Success,
                format!("\"{name}\" now tracks {chosen}"),
                cx,
            );
        }
    }

    pub async fn clear_upstream(&self, branch: BranchInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let name = branch.name.clone();
        let change = move |b: &dyn Backend, r: &str| b.set_upstream(r, &name, None);
        let headline = "Couldn't unset the upstream";
        if self
            .guarded(&path, "branch", headline, change, cx)
            .await
            .is_some()
        {
            let old = branch.upstream.as_deref().unwrap_or("a remote branch");
            let text = format!("\"{}\" no longer tracks {old}", branch.name);
            self.say(ToastKind::Success, text, cx);
        }
    }

    pub async fn force_move(&self, branch: BranchInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let name = branch.name;
        let spec = DialogSpec::text(
            "Move branch to commit",
            "Commit SHA or revision",
            "",
            "Next",
        )
        .message(format!("Target commit or revision for \"{name}\""))
        .validate(|text| {
            text.trim()
                .is_empty()
                .then(|| "Enter a commit SHA or revision.".to_string())
        });
        let Some(target) = self.ask_text(spec, cx).await else {
            return;
        };
        let question = DialogSpec::confirm(
            "Move branch pointer?",
            format!("Force-move \"{name}\" to {target}? Commits unique to \"{name}\" may become unreachable until undone."),
            "Move branch",
        )
        .destructive();
        if !self.confirm(question, cx).await {
            return;
        }
        let (moved, to) = (name.clone(), target.clone());
        let change = move |b: &dyn Backend, r: &str| b.force_move(r, &moved, &to);
        let headline = "Couldn't move the branch";
        let Some(tip) = self.guarded(&path, "branch", headline, change, cx).await else {
            return;
        };
        let text = format!("Moved branch \"{name}\" to {}", commit_label(&target));
        if tip.is_empty() {
            return self.say(ToastKind::Success, text, cx);
        }
        let remedy = Remedy::MoveBack {
            path,
            branch: name,
            tip,
        };
        self.offer(text, Tone::Ok, remedy, cx);
    }

    pub async fn delete_remote_branch(&self, branch: BranchInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let Some(remote) = branch
            .remote_name
            .clone()
            .filter(|_| can_delete_remote(&branch))
        else {
            return;
        };
        let name = local_name(&branch).to_string();
        let question = DialogSpec::confirm(
            "Delete remote branch?",
            format!("Delete \"{name}\" from {remote}? Everyone who uses {remote} loses it, with any commits pushed there since your last fetch.\n\nThe commit you last fetched is saved to a branch backup first. Local branches are not changed."),
            "Delete from remote",
        )
        .destructive();
        if !self.confirm(question, cx).await {
            return;
        }
        const HEADLINE: &str = "Couldn't delete the remote branch";
        let refs = vec![full_ref(&branch)];
        let change = move |b: &dyn Backend, r: &str| b.deadbranch_clean(r, &refs, true, true);
        let Some(done) = self.guarded(&path, "branch", HEADLINE, change, cx).await else {
            return;
        };
        if done.deleted.is_empty() {
            let why = done.failed.first().map_or_else(
                || {
                    format!(
                        "{} is no longer listed. Fetch, then look again.",
                        branch.name
                    )
                },
                |(_, why)| why.clone(),
            );
            return self.say(ToastKind::Error, failure_line(HEADLINE, &why), cx);
        }
        let text = format!("Deleted \"{name}\" from {remote}");
        self.say(ToastKind::Success, text, cx);
    }

    // Tags.

    /// Whether the tag was made, or why not.
    pub async fn create_tag(&self, path: &str, request: TagRequest, cx: &mut Cx) -> bool {
        let change = move |b: &dyn Backend, r: &str| b.create_tag(r, &request);
        self.guarded(path, "tag", "Couldn't create the tag", change, cx)
            .await
            .is_some()
    }

    pub async fn delete_tag(&self, tag: TagInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let question = DialogSpec::confirm(
            "Delete tag",
            format!(
                "Delete tag {}? The commit it points at is untouched.",
                tag.name
            ),
            "Delete",
        )
        .destructive();
        if self.confirm(question, cx).await {
            let change = move |b: &dyn Backend, r: &str| b.delete_tag(r, &tag.name);
            self.guarded(&path, "tag", "Couldn't delete the tag", change, cx)
                .await;
        }
    }

    /// The remote for a tag: the only one, or the one the person names.
    async fn tag_remote(&self, title: &str, what: String, cx: &mut Cx) -> Option<String> {
        let list = self
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.remotes(r), cx))
            .await;
        let list = self.report(list, "Couldn't list the remotes", cx)?;
        let names: Vec<String> = list.remotes.iter().map(|r| r.name.clone()).collect();
        match &names[..] {
            [] => {
                let text = "This repository has no remotes. Add a remote first.";
                self.say(ToastKind::Info, text, cx);
                return None;
            }
            [only] => return Some(only.clone()),
            _ => {}
        }
        let preferred = list.remotes.iter().find(|remote| remote.is_default);
        let preferred = preferred.map_or_else(String::new, |remote| remote.name.clone());
        let all = names.join(", ");
        let spec = DialogSpec::text(title.to_string(), "Remote", preferred, "Next")
            .message(format!("{what} which remote? ({all})"))
            .validate(move |text| {
                (!names.iter().any(|name| name == text.trim()))
                    .then(|| format!("Enter one of: {all}."))
            });
        self.ask_text(spec, cx).await
    }

    pub async fn push_tag(&self, tag: TagInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let name = tag.name;
        let what = format!("Push tag \"{name}\" to");
        let Some(remote) = self.tag_remote("Push tag", what, cx).await else {
            return;
        };
        let question = DialogSpec::confirm(
            "Push tag?",
            format!("Push tag \"{name}\" to {remote}? Commits it points at that {remote} does not have yet are sent with it."),
            "Push tag",
        );
        if self.confirm(question, cx).await {
            self.push_tag_from(path, remote, name, None, cx).await;
        }
    }

    async fn push_tag_from(
        &self,
        path: String,
        remote: String,
        tag: String,
        shown: Option<ShownFindings>,
        cx: &mut Cx,
    ) -> bool {
        let (to, name) = (remote.clone(), tag.clone());
        let change = move |b: &dyn Backend, r: &str| b.push_tag(r, &to, &name, shown.as_ref());
        let answer = self.act(&path, "push", change, cx).await;
        if let Ok(Outcome::Refused(Refusal::SecretScan { message, shown })) = answer {
            let remedy = Remedy::PushTagAnyway {
                path,
                remote,
                tag,
                shown,
            };
            self.offer(message, Tone::Danger, remedy, cx);
            return false;
        }
        let done = self.remote_answer(answer, "Push", "Couldn't push the tag", cx);
        if done.is_some() {
            let text = format!("Pushed tag \"{tag}\" to {remote}");
            self.say(ToastKind::Success, text, cx);
        }
        done.is_some()
    }

    pub async fn delete_remote_tag(&self, tag: TagInfo, cx: &mut Cx) {
        let Some(path) = self.here(cx) else { return };
        let name = tag.name;
        let what = format!("Delete tag \"{name}\" from");
        let Some(remote) = self.tag_remote("Delete remote tag", what, cx).await else {
            return;
        };
        let question = DialogSpec::confirm(
            "Delete remote tag?",
            format!("Delete tag \"{name}\" from {remote}? A release published from it loses its tag. Your local tag is not deleted."),
            "Delete from remote",
        )
        .destructive();
        if !self.confirm(question, cx).await {
            return;
        }
        let (from, gone) = (remote.clone(), name.clone());
        let change = move |b: &dyn Backend, r: &str| b.delete_remote_tag(r, &from, &gone);
        let answer = self.act(&path, "push", change, cx).await;
        let headline = "Couldn't delete the remote tag";
        if self.remote_answer(answer, "Push", headline, cx).is_some() {
            let text = format!("Deleted tag \"{name}\" from {remote}");
            self.say(ToastKind::Success, text, cx);
        }
    }

    pub async fn verify_tag(&self, tag: String, cx: &mut Cx) {
        let check = self
            .repo
            .update(cx, |repo, cx| repo.verify_tag(&tag, cx))
            .await;
        match check {
            Ok(check) => {
                let (label, good) = signature_label(Some(&check));
                let signer = match check.signer.as_str() {
                    signer if good && !signer.is_empty() => format!(" ({signer})"),
                    _ => String::new(),
                };
                let kind = if good {
                    ToastKind::Success
                } else {
                    ToastKind::Info
                };
                self.say(kind, format!("{tag}: {label}{signer}"), cx);
            }
            Err(why) => {
                let headline = format!("Couldn't verify signature for {tag}");
                self.say(ToastKind::Error, failure_line(&headline, &why), cx);
            }
        }
    }

    // What can still be undone.

    /// Answers what is left to do, `None` when the notice has done its work.
    pub async fn remedy(&self, remedy: Remedy, cx: &mut Cx) -> Option<Remedy> {
        match remedy {
            Remedy::RestoreBranches { path, mut undo } => {
                let tips = undo.missing().to_vec();
                let answer = self
                    .act(
                        &path,
                        "branch",
                        move |b, r| {
                            let mut failed = Vec::new();
                            for tip in tips {
                                if let Err(why) = b.create_branch(r, &tip.name, Some(&tip.tip)) {
                                    failed.push((tip, why));
                                }
                            }
                            Ok(failed)
                        },
                        cx,
                    )
                    .await;
                let headline = "Couldn't restore the branch";
                let Some(failed) = self.report(answer, headline, cx) else {
                    return Some(Remedy::RestoreBranches { path, undo });
                };
                match undo.finish(failed) {
                    UndoResult::All(text) => self.say(ToastKind::Success, text, cx),
                    UndoResult::Some(text) => self.say(ToastKind::Warning, text, cx),
                    UndoResult::Failed(text) => {
                        self.say(ToastKind::Error, text, cx);
                        return Some(Remedy::RestoreBranches { path, undo });
                    }
                }
                None
            }
            Remedy::MoveBack { path, branch, tip } => {
                let (name, to) = (branch.clone(), tip.clone());
                let change = move |b: &dyn Backend, r: &str| b.force_move(r, &name, &to);
                let headline = "Couldn't undo the branch move";
                let done = self.guarded(&path, "branch", headline, change, cx).await;
                if done.is_none() {
                    return Some(Remedy::MoveBack { path, branch, tip });
                }
                let text = format!("Restored branch \"{branch}\" to {}", short_hash(&tip));
                self.say(ToastKind::Success, text, cx);
                None
            }
            Remedy::UndoDiscard { path, oid } => {
                let wanted = oid.clone();
                let answer = self
                    .act(
                        &path,
                        "stash-pop",
                        move |b, r| {
                            let list = b.stash_list(r).and_then(stash::check)?;
                            let entry = list
                                .entries
                                .iter()
                                .find(|entry| entry.oid == wanted)
                                .ok_or(
                                "The stash entry of this discard is no longer in the Stash list.",
                            )?;
                            b.stash_action(
                                r,
                                &StashRequest {
                                    action: StashAction::Pop,
                                    index: entry.index,
                                    expected_oid: wanted,
                                    ..Default::default()
                                },
                            )
                        },
                        cx,
                    )
                    .await;
                let headline = "Couldn't undo the discard";
                match self.report(answer, headline, cx) {
                    Some(Outcome::Done(_)) => None,
                    Some(Outcome::Refused(refusal)) => {
                        let text = failure_line(headline, refusal.message());
                        self.say(ToastKind::Error, text, cx);
                        Some(Remedy::UndoDiscard { path, oid })
                    }
                    None => Some(Remedy::UndoDiscard { path, oid }),
                }
            }
            Remedy::PushAnyway { path, request } => {
                // Another refusal offers itself again, with what it showed.
                self.push_from(path, request, "Couldn't push", cx).await;
                None
            }
            Remedy::PushTagAnyway {
                path,
                remote,
                tag,
                shown,
            } => {
                self.push_tag_from(path, remote, tag, Some(shown), cx).await;
                None
            }
        }
    }
}
