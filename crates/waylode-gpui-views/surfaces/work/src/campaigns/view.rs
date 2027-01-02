// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The page of campaigns and races, ported from `CampaignsMatrixPanel.svelte`.

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Subscription, Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_TITLE};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, chip, code, empty, failure, heading, icon_button, list_row,
    loading, notice, row_id, segment, segments, surface, tip, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    dialog, icon, Icon, Load, SurfaceEvent, TextField, TextFieldEvent, Theme, ToastKind,
};

use super::consent::{agreed, campaign_consent, race_consent};
use super::model::{
    chained, ci_chip, dag_layers, duration_ms, matrix_into_race, normalized, promotion,
    promotion_outcome, put, race_into_matrix, rows, status_tone, uncommitted_label, MAX_CANDIDATES,
    MIN_CANDIDATES, PROVIDERS,
};
use super::retired::{can_cancel, cancel_question, saved_lanes};
use crate::backend::{Host, WorkBackend};
use crate::text::{count, head};
use crate::ui::{
    button_if, confirm, copy, lines, patch_lines, run, settled_head, settled_list, Asking, Asks,
    Page, PATCH_BLOCK,
};
use crate::wire::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Campaigns,
    Races,
}

/// A step of the campaign that is being written.
struct Step {
    id: String,
    title: Entity<TextField>,
    role: &'static str,
    launcher: &'static str,
}

struct Lane {
    key: usize,
    label: Entity<TextField>,
    model: Entity<TextField>,
    provider: &'static str,
    _listen: [Subscription; 2],
}

/// The patch of one candidate, under its race.
struct Inspected {
    race: String,
    row: ComparisonRow,
    base: String,
    worktree: Option<String>,
    files: Load<CompareFiles>,
    file: Option<String>,
    diff: Load<DiffPayload>,
}

struct Promoting {
    race: String,
    base: String,
    row: ComparisonRow,
    losing: usize,
    /// Merges without a CI pass, so the person has to tick that they know.
    override_ci: bool,
    agreed: bool,
    focus: FocusHandle,
}

enum Block {
    Notice(&'static str, String, Tone),
    Settled,
    Failed(String),
    Waiting,
    NewCampaign,
    NoCampaigns,
    Campaign(usize),
    Replay,
    NewRace,
    NoRaces,
    Race(usize),
    Files,
    Patch(usize),
    PatchNote(String, Tone),
}

pub struct CampaignsView {
    host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    tab: Tab,
    campaigns: Load<Vec<CampaignDagView>>,
    races: Load<Vec<BestOfNRaceView>>,
    matrices: HashMap<String, ComparisonMatrix>,
    turn: Turn,
    /// What is being done, as `action:what`.
    doing: Option<String>,
    problem: Option<String>,
    warning: Option<String>,
    notice: Option<String>,
    settled: Vec<AutoResolvedFile>,
    settled_open: bool,
    replay: Option<ReplayBundleExport>,
    title: Entity<TextField>,
    steps: Vec<Step>,
    next_step: usize,
    /// The campaign, exactly as shown, that the person allowed.
    agreed_campaign: Option<(String, AgreedCampaign)>,
    race_title: Entity<TextField>,
    race_prompt: Entity<TextField>,
    lanes: Vec<Lane>,
    next_lane: usize,
    /// Holds for the race on screen. Any change to it takes this away.
    race_agreed: bool,
    _listen: Vec<Subscription>,
    inspected: Option<Inspected>,
    inspect_turn: Turn,
    promoting: Option<Promoting>,
}

impl EventEmitter<SurfaceEvent> for CampaignsView {}

impl Focusable for CampaignsView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for CampaignsView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

impl CampaignsView {
    pub fn new(host: Host, tab: Tab, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field =
            |id: &'static str, label: &'static str, hint: &'static str, cx: &mut Context<Self>| {
                cx.new(|cx| TextField::new(id, label, cx).placeholder(hint))
            };
        let title = field(
            "campaign-title",
            "Campaign title",
            "Campaign title (e.g. Auth refactor + verifier gate)",
            cx,
        );
        let race_title = field("race-title", "Race title", "Race title", cx);
        let race_prompt = cx.new(|cx| {
            TextField::new("race-prompt", "Race prompt", cx)
                .placeholder("Shared prompt across all candidate worktrees\u{2026}")
                .multiline(3, 8)
        });
        let listen = vec![
            cx.subscribe(&title, |_, _, _, cx| cx.notify()),
            cx.subscribe(&race_title, Self::race_changed),
            cx.subscribe(&race_prompt, Self::race_changed),
        ];
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            tab,
            campaigns: Load::Idle,
            races: Load::Idle,
            matrices: HashMap::new(),
            turn: Turn::default(),
            doing: None,
            problem: None,
            warning: None,
            notice: None,
            settled: Vec::new(),
            settled_open: false,
            replay: None,
            title,
            steps: Vec::new(),
            next_step: 3,
            agreed_campaign: None,
            race_title,
            race_prompt,
            lanes: Vec::new(),
            next_lane: 0,
            race_agreed: false,
            _listen: listen,
            inspected: None,
            inspect_turn: Turn::default(),
            promoting: None,
        };
        for (id, text, role, launcher) in [
            ("impl", "Implement change", "author", "claude"),
            ("verify", "Adversarial review", "verifier", "codex"),
        ] {
            let step = Self::step(id.into(), text, role, launcher, cx);
            view.steps.push(step);
        }
        view.add_lane("Claude Sonnet", "claude", "sonnet", cx);
        view.add_lane("Codex", "codex", "", cx);
        view.reload(window, cx);
        view
    }

    fn step(
        id: String,
        text: &str,
        role: &'static str,
        launcher: &'static str,
        cx: &mut Context<Self>,
    ) -> Step {
        let name = format!("step-title-{id}");
        let title = cx.new(|cx| TextField::new(name, "What this step does", cx).with_text(text));
        Step {
            id,
            title,
            role,
            launcher,
        }
    }

    fn add_lane(
        &mut self,
        label: &str,
        provider: &'static str,
        model: &str,
        cx: &mut Context<Self>,
    ) {
        let key = self.next_lane;
        self.next_lane += 1;
        let label = cx.new(|cx| {
            TextField::new(format!("lane-label-{key}"), "Candidate label", cx).with_text(label)
        });
        let model = cx.new(|cx| {
            TextField::new(format!("lane-model-{key}"), "Candidate model", cx)
                .placeholder("Model (optional)")
                .with_text(model)
        });
        let listen = [
            cx.subscribe(&label, Self::race_changed),
            cx.subscribe(&model, Self::race_changed),
        ];
        self.lanes.push(Lane {
            key,
            label,
            model,
            provider,
            _listen: listen,
        });
    }

    fn race_changed(
        &mut self,
        _: Entity<TextField>,
        event: &TextFieldEvent,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, TextFieldEvent::Changed) {
            self.race_agreed = false;
            cx.notify();
        }
    }

    pub fn show_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.page.to_top();
        cx.notify();
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.campaigns.start();
        self.races.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let races = backend.best_of_n_list(&repo);
                let mut matrices = HashMap::new();
                for race in races.as_deref().unwrap_or_default() {
                    // Without a comparison the race itself is shown.
                    if let Ok(matrix) = backend.best_of_n_compare(&repo, &race.id) {
                        matrices.insert(race.id.clone(), matrix);
                    }
                }
                (backend.campaign_list(&repo), races, matrices)
            },
            move |view, (campaigns, races, matrices), _, _| {
                if view.turn.is_current(turn) {
                    view.campaigns.finish(campaigns);
                    view.races.finish(races);
                    view.matrices = matrices;
                }
            },
        );
        cx.notify();
    }

    /// The host pushed a campaign (`campaign-updated`).
    pub fn campaign_updated(&mut self, campaign: CampaignDagView, cx: &mut Context<Self>) {
        if campaign.repo_path.is_empty() || campaign.repo_path == self.host.repo {
            self.put_campaign(campaign);
            cx.notify();
        }
    }

    /// The host pushed a race (`best-of-n-updated`).
    pub fn race_updated(
        &mut self,
        race: BestOfNRaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !race.repo_path.is_empty() && race.repo_path != self.host.repo {
            return;
        }
        if let Some(matrix) = self.matrices.get_mut(&race.id) {
            race_into_matrix(matrix, &race);
        }
        let (id, status) = (race.id.clone(), race.status.clone());
        self.put_race(race);
        if matches!(status.as_str(), "cancelled" | "promoted") {
            self.race_over(&id);
        } else if status == "ready_for_selection" {
            let repo = self.host.repo.clone();
            run(
                &self.host.backend.clone(),
                window,
                cx,
                move |backend| backend.best_of_n_compare(&repo, &id),
                |view, matrix, _, _| {
                    if let Ok(matrix) = matrix {
                        view.put_matrix(matrix);
                    }
                },
            );
        }
        cx.notify();
    }

    fn put_campaign(&mut self, campaign: CampaignDagView) {
        let mut all = self.campaigns.value().cloned().unwrap_or_default();
        put(&mut all, campaign, |c| &c.id);
        self.campaigns = Load::Ready(all);
    }

    fn put_race(&mut self, race: BestOfNRaceView) {
        let mut all = self.races.value().cloned().unwrap_or_default();
        put(&mut all, race, |r| &r.id);
        self.races = Load::Ready(all);
    }

    fn put_matrix(&mut self, matrix: ComparisonMatrix) {
        let races = self.races.value_mut().into_iter().flatten();
        for race in races.filter(|race| race.id == matrix.race_id) {
            matrix_into_race(race, &matrix);
        }
        self.matrices.insert(matrix.race_id.clone(), matrix);
    }

    /// Nothing of a race that ended can be inspected or promoted.
    fn race_over(&mut self, id: &str) {
        if self.inspected.as_ref().is_some_and(|i| i.race == id) {
            self.inspect_turn.next();
            self.inspected = None;
        }
        if self.promoting.as_ref().is_some_and(|p| p.race == id) {
            self.promoting = None;
        }
    }

    fn blocked(&self) -> Option<&'static str> {
        self.doing
            .as_ref()
            .map(|_| "Something else here is still running.")
    }

    fn is_doing(&self, key: &str) -> bool {
        self.doing.as_deref() == Some(key)
    }

    /// One change at a time. A failure stays on screen until the next one.
    fn act<T: Send + 'static>(
        &mut self,
        key: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&dyn WorkBackend, &str) -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.doing.is_some() {
            return;
        }
        self.doing = Some(key);
        self.problem = None;
        self.warning = None;
        self.notice = None;
        self.settled.clear();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| work(backend, &repo),
            |view, done, window, cx| {
                view.doing = None;
                match done {
                    Ok(done) => then(view, done, window, cx),
                    Err(error) => view.problem = Some(error),
                }
            },
        );
        cx.notify();
    }

    fn create_campaign(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.title.read(cx).text().trim().to_string();
        if title.is_empty() {
            return;
        }
        let spec = |step: &Step| CampaignNodeSpec {
            id: step.id.clone(),
            title: step.title.read(cx).text(),
            launcher: step.launcher.into(),
            role: step.role.into(),
            ..Default::default()
        };
        let nodes = chained(self.steps.iter().map(spec).collect());
        self.act(
            "create".into(),
            window,
            cx,
            move |backend, repo| backend.campaign_create(repo, &title, 1, &nodes),
            |view, made, _, cx| {
                view.title.update(cx, |field, cx| field.set_text("", cx));
                view.notice = Some(format!("Created campaign \"{}\". Read its steps, tick the consent box and press Start.", made.title));
                view.put_campaign(made);
            },
        );
    }

    fn has_agreed(&self, campaign: &CampaignDagView) -> bool {
        let now = (&campaign.id, agreed(campaign));
        self.agreed_campaign
            .as_ref()
            .is_some_and(|(id, seen)| (id, seen) == (now.0, &now.1))
    }

    fn start_campaign(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let campaign = self
            .campaigns
            .value()
            .and_then(|all| all.iter().find(|c| c.id == id));
        let Some(campaign) = campaign.filter(|c| self.has_agreed(c)) else {
            return;
        };
        let shown = agreed(campaign);
        // One tick starts it once.
        self.agreed_campaign = None;
        self.act(
            format!("start:{id}"),
            window,
            cx,
            move |backend, repo| backend.campaign_start(repo, &id, &shown, Some(true)),
            |view, started, _, _| {
                view.notice = Some(format!("Started campaign \"{}\".", started.title));
                view.put_campaign(started);
            },
        );
    }

    fn cancel_campaign(
        &mut self,
        id: String,
        node: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = match &node {
            Some(node) => format!("cancel:{id}:{node}"),
            None => format!("cancel:{id}"),
        };
        let step = node.clone();
        self.act(
            key,
            window,
            cx,
            move |backend, repo| backend.campaign_cancel(repo, &id, node.as_deref()),
            move |view, ended, _, _| {
                view.notice = Some(match step {
                    Some(step) => {
                        format!("Cancelled node \"{step}\" in campaign \"{}\".", ended.title)
                    }
                    None => format!("Cancelled campaign \"{}\".", ended.title),
                });
                view.put_campaign(ended);
            },
        );
    }

    fn land_campaign(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.act(
            format!("land:{id}"),
            window,
            cx,
            move |backend, repo| backend.campaign_land(repo, &id),
            |view, landed, _, cx| {
                view.notice = Some(format!("Landed campaign \"{}\".", landed.title));
                view.put_campaign(landed);
                cx.emit(SurfaceEvent::RepositoryChanged(
                    view.host.repo.clone().into(),
                ));
            },
        );
    }

    fn export_replay(
        &mut self,
        id: String,
        node: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.act(
            format!("export:{id}:{node}"),
            window,
            cx,
            move |backend, repo| backend.campaign_export_replay(repo, &id, &node),
            |view, out, _, _| {
                view.notice = Some(format!(
                    "Exported redacted replay bundle {} ({} secret(s) scrubbed).",
                    out.bundle_id, out.redacted_secrets_count
                ));
                view.replay = Some(out);
            },
        );
    }

    fn lane_specs(&self, cx: &gpui::App) -> Vec<BestOfNCandidateSpec> {
        let spec = |lane: &Lane| BestOfNCandidateSpec {
            label: lane.label.read(cx).text(),
            provider: lane.provider.into(),
            model: Some(lane.model.read(cx).text()),
        };
        self.lanes.iter().map(spec).collect()
    }

    fn start_race(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let title = self.race_title.read(cx).text().trim().to_string();
        let prompt = self.race_prompt.read(cx).text().trim().to_string();
        if title.is_empty() || prompt.is_empty() || !self.race_agreed || self.doing.is_some() {
            return;
        }
        self.race_agreed = false;
        let specs = match normalized(&self.lane_specs(cx)) {
            Ok(specs) => specs,
            Err(problem) => {
                self.problem = Some(problem);
                return cx.notify();
            }
        };
        self.act(
            "race".into(),
            window,
            cx,
            move |backend, repo| backend.best_of_n_start(repo, &title, &prompt, &specs, Some(true)),
            |view, race, _, cx| {
                for field in [&view.race_title, &view.race_prompt] {
                    field.update(cx, |field, cx| field.set_text("", cx));
                }
                let n = race.candidates.len();
                view.notice = Some(format!("Started Best-of-{n} race \"{}\".", race.title));
                view.put_race(race);
            },
        );
    }

    fn compare(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.act(
            format!("compare:{id}"),
            window,
            cx,
            move |backend, repo| backend.best_of_n_compare(repo, &id),
            |view, matrix, _, _| {
                view.notice = Some(format!(
                    "Refreshed comparison matrix for \"{}\".",
                    matrix.title
                ));
                view.put_matrix(matrix);
            },
        );
    }

    fn verify(&mut self, race: String, lane: String, window: &mut Window, cx: &mut Context<Self>) {
        let id = lane.clone();
        self.act(
            format!("verify:{race}:{lane}"),
            window,
            cx,
            move |backend, repo| backend.best_of_n_verify(repo, &race, &lane),
            move |view, matrix, _, _| {
                let row = matrix.rows.iter().find(|row| row.candidate_id == id);
                view.notice = Some(match row {
                    Some(row) => format!(
                        "Verified {}: {} (rank #{}).",
                        row.label, row.ci_summary, row.rank
                    ),
                    None => format!("Verified candidate {id}."),
                });
                view.put_matrix(matrix);
            },
        );
    }

    /// Counts the uncommitted files afresh before it asks.
    fn ask_cancel_race(
        &mut self,
        race: BestOfNRaceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = race.id.clone();
        self.act(
            format!("end:{id}"),
            window,
            cx,
            move |backend, repo| Ok(backend.best_of_n_compare(repo, &id).ok()),
            move |view, matrix, window, cx| {
                let rows = matrix.as_ref().map(|m| m.rows.as_slice());
                let spec = cancel_question(&race, rows);
                confirm(view, spec, window, cx, move |view, window, cx| {
                    view.cancel_race(race.id, window, cx);
                });
            },
        );
    }

    fn cancel_race(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.act(
            format!("end:{id}"),
            window,
            cx,
            move |backend, repo| backend.best_of_n_cancel(repo, &id),
            |view, race, _, cx| {
                view.race_over(&race.id);
                view.notice = Some(if race.status == "promoted" {
                    format!(
                        "Removed the remaining worktrees of race \"{}\".",
                        race.title
                    )
                } else {
                    format!(
                        "Cancelled race \"{}\" and retired all candidate worktrees.",
                        race.title
                    )
                });
                view.put_race(race);
                cx.emit(SurfaceEvent::RepositoryChanged(
                    view.host.repo.clone().into(),
                ));
            },
        );
    }

    fn inspect(
        &mut self,
        race: &BestOfNRaceView,
        row: ComparisonRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = |i: &Inspected| i.race == race.id && i.row.candidate_id == row.candidate_id;
        if self.inspected.as_ref().is_some_and(same) {
            self.inspect_turn.next();
            self.inspected = None;
            return cx.notify();
        }
        let lane = race.candidates.iter().find(|c| c.id == row.candidate_id);
        let worktree = lane
            .map(|l| l.worktree_path.clone())
            .filter(|p| !p.is_empty());
        self.inspected = Some(Inspected {
            race: race.id.clone(),
            row,
            base: race.base_oid.clone(),
            worktree,
            files: Load::Idle,
            file: None,
            diff: Load::Idle,
        });
        self.read_diff(None, true, window, cx);
    }

    fn read_diff(
        &mut self,
        file: Option<String>,
        files_too: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn = self.inspect_turn.next();
        let Some(seen) = &mut self.inspected else {
            return;
        };
        seen.file = file.clone();
        seen.diff = Load::Idle;
        seen.diff.start();
        if files_too {
            seen.files.start();
        }
        let repo = self.host.repo.clone();
        let (base, branch, tree) = (
            seen.base.clone(),
            seen.row.branch.clone(),
            seen.worktree.clone(),
        );
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let tree = tree.as_deref();
                let files = files_too.then(|| backend.compare_files(&repo, &base, &branch, tree));
                (
                    files,
                    backend.compare_diff(&repo, &base, &branch, file.as_deref(), tree),
                )
            },
            move |view, (files, diff), _, _| {
                let current = view.inspect_turn.is_current(turn);
                if let Some(seen) = view.inspected.as_mut().filter(|_| current) {
                    if let Some(files) = files {
                        seen.files.finish(files);
                    }
                    seen.diff.finish(diff);
                }
            },
        );
        cx.notify();
    }

    fn ask_promote(
        &mut self,
        race: &BestOfNRaceView,
        row: ComparisonRow,
        override_ci: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.doing.is_some() {
            return;
        }
        let losing = race.candidates.iter();
        let losing = losing
            .filter(|c| c.id != row.candidate_id && c.status != "retired")
            .count();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.promoting = Some(Promoting {
            race: race.id.clone(),
            base: race.base_oid.clone(),
            row,
            losing,
            override_ci,
            agreed: false,
            focus,
        });
        cx.notify();
    }

    fn close_promote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.doing.is_none() {
            self.promoting = None;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn promote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = self
            .promoting
            .as_ref()
            .filter(|p| p.agreed || !p.override_ci)
        else {
            return;
        };
        if self.doing.is_some() {
            return;
        }
        let (race, lane) = (ask.race.clone(), ask.row.candidate_id.clone());
        let need_ci = ask.override_ci.then_some(false);
        self.act(
            format!("promote:{race}"),
            window,
            cx,
            move |backend, repo| {
                // The dialog has to close on a refusal too, so that it is read.
                let done = backend.best_of_n_promote(repo, &race, &lane, need_ci);
                let fresh = done
                    .is_ok()
                    .then(|| backend.best_of_n_compare(repo, &race).ok());
                Ok((done, fresh.flatten()))
            },
            |view, (done, fresh), window, cx| {
                view.promoting = None;
                window.focus(&view.focus, cx);
                let done = match done {
                    Ok(done) => done,
                    Err(error) => {
                        view.problem = Some(error);
                        return;
                    }
                };
                let told = promotion_outcome(&done.race.title, &done.report);
                let id = done.race.id.clone();
                view.put_race(done.race);
                if let Some(matrix) = fresh {
                    view.matrices.insert(matrix.race_id.clone(), matrix);
                }
                view.race_over(&id);
                view.notice = Some(told.notice);
                view.warning = told.warning;
                view.settled = told.settled;
                view.settled_open = false;
                view.page.to_top();
                cx.emit(SurfaceEvent::RepositoryChanged(
                    view.host.repo.clone().into(),
                ));
            },
        );
    }

    fn lay_out(&self) -> Vec<Block> {
        let mut out = Vec::new();
        for (id, text, tone) in [
            ("campaigns-problem", &self.problem, Tone::Danger),
            ("campaigns-warning", &self.warning, Tone::Warn),
            ("campaigns-notice", &self.notice, Tone::Ok),
        ] {
            out.extend(text.clone().map(|text| Block::Notice(id, text, tone)));
        }
        if !self.settled.is_empty() {
            out.push(Block::Settled);
        }
        match self.tab {
            Tab::Campaigns => {
                out.push(Block::NewCampaign);
                out.extend(self.campaigns.error().map(|e| Block::Failed(e.into())));
                match self.campaigns.value() {
                    Some(all) if all.is_empty() => out.push(Block::NoCampaigns),
                    Some(all) => out.extend((0..all.len()).map(Block::Campaign)),
                    None if self.campaigns.is_loading() => out.push(Block::Waiting),
                    None => {}
                }
                out.extend(self.replay.as_ref().map(|_| Block::Replay));
            }
            Tab::Races => {
                out.push(Block::NewRace);
                out.extend(self.races.error().map(|e| Block::Failed(e.into())));
                match self.races.value() {
                    Some(all) if all.is_empty() => out.push(Block::NoRaces),
                    Some(all) => {
                        for (at, race) in all.iter().enumerate() {
                            out.push(Block::Race(at));
                            if let Some(seen) =
                                self.inspected.as_ref().filter(|i| i.race == race.id)
                            {
                                out.push(Block::Files);
                                lay_out_patch(seen, &mut out);
                            }
                        }
                    }
                    None if self.races.is_loading() => out.push(Block::Waiting),
                    None => {}
                }
            }
        }
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(block) = self.blocks.get(at) else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Notice(id, text, tone) => {
                notice(*id, text.clone(), *tone, &theme).into_any_element()
            }
            Block::Settled => div()
                .child(
                    settled_head(
                        "campaigns-settled",
                        &self.settled,
                        None,
                        self.settled_open,
                        &theme,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.settled_open = !view.settled_open;
                        cx.notify();
                    })),
                )
                .when(self.settled_open, |this| {
                    this.child(settled_list(&self.settled, &theme))
                })
                .into_any_element(),
            Block::Failed(why) => {
                let retry = button("campaigns-retry", "Try again", Tone::Neutral, &theme)
                    .on_click(cx.listener(|view, _, window, cx| view.reload(window, cx)));
                let what = match self.tab {
                    Tab::Campaigns => "Couldn't read the campaigns",
                    Tab::Races => "Couldn't read the races",
                };
                failure("campaigns-failed", what, why, retry, &theme).into_any_element()
            }
            Block::Waiting => {
                loading("campaigns-loading", "Reading\u{2026}", &theme, cx).into_any_element()
            }
            Block::NewCampaign => self.draw_new_campaign(&theme, cx),
            Block::NoCampaigns => empty(
                "campaigns-empty",
                "No campaigns",
                "No Campaign DAGs recorded for this repository yet.",
                &theme,
            )
            .into_any_element(),
            Block::Campaign(at) => self.draw_campaign(*at, &theme, cx),
            Block::Replay => self.draw_replay(&theme, cx),
            Block::NewRace => self.draw_new_race(&theme, cx),
            Block::NoRaces => empty(
                "races-empty",
                "No races",
                "No Best-of-N worktree races started yet.",
                &theme,
            )
            .into_any_element(),
            Block::Race(at) => self.draw_race(*at, &theme, cx),
            Block::Files => self.draw_files(&theme, cx),
            Block::PatchNote(text, tone) => {
                notice("race-patch-note", text.clone(), *tone, &theme).into_any_element()
            }
            Block::Patch(start) => {
                let text = self
                    .inspected
                    .as_ref()
                    .and_then(|i| i.diff.value())
                    .map_or("", |d| &d.text);
                let lines = text.lines().skip(*start).take(PATCH_BLOCK);
                return div()
                    .px(px(28.))
                    .child(patch_lines(lines, &theme))
                    .into_any_element();
            }
        };
        div()
            .px(px(16.))
            .pb(px(10.))
            .child(content)
            .into_any_element()
    }

    fn draw_new_campaign(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let blank = self.title.read(cx).text().trim().is_empty();
        let blocked = self
            .blocked()
            .or(blank.then_some("Give the campaign a title first."));
        let steps = self.steps.iter().enumerate().map(|(at, step)| {
            let pick =
                |prefix: &str, options: &[&'static str; 2], on: &str, cx: &mut Context<Self>| {
                    let label = if prefix == "role" {
                        "Node role"
                    } else {
                        "Node launcher"
                    };
                    let choices = options.map(|option| {
                        let is_role = prefix == "role";
                        let id = row_id(&format!("step-{prefix}-{}", step.id), option);
                        segment(id, option, option == on, theme).on_click(cx.listener(
                            move |view, _, _, cx| {
                                let step = &mut view.steps[at];
                                if is_role {
                                    step.role = option
                                } else {
                                    step.launcher = option
                                }
                                cx.notify();
                            },
                        ))
                    });
                    segments("step-choice", label, theme).children(choices)
                };
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().w(px(260.)).child(step.title.clone()))
                .child(pick("role", &["author", "verifier"], step.role, cx))
                .child(pick("launcher", &PROVIDERS, step.launcher, cx))
        });
        let steps: Vec<_> = steps.collect();
        card(theme)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.title.clone()))
                    .child(button("campaign-add-step", "Add step", Tone::Neutral, theme).on_click(
                        cx.listener(|view, _, _, cx| {
                            let n = view.next_step;
                            view.next_step += 1;
                            let step = Self::step(format!("step-{n}"), &format!("Step {n}"), "author", "claude", cx);
                            // The last one is the verifier.
                            let at = view.steps.len().saturating_sub(1);
                            view.steps.insert(at, step);
                            cx.notify();
                        }),
                    ))
                    .child(button_if(
                        "campaign-create",
                        "Create campaign",
                        Tone::Primary,
                        blocked,
                        theme,
                        cx.listener(|view, _, window, cx| view.create_campaign(window, cx)),
                    )),
            )
            .children(steps)
            .child(caption("Steps run one after the other and the last one is the verifier. It must pass the exact commit that lands.", theme))
            .into_any_element()
    }

    fn draw_campaign(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(campaign) = self.campaigns.value().and_then(|all| all.get(at)) else {
            return div().into_any_element();
        };
        let (id, status) = (campaign.id.clone(), campaign.status.as_str());
        let can_start = matches!(status, "pending" | "waiting");
        let agreed_now = self.has_agreed(campaign);
        let blocked = self.blocked();
        let press = |work: fn(&mut Self, String, &mut Window, &mut Context<Self>)| {
            let id = id.clone();
            move |view: &mut Self,
                  _: &gpui::ClickEvent,
                  window: &mut Window,
                  cx: &mut Context<Self>| { work(view, id.clone(), window, cx) }
        };
        let doing = |what: &str| self.is_doing(&format!("{what}:{id}"));
        let mut top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(TEXT_TITLE)
                    .child(campaign.title.clone()),
            )
            .child(chip(campaign.status.clone(), status_tone(status), theme))
            .child(div().flex_1());
        if can_start {
            let label = if doing("start") {
                "Starting\u{2026}"
            } else if status == "waiting" {
                "Continue"
            } else {
                "Start"
            };
            let why =
                blocked.or((!agreed_now).then_some("Read what it starts and tick the box first."));
            let press = cx.listener(press(Self::start_campaign));
            top = top.child(button_if(
                row_id("campaign-start", &id),
                label,
                Tone::Primary,
                why,
                theme,
                press,
            ));
        }
        if matches!(status, "running" | "pending" | "waiting" | "imported") {
            let label = if doing("cancel") {
                "Cancelling\u{2026}"
            } else {
                "Cancel"
            };
            let press = cx.listener(press(|view, id, window, cx| {
                view.cancel_campaign(id, None, window, cx)
            }));
            top = top.child(button_if(
                row_id("campaign-cancel", &id),
                label,
                Tone::Neutral,
                blocked,
                theme,
                press,
            ));
        }
        if status == "verified" {
            let label = if doing("land") {
                "Landing\u{2026}"
            } else {
                "Land"
            };
            let branch = campaign.target_branch.as_deref().unwrap_or("its branch");
            let why = format!("Runs the repository's checks, and with them the changed code, on the verified commit, then fast-forwards {branch} to it");
            let press = cx.listener(press(Self::land_campaign));
            let land = button_if(
                row_id("campaign-land", &id),
                label,
                Tone::Primary,
                blocked,
                theme,
                press,
            );
            top = top.child(land.when(blocked.is_none(), |this| this.tooltip(tip(why))));
        }
        let layout = dag_layers(&campaign.nodes);
        let integrity = if layout.has_cycle {
            Some("cycle detected".to_string())
        } else {
            (!layout.missing.is_empty())
                .then(|| format!("missing dependencies: {}", layout.missing.join(", ")))
        };
        let mut stages = Vec::new();
        for (stage, layer) in layout.layers.iter().enumerate() {
            let mut column = div().flex().flex_none().flex_col().gap(px(6.)).w(px(210.));
            column = column.child(caption(format!("Stage {}", stage + 1), theme));
            for &at in layer {
                column = column.child(self.draw_node(campaign, &campaign.nodes[at], theme, cx));
            }
            stages.push(column);
        }
        let consent = can_start.then(|| {
            let label = "Run this campaign's agents without asking before each step";
            let now = (id.clone(), agreed(campaign));
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    checkbox(
                        row_id("campaign-consent", &id),
                        label,
                        Some(agreed_now),
                        theme,
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.agreed_campaign = (!agreed_now).then(|| now.clone());
                        cx.notify();
                    })),
                )
                .child(caption(campaign_consent(campaign), theme).pl(px(22.)))
        });
        card(theme)
            .child(top)
            .children(consent)
            .children(
                campaign
                    .notes
                    .iter()
                    .map(|line| caption(line.clone(), theme)),
            )
            .children(integrity.map(|what| {
                let text = format!("DAG integrity warning: {what}");
                notice(row_id("campaign-integrity", &id), text, Tone::Warn, theme)
            }))
            .child(
                div()
                    .id(row_id("campaign-stages", &id))
                    .flex()
                    .gap(px(12.))
                    .overflow_x_scroll()
                    .children(stages),
            )
            .into_any_element()
    }

    fn draw_node(
        &self,
        campaign: &CampaignDagView,
        node: &CampaignNodeView,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = format!("{}-{}", campaign.id, node.id);
        let (id, step) = (campaign.id.clone(), node.id.clone());
        let mut about = format!("{} \u{b7} {}", node.role, node.launcher);
        if !node.depends_on.is_empty() {
            about.push_str(&format!(" \u{b7} after {}", node.depends_on.join(", ")));
        }
        let cancel = matches!(node.status.as_str(), "running" | "pending").then(|| {
            let doing = self.is_doing(&format!("cancel:{id}:{step}"));
            let label = if doing {
                "Cancelling\u{2026}"
            } else {
                "Cancel"
            };
            let (id, step) = (id.clone(), step.clone());
            button_if(
                row_id("campaign-cancel-step", &key),
                label,
                Tone::Neutral,
                self.blocked(),
                theme,
                cx.listener(move |view, _, window, cx| {
                    view.cancel_campaign(id.clone(), Some(step.clone()), window, cx);
                }),
            )
            .when(self.blocked().is_none(), |this| {
                this.tooltip(tip("Stops the campaign: the later steps need this one"))
            })
        });
        card(theme)
            .p(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(div().min_w_0().truncate().child(node.title.clone()))
                    .child(chip(node.status.clone(), status_tone(&node.status), theme)),
            )
            .child(caption(about, theme))
            .children(node.error.as_ref().map(|error| {
                notice(
                    row_id("campaign-step-error", &key),
                    error.clone(),
                    Tone::Danger,
                    theme,
                )
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .children(cancel)
                    .child(button_if(
                        row_id("campaign-export", &key),
                        "Export Replay Bundle",
                        Tone::Neutral,
                        self.blocked(),
                        theme,
                        cx.listener(move |view, _, window, cx| {
                            view.export_replay(id.clone(), step.clone(), window, cx);
                        }),
                    )),
            )
            .into_any_element()
    }

    fn draw_replay(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(out) = &self.replay else {
            return div().into_any_element();
        };
        let about = format!(
            "Replay bundle {} \u{b7} base {} \u{b7} {} secret(s) redacted",
            out.bundle_id,
            head(&out.base_sha, 8),
            out.redacted_secrets_count
        );
        let text = head(&out.bundle_json, 8000);
        let cut = text.len() < out.bundle_json.len();
        card(theme)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(about))
                    .child(
                        button("campaign-replay-copy", "Copy JSON", Tone::Neutral, theme).on_click(
                            cx.listener(|view, _, _, cx| {
                                if let Some(out) = &view.replay {
                                    copy(&out.bundle_json, cx);
                                    cx.emit(SurfaceEvent::toast(ToastKind::Info, "Copied."));
                                }
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .id("campaign-replay")
                    .debug_selector(|| "campaign-replay".into())
                    .max_h(px(150.))
                    .overflow_y_scroll()
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(code("").child(lines(&text))),
            )
            .when(cut, |this| {
                this.child(caption(
                    "The start of the bundle. Copy JSON takes all of it.",
                    theme,
                ))
            })
            .into_any_element()
    }

    fn draw_new_race(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let specs = self.lane_specs(cx);
        let n = self.lanes.len();
        let blank = |field: &Entity<TextField>| field.read(cx).text().trim().is_empty();
        let why = if blank(&self.race_title) || blank(&self.race_prompt) {
            Some("A race needs a title and a prompt.")
        } else {
            (!self.race_agreed).then_some("Read what it starts and tick the box first.")
        };
        let full = (n >= MAX_CANDIDATES).then_some("A race has at most 8 candidates.");
        let least = (n <= MIN_CANDIDATES).then_some("A race needs at least 2 candidates.");
        let mut lanes = Vec::new();
        for (at, lane) in self.lanes.iter().enumerate() {
            let key = lane.key;
            let choices = PROVIDERS.map(|provider| {
                let id = row_id(&format!("lane-provider-{key}"), provider);
                segment(id, provider, lane.provider == provider, theme).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.lanes[at].provider = provider;
                        view.race_agreed = false;
                        cx.notify();
                    },
                ))
            });
            let name = specs[at].label.trim();
            let name = if name.is_empty() {
                (at + 1).to_string()
            } else {
                name.to_string()
            };
            lanes.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().w(px(200.)).child(lane.label.clone()))
                    .child(segments("lane-provider", "Candidate provider", theme).children(choices))
                    .child(div().w(px(200.)).child(lane.model.clone()))
                    .child(button_if(
                        row_id("lane-remove", key),
                        format!("Remove candidate {name}"),
                        Tone::Neutral,
                        least,
                        theme,
                        cx.listener(move |view, _, _, cx| {
                            if view.lanes.len() > MIN_CANDIDATES {
                                view.lanes.retain(|lane| lane.key != key);
                                view.race_agreed = false;
                                cx.notify();
                            }
                        }),
                    )),
            );
        }
        card(theme)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.race_title.clone()))
                    .child(button_if(
                        "race-add-candidate",
                        "Add candidate",
                        Tone::Neutral,
                        full,
                        theme,
                        cx.listener(|view, _, _, cx| {
                            if view.lanes.len() < MAX_CANDIDATES {
                                let label = format!("Candidate {}", view.lanes.len() + 1);
                                view.add_lane(&label, "claude", "", cx);
                                view.race_agreed = false;
                                cx.notify();
                            }
                        }),
                    ))
                    .child(button_if(
                        "race-start",
                        format!("Start Best-of-{n}"),
                        Tone::Primary,
                        self.blocked().or(why),
                        theme,
                        cx.listener(|view, _, window, cx| view.start_race(window, cx)),
                    )),
            )
            .child(self.race_prompt.clone())
            .child(
                checkbox(
                    "race-consent",
                    "Run every candidate preapproved for this race",
                    Some(self.race_agreed),
                    theme,
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.race_agreed = !view.race_agreed;
                    cx.notify();
                })),
            )
            .child(caption(race_consent(&specs), theme).pl(px(22.)))
            .children(lanes)
            .into_any_element()
    }

    fn draw_race(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(race) = self.races.value().and_then(|all| all.get(at)) else {
            return div().into_any_element();
        };
        let matrix = self.matrices.get(&race.id);
        let rows = rows(race, matrix);
        let best = matrix.and_then(|m| m.recommended_winner_id.as_deref());
        let best_row = rows
            .iter()
            .find(|row| Some(row.candidate_id.as_str()) == best);
        let best_row = best_row.filter(|_| race.winner_id.is_none());
        let doing = |what: &str| self.is_doing(&format!("{what}:{}", race.id));
        let id = race.id.clone();
        let mut top = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(icon(Icon::Trophy, px(14.), theme.accent))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(TEXT_TITLE)
                    .child(race.title.clone()),
            )
            .child(chip(race.status.clone(), status_tone(&race.status), theme))
            .children(
                best_row.map(|row| chip(format!("Recommended: {}", row.label), Tone::Ok, theme)),
            )
            .child(div().flex_1())
            .child(caption(
                format!("{} candidates", race.candidates.len()),
                theme,
            ))
            .child(button_if(
                row_id("race-compare", &race.id),
                if doing("compare") {
                    "Comparing\u{2026}"
                } else {
                    "Compare Matrix"
                },
                Tone::Neutral,
                self.blocked(),
                theme,
                cx.listener(move |view, _, window, cx| view.compare(id.clone(), window, cx)),
            ));
        if can_cancel(race) {
            let label = match (race.status == "promoted", doing("end")) {
                (true, false) => "Remove remaining worktrees",
                (true, true) => "Removing\u{2026}",
                (false, false) => "Cancel Race",
                (false, true) => "Cancelling\u{2026}",
            };
            let whole = race.clone();
            top = top.child(button_if(
                row_id("race-cancel", &race.id),
                label,
                Tone::Danger,
                self.blocked(),
                theme,
                cx.listener(move |view, _, window, cx| {
                    view.ask_cancel_race(whole.clone(), window, cx);
                }),
            ));
        }
        let mut body = card(theme).child(top);
        for note in saved_lanes(race) {
            let states = note.states.into_iter().enumerate().map(|(at, state)| {
                let id = row_id("race-copy-restore", format!("{}-{at}", note.candidate));
                let command = state.command.clone();
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(caption(format!("{}:", state.label), theme))
                    .child(code(state.command).text_size(TEXT_META))
                    .child(
                        button(id, "Copy", Tone::Neutral, theme).on_click(cx.listener(
                            move |_, _, _, cx| {
                                copy(&command, cx);
                                cx.emit(SurfaceEvent::toast(ToastKind::Info, "Copied."));
                            },
                        )),
                    )
            });
            let states: Vec<_> = states.collect();
            body = body
                .child(notice(
                    row_id("race-saved", &note.candidate),
                    note.text,
                    Tone::Ok,
                    theme,
                ))
                .children(states);
        }
        if let Some(rule) = matrix
            .map(|m| &m.tie_break_rule)
            .filter(|rule| !rule.is_empty())
        {
            body = body.child(caption(format!("Ranking rule: {rule}"), theme));
        }
        let mut drawn = Vec::new();
        for row in &rows {
            drawn.push(self.draw_lane(race, row, best, theme, cx));
        }
        body.children(drawn).into_any_element()
    }

    fn draw_lane(
        &self,
        race: &BestOfNRaceView,
        row: &ComparisonRow,
        best: Option<&str>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lane = &row.candidate_id;
        let key = format!("{}-{lane}", race.id);
        let is_best = best == Some(lane);
        let closed = matches!(race.status.as_str(), "promoted" | "cancelled");
        let winner = race.winner_id.as_ref() == Some(lane);
        let (ci, ci_tone) = ci_chip(row);
        let model = row
            .model
            .as_ref()
            .map(|m| format!("/{m}"))
            .unwrap_or_default();
        let rank_tone = if row.rank == 1 && is_best {
            Tone::Ok
        } else {
            Tone::Neutral
        };
        let mut first = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(chip(format!("#{}", row.rank), rank_tone, theme))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(row.label.clone()),
            )
            .when(is_best && race.winner_id.is_none(), |this| {
                this.child(chip("Top pick", Tone::Primary, theme))
            })
            .child(chip(ci, ci_tone, theme))
            .child(caption(row.ci_summary.clone(), theme));
        if let Some(text) = uncommitted_label(row.dirty_files, row.dirty_unknown) {
            first = first.child(chip(text, Tone::Warn, theme));
        }
        let facts = format!(
            "{}f \u{b7} +{} -{} \u{b7} {} \u{b7} ${:.3}",
            row.files_changed,
            row.insertions,
            row.deletions,
            duration_ms(row.duration_ms),
            row.cost_usd
        );
        let score = div()
            .id(row_id("race-score", &key))
            .child(caption(format!("score {:.2}", row.score), theme))
            .tooltip(tip(row.rationale.clone()));
        let mut actions = div().flex().flex_wrap().items_center().gap(px(6.));
        if !closed {
            let seen = |i: &Inspected| i.race == race.id && i.row.candidate_id == *lane;
            let label = if self.inspected.as_ref().is_some_and(seen) {
                "Hide Diff"
            } else {
                "Inspect Diff"
            };
            let (one, two) = (race.clone(), row.clone());
            let verifying = self.is_doing(&format!("verify:{}:{lane}", race.id));
            let (race_id, lane_id) = (race.id.clone(), lane.clone());
            actions = actions
                .child(button_if(
                    row_id("race-inspect", &key),
                    label,
                    Tone::Neutral,
                    self.blocked(),
                    theme,
                    cx.listener(move |view, _, window, cx| {
                        view.inspect(&one, two.clone(), window, cx)
                    }),
                ))
                .child(button_if(
                    row_id("race-verify", &key),
                    if verifying {
                        "Verifying\u{2026}"
                    } else {
                        "Verify CI"
                    },
                    Tone::Neutral,
                    self.blocked(),
                    theme,
                    cx.listener(move |view, _, window, cx| {
                        view.verify(race_id.clone(), lane_id.clone(), window, cx);
                    }),
                ));
        }
        if winner {
            actions = actions.child(chip("Winner", Tone::Ok, theme));
        } else if !closed {
            let state = promotion(row);
            for (id, label, tone, skip) in [
                ("race-override", "Override CI", Tone::Neutral, true),
                ("race-promote", "Promote Winner", Tone::Primary, false),
            ] {
                if skip && !state.can_override_ci {
                    continue;
                }
                let refused = state.reason.as_deref().filter(|_| !skip);
                let (one, two) = (race.clone(), row.clone());
                let press =
                    cx.listener(move |view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                        view.ask_promote(&one, two.clone(), skip, window, cx);
                    });
                let blocked = self.blocked().or(refused);
                actions = actions.child(
                    button_if(row_id(id, &key), label, tone, blocked, theme, press).when(
                        skip && blocked.is_none(),
                        |this| {
                            this.tooltip(tip("Promote without passing CI (requires confirmation)"))
                        },
                    ),
                );
            }
        }
        let withheld = row.edits_withheld.as_ref().map(|why| {
            caption(
                format!("Not given permission to edit without asking, because {why}."),
                theme,
            )
        });
        div()
            .id(row_id("race-lane", &key))
            .debug_selector({
                let id = row_id("race-lane", &key);
                move || id.to_string()
            })
            .flex()
            .flex_col()
            .gap(px(4.))
            .pt(px(8.))
            .border_t_1()
            .border_color(theme.border)
            .child(first)
            .child(caption(
                format!("{} \u{b7} {}{model}", row.branch, row.provider),
                theme,
            ))
            .children(withheld)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(code(facts).text_size(TEXT_META))
                    .child(score)
                    .child(div().flex_1())
                    .child(actions),
            )
            .into_any_element()
    }

    fn draw_files(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(seen) = &self.inspected else {
            return div().into_any_element();
        };
        let top = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(icon(Icon::FileDiff, px(13.), theme.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(format!("Patch diff: {}", seen.row.label)),
            )
            .child(
                code(format!("{}..{}", head(&seen.base, 8), seen.row.branch)).text_size(TEXT_META),
            )
            .child(
                icon_button("race-inspect-close", Icon::X, "Close diff drawer", theme).on_click(
                    cx.listener(|view, _, _, cx| {
                        view.inspect_turn.next();
                        view.inspected = None;
                        cx.notify();
                    }),
                ),
            );
        let files = seen.files.value().map_or(&[][..], |f| &f.files);
        let pick = |id: gpui::SharedString,
                    label: String,
                    file: Option<String>,
                    cx: &mut Context<Self>| {
            list_row(id, label.clone(), seen.file == file, theme)
                .child(label)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.read_diff(file.clone(), false, window, cx);
                }))
        };
        let mut listed = vec![pick(
            "race-file-all".into(),
            format!("All files ({})", files.len()),
            None,
            cx,
        )];
        for (at, file) in files.iter().enumerate() {
            let label = format!("{}  {}", file.status_code, file.path);
            listed.push(pick(
                row_id("race-file", at),
                label,
                Some(file.path.clone()),
                cx,
            ));
        }
        let note = if let Some(error) = seen.files.error() {
            Some(format!("Couldn't read the changed files. {error}"))
        } else if seen.files.is_loading() {
            Some("Loading changed files and unified diff\u{2026}".into())
        } else if files.is_empty() {
            Some("No committed file changes yet.".into())
        } else {
            let cut = seen.files.value().filter(|f| f.truncated);
            cut.map(|f| {
                f.truncation_reason
                    .clone()
                    .unwrap_or_else(|| "The list of files is cut.".into())
            })
        };
        card(theme)
            .child(top)
            .child(
                div()
                    .id("race-files")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .children(listed),
            )
            .children(note.map(|text| caption(text, theme)))
            .into_any_element()
    }

    fn draw_promoting(
        &self,
        ask: &Promoting,
        window: &Window,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.doing.is_some();
        let (one, many) = ("worktree and branch", "worktrees and branches");
        let lost = if ask.losing == 1 { one } else { many };
        let retire = format!(
            "Promotion merges this branch and permanently retires {} losing {lost}.",
            ask.losing
        );
        let files = ask.row.dirty_files;
        let dirty = (files > 0 || ask.row.dirty_unknown).then(|| {
            let has = if files == 0 {
                "Waylode couldn't check this candidate's worktree for uncommitted files.".into()
            } else {
                let least = if ask.row.dirty_unknown { "at least " } else { "" };
                format!("This candidate has {least}{} in its worktree.", count(files, "uncommitted file"))
            };
            format!("{has} Uncommitted and untracked files that aren't ignored will be committed to the branch and merged too.")
        });
        let why = busy.then_some("The promotion is running.");
        let unread = (ask.override_ci && !ask.agreed).then_some("Tick the box first.");
        let fact = |name: &str, value: String| {
            waylode_gpui_views::kit::widgets::fact(name.to_string(), value, theme)
        };
        let content = dialog::frame("promote", "Confirm winner promotion", px(460.), theme)
            .track_focus(&ask.focus)
            .on_action(cx.listener(|view, _: &dialog::Cancel, window, cx| view.close_promote(window, cx)))
            .child(heading("Confirm winner promotion", 2, theme))
            .child(fact("Winner", ask.row.label.clone()))
            .child(fact("Source branch", ask.row.branch.clone()))
            .child(fact("Race started at", head(&ask.base, 8)))
            .child(notice("promote-retires", retire, Tone::Warn, theme))
            .children(dirty.map(|text| notice("promote-dirty", text, Tone::Warn, theme)))
            .when(ask.override_ci, |this| {
                this.child(notice("promote-no-ci", "CI verification has not passed for this candidate. Promoting without passing CI skips the verification gate.", Tone::Danger, theme))
                    .child(
                        checkbox("promote-override", "Promote without passing CI verification", Some(ask.agreed), theme)
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(ask) = &mut view.promoting {
                                    ask.agreed = !ask.agreed;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(caption("I understand CI checks have not passed and want to merge this candidate anyway.", theme).pl(px(22.)))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(button_if(
                        "promote-cancel",
                        "Cancel",
                        Tone::Neutral,
                        why,
                        theme,
                        cx.listener(|view, _, window, cx| view.close_promote(window, cx)),
                    ))
                    .child(button_if(
                        "promote-confirm",
                        if busy { "Promoting\u{2026}" } else { "Confirm Promotion" },
                        if ask.override_ci { Tone::Danger } else { Tone::Primary },
                        why.or(unread),
                        theme,
                        cx.listener(|view, _, window, cx| view.promote(window, cx)),
                    )),
            );
        let view = cx.entity();
        dialog::float(content, window, move |window, cx| {
            view.update(cx, |view, cx| view.close_promote(window, cx));
        })
        .into_any_element()
    }
}

fn lay_out_patch(seen: &Inspected, out: &mut Vec<Block>) {
    if let Some(error) = seen.diff.error() {
        return out.push(Block::PatchNote(
            format!("Couldn't read the patch. {error}"),
            Tone::Danger,
        ));
    }
    let Some(diff) = seen.diff.value() else {
        return out.push(Block::PatchNote(
            "Loading patch\u{2026}".into(),
            Tone::Neutral,
        ));
    };
    if diff.truncated {
        let why = diff.truncation_reason.as_ref();
        let why = why.map_or(".".into(), |why| format!(": {why}"));
        out.push(Block::PatchNote(format!("Diff truncated{why}"), Tone::Warn));
    }
    if diff.text.is_empty() {
        let text = "No patch hunks between base commit and candidate branch.";
        return out.push(Block::PatchNote(text.into(), Tone::Neutral));
    }
    out.extend(
        (0..diff.text.lines().count())
            .step_by(PATCH_BLOCK)
            .map(Block::Patch),
    );
}

impl Render for CampaignsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        self.blocks = self.lay_out();
        let count = self.blocks.len();
        let number = |n: Option<usize>| n.map_or("\u{2026}".into(), |n| n.to_string());
        let campaigns = number(self.campaigns.value().map(Vec::len));
        let races = number(self.races.value().map(Vec::len));
        let reading = self.races.is_loading().then_some("Being read.");
        let promoting = self.promoting.as_ref();
        let promoting = promoting.map(|ask| self.draw_promoting(ask, window, &theme, cx));
        surface("campaigns", "Campaign DAGs and Best-of-N Races", &theme)
            .track_focus(&self.focus)
            .child(
                toolbar(&theme)
                    .child(icon(Icon::Workflow, px(16.), theme.accent))
                    .child(heading("Campaign DAGs & Best-of-N Worktree Races", 2, &theme).flex_1())
                    .child(
                        segments("campaigns-tabs", "Orchestration mode", &theme)
                            .child(
                                segment(
                                    "campaigns-tab-campaigns",
                                    format!("Campaign DAGs ({campaigns})"),
                                    self.tab == Tab::Campaigns,
                                    &theme,
                                )
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.show_tab(Tab::Campaigns, cx)),
                                ),
                            )
                            .child(
                                segment(
                                    "campaigns-tab-races",
                                    format!("Best-of-N Matrix ({races})"),
                                    self.tab == Tab::Races,
                                    &theme,
                                )
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.show_tab(Tab::Races, cx)),
                                ),
                            ),
                    )
                    .child(button_if(
                        "campaigns-refresh",
                        "Refresh",
                        Tone::Neutral,
                        reading,
                        &theme,
                        cx.listener(|view, _, window, cx| view.reload(window, cx)),
                    )),
            )
            .child(div().h(px(8.)).flex_none())
            .child(self.page.draw(count, cx, Self::draw_block))
            .children(promoting)
            .children(self.asking.dialog())
    }
}

#[cfg(test)]
impl CampaignsView {
    pub(super) fn show_block(&self, at: usize, cx: &mut Context<Self>) {
        self.page.show(at);
        cx.notify();
    }
}
