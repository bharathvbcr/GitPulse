use super::{
    announce, claude_hook, query, receipts, terminal_command, terminal_launch, WorkbenchError,
    WorkbenchState,
};
use crate::terminal::{
    self, SessionObserver, TerminalExitPayload, TerminalSessions, TerminalSpawned,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::AppHandle;

static OWNER_SEQUENCE: AtomicU64 = AtomicU64::new(1);
/// How long a second launch of one attempt waits for the first to register
/// its session. Covers a fork and two store writes with room to spare.
const LAUNCH_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Launch {
    id: String,
    expected_revision: u64,
    rows: u16,
    cols: u16,
}

pub(super) fn parse(input: &str) -> Result<Launch, WorkbenchError> {
    if input.len() > 4096 || !input.trim_start().starts_with('{') {
        return Err(WorkbenchError::new(
            "invalid_input",
            "A terminal launch must be a JSON object of at most 4 KiB.",
        ));
    }
    let launch: Launch = serde_json::from_str(input)
        .map_err(|e| WorkbenchError::new("invalid_input", e.to_string()))?;
    if !super::is_record_id(&launch.id)
        || launch.expected_revision != terminal_launch::PREPARED_REVISION
        || launch.rows == 0
        || launch.rows > 1000
        || launch.cols == 0
        || launch.cols > 1000
    {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Launch requires a prepared attempt and bounded terminal dimensions.",
        ));
    }
    Ok(launch)
}

#[derive(Deserialize)]
struct Source {
    id: String,
    #[serde(default)]
    task_id: String,
    revision: u64,
    state: String,
    cwd: String,
    provider: String,
    permission_mode: String,
    bypass_acknowledged: bool,
    #[serde(default)]
    runner_id: Option<String>,
    brief: Brief,
}
#[derive(Deserialize)]
struct Brief {
    markdown: String,
}

const PREVIOUS_ATTEMPTS_HEADING: &str = "## Previous attempts";
const MAX_PREVIOUS_ATTEMPTS: usize = 5;
const MAX_PREVIOUS_ATTEMPTS_BYTES: usize = 4096;
const MAX_BRIEF_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const MAX_ATTEMPT_FIELD_CHARS: usize = 240;
const MAX_CRITERIA_PER_ATTEMPT: usize = 6;
const MAX_FINDINGS_PER_CRITERION: usize = 3;

fn sanitize_attempt_text(raw: &str, max_chars: usize) -> String {
    let redacted = crate::ledger::redact::text(raw);
    let mut out = String::new();
    let mut pending_space = false;
    let mut truncated = false;
    for ch in redacted.chars() {
        if ch.is_control() || ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if out.chars().count() >= max_chars {
            truncated = true;
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    if truncated && max_chars > 1 {
        let trimmed: String = out.chars().take(max_chars - 1).collect();
        format!("{trimmed}…")
    } else {
        out
    }
}

fn prior_attempt_outcome(record: &super::verification_gate::Record) -> Option<&'static str> {
    match record.outcome.as_str() {
        "failed" => Some("failed"),
        "held" => Some("held"),
        "degraded" => Some("degraded"),
        "" if record.state == "held" => Some("held"),
        _ => None,
    }
}

fn format_attempt_entry(record: &super::verification_gate::Record, outcome: &str) -> String {
    let head = sanitize_attempt_text(record.head.trim(), 64);
    let head_display = if head.is_empty() {
        "unknown"
    } else {
        head.as_str()
    };
    let mut entry = format!("- Attempt (head: {head_display}, outcome: {outcome})\n");
    let mut details = 0usize;
    for criterion in record
        .criteria
        .iter()
        .filter(|c| c.status != "met")
        .take(MAX_CRITERIA_PER_ATTEMPT)
    {
        let status = sanitize_attempt_text(&criterion.status, 32);
        let status = if status.is_empty() {
            "unmet"
        } else {
            status.as_str()
        };
        let text = sanitize_attempt_text(&criterion.text, MAX_ATTEMPT_FIELD_CHARS);
        entry.push_str(&format!(
            "  - criterion {} ({status}): {text}",
            criterion.index
        ));
        let findings: Vec<String> = criterion
            .findings
            .iter()
            .map(|f| sanitize_attempt_text(f, MAX_ATTEMPT_FIELD_CHARS))
            .filter(|f| !f.is_empty())
            .take(MAX_FINDINGS_PER_CRITERION)
            .collect();
        if !findings.is_empty() {
            entry.push_str(&format!("; findings: {}", findings.join("; ")));
        }
        entry.push('\n');
        details += 1;
    }
    for item in record.degraded.iter().take(MAX_CRITERIA_PER_ATTEMPT) {
        let text = sanitize_attempt_text(item, MAX_ATTEMPT_FIELD_CHARS);
        if !text.is_empty() {
            entry.push_str(&format!("  - degraded: {text}\n"));
            details += 1;
        }
    }
    let summary = sanitize_attempt_text(&record.critic_summary, MAX_ATTEMPT_FIELD_CHARS);
    if !summary.is_empty() {
        entry.push_str(&format!("  - summary: {summary}\n"));
        details += 1;
    }
    if details == 0 {
        entry.push_str("  - summary: No unmet criteria details recorded.\n");
    }
    entry
}

/// Appends a bounded, redacted `"## Previous attempts"` section when prior
/// `failed` / `held` / `degraded` verification verdicts exist in `dc_store`
/// evidence for `task_id`. First-attempt briefs with no matching verdicts are
/// returned untouched.
pub(crate) fn augment_brief_with_previous_attempts(
    store: &dc_store::Store,
    task_id: &str,
    markdown: &str,
) -> String {
    if task_id.trim().is_empty() {
        return markdown.to_owned();
    }
    let Ok((rows, _)) = store.evidence_list(Some(task_id)) else {
        return markdown.to_owned();
    };
    let mut matching: Vec<(super::verification_gate::Record, &'static str)> = Vec::new();
    for row in rows {
        if row.kind != super::verification_gate::EVIDENCE_TYPE {
            continue;
        }
        let Ok(record) = serde_json::from_str::<super::verification_gate::Record>(&row.data_json)
        else {
            continue;
        };
        if !record.item_id.is_empty() && record.item_id != task_id {
            continue;
        }
        if let Some(outcome) = prior_attempt_outcome(&record) {
            matching.push((record, outcome));
        }
    }
    if matching.is_empty() {
        return markdown.to_owned();
    }

    let separator = if markdown.ends_with("\n\n") {
        ""
    } else if markdown.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let remaining_total = MAX_BRIEF_TOTAL_BYTES.saturating_sub(markdown.len() + separator.len());
    let section_budget = MAX_PREVIOUS_ATTEMPTS_BYTES.min(remaining_total);
    let header = format!("{PREVIOUS_ATTEMPTS_HEADING}\n");
    if section_budget <= header.len() + 16 {
        return markdown.to_owned();
    }

    let mut section = header;
    let total = matching.len();
    let mut shown = 0usize;
    for (record, outcome) in matching.iter().take(MAX_PREVIOUS_ATTEMPTS) {
        let entry = format_attempt_entry(record, outcome);
        if section.len() + entry.len() > section_budget {
            if shown == 0 {
                let mut end = section_budget.saturating_sub(2);
                while end > section.len() && !entry.is_char_boundary(end - section.len()) {
                    end -= 1;
                }
                let take = end.saturating_sub(section.len());
                if take == 0 {
                    return markdown.to_owned();
                }
                section.push_str(&entry[..take]);
                section.push_str("…\n");
                shown += 1;
            }
            break;
        }
        section.push_str(&entry);
        shown += 1;
    }
    if total > shown {
        let omitted = format!(
            "- … ({} older failed/held/degraded attempts omitted)\n",
            total - shown
        );
        if section.len() + omitted.len() <= section_budget {
            section.push_str(&omitted);
        }
    }

    format!("{markdown}{separator}{section}")
}

fn prepare_brief_markdown(state: &WorkbenchState, task_id: &str, markdown: &str) -> String {
    if task_id.trim().is_empty() {
        return markdown.to_owned();
    }
    match state.with_store(|store| {
        Ok(augment_brief_with_previous_attempts(
            store, task_id, markdown,
        ))
    }) {
        Ok(augmented) => augmented,
        Err(error) => {
            log::warn!(
                target: "workbench",
                "could not read prior attempt evidence for task {task_id}: {}: {}",
                error.code,
                error.message
            );
            markdown.to_owned()
        }
    }
}

pub(super) fn spawn<R: tauri::Runtime>(
    app: &AppHandle<R>,
    terminals: &TerminalSessions,
    state: &WorkbenchState,
    launch: Launch,
    output: terminal::OutputSink,
) -> Result<TerminalSpawned, WorkbenchError> {
    // One launch of this attempt at a time, and a second one waits for the
    // first rather than failing. The claim below is single-use and the
    // session is registered only after the fork, so a second caller in that
    // window read "already claimed" with nothing to attach to — a reloaded
    // page or a second window asking for the same terminal got an error
    // instead of the terminal.
    //
    // Each stage is logged with its time. A launch whose run was prepared and
    // never claimed left nothing in the log to say whether it waited here, in
    // the CLI check, or in the spawn, so a stall could not be placed.
    let began = std::time::Instant::now();
    let _launch = state
        .0
        .terminal_launches
        .enter_within(&launch.id, LAUNCH_WAIT)
        .inspect_err(|e| log::warn!(target: "workbench", "launch {}: not entered after {}ms: {}", launch.id, began.elapsed().as_millis(), e.code))?;
    log::info!(target: "workbench", "launch {}: entered after {}ms", launch.id, began.elapsed().as_millis());
    let response =
        state.with_store(|store| query(store, "runs.get", &json!({"id":launch.id}).to_string()))?;
    let source: Source = serde_json::from_value(response["item"].clone())
        .map_err(|e| WorkbenchError::new("protocol_error", e.to_string()))?;
    if let Some(session) = terminal::attach_tracked_session(
        terminals,
        &source.id,
        launch.rows,
        launch.cols,
        output.clone(),
    ) {
        return Ok(session);
    }
    if source.state != "prepared" || source.revision != launch.expected_revision {
        return Err(WorkbenchError::new("launch_consumed", "This attempt was already claimed or ended. Inspect its run state; starting again requires a new attempt."));
    }
    if let Some(runner_id) = source.runner_id.clone() {
        let id = source.id.clone();
        let outcome = start_remote(app, terminals, state, launch, source, runner_id, output);
        match &outcome {
            Ok(_) => {
                log::info!(target: "workbench", "remote launch {id}: started after {}ms", began.elapsed().as_millis())
            }
            Err(e) => {
                log::warn!(target: "workbench", "remote launch {id}: failed after {}ms: {}", began.elapsed().as_millis(), e.code)
            }
        }
        return outcome;
    }
    let program = terminal_command::program(&source.provider)?;
    // Read once, so the flags the build is checked for are the flags it gets.
    let defaults = crate::tool_config::agent_defaults();
    let sources = defaults.claude_setting_sources_arg();
    // The model the attempt recorded when it was prepared — the saved default
    // with that launch's override — not the default as it is now. An attempt
    // stored before runs recorded one has no `model_choice` key and takes the
    // default, as it always did.
    let recorded = match response["item"].get("model_choice") {
        Some(record) => terminal_command::model_choice_from_record(record)
            .map_err(|message| WorkbenchError::new("protocol_error", message))?,
        None => defaults.model_for(&source.provider).cloned(),
    };
    // Decided once, here, so the build is checked for the flags it is given.
    let hook = claude_hook::for_launch(&source.provider);
    let options = terminal_command::LaunchOptions {
        notify: crate::tool_config::session_alerts().configure_agents,
        setting_sources: sources.as_deref(),
        model: recorded.as_ref(),
        hook: hook.binary(),
    };
    terminal_command::check(
        &program,
        &source.cwd,
        &source.provider,
        &source.permission_mode,
        &options,
    )
    .inspect_err(|e| log::warn!(target: "workbench", "launch {}: refused by the CLI check after {}ms: {}", source.id, began.elapsed().as_millis(), e.code))?;
    log::info!(target: "workbench", "launch {}: checked after {}ms", source.id, began.elapsed().as_millis());
    let id = source.id.clone();
    let outcome = start(
        app, terminals, state, launch, source, program, options, output,
    );
    match &outcome {
        Ok(_) => {
            log::info!(target: "workbench", "launch {id}: started after {}ms", began.elapsed().as_millis())
        }
        Err(e) => {
            log::warn!(target: "workbench", "launch {id}: failed after {}ms: {}", began.elapsed().as_millis(), e.code)
        }
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn start<R: tauri::Runtime>(
    app: &AppHandle<R>,
    terminals: &TerminalSessions,
    state: &WorkbenchState,
    launch: Launch,
    source: Source,
    program: String,
    options: terminal_command::LaunchOptions<'_>,
    output: terminal::OutputSink,
) -> Result<TerminalSpawned, WorkbenchError> {
    let brief_markdown = prepare_brief_markdown(state, &source.task_id, &source.brief.markdown);
    let brief = terminal_command::BriefFile::create(&brief_markdown)?;
    let args = terminal_command::arguments(
        &source.provider,
        &source.permission_mode,
        source.bypass_acknowledged,
        &source.cwd,
        &brief.path,
        &terminal_command::Extras {
            run_id: Some(&source.id),
            brief_dir: Some(&brief.dir),
            launch: options,
        },
    )?;
    let isolation_policy = crate::isolation::effective::effective_isolation_policy()
        .map_err(|message| WorkbenchError::new("isolation_error", message))?;
    let (args, isolation) = terminal_command::apply_isolation_posture(
        Some(&source.provider),
        Some(&source.permission_mode),
        std::path::Path::new(&source.cwd),
        &isolation_policy,
        Some(args),
    )
    .map_err(|message| WorkbenchError::new("isolation_error", message))?;
    let args = args.unwrap_or_default();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| WorkbenchError::new("clock_error", e.to_string()))?
        .as_nanos();
    let owner = format!(
        "native-{}-{stamp}-{}",
        std::process::id(),
        OWNER_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let observer = Arc::new(RunObserver {
        app: app.clone(),
        host: state.clone(),
        observed: Mutex::new(receipts::Observed {
            run_id: source.id.clone(),
            owner: owner.clone(),
            session: String::new(),
            start: None,
            exit: None,
            spawn_failure: None,
        }),
        run_id: source.id,
        owner,
        _brief: Some(brief),
    });
    // The attempt's provider is the launcher it was prepared for (checked by
    // `terminal_command::check` above); the program is only where it lives.
    let launcher = terminal::session_identity::Launcher::from_name(&source.provider)
        .ok_or_else(|| WorkbenchError::new("launch_error", "That provider is not a launcher."))?;
    terminal::spawn_tracked_session_isolated(
        app,
        terminals,
        &source.cwd,
        launch.rows,
        launch.cols,
        launcher,
        program,
        args,
        output,
        observer,
        isolation,
    )
    .map_err(|e| WorkbenchError::new("launch_error", e.into_message()))
}

/// Bridges a workbench attempt into `RunnerService::start`, claiming the
/// attempt under `runner-{runner_id}-{session_id}` before any SSH connection
/// and cancelling or failing it if the remote start does not reach a live tab.
pub(crate) struct WorkbenchAttemptLink<R: tauri::Runtime> {
    app: AppHandle<R>,
    host: WorkbenchState,
    run_id: String,
    runner_id: String,
    claimed: Mutex<Option<(String, String)>>,
}

impl<R: tauri::Runtime> WorkbenchAttemptLink<R> {
    pub(crate) fn new(
        app: AppHandle<R>,
        host: WorkbenchState,
        run_id: String,
        runner_id: String,
    ) -> Self {
        Self {
            app,
            host,
            run_id,
            runner_id,
            claimed: Mutex::new(None),
        }
    }
}

impl<R: tauri::Runtime> crate::runner::service::AttemptLink for WorkbenchAttemptLink<R> {
    fn run_id(&self) -> &str {
        &self.run_id
    }

    fn claim(&self, session_id: &str) -> Result<(), crate::runner::error::RunnerRefusal> {
        let owner_id = format!("runner-{}-{session_id}", self.runner_id);
        let payload = json!({
            "id": self.run_id,
            "request_id": format!("{owner_id}-claim"),
            "expected_revision": terminal_launch::PREPARED_REVISION,
            "owner_id": owner_id,
            "session_id": session_id,
        });
        let result = terminal_launch::claim(&self.host, &payload.to_string()).map_err(|error| {
            crate::runner::error::RunnerRefusal::new(
                crate::runner::error::Code::RemoteFailed,
                message(error),
            )
        })?;
        announce(&self.app, &result);
        if let Ok(mut slot) = self.claimed.lock() {
            *slot = Some((owner_id, session_id.to_owned()));
        }
        Ok(())
    }

    fn abandon(&self, reason: &str) {
        let claimed = self.claimed.lock().ok().and_then(|slot| slot.clone());
        match claimed {
            None => {
                let payload = json!({
                    "id": self.run_id,
                    "request_id": format!("runner-abandon-{}", self.run_id),
                    "expected_revision": terminal_launch::PREPARED_REVISION,
                });
                match terminal_launch::cancel(&self.host, &payload.to_string()) {
                    Ok(result) => announce(&self.app, &result),
                    Err(error) => {
                        log::warn!(
                            target: "workbench",
                            "could not cancel abandoned remote attempt {}: {}",
                            self.run_id,
                            message(error)
                        );
                    }
                }
            }
            Some((owner, session)) => {
                let observed = receipts::Observed {
                    run_id: self.run_id.clone(),
                    owner,
                    session,
                    start: None,
                    exit: None,
                    spawn_failure: Some(reason.to_owned()),
                };
                let store = |method: &str, input: &Value| {
                    self.host
                        .with_run_receipt(|store| query(store, method, &input.to_string()))
                };
                match receipts::apply(&store, &observed) {
                    Ok(written) => {
                        for result in &written {
                            announce(&self.app, result);
                        }
                        receipts::retire(&self.host, &self.run_id);
                    }
                    Err(error) => {
                        log::error!(
                            target: "workbench",
                            "could not record failed remote attempt {}: {}",
                            self.run_id,
                            message(error)
                        );
                    }
                }
            }
        }
    }
}

fn bound_remote_prompt(markdown: &str) -> String {
    let max = crate::runner::service::MAX_PROMPT_BYTES;
    let sanitized = markdown.replace('\0', "");
    if sanitized.len() <= max {
        return sanitized;
    }
    let mut end = max;
    while end > 0 && !sanitized.is_char_boundary(end) {
        end -= 1;
    }
    sanitized[..end].to_owned()
}

fn start_remote<R: tauri::Runtime>(
    app: &AppHandle<R>,
    terminals: &TerminalSessions,
    state: &WorkbenchState,
    launch: Launch,
    source: Source,
    runner_id: String,
    output: terminal::OutputSink,
) -> Result<TerminalSpawned, WorkbenchError> {
    let brief_markdown = prepare_brief_markdown(state, &source.task_id, &source.brief.markdown);
    let prompt = bound_remote_prompt(&brief_markdown);
    let spawner = crate::commands::runners::TauriSpawner::new(
        app.clone(),
        terminals.clone(),
        launch.rows,
        launch.cols,
        output,
        false,
        false,
    );
    let link = WorkbenchAttemptLink::new(app.clone(), state.clone(), source.id, runner_id.clone());
    let started = crate::runner::service::RunnerService::global()
        .start(
            crate::runner::service::StartRequest {
                repo_path: &source.cwd,
                runner_id: &runner_id,
                launcher: &source.provider,
                permission_mode: Some(&source.permission_mode),
                acknowledged: source.bypass_acknowledged,
                prompt: (!prompt.trim().is_empty()).then_some(prompt.as_str()),
                attempt: Some(&link),
                signin_account: None,
            },
            &spawner,
        )
        .map_err(|error| {
            let code = error
                .code()
                .map(crate::runner::error::Code::as_str)
                .unwrap_or("launch_error");
            WorkbenchError::new(code, error.message())
        })?;
    Ok(started.terminal)
}

struct RunObserver<R: tauri::Runtime> {
    app: AppHandle<R>,
    host: WorkbenchState,
    run_id: String,
    owner: String,
    /// Everything seen so far. The decision about what to store is
    /// `receipts::apply`, shared with the replay of a receipt that storage
    /// refused.
    observed: Mutex<receipts::Observed>,
    /// The launch's brief, removed when the observer is. `None` for a run
    /// adopted from an earlier app, whose brief went with that app.
    _brief: Option<terminal_command::BriefFile>,
}

/// The observer for a task run whose terminal outlived the app that launched
/// it: a terminal host kept it running, or recorded its exit while no app was
/// there. What that app's observer had seen is read back from the run itself
/// — its owner, its session and its process identity — so the exit goes
/// through the same `receipts::apply` decision, under the same owner and
/// the same request ids, as it would have.
///
/// `None` for a run the store cannot read or that has no owner: nothing can
/// be recorded for it, and reconciliation decides it instead.
#[cfg(unix)]
pub(crate) fn adopted_observer<R: tauri::Runtime>(
    app: &AppHandle<R>,
    host: &WorkbenchState,
    run_id: &str,
) -> Option<Arc<dyn SessionObserver>> {
    let response = host
        .with_store(|store| query(store, "runs.get", &json!({"id": run_id}).to_string()))
        .inspect_err(|e| log::warn!(target: "workbench", "run {run_id}: its terminal outlived its app, but the run could not be read: {}: {}", e.code, e.message))
        .ok()?;
    let item = &response["item"];
    let owner = item["owner_id"]
        .as_str()
        .filter(|o| !o.is_empty())?
        .to_owned();
    let session = item["session_id"].as_str().unwrap_or_default().to_owned();
    let start = match (item["process_id"].as_u64(), item["process_start"].as_str()) {
        (Some(pid), Some(birth)) => u32::try_from(pid).ok().map(|pid| (pid, birth.to_owned())),
        _ => None,
    };
    Some(Arc::new(RunObserver {
        app: app.clone(),
        host: host.clone(),
        observed: Mutex::new(receipts::Observed {
            run_id: run_id.to_owned(),
            owner: owner.clone(),
            session,
            start,
            exit: None,
            spawn_failure: None,
        }),
        run_id: run_id.to_owned(),
        owner,
        _brief: None,
    }))
}

impl<R: tauri::Runtime> RunObserver<R> {
    /// Adds what was just seen, then brings the store up to date. A refusal
    /// is journaled before it is returned, so the observation outlives this
    /// process; the store taking it retires any earlier journal entry.
    fn observe(&self, update: impl FnOnce(&mut receipts::Observed)) -> Result<(), WorkbenchError> {
        let observed = {
            let mut observed = self.observed.lock().map_err(|_| {
                WorkbenchError::new("process_error", "Process identity lock failed.")
            })?;
            update(&mut observed);
            observed.clone()
        };
        let store = |method: &str, input: &Value| {
            self.host
                .with_run_receipt(|store| query(store, method, &input.to_string()))
        };
        match receipts::apply(&store, &observed) {
            Ok(written) => {
                for result in &written {
                    announce(&self.app, result);
                }
                receipts::retire(&self.host, &self.run_id);
                Ok(())
            }
            Err(error) => {
                let why = format!("{}: {}", error.code, error.message);
                match receipts::journal(&self.host, &observed) {
                    Ok(()) => {
                        log::warn!(target: "workbench", "run {} receipt was not stored ({why}); kept on disk for the next reconciliation", self.run_id)
                    }
                    Err(journal) => {
                        log::error!(target: "workbench", "run {} receipt was not stored ({why}) and could not be kept on disk: {journal}", self.run_id)
                    }
                }
                Err(error)
            }
        }
    }
}

impl<R: tauri::Runtime> SessionObserver for RunObserver<R> {
    fn run_id(&self) -> &str {
        &self.run_id
    }
    fn before_spawn(&self, session: &str) -> Result<(), String> {
        let result = terminal_launch::claim(&self.host, &json!({"id":self.run_id,"request_id":format!("{}-claim",self.owner),"expected_revision":terminal_launch::PREPARED_REVISION,"owner_id":self.owner,"session_id":session}).to_string()).map_err(message)?;
        announce(&self.app, &result);
        Ok(())
    }
    fn started(&self, session: &str, process: Result<(u32, String), String>) -> Result<(), String> {
        let (pid, birth) = process?;
        self.observe(|observed| {
            observed.session = session.to_owned();
            observed.start = Some((pid, birth));
        })
        .map_err(message)
    }
    fn spawn_failed(&self, session: &str, reason: &str) {
        if let Err(error) = self.observe(|observed| {
            observed.session = session.to_owned();
            observed.spawn_failure = Some(reason.to_owned());
        }) {
            log::error!(target: "workbench", "Could not record a failed task launch: {}", message(error));
        }
    }
    fn finished(&self, payload: &TerminalExitPayload) {
        if let Err(error) = self.observe(|observed| {
            observed.session = payload.id.clone();
            observed.exit = Some(receipts::ObservedExit::from(payload));
        }) {
            log::error!(target: "workbench", "Task terminal exited but its receipt is unresolved: {}", message(error));
        }
    }
}

fn message(error: WorkbenchError) -> String {
    format!("{}: {}", error.code, error.message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::{parse, spawn, start, Launch, Source};
    use crate::engine::git_cli::git_global;
    use crate::terminal::{
        acknowledge_output, shutdown_sessions, write_to_session, TerminalSessions,
    };
    use crate::workbench::{Inner, WorkbenchState};
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};
    use tauri::Listener;

    struct Cleanup(TerminalSessions);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Err(error) = shutdown_sessions(&self.0) {
                eprintln!("task terminal cleanup: {error}");
            }
        }
    }

    fn fixture(root: &Path) -> WorkbenchState {
        git_global(&["init", root.to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(root);
        let state = WorkbenchState(Arc::new(Inner {
            path: Some(root.join("profile.sqlite")),
            ..Inner::default()
        }));
        state
            .register(root.to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Keep E42","description":"Do not execute $(untrusted) 🧪".repeat(2000),"repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        state.request("runs.prepare_terminal", &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"repo_path":root,"provider":"claude","permission_mode":"ask"}).to_string()).unwrap();
        state
    }
    fn source(state: &WorkbenchState) -> Source {
        serde_json::from_value(
            state.request("runs.get", r#"{"id":"run"}"#).unwrap()["item"].clone(),
        )
        .unwrap()
    }
    fn launch() -> Launch {
        parse(r#"{"id":"run","expected_revision":1,"rows":24,"cols":80}"#).unwrap()
    }
    fn script(root: &Path, body: &str) -> String {
        let path = root.join("scripted provider");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// An attempt chosen for a folder inside a checkout runs its agent in that
    /// folder, with the checkout's root as the repository it trusts and
    /// records. It could not run at all: preparation refused anything but
    /// the root, and the spawn validated the folder as if it were a
    /// repository of its own.
    #[test]
    fn an_attempt_in_a_subdirectory_of_its_checkout_starts_there() {
        let root = tempfile::tempdir().unwrap();
        git_global(&["init", root.path().to_str().unwrap()]).unwrap();
        crate::test_support::trust_repo(root.path());
        let folder = root.path().join("packages").join("web app");
        std::fs::create_dir_all(&folder).unwrap();
        let state = WorkbenchState(Arc::new(Inner {
            path: Some(root.path().join("profile.sqlite")),
            ..Inner::default()
        }));
        state
            .register(root.path().to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Keep E42","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        let prepared = state
            .request("runs.prepare_terminal", &json!({"id":"run","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"repo_path":folder,"provider":"claude","permission_mode":"ask"}).to_string())
            .unwrap_or_else(|e| panic!("a subdirectory of the checkout was refused: {} {}", e.code, e.message));
        let canonical = folder.canonicalize().unwrap();
        assert_eq!(prepared["item"]["cwd"], json!(canonical));
        assert_eq!(
            prepared["item"]["git_dir"],
            json!(root.path().join(".git").canonicalize().unwrap())
        );
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        let output = Arc::new(Mutex::new(String::new()));
        let captured = output.clone();
        let ack = terminals.clone();
        app.listen("terminal-output", move |event| {
            let value: Value = serde_json::from_str(event.payload()).unwrap();
            let bytes = STANDARD
                .decode(value["data_b64"].as_str().unwrap())
                .unwrap();
            captured
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&bytes));
            acknowledge_output(&ack, value["id"].as_str().unwrap(), bytes.len()).unwrap();
        });
        let program = script(
            root.path(),
            "printf 'cwd=%s\\n' \"$(pwd -P)\"\nIFS= read -r finish\nexit 0",
        );
        let started = start(
            app.handle(),
            &terminals,
            &state,
            launch(),
            source(&state),
            program,
            super::terminal_command::LaunchOptions::default(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .unwrap_or_else(|e| {
            panic!(
                "the agent could not start in the subdirectory: {} {}",
                e.code, e.message
            )
        });
        let expected = format!("cwd={}", canonical.display());
        let waited = Instant::now();
        while !output.lock().unwrap().contains(&expected) {
            assert!(
                waited.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(30)),
                "the agent did not start in {}: {}",
                canonical.display(),
                output.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            state.request("runs.get", r#"{"id":"run"}"#).unwrap()["item"]["state"],
            "running"
        );
        write_to_session(&terminals, &started.id, "finish\n").unwrap();
    }

    /// A second launch of one attempt that arrives while the first holds it —
    /// claimed, forking, not yet registered — waits and then gets the first
    /// one's session. It read "already claimed" with nothing to attach to,
    /// so a reloaded page or a second window got an error instead of the
    /// terminal. One process, one claim, the same session for both.
    #[test]
    fn a_second_launch_in_flight_waits_and_attaches_to_the_first() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        let ack = terminals.clone();
        app.listen("terminal-output", move |event| {
            let value: Value = serde_json::from_str(event.payload()).unwrap();
            let _ = acknowledge_output(
                &ack,
                value["id"].as_str().unwrap(),
                value["bytes"].as_u64().unwrap() as usize,
            );
        });
        let program = script(root.path(), "IFS= read -r finish\nexit 0");
        let first = state.0.terminal_launches.try_enter("run").unwrap();
        let (first_session, second) = std::thread::scope(|scope| {
            let handle = app.handle();
            let waiter = scope.spawn(|| {
                spawn(
                    handle,
                    &terminals,
                    &state,
                    launch(),
                    crate::terminal::OutputSink::events(handle),
                )
            });
            let parked = Instant::now();
            while state.0.terminal_launches.waiting() == 0 {
                assert!(
                    parked.elapsed()
                        < crate::test_support::coverage_relaxed(Duration::from_secs(10)),
                    "the second launch never waited"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let started = start(
                app.handle(),
                &terminals,
                &state,
                launch(),
                source(&state),
                program,
                super::terminal_command::LaunchOptions::default(),
                crate::terminal::OutputSink::events(app.handle()),
            )
            .unwrap();
            drop(first);
            (started, waiter.join().unwrap())
        });
        let second = second.expect("the second launch got an error instead of the terminal");
        assert_eq!(second.id, first_session.id);
        assert_eq!(
            state.request("runs.get", r#"{"id":"run"}"#).unwrap()["item"]["state"],
            "running"
        );
        assert!(state.0.terminal_launches.is_empty());
        write_to_session(&terminals, &first_session.id, "finish\n").unwrap();
    }

    #[test]
    fn real_pty_records_process_then_exit_and_replay_attaches_without_spawning() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        let output = Arc::new(Mutex::new(String::new()));
        let captured = output.clone();
        let ack = terminals.clone();
        app.listen("terminal-output", move |event| {
            let value: Value = serde_json::from_str(event.payload()).unwrap();
            let bytes = STANDARD
                .decode(value["data_b64"].as_str().unwrap())
                .unwrap();
            let reserved = value["bytes"]
                .as_u64()
                .expect("terminal output must name its reserved length")
                as usize;
            assert_eq!(
                reserved,
                bytes.len(),
                "reserved credit must equal the emitted chunk"
            );
            captured
                .lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&bytes));
            acknowledge_output(&ack, value["id"].as_str().unwrap(), bytes.len()).unwrap();
        });
        let (sent, received) = mpsc::channel();
        app.listen("terminal-exit", move |event| {
            sent.send(event.payload().to_owned()).unwrap();
        });
        let program = script(
            root.path(),
            "printf '%s\\n' \"$DEVCOUNCIL_ROOT\" \"$@\"\nIFS= read -r finish\nexit 37",
        );
        let started = start(
            app.handle(),
            &terminals,
            &state,
            launch(),
            source(&state),
            program,
            super::terminal_command::LaunchOptions::default(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .unwrap();
        let running = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(running["item"]["state"], "running");
        assert!(running["item"]["process_id"].as_u64().unwrap() > 0);
        assert!(running["item"]["process_start"]
            .as_str()
            .unwrap()
            .contains(':'));
        let replay = spawn(
            app.handle(),
            &terminals,
            &state,
            launch(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .unwrap();
        assert_eq!(replay.id, started.id);
        assert_eq!(
            state.request("runs.get", r#"{"id":"run"}"#).unwrap(),
            running
        );
        // What the agent is handed: the store's export, which opens with the
        // agent guidance every handoff carries, then the saved task. Read while
        // the agent is alive, because the file is released when it exits.
        let prompt = "Read the UTF-8 task brief at ";
        let waited = Instant::now();
        let handed = loop {
            let seen = output.lock().unwrap().clone();
            let path = seen.find(prompt).and_then(|at| {
                serde_json::Deserializer::from_str(&seen[at + prompt.len()..])
                    .into_iter::<String>()
                    .next()
                    .and_then(Result::ok)
            });
            if let Some(path) = path {
                break std::fs::read_to_string(path).unwrap();
            }
            assert!(
                waited.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(30)),
                "the launch prompt never named the brief"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let opening = format!(
            "# Task brief v1\n\n{}\n{}\n\n## Title\nKeep E42\n",
            dc_store::workbench::AGENT_GUIDANCE_HEADING,
            dc_store::workbench::AGENT_GUIDANCE.trim()
        );
        assert!(
            handed.starts_with(&opening),
            "the brief must open with the guidance, then the task: {handed:.200}"
        );
        assert!(handed.contains("Task: task (revision 1)"));
        assert!(handed.contains("Do not execute $(untrusted) 🧪"));
        write_to_session(&terminals, &started.id, "finish\n").unwrap();
        // The script exits as soon as it has read that line, so the only open
        // question is when the host schedules it — which is not what this test is
        // about. Watch the process itself go away first, then require the exit
        // event, which is the property: an exit that happened is reported and
        // recorded. Waiting 5s on the event alone made a busy host the likeliest
        // way to fail this, and it failed exactly that way in a full-suite run.
        // The outer bound is a backstop only: it turns a child that never exits
        // into a failure instead of a suite that hangs.
        let pid = running["item"]["process_id"].as_u64().unwrap() as libc::pid_t;
        let waited = Instant::now();
        // SAFETY: signal 0 checks for the process's existence and delivers
        // nothing. The pid came from this test's own child moments ago.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(
                waited.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(120)),
                "the pty child never exited after being told to finish"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let exited: Value = serde_json::from_str(
            &received
                .recv_timeout(Duration::from_secs(5))
                .expect("an exit that happened must be reported"),
        )
        .unwrap();
        assert_eq!(exited["exit_code"], 37);
        let saved = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(saved["item"]["state"], "exited");
        assert_eq!(saved["item"]["exit_code"], 37);
        assert_eq!(
            state.request("items.get", r#"{"id":"task"}"#).unwrap()["item"]["status"],
            "backlog"
        );
        assert_eq!(
            spawn(
                app.handle(),
                &terminals,
                &state,
                launch(),
                crate::terminal::OutputSink::events(app.handle()),
            )
            .unwrap_err()
            .code,
            "launch_consumed"
        );
        let output = output.lock().unwrap().clone();
        assert!(!output.contains("untrusted"));
        assert!(output.contains(root.path().canonicalize().unwrap().to_str().unwrap()));
        let start = output.find("Read the UTF-8 task brief at ").unwrap()
            + "Read the UTF-8 task brief at ".len();
        let path = serde_json::Deserializer::from_str(&output[start..])
            .into_iter::<String>()
            .next()
            .unwrap()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while Path::new(&path).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !Path::new(&path).exists(),
            "temporary brief must be released after exit"
        );
    }

    #[test]
    fn shutdown_preserves_the_exit_receipt_and_refuses_new_work() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        let (sent, received) = mpsc::channel();
        app.listen("terminal-exit", move |event| {
            sent.send(event.payload().to_owned()).unwrap();
        });
        let program = script(root.path(), "IFS= read -r finish");
        start(
            app.handle(),
            &terminals,
            &state,
            launch(),
            source(&state),
            program,
            super::terminal_command::LaunchOptions::default(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .unwrap();
        state.shutdown();
        assert_eq!(
            state
                .request("runs.get", r#"{"id":"run"}"#)
                .unwrap_err()
                .code,
            "closed"
        );
        shutdown_sessions(&terminals).unwrap();
        let exit: Value =
            serde_json::from_str(&received.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
        assert_eq!(exit["reaped"], true);
        let reopened = WorkbenchState(Arc::new(Inner {
            path: Some(root.path().join("profile.sqlite")),
            ..Inner::default()
        }));
        let saved = reopened.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(saved["item"]["state"], "exited");
        assert_eq!(saved["item"]["outcome_uncertain"], false);
        assert_eq!(
            reopened.request("items.get", r#"{"id":"task"}"#).unwrap()["item"]["status"],
            "backlog"
        );
    }

    #[test]
    fn failed_spawn_is_recorded_without_claim_replay_or_task_completion() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        assert!(start(
            app.handle(),
            &terminals,
            &state,
            launch(),
            source(&state),
            root.path()
                .join("removed-provider")
                .to_string_lossy()
                .into_owned(),
            super::terminal_command::LaunchOptions::default(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .is_err());
        let saved = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(saved["item"]["state"], "failed");
        assert!(saved["item"]["process_id"].is_null());
        assert_eq!(
            spawn(
                app.handle(),
                &terminals,
                &state,
                launch(),
                crate::terminal::OutputSink::events(app.handle()),
            )
            .unwrap_err()
            .code,
            "launch_consumed"
        );
    }

    #[test]
    fn start_receipt_failure_stops_the_child_and_preserves_uncertainty() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        state.with_store(|store| { store.connection().execute_batch("CREATE TRIGGER fail_start BEFORE UPDATE ON work_runs WHEN json_extract(NEW.body,'$.state')='running' BEGIN SELECT RAISE(ABORT,'injected start failure'); END;").unwrap(); Ok(()) }).unwrap();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        let (sent, received) = mpsc::channel();
        app.listen("terminal-exit", move |event| {
            sent.send(event.payload().to_owned()).unwrap();
        });
        let program = script(root.path(), "IFS= read -r finish");
        assert!(start(
            app.handle(),
            &terminals,
            &state,
            launch(),
            source(&state),
            program,
            super::terminal_command::LaunchOptions::default(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .is_err());
        received.recv_timeout(Duration::from_secs(5)).unwrap();
        let saved = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(saved["item"]["state"], "unresolved");
        assert_eq!(saved["item"]["outcome_uncertain"], true);
    }

    /// The exit receipt is refused by storage. Before, the observer logged it
    /// and the exit code the PTY reported was gone for good: the run stayed
    /// `running` until a reconciler released it as `outcome_uncertain` with
    /// no code. Now the observation is kept on disk and stored on the next
    /// start, exactly once.
    #[test]
    fn an_exit_receipt_storage_refused_is_stored_after_a_restart_exactly_once() {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        state.with_store(|store| { store.connection().execute_batch("CREATE TRIGGER fail_finish BEFORE UPDATE ON work_runs WHEN json_extract(NEW.body,'$.state')='exited' BEGIN SELECT RAISE(ABORT,'injected finish failure'); END;").unwrap(); Ok(()) }).unwrap();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::default();
        let _cleanup = Cleanup(terminals.clone());
        let (sent, received) = mpsc::channel();
        app.listen("terminal-exit", move |event| {
            sent.send(event.payload().to_owned()).unwrap();
        });
        let program = script(root.path(), "IFS= read -r finish\nexit 7");
        let session = start(
            app.handle(),
            &terminals,
            &state,
            launch(),
            source(&state),
            program,
            super::terminal_command::LaunchOptions::default(),
            crate::terminal::OutputSink::events(app.handle()),
        )
        .unwrap();
        write_to_session(&terminals, &session.id, "finish\n").unwrap();
        let exit: Value =
            serde_json::from_str(&received.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
        assert_eq!(exit["exit_code"], 7);

        let saved = state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(
            saved["item"]["state"], "running",
            "the injected failure did not fire"
        );
        let journal = root.path().join("run-receipts").join("run.json");
        assert!(journal.exists(), "the refused receipt was not kept on disk");
        let kept: super::receipts::Observed =
            serde_json::from_slice(&std::fs::read(&journal).unwrap()).unwrap();
        assert_eq!(kept.exit.as_ref().and_then(|e| e.exit_code), Some(7));

        // The storage fault clears; GitPulse starts again.
        state
            .with_store(|store| {
                store
                    .connection()
                    .execute_batch("DROP TRIGGER fail_finish;")
                    .unwrap();
                Ok(())
            })
            .unwrap();
        state.shutdown();
        let restarted = WorkbenchState(Arc::new(Inner {
            path: Some(root.path().join("profile.sqlite")),
            ..Inner::default()
        }));
        restarted.reconcile_stale_runs().unwrap();
        let stored = restarted.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(stored["item"]["state"], "exited");
        assert_eq!(
            stored["item"]["exit_code"], 7,
            "the observed exit code was lost"
        );
        assert_eq!(stored["item"]["outcome_uncertain"], false);
        assert!(!journal.exists(), "a stored receipt must be retired");

        // Idempotent: another pass changes nothing.
        let revision = stored["item"]["revision"].clone();
        restarted.reconcile_stale_runs().unwrap();
        assert_eq!(
            restarted.request("runs.get", r#"{"id":"run"}"#).unwrap()["item"]["revision"],
            revision
        );

        // A receipt for a run the store has already ended is retired, and the
        // store's record stands.
        let mut stale = kept.clone();
        stale.exit.as_mut().unwrap().exit_code = Some(9);
        super::receipts::journal(&restarted, &stale).unwrap();
        restarted.reconcile_stale_runs().unwrap();
        let after = restarted.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(after["item"]["exit_code"], 7);
        assert_eq!(after["item"]["revision"], revision);
        assert!(!journal.exists());
    }

    /// AC: an agent that exits while no app is connected to its terminal host
    /// gets its real exit status recorded in its run when the next app
    /// connects. The first app goes away with the agent running; the agent
    /// exits with 7 while nothing is connected; the host keeps the receipt;
    /// the next app adopts the run and records the 7.
    ///
    /// The host is the real server (`host::server::serve`), on a thread of this
    /// process rather than as `gitpulse-ptyd`: a unit test has no path to the
    /// binary. `tests/terminal_host.rs` runs the binary itself.
    #[test]
    fn a_task_agent_that_exits_while_no_app_is_connected_gets_its_real_exit_recorded() {
        use crate::terminal::host::{client::HostConfig, server};
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        let dir = tempfile::Builder::new()
            .prefix("ph")
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap();
        let serving = {
            let dir = dir.path().to_path_buf();
            std::thread::spawn(move || {
                server::serve(server::ServeConfig {
                    dir,
                    idle_exit: Duration::from_secs(2),
                    wakeups: None,
                })
            })
        };
        let socket = dir.path().join(crate::terminal::host::socket_name(
            crate::terminal::host::PROTOCOL,
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "the host never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Never started by these apps: the host above is already listening.
        let config = HostConfig {
            dir: dir.path().to_path_buf(),
            binary: Some("/nonexistent/gitpulse-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        };
        let release = root.path().join("release");
        let program = script(
            root.path(),
            &format!(
                "while [ ! -e '{}' ]; do sleep 0.05; done\nexit 7",
                release.display()
            ),
        );
        let run = |state: &WorkbenchState| state.request("runs.get", r#"{"id":"run"}"#).unwrap();
        {
            let app = tauri::test::mock_builder().build(crate::context()).unwrap();
            let terminals = TerminalSessions::with_host(config.clone());
            terminals.bind_app(app.handle());
            start(
                app.handle(),
                &terminals,
                &state,
                launch(),
                source(&state),
                program,
                super::terminal_command::LaunchOptions::default(),
                crate::terminal::OutputSink::events(app.handle()),
            )
            .unwrap();
            assert_eq!(run(&state)["item"]["state"], "running");
        } // This app is gone: its connection closes, its observer with it.
        std::fs::write(&release, b"").unwrap();
        let receipts = dir.path().join("receipts");
        let exited = || {
            std::fs::read_dir(&receipts)
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    std::fs::read_to_string(e.path())
                        .unwrap_or_default()
                        .contains("{\"exit\"")
                })
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !exited() {
            assert!(
                Instant::now() < deadline,
                "the host never recorded the exit"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            run(&state)["item"]["state"],
            "running",
            "nobody has recorded it yet"
        );

        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let terminals = TerminalSessions::with_host(config);
        terminals.bind_app(app.handle());
        {
            let (handle, runs) = (app.handle().clone(), state.clone());
            terminals.set_adopter(Arc::new(move |run_id: &str| {
                super::adopted_observer(&handle, &runs, run_id)
            }));
        }
        terminals.connect_host().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while run(&state)["item"]["state"] != "exited" {
            assert!(
                Instant::now() < deadline,
                "the exit was never recorded: {}",
                run(&state)
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(run(&state)["item"]["exit_code"], 7);
        // Recorded, so the host forgets it.
        let deadline = Instant::now() + Duration::from_secs(5);
        while exited() {
            assert!(Instant::now() < deadline, "the receipt was never forgotten");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(terminals);
        assert_eq!(serving.join().unwrap(), server::exit_code::IDLE);
    }

    #[test]
    fn brief_omits_previous_attempts_on_first_attempt_and_includes_bounded_redacted_verdicts_after_failure(
    ) {
        let root = tempfile::tempdir().unwrap();
        let state = fixture(root.path());
        let first_source = source(&state);
        let first_brief = super::prepare_brief_markdown(
            &state,
            &first_source.task_id,
            &first_source.brief.markdown,
        );
        assert_eq!(
            first_brief, first_source.brief.markdown,
            "first-attempt brief must remain untouched"
        );
        assert!(!first_brief.contains("## Previous attempts"));

        // Passed verdict alone must also leave the brief untouched.
        let passed_head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let passed_evidence = json!({
            "request_id": "req-pass",
            "item_id": "task",
            "state": "settled",
            "outcome": "passed",
            "worktree": root.path().to_str().unwrap(),
            "head": passed_head,
            "criteria": [{"index": 1, "text": "builds", "status": "met", "findings": []}],
            "degraded": []
        });
        state
            .with_store(|store| {
                store
                    .evidence_append(
                        crate::workbench::verification_gate::EVIDENCE_TYPE,
                        Some("task"),
                        None,
                        None,
                        &passed_evidence.to_string(),
                    )
                    .map(|_| ())
                    .map_err(|e| {
                        crate::workbench::WorkbenchError::new("store_error", e.to_string())
                    })
            })
            .unwrap();
        let after_pass = super::prepare_brief_markdown(
            &state,
            &first_source.task_id,
            &first_source.brief.markdown,
        );
        assert_eq!(after_pass, first_source.brief.markdown);

        // Append failed and held attempts with a secret token and long criterion text.
        let secret = format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let failed_head = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let held_head = "cccccccccccccccccccccccccccccccccccccccc";
        let failed_evidence = json!({
            "request_id": "req-fail",
            "item_id": "task",
            "state": "settled",
            "outcome": "failed",
            "worktree": root.path().to_str().unwrap(),
            "head": failed_head,
            "criteria": [
                {
                    "index": 1,
                    "text": format!("exports csv without leaking {secret} {}", "x".repeat(400)),
                    "status": "unmet",
                    "findings": [format!("missing csv writer; saw {secret}")]
                },
                {
                    "index": 2,
                    "text": "compiles cleanly",
                    "status": "met",
                    "findings": []
                }
            ],
            "degraded": [],
            "critic_summary": format!("Verification failed near {secret}")
        });
        let held_evidence = json!({
            "request_id": "req-held",
            "item_id": "task",
            "state": "held",
            "outcome": "held",
            "worktree": root.path().to_str().unwrap(),
            "head": held_head,
            "criteria": [],
            "degraded": ["critic timed out"]
        });
        let degraded_head = "dddddddddddddddddddddddddddddddddddddddd";
        let degraded_evidence = json!({
            "request_id": "req-degraded",
            "item_id": "task",
            "state": "settled",
            "outcome": "degraded",
            "worktree": root.path().to_str().unwrap(),
            "head": degraded_head,
            "criteria": [{"index": 3, "text": "handles edge case", "status": "unknown", "findings": []}],
            "degraded": ["test runner skipped"]
        });
        state
            .with_store(|store| {
                for ev in [&failed_evidence, &held_evidence, &degraded_evidence] {
                    store
                        .evidence_append(
                            crate::workbench::verification_gate::EVIDENCE_TYPE,
                            Some("task"),
                            None,
                            None,
                            &ev.to_string(),
                        )
                        .map_err(|e| {
                            crate::workbench::WorkbenchError::new("store_error", e.to_string())
                        })?;
                }
                Ok(())
            })
            .unwrap();

        let retry_brief = super::prepare_brief_markdown(
            &state,
            &first_source.task_id,
            &first_source.brief.markdown,
        );
        assert!(retry_brief.starts_with(&first_source.brief.markdown));
        assert!(retry_brief.contains("\n## Previous attempts\n"));
        assert!(retry_brief.contains(failed_head));
        assert!(retry_brief.contains("outcome: failed"));
        assert!(retry_brief.contains("criterion 1 (unmet):"));
        assert!(retry_brief.contains("missing csv writer"));
        assert!(!retry_brief.contains("criterion 2 (met)"));
        assert!(retry_brief.contains(held_head));
        assert!(retry_brief.contains("outcome: held"));
        assert!(retry_brief.contains("critic timed out"));
        assert!(retry_brief.contains(degraded_head));
        assert!(retry_brief.contains("outcome: degraded"));
        assert!(retry_brief.contains("test runner skipped"));
        assert!(!retry_brief.contains(&secret), "secret must be redacted");
        let section = retry_brief.split("## Previous attempts").nth(1).unwrap();
        assert!(
            section.len() <= super::MAX_PREVIOUS_ATTEMPTS_BYTES,
            "section length {} exceeded bound",
            section.len()
        );
    }

    #[test]
    fn workbench_attempt_link_claims_with_runner_owner_id_and_handles_abandon() {
        use crate::runner::service::AttemptLink;

        // 1. Abandon before claim cancels the prepared attempt.
        let root_a = tempfile::tempdir().unwrap();
        let state_a = fixture(root_a.path());
        let app_a = tauri::test::mock_builder().build(crate::context()).unwrap();
        let link_a = super::WorkbenchAttemptLink::new(
            app_a.handle().clone(),
            state_a.clone(),
            "run".into(),
            "r-abc123456789".into(),
        );
        assert_eq!(link_a.run_id(), "run");
        link_a.abandon("ssh check failed before claim");
        let after_cancel = state_a.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(after_cancel["item"]["state"], "cancelled");

        // 2. Claim sets owner_id to runner-{runner_id}-{session_id}, and abandon after claim marks failed.
        let root_b = tempfile::tempdir().unwrap();
        let state_b = fixture(root_b.path());
        let app_b = tauri::test::mock_builder().build(crate::context()).unwrap();
        let link_b = super::WorkbenchAttemptLink::new(
            app_b.handle().clone(),
            state_b.clone(),
            "run".into(),
            "r-abc123456789".into(),
        );
        link_b.claim("s-111111111111").unwrap();
        let claimed = state_b.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(claimed["item"]["state"], "starting");
        assert_eq!(
            claimed["item"]["owner_id"],
            "runner-r-abc123456789-s-111111111111"
        );
        assert_eq!(claimed["item"]["session_id"], "s-111111111111");

        link_b.abandon("remote spawn failed");
        let failed = state_b.request("runs.get", r#"{"id":"run"}"#).unwrap();
        assert_eq!(failed["item"]["state"], "failed");
        assert!(failed["item"]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("remote spawn failed"));
    }

    #[test]
    fn bound_remote_prompt_strips_nuls_and_truncates_on_utf8_boundary() {
        let with_nul = "hello\0world";
        assert_eq!(super::bound_remote_prompt(with_nul), "helloworld");

        let oversized = "é".repeat(crate::runner::service::MAX_PROMPT_BYTES);
        let bounded = super::bound_remote_prompt(&oversized);
        assert!(bounded.len() <= crate::runner::service::MAX_PROMPT_BYTES);
        assert!(bounded.is_char_boundary(bounded.len()));
    }
}
