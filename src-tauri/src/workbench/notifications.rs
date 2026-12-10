//! One bounded delivery worker for a profile, with no model or repository work.
//! Durable claims precede OS calls; uncertain submissions are never retried.
use super::store_probe::StoreWatcher;
use super::{query, WorkbenchError, WorkbenchState};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Manager};

mod graft;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    fn unsupported() -> WorkbenchError {
        WorkbenchError::new(
            "unsupported",
            "Native activity notifications are not supported on this platform yet.",
        )
    }
    pub(super) fn install(
        _sender: mpsc::SyncSender<Event>,
        _status: Arc<Mutex<Status>>,
    ) -> Result<(), WorkbenchError> {
        Err(unsupported())
    }
    pub(super) fn authorization(_request: bool) -> Result<String, WorkbenchError> {
        Err(unsupported())
    }
    pub(super) fn local_minute() -> Result<u16, WorkbenchError> {
        Err(unsupported())
    }
    pub(super) fn submit(
        _native: &str,
        _title: &str,
        _sound: bool,
    ) -> Result<bool, WorkbenchError> {
        Err(unsupported())
    }
    pub(super) fn post(
        _native: &str,
        _heading: &str,
        _body: &str,
        _sound: bool,
        _category: &str,
    ) -> Result<bool, WorkbenchError> {
        Err(unsupported())
    }
    pub(super) fn delivered() -> Result<Vec<String>, WorkbenchError> {
        Err(unsupported())
    }
    pub(super) fn withdraw(_natives: &[String]) {}
    pub(super) const SESSION_CATEGORY: &str = "gitpulse-session";
    pub(super) const RELIEF_CATEGORY: &str = "gitpulse-relief";
    pub(super) const RELIEF_OFFER_CATEGORY: &str = "gitpulse-relief-offer";
    pub(super) const RELIEF_ADVICE_CATEGORY: &str = "gitpulse-relief-advice";
}

pub(super) struct Coordinator {
    sender: mpsc::SyncSender<Event>,
    status: Arc<Mutex<Status>>,
}
pub(super) enum Event {
    Wake,
    /// macOS notification center delivers this. Other targets never construct
    /// it, but the worker still matches it so the protocol stays one type.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Activate(String),
    /// The banner's own Snooze button. Same delegate and the same identity
    /// checks as [`Event::Activate`], but it never raises the window: Snooze
    /// is the person saying "not now", and stealing focus would contradict it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Snooze(String),
    /// The pressure-relief banner's Settings button or its body: open
    /// Settings. Its "Resume now" never becomes an event; the delegate leaves
    /// the supervisor's request file itself.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Relief,
}

/// Posts a pressure-relief banner (`desktop::pressure`) in its own category,
/// whose "Resume now" and "Settings" buttons the delegate answers. `native`
/// replaces the banner of the same identifier rather than stacking.
///
/// It obeys the person's notification preference like every other banner here:
/// off means no banner (the status item and Health still show the pause), the
/// sound setting decides the sound, and with "while GitPulse is in the
/// background" off a hidden window gets none. A preference or permission that
/// cannot be read is an error, not a banner.
pub(crate) fn post_relief(
    app: &tauri::AppHandle,
    native: &str,
    heading: &str,
    body: &str,
    banner: ReliefBanner,
) -> Result<bool, String> {
    let host = app.state::<WorkbenchState>().inner().clone();
    let preferences = settings(&host).map_err(|error| {
        format!(
            "the notification preference could not be read: {}",
            error.message
        )
    })?;
    let window_visible = app.get_webview_window("main").is_some_and(|window| {
        window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
    });
    if !relief_banner_wanted(&preferences, window_visible) {
        return Ok(false);
    }
    let authorization = platform::authorization(false).map_err(|error| error.message)?;
    if !matches!(authorization.as_str(), "authorized" | "provisional") {
        return Err(format!("macOS notification permission is {authorization}"));
    }
    platform::post(
        native,
        heading,
        body,
        preferences.sound,
        match banner {
            ReliefBanner::Paused => platform::RELIEF_CATEGORY,
            ReliefBanner::Offer => platform::RELIEF_OFFER_CATEGORY,
            ReliefBanner::Advice => platform::RELIEF_ADVICE_CATEGORY,
        },
    )
    .map_err(|error| error.message)
}

/// Which buttons a relief banner carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReliefBanner {
    /// "Resume now", "End it" and "Settings".
    Paused,
    /// "Pause it" and "Settings": a tree of an agent GitPulse did not launch.
    Offer,
    /// "Settings" only: advice about a tree it may not pause.
    Advice,
}

/// The identifier prefixes of the relief banners that are about one tree
/// (`<prefix>:<pid>:<start_us>`, `relief_status::banner_id`).
pub(crate) const RELIEF_PAUSED_PREFIX: &str = "gitpulse.relief.paused";
pub(crate) const RELIEF_OFFER_PREFIX: &str = "gitpulse.relief.offer";
pub(crate) const RELIEF_ADVICE_PREFIX: &str = "gitpulse.relief.advice";

/// The relief banners' buttons, by the identifier each is registered under.
/// Only macOS registers banner buttons.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const RELIEF_RESUME_ACTION: &str = "relief-resume";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const RELIEF_TERMINATE_ACTION: &str = "relief-terminate";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const RELIEF_PAUSE_ACTION: &str = "relief-pause";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const RELIEF_SETTINGS_ACTION: &str = "relief-settings";

/// What a press on a relief banner asks for.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReliefTap {
    /// Resume everything.
    Resume,
    /// End the paused tree the banner names.
    Terminate(crate::sysload::relief_status::TreeId),
    /// Pause the offered tree the banner names.
    Pause(crate::sysload::relief_status::TreeId),
    /// Open Settings (the Settings button and a click on the body).
    Settings,
    /// A button whose banner does not name a tree: nothing to act on.
    Ignore,
}

/// Routes a press on a relief banner. Each button acts only on the category
/// it is registered with, and the tree comes only from the banner's own
/// identifier, parsed by `relief_status::banner_target`: an identifier that
/// does not name a plausible tree is [`ReliefTap::Ignore`], never a guess.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) fn relief_tap(category: &str, action: &str, native: &str) -> ReliefTap {
    use crate::sysload::relief_status::banner_target;
    let target = |prefix: &str, make: fn(crate::sysload::relief_status::TreeId) -> ReliefTap| {
        banner_target(native, prefix).map_or(ReliefTap::Ignore, make)
    };
    match (category, action) {
        (platform::RELIEF_CATEGORY, RELIEF_RESUME_ACTION) => ReliefTap::Resume,
        (platform::RELIEF_CATEGORY, RELIEF_TERMINATE_ACTION) => {
            target(RELIEF_PAUSED_PREFIX, ReliefTap::Terminate)
        }
        (platform::RELIEF_OFFER_CATEGORY, RELIEF_PAUSE_ACTION) => {
            target(RELIEF_OFFER_PREFIX, ReliefTap::Pause)
        }
        _ => ReliefTap::Settings,
    }
}

/// Whether the saved notification preference lets a relief banner out.
fn relief_banner_wanted(preferences: &Settings, window_visible: bool) -> bool {
    preferences.enabled && (preferences.background || window_visible)
}

/// The identity a relief banner's Settings button is forwarded under when the
/// banner was answered by a launch that only passes requests on.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const RELIEF_SETTINGS_ID: &str = "gitpulse.relief.settings";

/// How long the banner's Snooze defers a notice. The activity inbox's own
/// Snooze sends the same number from `attentionWrite` in
/// `src/lib/workbench/client.ts`; `scripts/notification-snooze-contract.test.ts`
/// holds the two equal, because a banner and the inbox row it mirrors must not
/// disagree about what Snooze means.
pub(super) const SNOOZE_SECONDS: u32 = 3600;

/// The heading of every activity banner. The same words go to Graft, so the
/// phone shows what the Mac showed.
pub(super) const ACTIVITY_HEADING: &str = "Waylode activity";

/// At most this many delivered banners are checked for withdrawal in one pass.
/// Notification Center keeps a history of its own; the cap keeps a pass to a
/// fixed number of store reads whatever it reports.
const WITHDRAW_BATCH: usize = 64;
#[derive(Clone, serde::Serialize)]
struct Status {
    available: bool,
    authorization: String,
    error: Option<String>,
}
impl Default for Status {
    fn default() -> Self {
        Self {
            available: false,
            authorization: "unavailable".into(),
            error: None,
        }
    }
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Settings {
    enabled: bool,
    sound: bool,
    background: bool,
    #[serde(default)]
    quiet_start: Option<u16>,
    #[serde(default)]
    quiet_end: Option<u16>,
}
#[derive(Deserialize)]
struct Delivery {
    id: String,
    revision: u64,
    native_id: String,
    state: String,
}
#[derive(Deserialize)]
struct Notice {
    id: String,
    title: String,
}

impl Coordinator {
    pub(super) fn wake(&self) {
        // Full means a wake is already queued. Enabled profiles also reconcile
        // every five seconds, including outcomes committed by the Go host.
        if let Err(mpsc::TrySendError::Disconnected(_)) = self.sender.try_send(Event::Wake) {
            self.error("Native notification worker stopped.");
        }
    }
    fn error(&self, message: &str) {
        if let Ok(mut s) = self.status.lock() {
            s.error = Some(message.into());
        }
    }
}

fn decoded<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, WorkbenchError> {
    serde_json::from_value(value.clone())
        .map_err(|_| WorkbenchError::new("protocol_error", "Invalid native notification record."))
}
fn call(host: &WorkbenchState, method: &str, input: Value) -> Result<Value, WorkbenchError> {
    host.with_store(|store| query(store, method, &input.to_string()))
}
fn settings(host: &WorkbenchState) -> Result<Settings, WorkbenchError> {
    decoded(&call(host, "notifications.settings.get", json!({"id":"profile"}))?["item"])
}
fn delivery(host: &WorkbenchState, id: &str) -> Result<Delivery, WorkbenchError> {
    decoded(&call(host, "notifications.delivery.get", json!({"id":id}))?["item"])
}
fn notice_id(native: &str) -> Option<&str> {
    let tail = native.strip_prefix("gitpulse.")?;
    let (profile, id) = tail.split_once('.')?;
    if profile.len() != 32 || !profile.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let sequence = id.strip_prefix("event-")?;
    if sequence.is_empty() || sequence.len() > 16 || !sequence.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(id)
}
/// The notice a banner identity names, once its saved delivery confirms the
/// banner is this profile's. A well-formed identity from another profile (or
/// one no claim was ever saved for) is refused, never acted on.
fn owned<'a>(
    host: &WorkbenchState,
    native: &'a str,
) -> Result<(&'a str, Delivery), WorkbenchError> {
    let id = notice_id(native)
        .ok_or_else(|| WorkbenchError::new("invalid_input", "Invalid notification identity."))?;
    let current = delivery(host, id)?;
    if current.native_id != native {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Notification belongs to a different profile.",
        ));
    }
    Ok((id, current))
}
#[derive(Deserialize)]
struct Attention {
    revision: u64,
    read_at: Option<i64>,
    dismissed_at: Option<i64>,
    snoozed_until: Option<i64>,
    target_status: String,
}
fn attention(host: &WorkbenchState, id: &str) -> Result<Attention, WorkbenchError> {
    decoded(&call(host, "attention.get", json!({"id":id}))?["item"])
}
/// The banner's Snooze, written as the same `attention.update` the inbox's
/// Snooze sends, so the durable inbox is the only record of it. No delivery
/// field changes: the claim stays consumed, which is what keeps a snoozed
/// notice from being bannered a second time when it comes back.
fn snooze(host: &WorkbenchState, native: &str) -> Result<(), WorkbenchError> {
    let (id, _) = owned(host, native)?;
    for _ in 0..3 {
        let current = attention(host, id)?;
        let result = call(
            host,
            "attention.update",
            json!({"id":id,"request_id":format!("native-snooze-{id}-{}",current.revision),"expected_revision":current.revision,"action":"snooze","seconds":SNOOZE_SECONDS}),
        );
        match result {
            Ok(_) => return Ok(()),
            Err(e) if e.code == "revision_conflict" => continue,
            Err(e) => return Err(e),
        }
    }
    Err(WorkbenchError::new(
        "busy",
        "Notification changed while snoozing. Snooze it from the activity inbox.",
    ))
}
/// Whether a delivered banner has stopped saying something true. Each arm is a
/// way the notice was resolved somewhere other than the banner: read or
/// dismissed in the inbox, snoozed (from either surface), or its target moved
/// on — a decision answered, expired or withdrawn by the provider, a run that
/// changed, a task edited or deleted. `target_status` is the store's own
/// verdict, the same one eligibility uses, so this cannot drift from it.
fn resolved(notice: &Attention, now: i64) -> bool {
    notice.read_at.is_some()
        || notice.dismissed_at.is_some()
        || notice.snoozed_until.is_some_and(|until| until > now)
        || notice.target_status != "current"
}
/// Which of `delivered` to take back out of Notification Center. Identities in
/// another namespace (session banners), from another profile, or with no saved
/// claim are left alone: this profile can only vouch for its own banners.
fn stale_banners(
    host: &WorkbenchState,
    delivered: &[String],
    now: i64,
) -> Result<Vec<String>, WorkbenchError> {
    let mut stale = Vec::new();
    for native in delivered.iter().take(WITHDRAW_BATCH) {
        let id = match owned(host, native) {
            Ok((id, _)) => id,
            Err(e) if matches!(e.code.as_str(), "invalid_input" | "not_found") => continue,
            Err(e) => return Err(e),
        };
        if resolved(&attention(host, id)?, now) {
            stale.push(native.clone());
        }
    }
    Ok(stale)
}
fn withdraw(
    host: &WorkbenchState,
    delivered: &[String],
    now: i64,
    remove: impl FnOnce(&[String]),
) -> Result<usize, WorkbenchError> {
    let stale = stale_banners(host, delivered, now)?;
    if !stale.is_empty() {
        remove(&stale);
    }
    Ok(stale.len())
}
/// The clock a snooze is compared against. An unreadable clock is an error,
/// not zero: zero would read every snooze as still running and withdraw it.
fn unix_now() -> Result<i64, WorkbenchError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .ok_or_else(|| WorkbenchError::new("clock_error", "System clock is unavailable."))
}
fn activate(host: &WorkbenchState, native: &str) -> Result<(), WorkbenchError> {
    for _ in 0..3 {
        let (id, current) = owned(host, native)?;
        let result = call(
            host,
            "notifications.activate",
            json!({"id":id,"request_id":format!("native-open-{id}-{}",current.revision),"expected_revision":current.revision,"native_id":native}),
        );
        match result {
            Ok(_) => return Ok(()),
            Err(e) if e.code == "revision_conflict" => continue,
            Err(e) => return Err(e),
        }
    }
    Err(WorkbenchError::new(
        "busy",
        "Notification changed while opening. Open the activity inbox.",
    ))
}
fn finish(host: &WorkbenchState, id: &str, submitted: bool) -> Result<(), WorkbenchError> {
    for _ in 0..3 {
        let current = delivery(host, id)?;
        if current.state != "uncertain" {
            return Ok(());
        }
        let result = call(
            host,
            "notifications.finish",
            json!({"id":id,"request_id":format!("native-result-{id}-{}",current.revision),"expected_revision":current.revision,"state":if submitted {"submitted"}else{"failed"}}),
        );
        match result {
            Ok(_) => return Ok(()),
            Err(e) if e.code == "revision_conflict" => continue,
            Err(e) => return Err(e),
        }
    }
    Err(WorkbenchError::new(
        "busy",
        "OS reply received but its receipt could not be saved.",
    ))
}

/// Takes banners down: Notification Center first, then the copy Graft holds
/// for the phone. The second half only enqueues and cannot hold the first up.
fn retract(natives: &[String]) {
    platform::withdraw(natives);
    graft::remove(natives);
}

// A send error is an uncertain result (including callback timeout), so only an
// explicit callback outcome may move the saved claim to submitted or failed.
//
// Returns the banner's identity once the saved delivery reads `submitted`, so
// the caller can offer the same banner to Graft. Nothing here depends on that:
// the delivery record is final before the return, and an unreadable record
// simply yields `None`.
fn deliver(
    host: &WorkbenchState,
    notice: &Notice,
    minute: u16,
    sound: bool,
    send: impl FnOnce(&str, &str, bool) -> Result<bool, WorkbenchError>,
) -> Result<Option<String>, WorkbenchError> {
    let claimed = call(
        host,
        "notifications.claim",
        json!({"id":notice.id,"request_id":format!("native-claim-{}",notice.id),"expected_revision":0,"minute_of_day":minute}),
    )?;
    let record: Delivery = decoded(&claimed["item"])?;
    if record.id != notice.id || record.state != "uncertain" || record.revision != 1 {
        return Err(WorkbenchError::new(
            "protocol_error",
            "Invalid native delivery claim.",
        ));
    }
    host.check_open()?;
    let submitted = send(&record.native_id, &notice.title, sound)?;
    finish(host, &record.id, submitted)?;
    let recorded =
        submitted && delivery(host, &record.id).is_ok_and(|saved| saved.state == "submitted");
    Ok(recorded.then_some(record.native_id))
}

/// What the worker does with one [`deliver`] result.
///
/// A banner recorded as submitted is offered to Graft, by enqueueing it and
/// nothing more: the socket is never touched on this thread. The three codes
/// below mean another pass or process already settled this notice, which is
/// the claim doing its job; any other error stops the batch.
fn settle(
    delivered: Result<Option<String>, WorkbenchError>,
    notice: &Notice,
    sound: bool,
) -> Result<(), WorkbenchError> {
    match delivered {
        Ok(Some(native)) => {
            graft::post(&native, ACTIVITY_HEADING, &notice.title, sound);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error)
            if matches!(
                error.code.as_str(),
                "not_eligible" | "revision_conflict" | "claim_consumed"
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn install(app: &tauri::AppHandle) {
    let host = app.state::<WorkbenchState>().inner().clone();
    let (sender, receiver) = mpsc::sync_channel(32);
    let status = Arc::new(Mutex::new(Status::default()));
    let coordinator = Coordinator {
        sender: sender.clone(),
        status: status.clone(),
    };
    if host.0.notifications.set(coordinator).is_err() {
        return;
    }
    let installed = platform::install(sender.clone(), status.clone());
    if let Err(error) = installed {
        if let Ok(mut current) = status.lock() {
            current.error = Some(error.message);
        }
        return;
    }
    // Wake the worker when the main window is shown so a worker blocked on
    // `preferences.background == false` reconciles immediately.
    let wake_sender = sender;
    crate::lifecycle::register_on_show(Arc::new(move || {
        let _ = wake_sender.try_send(Event::Wake);
    }));
    if let Ok(mut current) = status.lock() {
        current.available = true;
        current.authorization = "unknown".into();
    }
    let app = app.clone();
    let failure = status.clone();
    if let Err(error) =
        crate::supervisor::spawn_once("workbench-notifications", "task notifications", move || {
            run(host, app, receiver, status)
        })
    {
        if let Ok(mut current) = failure.lock() {
            current.available = false;
            current.error = Some(error.to_string());
        }
    }
}

/// A banner response that macOS delivered to another launch of GitPulse,
/// which handed it here (`desktop::instance`) instead of starting a second app.
///
/// It joins the same queue the delegate in this process feeds, so it gets the
/// same identity checks and the same open-or-snooze handling as a click this
/// process received itself.
#[cfg(target_os = "macos")]
pub(crate) fn forward(app: &tauri::AppHandle, native: String, snooze: bool) -> Result<(), String> {
    enqueue_response(&app.state::<WorkbenchState>(), native, snooze)
}

#[cfg(any(target_os = "macos", test))]
fn enqueue_response(host: &WorkbenchState, native: String, snooze: bool) -> Result<(), String> {
    let coordinator = host
        .0
        .notifications
        .get()
        .ok_or("native notifications are not installed in this process")?;
    let event = if native == RELIEF_SETTINGS_ID {
        // A relief banner's Settings, answered by another launch: it opens
        // Settings, and there is nothing to claim or snooze in the store.
        Event::Relief
    } else if snooze {
        Event::Snooze(native)
    } else {
        Event::Activate(native)
    };
    coordinator
        .sender
        .try_send(event)
        .map_err(|error| match error {
            mpsc::TrySendError::Full(_) => "the notification queue is full".to_owned(),
            mpsc::TrySendError::Disconnected(_) => "the notification worker has stopped".to_owned(),
        })
}

/// Banner responses delivered to a launch that is only passing a request on
/// to the GitPulse already running. See [`responses`].
#[cfg(target_os = "macos")]
pub(crate) struct ResponseTap(mpsc::Receiver<Event>);

#[cfg(target_os = "macos")]
impl ResponseTap {
    /// The first response, as `(native identifier, snooze)`.
    pub(crate) fn try_take(&self) -> Option<(String, bool)> {
        loop {
            match self.0.try_recv().ok()? {
                Event::Activate(native) => return Some((native, false)),
                Event::Snooze(native) => return Some((native, true)),
                // Passed on under a fixed identity, so the running app opens
                // Settings (`enqueue_response`).
                Event::Relief => return Some((RELIEF_SETTINGS_ID.to_owned(), false)),
                Event::Wake => continue,
            }
        }
    }
}

/// Installs this process's notification delegate only to catch the response
/// macOS launched it to deliver. Main thread, before AppKit finishes launching.
#[cfg(target_os = "macos")]
pub(crate) fn responses() -> Result<ResponseTap, String> {
    let (sender, receiver) = mpsc::sync_channel(4);
    platform::install(sender, Arc::new(Mutex::new(Status::default())))
        .map(|()| ResponseTap(receiver))
        .map_err(|error| error.message)
}

fn deliver_notification_activation(opening: &tauri::AppHandle, session: Option<String>) {
    if let Err(error) = crate::desktop::reveal_main(opening) {
        log::warn!(target: "workbench", "notification window activation: {error}");
    }
    if crate::desktop::is_main_ready(opening) {
        let emitted = match &session {
            Some(key) => opening.emit("gitpulse-session-notification-open", key.clone()),
            None => opening.emit("workbench-notification-open", ()),
        };
        if let Err(error) = emitted {
            log::warn!(target: "workbench", "notification activation wake: {error}");
        }
    } else {
        let (event, payload) = match &session {
            Some(key) => (
                "gitpulse-session-notification-open",
                serde_json::Value::String(key.clone()),
            ),
            None => ("workbench-notification-open", serde_json::Value::Null),
        };
        crate::desktop::queue_main_event(opening, event, payload);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitMode {
    BlockUntilEvent,
    Timeout(Duration),
}

trait WorkerOps {
    fn profile_path(&self) -> Option<std::path::PathBuf>;
    fn window_on_screen(&self) -> bool;
    fn unix_now(&self) -> Result<i64, WorkbenchError>;
    fn settings(&self) -> Result<Settings, WorkbenchError>;
    fn delivered(&self) -> Result<Vec<String>, WorkbenchError>;
    fn withdraw(&self, delivered: &[String], now: i64) -> Result<usize, WorkbenchError>;
    fn authorization(&self) -> Result<String, WorkbenchError>;
    fn local_minute(&self) -> Result<u16, WorkbenchError>;
    fn pending_list(&self, minute: u16) -> Result<Vec<Notice>, WorkbenchError>;
    fn deliver_notice(
        &self,
        notice: &Notice,
        minute: u16,
        sound: bool,
    ) -> Result<Option<String>, WorkbenchError>;
    fn set_authorization(&self, authorization: String);
    fn set_error(&self, message: String);
}

struct LiveWorkerOps<'a> {
    host: &'a WorkbenchState,
    app: &'a tauri::AppHandle,
    status: &'a Arc<Mutex<Status>>,
}

impl WorkerOps for LiveWorkerOps<'_> {
    fn profile_path(&self) -> Option<std::path::PathBuf> {
        self.host.profile_path().ok()
    }
    fn window_on_screen(&self) -> bool {
        self.app.get_webview_window("main").is_some_and(|window| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
        })
    }
    fn unix_now(&self) -> Result<i64, WorkbenchError> {
        unix_now()
    }
    fn settings(&self) -> Result<Settings, WorkbenchError> {
        settings(self.host)
    }
    fn delivered(&self) -> Result<Vec<String>, WorkbenchError> {
        platform::delivered()
    }
    fn withdraw(&self, delivered: &[String], now: i64) -> Result<usize, WorkbenchError> {
        withdraw(self.host, delivered, now, retract)
    }
    fn authorization(&self) -> Result<String, WorkbenchError> {
        platform::authorization(false)
    }
    fn local_minute(&self) -> Result<u16, WorkbenchError> {
        platform::local_minute()
    }
    fn pending_list(&self, minute: u16) -> Result<Vec<Notice>, WorkbenchError> {
        let page = call(
            self.host,
            "notifications.pending.list",
            json!({"minute_of_day":minute,"limit":3}),
        )?;
        let notices: Vec<Notice> = decoded(&page["items"])?;
        if notices.len() > 3 {
            return Err(WorkbenchError::new(
                "protocol_error",
                "Native delivery batch exceeded its limit.",
            ));
        }
        Ok(notices)
    }
    fn deliver_notice(
        &self,
        notice: &Notice,
        minute: u16,
        sound: bool,
    ) -> Result<Option<String>, WorkbenchError> {
        let delivered = deliver(self.host, notice, minute, sound, platform::submit);
        let submitted_id = match &delivered {
            Ok(Some(id)) => Some(id.clone()),
            _ => None,
        };
        settle(delivered, notice, sound)?;
        Ok(submitted_id)
    }
    fn set_authorization(&self, authorization: String) {
        if let Ok(mut current) = self.status.lock() {
            current.authorization = authorization;
        }
    }
    fn set_error(&self, message: String) {
        if let Ok(mut current) = self.status.lock() {
            current.error = Some(message);
        }
    }
}

struct WorkerState {
    store_watcher: StoreWatcher,
    cached_settings: Option<Settings>,
    tracked_delivered: bool,
    was_in_quiet_hours: Option<bool>,
    snooze_deadline: Option<i64>,
    needs_initial_reconcile: bool,
}

impl WorkerState {
    fn new(profile_exists: bool) -> Self {
        Self {
            store_watcher: StoreWatcher::read_write(),
            cached_settings: None,
            tracked_delivered: false,
            was_in_quiet_hours: None,
            snooze_deadline: None,
            needs_initial_reconcile: profile_exists,
        }
    }

    fn wait_mode(&self, ops: &dyn WorkerOps) -> WaitMode {
        match &self.cached_settings {
            None => WaitMode::BlockUntilEvent,
            Some(prefs) if !prefs.enabled => WaitMode::BlockUntilEvent,
            Some(prefs)
                if !prefs.background && !ops.window_on_screen() && !self.tracked_delivered =>
            {
                WaitMode::BlockUntilEvent
            }
            Some(_) => WaitMode::Timeout(Duration::from_secs(5)),
        }
    }

    fn step(&mut self, ops: &dyn WorkerOps, forced: bool) {
        let store_changed = match ops.profile_path() {
            Some(path) => match self.store_watcher.poll_status(&path) {
                Ok(status) => {
                    if matches!(
                        status,
                        super::store_probe::PollStatus::Missing
                            | super::store_probe::PollStatus::Vanished
                    ) {
                        self.cached_settings = None;
                        self.tracked_delivered = false;
                        self.was_in_quiet_hours = None;
                        self.snooze_deadline = None;
                        self.needs_initial_reconcile = false;
                        return;
                    }
                    status.should_refresh()
                }
                Err(_) => true,
            },
            None => false,
        };

        let quiet_hours_ended = match (&self.cached_settings, self.was_in_quiet_hours) {
            (
                Some(Settings {
                    quiet_start: Some(qs),
                    quiet_end: Some(qe),
                    ..
                }),
                Some(true),
            ) => ops
                .local_minute()
                .is_ok_and(|minute| !crate::alerts::policy::in_quiet_hours(minute, *qs, *qe)),
            _ => false,
        };

        let snooze_due = self
            .snooze_deadline
            .is_some_and(|deadline| ops.unix_now().is_ok_and(|now| now >= deadline));
        if snooze_due {
            self.snooze_deadline = None;
        }

        let needs_full = forced
            || self.needs_initial_reconcile
            || store_changed
            || quiet_hours_ended
            || snooze_due
            || self.cached_settings.is_none();

        if !needs_full {
            if !self.tracked_delivered {
                // Unchanged idle tick with no tracked banners: skip SQLite
                // settings/withdraw/pending.list and OS delivered/authorization.
                return;
            }
            let withdraw_result = ops.delivered().and_then(|delivered| {
                if delivered.is_empty() {
                    self.tracked_delivered = false;
                    return Ok(());
                }
                let withdrawn = ops.withdraw(&delivered, ops.unix_now()?)?;
                self.tracked_delivered = delivered.len() > withdrawn;
                Ok(())
            });
            if let Err(error) = withdraw_result {
                ops.set_error(error.message);
            }
            return;
        }

        let result = (|| -> Result<(), WorkbenchError> {
            let preferences = ops.settings()?;
            self.cached_settings = Some(preferences.clone());
            self.needs_initial_reconcile = false;
            // Withdrawal runs before every gate below. It posts nothing, so
            // neither the background setting nor a hidden window is a reason
            // to leave a resolved banner on screen — and a notice resolved
            // in the open window is the commonest case of all. A disabled
            // profile still takes back what it delivered while enabled; it
            // only reaches here on a wake, never on the periodic timer.
            // A failed pass is reported but does not hold back delivery:
            // the next pass retries it, and a stale banner is a smaller
            // harm than a withheld one.
            let withdrawn = ops.delivered().and_then(|delivered| {
                if delivered.is_empty() {
                    self.tracked_delivered = false;
                    return Ok(0);
                }
                let count = ops.withdraw(&delivered, ops.unix_now()?)?;
                self.tracked_delivered = delivered.len() > count;
                Ok(count)
            });
            if let Err(error) = withdrawn {
                ops.set_error(error.message);
            }
            if !preferences.enabled {
                return Ok(());
            }
            if !preferences.background && !ops.window_on_screen() {
                return Ok(());
            }
            let authorization = ops.authorization()?;
            ops.set_authorization(authorization.clone());
            if !matches!(authorization.as_str(), "authorized" | "provisional") {
                return Ok(());
            }
            let minute = ops.local_minute()?;
            self.was_in_quiet_hours = match (preferences.quiet_start, preferences.quiet_end) {
                (Some(qs), Some(qe)) => Some(crate::alerts::policy::in_quiet_hours(minute, qs, qe)),
                _ => None,
            };
            let notices = ops.pending_list(minute)?;
            for notice in notices {
                if ops
                    .deliver_notice(&notice, minute, preferences.sound)?
                    .is_some()
                {
                    self.tracked_delivered = true;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            ops.set_error(error.message);
        }
    }
}

fn run(
    host: WorkbenchState,
    app: tauri::AppHandle,
    receiver: mpsc::Receiver<Event>,
    status: Arc<Mutex<Status>>,
) {
    // Do not create a database merely because the application was launched.
    let profile_exists = host.profile_path().is_ok_and(|path| path.exists());
    let mut state = WorkerState::new(profile_exists);
    let mut forced = profile_exists;
    let ops = LiveWorkerOps {
        host: &host,
        app: &app,
        status: &status,
    };
    loop {
        if host.check_open().is_err() {
            break;
        }
        if forced || state.cached_settings.as_ref().is_some_and(|s| s.enabled) {
            state.step(&ops, forced);
        }
        let event = match state.wait_mode(&ops) {
            WaitMode::Timeout(timeout) => receiver.recv_timeout(timeout),
            WaitMode::BlockUntilEvent => receiver
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match event {
            Ok(Event::Snooze(native)) => {
                // The next pass (this loop, straight away) withdraws the banner
                // if macOS has not already taken it down on the button press.
                if let Err(error) = snooze(&host, &native) {
                    if let Ok(mut current) = status.lock() {
                        current.error = Some(error.message);
                    }
                }
                if let Ok(now) = unix_now() {
                    state.snooze_deadline = Some(now.saturating_add(i64::from(SNOOZE_SECONDS)));
                }
                forced = true;
            }
            Ok(Event::Activate(native)) => {
                // Two namespaces arrive through one delegate. A session banner
                // has no durable claim behind it — the session either still
                // exists or it does not — so it skips the store entirely and
                // asks the renderer to raise the tab. An activity banner keeps
                // the acknowledged-claim path it always had.
                let session = crate::alerts::native_session_key(&native).map(str::to_owned);
                if session.is_none() {
                    if let Err(error) = activate(&host, &native) {
                        if let Ok(mut current) = status.lock() {
                            current.error = Some(error.message);
                        }
                        forced = false;
                        continue;
                    }
                }
                let opening = app.clone();
                if let Err(error) = app.run_on_main_thread(move || {
                    deliver_notification_activation(&opening, session);
                }) {
                    if let Ok(mut current) = status.lock() {
                        current.error = Some(error.to_string());
                    }
                }
                forced = true;
            }
            Ok(Event::Relief) => {
                let opening = app.clone();
                if let Err(error) = app.run_on_main_thread(move || {
                    crate::desktop::handle_menu_event(&opening, "tray:settings");
                }) {
                    if let Ok(mut current) = status.lock() {
                        current.error = Some(error.to_string());
                    }
                }
                forced = false;
            }
            Ok(Event::Wake) => {
                forced = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                forced = false;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// The [`crate::alerts::Host`] backed by this process's notification centre.
///
/// Session banners share the centre, the delegate and the user's OS-level
/// permission with activity banners — there is only one of each per
/// application — so they are posted through this module rather than through a
/// second bridge that would need its own delegate and its own authorization.
struct SessionHost<R: tauri::Runtime = tauri::Wry> {
    app: tauri::AppHandle<R>,
}

impl<R: tauri::Runtime> crate::alerts::Host for SessionHost<R> {
    fn submit(&self, native: &str, heading: &str, body: &str, sound: bool) -> Result<bool, String> {
        let accepted = platform::post(native, heading, body, sound, platform::SESSION_CATEGORY)
            .map_err(|error| error.message)?;
        // Session banners have no durable record, so the OS accepting one is
        // the whole condition. An uncertain result (an `Err` above) is not
        // forwarded: nothing says the Mac showed it.
        if accepted {
            graft::post(native, heading, body, sound);
        }
        Ok(accepted)
    }

    /// Both halves are required, and the window half is asked of the window
    /// rather than of the renderer.
    ///
    /// The renderer reports which tab is on screen, which only it knows. It
    /// cannot be trusted to report focus: a webview that has been throttled,
    /// or has stopped running scripts entirely, is exactly the situation in
    /// which a notification matters most, and its last word would have been
    /// "focused". So an unreported tab counts as unattended and the window's
    /// own focus is read natively.
    fn attended(&self, key: &str) -> bool {
        if !crate::alerts::session_is_visible(key) {
            return false;
        }
        self.app
            .get_webview_window("main")
            .is_some_and(|window| window.is_focused().unwrap_or(false))
    }

    /// The terminal registry holds the session (one still ending counts: its
    /// last reports are real). This runs on a bridge worker that holds an
    /// intake slot, so it is answered from this app's own snapshot of what the
    /// terminal host holds and never asks the host: a hung host would
    /// otherwise fill every slot, and a report would be applied long after its
    /// hook gave up. The snapshot lags the host only by an exit not yet read.
    /// A registry that cannot tell (the host has not been listed yet, the
    /// connection is down, or the app has let the host go) answers no: a check
    /// that could not run is not one that passed.
    fn knows(&self, key: &str) -> bool {
        let Some(sessions) = self.app.try_state::<crate::terminal::TerminalSessions>() else {
            return false;
        };
        #[cfg(unix)]
        let held = crate::terminal::host::client::registry_holds(&sessions, key);
        #[cfg(not(unix))]
        let held = crate::terminal::list_sessions(&sessions)
            .ok()
            .map(|listed| listed.iter().any(|session| session.id == key));
        held.unwrap_or_else(|| {
            log::debug!(target: "alerts", "terminal registry cannot tell; hook report refused");
            false
        })
    }

    /// Records a session's change of state in its repository's ledger
    /// (`ledger::lifecycle`), on a thread of its own: the intake calls this
    /// from a bridge worker and never waits on SQLite or on the terminal host.
    ///
    /// The repository and the task attempt come from the terminal registry,
    /// not from the report, which is a peer's word: a session the registry no
    /// longer lists (it exited before its last report was read) has no known
    /// repository and records nothing, said in the log and not as a row. The
    /// recording process is this app, as for `session.spawn`.
    fn lifecycle(&self, change: crate::ledger::lifecycle::Change) {
        let app = self.app.clone();
        let work = move || {
            let Some(sessions) = app.try_state::<crate::terminal::TerminalSessions>() else {
                return;
            };
            let listed = match crate::terminal::list_sessions(&sessions) {
                Ok(listed) => listed,
                Err(error) => {
                    log::warn!(target: "alerts", "lifecycle change not recorded, registry unreadable: {error}");
                    return;
                }
            };
            let Some(entry) = listed.iter().find(|entry| entry.id == change.session) else {
                log::debug!(target: "alerts", "lifecycle change not recorded: the registry no longer lists the session");
                return;
            };
            crate::ledger::lifecycle::record(&entry.repo, entry.run_id.as_deref(), &change);
        };
        if let Err(error) = crate::supervisor::spawn_one_of_many(
            "session-lifecycle-ledger",
            "session lifecycle ledger",
            work,
        ) {
            log::warn!(target: "alerts", "lifecycle change not recorded: {error}");
        }
    }

    /// A failed emit is logged, not retried: the next notice from the session
    /// replaces this one, and the pane's own activity reading still stands.
    fn announce(&self, attention: &crate::alerts::Attention) {
        if let Err(error) = self.app.emit(crate::alerts::ATTENTION_EVENT, attention) {
            log::warn!(target: "alerts", "session attention event: {error}");
        }
        if let Some(provider_thread_id) = attention
            .provider_session_id
            .as_deref()
            .filter(|id| !id.is_empty())
        {
            let app = self.app.clone();
            let session = attention.session.clone();
            let provider_thread_id = provider_thread_id.to_owned();
            let work = move || {
                let Some(sessions) = app.try_state::<crate::terminal::TerminalSessions>() else {
                    return;
                };
                let Ok(listed) = crate::terminal::list_sessions(&sessions) else {
                    return;
                };
                let Some(entry) = listed.iter().find(|entry| entry.id == session) else {
                    return;
                };
                let Some(run_id) = entry.run_id.as_deref() else {
                    return;
                };
                let Some(workbench) = app.try_state::<super::WorkbenchState>() else {
                    return;
                };
                let _ = workbench.with_store(|store| {
                    let current =
                        super::query(store, "runs.get", &json!({ "id": run_id }).to_string())?;
                    let item = &current["item"];
                    if item["run_kind"] != "external_terminal" {
                        return Ok(());
                    }
                    if let Some(bound_session) = item["session_id"].as_str() {
                        if !bound_session.is_empty() && bound_session != session {
                            return Ok(());
                        }
                    }
                    if item["provider_thread_id"]
                        .as_str()
                        .is_some_and(|existing| !existing.is_empty())
                    {
                        return Ok(());
                    }
                    let Some(owner_id) = item["owner_id"].as_str().filter(|o| !o.is_empty()) else {
                        return Ok(());
                    };
                    let _ = super::query(
                        store,
                        "runs.bind_thread",
                        &json!({
                            "id": run_id,
                            "owner_id": owner_id,
                            "provider_thread_id": provider_thread_id,
                        })
                        .to_string(),
                    )?;
                    Ok(())
                });
            };
            if let Err(error) = crate::supervisor::spawn_one_of_many(
                "session-bind-thread",
                "session bind thread",
                work,
            ) {
                log::warn!(target: "alerts", "session bind_thread not recorded: {error}");
            }
        }
    }

    fn state_snapshot_path(&self) -> Option<std::path::PathBuf> {
        crate::alerts::default_state_snapshot_path()
    }
}

/// The delivery host for [`crate::alerts::start`].
pub(crate) fn session_host<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Arc<dyn crate::alerts::Host> {
    Arc::new(SessionHost { app: app.clone() })
}

/// Deterministic Graft notification key (`[A-Za-z0-9._:-]{1,128}`) for an Agent
/// Inbox `thread_key`. Including a 64-bit FNV-1a suffix guarantees two distinct
/// `thread_key` strings (e.g. `feat/auth` vs `feat_auth` or UTF-8 keys) never
/// alias to the same held Graft notification slot.
#[cfg_attr(all(test, not(unix)), allow(dead_code))]
pub(crate) fn inbox_graft_key(thread_key: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in thread_key.as_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let mut clean = String::with_capacity(thread_key.len().min(64));
    for byte in thread_key.bytes().take(64) {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-') {
            clean.push(byte as char);
        } else {
            clean.push('_');
        }
    }
    if clean.is_empty() {
        clean.push_str("thread");
    }
    format!("gitpulse.inbox.{clean}.{hash:016x}")
}

#[cfg_attr(all(test, not(unix)), allow(dead_code))]
fn extract_ask_summary(body: &str) -> String {
    let raw = if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        ["title", "question", "summary", "action", "target", "text"]
            .iter()
            .find_map(|field| {
                parsed
                    .get(*field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .or_else(|| {
                parsed
                    .get("steps")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| body.trim().to_owned())
    } else {
        body.trim().to_owned()
    };

    if raw.len() <= 512 {
        return raw;
    }
    let mut end = 512;
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &raw[..end])
}

/// Forwards new Agent Inbox structured asks to Graft's local notification socket
/// and retracts held asks when a thread receives a reply, answer, or withdrawal.
#[cfg_attr(all(test, not(unix)), allow(dead_code))]
pub(crate) fn sync_graft_inbox_message(msg: &crate::engine::agent_bus::AgentBusMessage) {
    let Some(thread_key) = msg
        .thread_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let key = inbox_graft_key(thread_key);
    match msg.kind.as_str() {
        "ask" => {
            let heading = format!("Agent Ask ({})", msg.from_agent);
            let summary = extract_ask_summary(&msg.body);
            graft::post(&key, &heading, &summary, true);
        }
        "reply" | "answer" | "withdraw" | "withdrawn" => {
            graft::remove(&[key]);
        }
        _ => {}
    }
}

pub(super) fn native_request(
    host: &WorkbenchState,
    method: &str,
    input: &str,
) -> Result<Value, WorkbenchError> {
    let args: Value = serde_json::from_str(input).map_err(|_| {
        WorkbenchError::new(
            "invalid_input",
            "Native notification request must be an empty object.",
        )
    })?;
    if !args.as_object().is_some_and(|o| o.is_empty()) {
        return Err(WorkbenchError::new(
            "invalid_input",
            "Native notification request must be an empty object.",
        ));
    }
    if method == "notifications.native.pending" {
        if !host.profile_path()?.exists() {
            return Ok(
                json!({"ok":true,"items":[],"total":0,"shown":0,"has_more":false,"next_cursor":null}),
            );
        }
        return call(host, "notifications.activations.list", json!({"limit":1}));
    }
    if !matches!(
        method,
        "notifications.native.status" | "notifications.native.authorize"
    ) {
        return Err(WorkbenchError::new(
            "unknown_method",
            "Unknown native notification method.",
        ));
    }
    let coordinator = host.0.notifications.get().ok_or_else(|| {
        WorkbenchError::new(
            "unsupported",
            "Native notifications require the desktop application.",
        )
    })?;
    let available = coordinator
        .status
        .lock()
        .map_err(|_| WorkbenchError::new("worker_error", "Notification status lock failed."))?
        .available;
    if available {
        {
            let authorization =
                platform::authorization(method == "notifications.native.authorize")?;
            let mut status = coordinator.status.lock().map_err(|_| {
                WorkbenchError::new("worker_error", "Notification status lock failed.")
            })?;
            status.authorization = authorization;
        }
    }
    let current = coordinator
        .status
        .lock()
        .map_err(|_| WorkbenchError::new("worker_error", "Notification status lock failed."))?
        .clone();
    serde_json::to_value(current).map_err(|e| WorkbenchError::new("protocol_error", e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relief_button_acts_on_the_tree_its_banner_names_and_on_nothing_else() {
        use crate::sysload::relief_status::TreeId;
        let id = |pid, start_us, since_ms| TreeId {
            pid,
            start_us,
            since_ms,
        };
        let paused =
            crate::sysload::relief_status::banner_id(RELIEF_PAUSED_PREFIX, id(4242, 77, 5));
        let offer = crate::sysload::relief_status::banner_id(RELIEF_OFFER_PREFIX, id(4243, 78, 6));
        let tap = relief_tap;
        assert_eq!(
            tap(platform::RELIEF_CATEGORY, RELIEF_TERMINATE_ACTION, &paused),
            ReliefTap::Terminate(id(4242, 77, 5)),
            "the pause the banner was raised for travels with it"
        );
        assert_eq!(
            tap(platform::RELIEF_CATEGORY, RELIEF_RESUME_ACTION, &paused),
            ReliefTap::Resume
        );
        assert_eq!(
            tap(platform::RELIEF_OFFER_CATEGORY, RELIEF_PAUSE_ACTION, &offer),
            ReliefTap::Pause(id(4243, 78, 6))
        );
        // The body click and the Settings button open Settings, on every banner.
        for category in [
            platform::RELIEF_CATEGORY,
            platform::RELIEF_OFFER_CATEGORY,
            platform::RELIEF_ADVICE_CATEGORY,
        ] {
            assert_eq!(
                tap(category, RELIEF_SETTINGS_ACTION, &paused),
                ReliefTap::Settings
            );
            assert_eq!(
                tap(
                    category,
                    "com.apple.UNNotificationDefaultActionIdentifier",
                    &paused
                ),
                ReliefTap::Settings
            );
        }
        // A button never acts across kinds: End it on an offer's identifier,
        // Pause it on a paused tree's, or on an untrusted advice banner.
        assert_eq!(
            tap(platform::RELIEF_CATEGORY, RELIEF_TERMINATE_ACTION, &offer),
            ReliefTap::Ignore
        );
        assert_eq!(
            tap(
                platform::RELIEF_OFFER_CATEGORY,
                RELIEF_PAUSE_ACTION,
                &paused
            ),
            ReliefTap::Ignore
        );
        let advice =
            crate::sysload::relief_status::banner_id(RELIEF_ADVICE_PREFIX, id(4244, 79, 7));
        assert_eq!(
            tap(
                platform::RELIEF_ADVICE_CATEGORY,
                RELIEF_PAUSE_ACTION,
                &advice
            ),
            ReliefTap::Settings,
            "an untrusted repository's advice has no pause path"
        );
        // A banner that names no tree (the cap notice) ends nothing.
        assert_eq!(
            tap(
                platform::RELIEF_CATEGORY,
                RELIEF_TERMINATE_ACTION,
                "gitpulse.relief.cap-resumed"
            ),
            ReliefTap::Ignore
        );
    }

    #[test]
    fn activation_is_a_queued_event_distinct_from_wake() {
        assert!(!matches!(Event::Wake, Event::Activate(_)));
        assert!(matches!(
            Event::Activate("gitpulse.0123456789abcdef0123456789abcdef.event-1".into()),
            Event::Activate(native) if notice_id(&native) == Some("event-1")
        ));
    }
    /// A banner response another launch handed over joins the same queue the
    /// delegate feeds, as the same event — so it gets the same identity checks
    /// and the same open-or-snooze handling — and every way it cannot be
    /// queued is an error the caller can act on, never a silent drop.
    #[test]
    fn a_handed_over_banner_response_joins_the_delegates_queue() {
        let host = WorkbenchState(Arc::new(super::super::Inner::default()));
        assert!(
            enqueue_response(&host, "n".into(), false).is_err(),
            "no worker"
        );

        let (sender, receiver) = mpsc::sync_channel(1);
        let coordinator = Coordinator {
            sender,
            status: Arc::new(Mutex::new(Status::default())),
        };
        assert!(host.0.notifications.set(coordinator).is_ok());
        enqueue_response(&host, "open-me".into(), false).unwrap();
        assert!(matches!(receiver.try_recv(), Ok(Event::Activate(n)) if n == "open-me"));
        enqueue_response(&host, "later".into(), true).unwrap();
        assert!(matches!(receiver.try_recv(), Ok(Event::Snooze(n)) if n == "later"));
        // A relief banner's Settings, answered by another launch, is not an
        // activity claim to look up: it arrives as its own event.
        enqueue_response(&host, RELIEF_SETTINGS_ID.into(), false).unwrap();
        assert!(matches!(receiver.try_recv(), Ok(Event::Relief)));

        enqueue_response(&host, "fills".into(), false).unwrap();
        let full = enqueue_response(&host, "overflows".into(), false).unwrap_err();
        assert!(full.contains("full"), "{full}");
        drop(receiver);
        let stopped = enqueue_response(&host, "nobody".into(), false).unwrap_err();
        assert!(stopped.contains("stopped"), "{stopped}");
    }
    #[test]
    fn a_relief_banner_obeys_the_saved_notification_preference() {
        let prefs = |enabled, background| Settings {
            enabled,
            sound: true,
            background,
            quiet_start: None,
            quiet_end: None,
        };
        assert!(
            !relief_banner_wanted(&prefs(false, true), true),
            "off is off"
        );
        assert!(relief_banner_wanted(&prefs(true, true), false));
        assert!(relief_banner_wanted(&prefs(true, false), true));
        assert!(
            !relief_banner_wanted(&prefs(true, false), false),
            "no banners while hidden when the person said so"
        );
    }
    #[test]
    fn native_id_cannot_be_a_path_command_or_another_namespace() {
        assert_eq!(
            notice_id("gitpulse.0123456789abcdef0123456789abcdef.event-42"),
            Some("event-42")
        );
        for id in [
            "event-42",
            "gitpulse.short.event-42",
            "gitpulse.0123456789abcdef0123456789abcdef.event-../repo",
            "gitpulse.0123456789abcdef0123456789abcdef.event-42;sh",
        ] {
            assert_eq!(notice_id(id), None);
        }
    }
    /// The rule that silences a notification overnight is written twice: once
    /// in SQL here, for activity notices, and once in Rust as
    /// `alerts::policy::in_quiet_hours`, for session notices, because a
    /// terminal session exists whether or not a profile database does.
    ///
    /// Two implementations of one rule drift. This drives the real store over
    /// a grid of windows and minutes and fails when they disagree, which a
    /// hand-written table of expectations could never do — it would only prove
    /// each file agreed with itself.
    #[test]
    fn quiet_hours_are_the_same_rule_the_session_notifier_applies() {
        let root = tempfile::tempdir().unwrap();
        let host = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(root.path().join("work.sqlite")),
            ..Default::default()
        }));
        call(&host,"repositories.put",json!({"id":"r","request_id":"r","expected_revision":0,"name":"r","identity_key":"local:r"})).unwrap();
        call(&host,"items.put",json!({"id":"t","request_id":"t","expected_revision":0,"title":"t","repository_ids":["r"],"primary_repository_id":"r"})).unwrap();
        call(
            &host,
            "notifications.settings.put",
            json!({"id":"profile","request_id":"on","expected_revision":1,"enabled":true}),
        )
        .unwrap();
        call(&host,"enhancements.create",json!({"id":"p","request_id":"p","expected_revision":0,"task_id":"t","source_revision":1,"fields":["title"],"provider":"local","model":"configured"})).unwrap();
        call(
            &host,
            "enhancements.complete",
            json!({"id":"p","request_id":"complete","expected_revision":1,"title":"Better"}),
        )
        .unwrap();
        // Outside any quiet window the notice is pending, so an empty page
        // later means "silenced", not "nothing to say".
        assert_eq!(
            call(
                &host,
                "notifications.pending.list",
                json!({"minute_of_day":720,"limit":3})
            )
            .unwrap()["items"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );

        let mut compared = 0;
        let windows: [(u16, u16); 5] = [
            (22 * 60, 7 * 60),
            (9 * 60, 17 * 60),
            (0, 1),
            (1439, 1438),
            (1, 0),
        ];
        // A stepped sweep plus every window's own edges. The sweep alone is
        // what a disagreement usually looks like, but the edges are where it
        // actually lives: a half-open window written closed differs from the
        // store at exactly one minute, and a grid of every 37th minute lands
        // on none of them. Verified by mutation — flipping `<` to `<=` in
        // `in_quiet_hours` left the stepped-only version green.
        let minutes: Vec<u16> = {
            let mut minutes: Vec<u16> = (0..1440u16).step_by(37).collect();
            for (start, end) in windows {
                for edge in [start, end] {
                    minutes.extend([edge.saturating_sub(1), edge, (edge + 1).min(1439)]);
                }
            }
            minutes.sort_unstable();
            minutes.dedup();
            minutes
        };
        // The store's optimistic concurrency means every write needs the
        // revision the previous one produced, which is what the counter is —
        // not an index into `windows`.
        for (revision, (start, end)) in (2u64..).zip(windows) {
            call(&host,"notifications.settings.put",json!({"id":"profile","request_id":format!("q{start}-{end}"),"expected_revision":revision,"enabled":true,"quiet_start":start,"quiet_end":end})).unwrap();
            for &minute in &minutes {
                let page = call(
                    &host,
                    "notifications.pending.list",
                    json!({"minute_of_day": minute, "limit": 3}),
                )
                .unwrap();
                let store_silent = page["items"].as_array().is_some_and(Vec::is_empty);
                assert_eq!(
                    crate::alerts::policy::in_quiet_hours(minute, start, end),
                    store_silent,
                    "window {start}..{end} disagreed at minute {minute}"
                );
                compared += 1;
            }
        }
        assert_eq!(
            compared,
            windows.len() * minutes.len(),
            "the comparison did not cover the grid"
        );
    }

    fn profile_host(root: &std::path::Path) -> WorkbenchState {
        let host = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(root.join("work.sqlite")),
            ..Default::default()
        }));
        call(&host,"repositories.put",json!({"id":"r","request_id":"r","expected_revision":0,"name":"r","identity_key":"local:r"})).unwrap();
        call(
            &host,
            "notifications.settings.put",
            json!({"id":"profile","request_id":"on","expected_revision":1,"enabled":true}),
        )
        .unwrap();
        host
    }

    /// One task with one activity notice that has not been bannered yet.
    fn noticed(host: &WorkbenchState, task: &str) -> Notice {
        call(host,"items.put",json!({"id":task,"request_id":task,"expected_revision":0,"title":task,"repository_ids":["r"],"primary_repository_id":"r"})).unwrap();
        let proposal = format!("{task}-p");
        call(host,"enhancements.create",json!({"id":proposal,"request_id":proposal,"expected_revision":0,"task_id":task,"source_revision":1,"fields":["title"],"provider":"local","model":"configured"})).unwrap();
        let done = call(
            host,
            "enhancements.complete",
            json!({"id":proposal,"request_id":format!("{task}-c"),"expected_revision":1,"title":"Better"}),
        )
        .unwrap();
        Notice {
            id: format!("event-{}", done["sequence"].as_u64().unwrap()),
            title: "Task enhancement ready to review".into(),
        }
    }

    /// [`noticed`], then accepted by the OS through the real claim/finish
    /// path. Returns (notice id, banner id).
    fn bannered(host: &WorkbenchState, task: &str) -> (String, String) {
        let notice = noticed(host, task);
        let mut native = String::new();
        deliver(host, &notice, 720, false, |n, _, _| {
            native = n.to_owned();
            Ok(true)
        })
        .unwrap();
        assert_eq!(delivery(host, &notice.id).unwrap().state, "submitted");
        (notice.id, native)
    }

    fn act(host: &WorkbenchState, id: &str, action: &str) {
        let revision = attention(host, id).unwrap().revision;
        let mut input = json!({"id":id,"request_id":format!("{action}-{id}"),"expected_revision":revision,"action":action});
        if action == "snooze" {
            input["seconds"] = json!(60);
        }
        call(host, "attention.update", input).unwrap();
    }

    #[test]
    fn the_banner_snooze_is_the_inbox_snooze_and_never_opens_or_rebanners() {
        let root = tempfile::tempdir().unwrap();
        let host = profile_host(root.path());
        let (id, native) = bannered(&host, "t");
        let before = unix_now().unwrap();
        snooze(&host, &native).unwrap();
        let after = unix_now().unwrap();

        let notice = attention(&host, &id).unwrap();
        let until = notice
            .snoozed_until
            .expect("the banner's Snooze reached the inbox row");
        let seconds = i64::from(SNOOZE_SECONDS);
        assert!(
            (before + seconds..=after + seconds).contains(&until),
            "{until}"
        );
        assert!(notice.read_at.is_none() && notice.dismissed_at.is_none());
        // Snooze is not an open: nothing for the review dialog to pick up.
        let activation = call(&host, "notifications.delivery.get", json!({"id":id})).unwrap();
        assert!(activation["item"]["activated_at"].is_null());
        assert_eq!(
            call(&host, "notifications.activations.list", json!({"limit":5})).unwrap()["total"],
            0
        );
        // Snoozed, it is not pending — and once its claim exists it never is
        // again, so the snooze ending brings back the inbox row, not a banner.
        assert_eq!(
            call(
                &host,
                "notifications.pending.list",
                json!({"minute_of_day":720,"limit":3})
            )
            .unwrap()["total"],
            0
        );
        // The banner is then stale, so the withdrawal pass takes it down.
        assert_eq!(
            stale_banners(&host, std::slice::from_ref(&native), after).unwrap(),
            vec![native.clone()]
        );

        // A well-formed banner identity from another profile cannot snooze
        // this profile's notice, and neither can an identity never claimed.
        let foreign = format!("gitpulse.{}.{id}", "f".repeat(32));
        assert_eq!(snooze(&host, &foreign).unwrap_err().code, "invalid_input");
        let unclaimed = native.replace(&id, "event-999999");
        assert_eq!(snooze(&host, &unclaimed).unwrap_err().code, "not_found");
    }

    #[test]
    fn withdrawal_takes_down_exactly_the_banners_resolved_elsewhere() {
        let root = tempfile::tempdir().unwrap();
        let host = profile_host(root.path());
        let read = bannered(&host, "read");
        let dismissed = bannered(&host, "dismissed");
        let snoozed = bannered(&host, "snoozed");
        let changed = bannered(&host, "changed");
        let deleted = bannered(&host, "deleted");
        let current = bannered(&host, "current");

        act(&host, &read.0, "read");
        act(&host, &dismissed.0, "dismiss");
        act(&host, &snoozed.0, "snooze");
        let task = |id: &str| {
            call(&host, "items.get", json!({"id":id})).unwrap()["item"]["revision"]
                .as_u64()
                .unwrap()
        };
        call(&host,"items.put",json!({"id":"changed","request_id":"edit","expected_revision":task("changed"),"title":"edited","repository_ids":["r"],"primary_repository_id":"r"})).unwrap();
        call(
            &host,
            "items.delete",
            json!({"id":"deleted","request_id":"delete","expected_revision":task("deleted")}),
        )
        .unwrap();

        let foreign = format!("gitpulse.{}.{}", "f".repeat(32), current.0);
        let session = "gitpulse-session.terminal-1".to_owned();
        let delivered = vec![
            read.1.clone(),
            dismissed.1.clone(),
            snoozed.1.clone(),
            changed.1.clone(),
            deleted.1.clone(),
            current.1.clone(),
            foreign,
            session,
        ];
        let now = unix_now().unwrap();
        let mut removed = Vec::new();
        let count = withdraw(&host, &delivered, now, |stale| removed = stale.to_vec()).unwrap();
        assert_eq!(count, 5);
        assert_eq!(
            removed,
            vec![
                read.1.clone(),
                dismissed.1.clone(),
                snoozed.1.clone(),
                changed.1.clone(),
                deleted.1.clone()
            ]
        );
        let later = now + 3600;
        assert_eq!(
            stale_banners(&host, &[snoozed.1.clone(), current.1.clone()], later).unwrap(),
            Vec::<String>::new(),
            "an ended snooze is not a reason to withdraw"
        );

        // Nothing resolved → the OS is not called at all.
        let quiet = withdraw(&host, std::slice::from_ref(&current.1), now, |_| {
            panic!("removed a current banner")
        })
        .unwrap();
        assert_eq!(quiet, 0);
    }

    /// Every managed callback the provider adapters capture reaches the banner
    /// queue. The adapters (Manvi `codingagent/codex.go` and `claude.go`) turn
    /// Codex `item/commandExecution/requestApproval`,
    /// `item/fileChange/requestApproval` and Claude `can_use_tool` into a
    /// `permission` request, and Codex `item/tool/requestUserInput` into a
    /// `question`; `serve/managed.go` records each with `decisions.create`.
    /// Those two kinds are the whole vocabulary `decisions.create` accepts, so
    /// both are driven here through the real store against a live run.
    #[test]
    fn every_managed_callback_kind_produces_a_bannerable_notice() {
        let root = tempfile::tempdir().unwrap();
        let host = profile_host(root.path());
        // The store resolves the checkout's git directories and refuses one
        // that is not a real directory, so the checkout is a real one, spelled
        // as the platform resolves it. It is the same in the registered
        // identity and in the run's common directory, which must agree.
        let checkout_dir = root.path().join("checkout");
        std::fs::create_dir_all(checkout_dir.join(".git")).unwrap();
        let checkout_dir = std::fs::canonicalize(&checkout_dir).unwrap();
        let checkout = checkout_dir.to_str().unwrap();
        let checkout_git = checkout_dir.join(".git");
        let checkout_git = checkout_git.to_str().unwrap();
        call(&host,"repositories.put",json!({"id":"m","request_id":"m","expected_revision":0,"name":"m","identity_key":format!("local:{checkout_git}")})).unwrap();
        call(&host,"items.put",json!({"id":"t","request_id":"t","expected_revision":0,"title":"private","repository_ids":["m"],"primary_repository_id":"m"})).unwrap();
        call(&host,"runs.prepare",json!({"id":"run","request_id":"prepare","expected_revision":0,"kind":"managed","task_id":"t","source_revision":1,"repository_id":"m","repository_revision":1,"provider":"codex","permission_mode":"ask","cwd":checkout,"git_dir":checkout_git,"git_common_dir":checkout_git,"head_oid":"0123456789abcdef0123456789abcdef01234567","head_ref":"refs/heads/main","max_active_runs":1})).unwrap();
        call(&host,"runs.claim",json!({"id":"run","request_id":"claim","expected_revision":1,"owner_id":"owner","session_id":"session","kind":"managed"})).unwrap();
        let pid = std::process::id();
        let birth = super::super::process_birth::read(pid).unwrap();
        call(&host,"runs.started",json!({"id":"run","request_id":"started","expected_revision":2,"owner_id":"owner","session_id":"session","process_id":pid,"process_start":birth})).unwrap();

        let deadline = unix_now().unwrap() + 300;
        let mut expected = Vec::new();
        for (n, kind, title) in [
            (1, "permission", "Coding agent needs permission"),
            (2, "question", "Coding agent needs input"),
        ] {
            let created = call(&host,"decisions.create",json!({"id":format!("d{n}"),"request_id":format!("d{n}"),"expected_revision":0,"run_id":"run","owner_id":"owner","session_id":"session","provider_thread_id":"thread","provider_turn_id":"turn","protocol_request_id":format!("wire-{n}"),"kind":kind,"payload":"{}","payload_digest":"a".repeat(64),"deadline":deadline})).unwrap();
            expected.push((
                format!("event-{}", created["sequence"].as_u64().unwrap()),
                title,
            ));
        }
        let page = call(
            &host,
            "notifications.pending.list",
            json!({"minute_of_day":720,"limit":3}),
        )
        .unwrap();
        let mut queued: Vec<(String, String)> = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["id"].as_str().unwrap().to_owned(),
                    n["title"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        queued.sort();
        let mut expected: Vec<(String, String)> = expected
            .into_iter()
            .map(|(id, t)| (id, t.to_owned()))
            .collect();
        let permission = expected[0].0.clone();
        expected.sort();
        assert_eq!(queued, expected);

        // Answering the request in the inspector resolves its banner: the
        // decision's revision moves, so its notice stops being `current` and
        // the withdrawal pass takes the banner down.
        let mut native = String::new();
        let notice = Notice {
            id: permission.clone(),
            title: "Coding agent needs permission".into(),
        };
        deliver(&host, &notice, 720, false, |n, _, _| {
            native = n.to_owned();
            Ok(true)
        })
        .unwrap();
        let now = unix_now().unwrap();
        assert!(stale_banners(&host, std::slice::from_ref(&native), now)
            .unwrap()
            .is_empty());
        call(&host,"decisions.decide",json!({"id":"d1","request_id":"deny","expected_revision":1,"payload_digest":"a".repeat(64),"decision":"deny"})).unwrap();
        assert_eq!(
            stale_banners(&host, std::slice::from_ref(&native), now).unwrap(),
            vec![native]
        );
    }

    /// Only a banner whose saved delivery reads `submitted` is named for
    /// forwarding. A refusal by the OS (`failed`) and a lost reply
    /// (`uncertain`) are not: nothing says the Mac showed them.
    #[test]
    fn only_a_recorded_submission_is_named_for_forwarding() {
        let root = tempfile::tempdir().unwrap();
        let host = profile_host(root.path());

        let accepted = noticed(&host, "accepted");
        let native = deliver(&host, &accepted, 720, false, |_, _, _| Ok(true))
            .unwrap()
            .expect("a submitted banner is named");
        assert_eq!(delivery(&host, &accepted.id).unwrap().native_id, native);

        let refused = noticed(&host, "refused");
        assert_eq!(
            deliver(&host, &refused, 720, false, |_, _, _| Ok(false)).unwrap(),
            None
        );
        assert_eq!(delivery(&host, &refused.id).unwrap().state, "failed");

        let lost = noticed(&host, "lost");
        deliver(&host, &lost, 720, false, |_, _, _| {
            Err(WorkbenchError::new("timeout", "OS callback lost"))
        })
        .unwrap_err();
        assert_eq!(delivery(&host, &lost.id).unwrap().state, "uncertain");
    }

    /// The hook between the delivery record and Graft: what is offered, what
    /// is not, and that neither the record nor the batch's error handling
    /// depends on the socket — present, answering, or absent.
    #[cfg(unix)]
    #[test]
    fn forwarding_follows_a_submission_and_never_touches_the_record() {
        use super::graft::fake_server_tests::{FakeGraft, Reply};
        use crate::test_support::coverage_relaxed;
        use crate::test_support::env::{bind_env, env_serial};

        let serial = env_serial();
        let root = tempfile::tempdir().unwrap();
        let host = profile_host(root.path());
        let fake = FakeGraft::start(Reply::Line(r#"{"ok":true,"sent":true}"#.into()));
        let _env = bind_env(&serial).set("GRAFT_NOTIFY_SOCKET", fake.path());

        let notice = noticed(&host, "t");
        let delivered = deliver(&host, &notice, 720, true, |_, _, _| Ok(true));
        let saved = delivery(&host, &notice.id).unwrap();
        assert_eq!(saved.state, "submitted");

        let started = std::time::Instant::now();
        settle(delivered, &notice, true).unwrap();
        assert!(
            started.elapsed() < coverage_relaxed(Duration::from_millis(250)),
            "settling waited on the socket"
        );
        let line = fake
            .next_request(coverage_relaxed(Duration::from_secs(3)))
            .expect("the banner was offered to Graft");
        let sent: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(sent["op"], "post");
        assert_eq!(sent["key"], saved.native_id.as_str());
        assert_eq!(sent["title"], ACTIVITY_HEADING);
        assert_eq!(sent["text"], notice.title.as_str());
        assert_eq!(sent["silent"], false, "the banner played its sound");

        // Forwarding changed nothing the coordinator owns.
        let after = delivery(&host, &notice.id).unwrap();
        assert_eq!(
            (after.state.as_str(), after.revision),
            ("submitted", saved.revision)
        );

        // Not named, not offered; settled-elsewhere errors are not errors;
        // anything else still stops the batch.
        settle(Ok(None), &notice, true).unwrap();
        for code in ["not_eligible", "revision_conflict", "claim_consumed"] {
            settle(Err(WorkbenchError::new(code, "x")), &notice, true).unwrap();
        }
        assert_eq!(
            settle(
                Err(WorkbenchError::new("protocol_error", "x")),
                &notice,
                true
            )
            .unwrap_err()
            .code,
            "protocol_error"
        );
        assert!(
            fake.next_request(Duration::from_millis(300)).is_none(),
            "nothing else was offered"
        );
        assert_eq!(fake.connections(), 1);
    }

    /// Graft not running: the same submission settles the same way, and the
    /// delivery record is exactly what it is without the feature.
    #[cfg(unix)]
    #[test]
    fn with_no_graft_a_submission_settles_unchanged() {
        use crate::test_support::coverage_relaxed;
        use crate::test_support::env::{bind_env, env_serial};

        let serial = env_serial();
        let root = tempfile::tempdir().unwrap();
        let host = profile_host(root.path());
        let nowhere = root.path().join("no-graft.sock");
        let _env = bind_env(&serial).set("GRAFT_NOTIFY_SOCKET", &nowhere);

        let notice = noticed(&host, "t");
        let delivered = deliver(&host, &notice, 720, false, |_, _, _| Ok(true));
        let before = delivery(&host, &notice.id).unwrap();
        let started = std::time::Instant::now();
        settle(delivered, &notice, false).unwrap();
        assert!(started.elapsed() < coverage_relaxed(Duration::from_millis(250)));
        // The worker finds no socket on its own time; give it one pass.
        std::thread::sleep(Duration::from_millis(200));
        let after = delivery(&host, &notice.id).unwrap();
        assert_eq!(
            (after.state, after.revision),
            (before.state, before.revision)
        );
        assert!(!nowhere.exists(), "nothing created a socket");
    }

    #[test]
    fn timeout_retains_claim_and_a_second_attempt_never_calls_the_os() {
        let root = tempfile::tempdir().unwrap();
        let host = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(root.path().join("work.sqlite")),
            ..Default::default()
        }));
        call(&host,"repositories.put",json!({"id":"r","request_id":"r","expected_revision":0,"name":"r","identity_key":"local:r"})).unwrap();
        call(&host,"items.put",json!({"id":"t","request_id":"t","expected_revision":0,"title":"private","repository_ids":["r"],"primary_repository_id":"r"})).unwrap();
        call(
            &host,
            "notifications.settings.put",
            json!({"id":"profile","request_id":"enabled","expected_revision":1,"enabled":true}),
        )
        .unwrap();
        call(&host,"enhancements.create",json!({"id":"p","request_id":"p","expected_revision":0,"task_id":"t","source_revision":1,"fields":["title"],"provider":"local","model":"configured"})).unwrap();
        let result = call(
            &host,
            "enhancements.complete",
            json!({"id":"p","request_id":"complete","expected_revision":1,"title":"Better"}),
        )
        .unwrap();
        let id = format!("event-{}", result["sequence"].as_u64().unwrap());
        let notice = Notice {
            id: id.clone(),
            title: "Task enhancement ready to review".into(),
        };
        assert_eq!(
            deliver(&host, &notice, 720, false, |_, _, _| Err(
                WorkbenchError::new("timeout", "OS callback lost")
            ))
            .unwrap_err()
            .code,
            "timeout"
        );
        assert_eq!(delivery(&host, &id).unwrap().state, "uncertain");
        assert_eq!(
            deliver(&host, &notice, 720, false, |_, _, _| panic!(
                "duplicate OS submission"
            ))
            .unwrap_err()
            .code,
            "claim_consumed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn inbox_ask_posts_and_withdraws_via_graft_socket_without_key_collision() {
        use super::graft::fake_server_tests::{FakeGraft, Reply};
        use super::{inbox_graft_key, sync_graft_inbox_message};
        use crate::engine::agent_bus::AgentBusMessage;
        use crate::test_support::coverage_relaxed;
        use crate::test_support::env::{bind_env, env_serial};

        assert_ne!(inbox_graft_key("feat/auth"), inbox_graft_key("feat_auth"));
        assert!(inbox_graft_key("🚀-thread-with-spaces and/slashes").len() <= 128);

        let serial = env_serial();
        let fake = FakeGraft::start(Reply::Line(r#"{"ok":true,"sent":true}"#.into()));
        let _env = bind_env(&serial).set("GRAFT_NOTIFY_SOCKET", fake.path());

        let ask = AgentBusMessage {
            seq: 1,
            from_agent: "claude-worker".into(),
            to_agent: Some("developer".into()),
            kind: "ask".into(),
            body: r#"{"ask_type":"decide","question":"Use WAL mode for index?"}"#.into(),
            branch: Some("feat/inbox".into()),
            created_at_ms: 1000,
            thread_key: Some("feat/inbox-wal".into()),
            msg_id: None,
            read_by: Vec::new(),
            hop: None,
            max_hops: None,
        };
        sync_graft_inbox_message(&ask);

        let post_line = fake
            .next_request(coverage_relaxed(Duration::from_secs(3)))
            .expect("ask offered to Graft");
        let post_json: Value = serde_json::from_slice(&post_line).unwrap();
        let expected_key = inbox_graft_key("feat/inbox-wal");
        assert_eq!(post_json["op"], "post");
        assert_eq!(post_json["key"], expected_key);
        assert_eq!(post_json["title"], "Agent Ask (claude-worker)");
        assert_eq!(post_json["text"], "Use WAL mode for index?");
        assert_eq!(post_json["silent"], false);

        let reply = AgentBusMessage {
            seq: 2,
            from_agent: "developer".into(),
            to_agent: Some("claude-worker".into()),
            kind: "reply".into(),
            body: "Yes, use WAL".into(),
            branch: Some("feat/inbox".into()),
            created_at_ms: 2000,
            thread_key: Some("feat/inbox-wal".into()),
            msg_id: None,
            read_by: Vec::new(),
            hop: None,
            max_hops: None,
        };
        sync_graft_inbox_message(&reply);

        let rm_line = fake
            .next_request(coverage_relaxed(Duration::from_secs(3)))
            .expect("reply offered remove to Graft");
        let rm_json: Value = serde_json::from_slice(&rm_line).unwrap();
        assert_eq!(rm_json["op"], "remove");
        assert_eq!(rm_json["key"], expected_key);
    }

    #[test]
    fn bundled_notification_icons_and_plugin_logo_match_current_brand() {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;

        const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        const RETIRED_PLUGIN_LOGO_SHA256S: [&str; 2] = [
            // Legacy Sep-14 pulse-only PNG
            "eb41940073257e695b51f513061f56446da9b4fdf995a6aa06d41387ea7e6ea1",
            // Legacy GitPulse G-ring PNG
            "1cf0341b1cc7b556701b5bfb17c3ed02b2eba2e87863928b4de8e1cc7225fd3b",
        ];

        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let tauri_conf_raw = std::fs::read_to_string(manifest_dir.join("tauri.conf.json"))
            .expect("read tauri.conf.json");
        let tauri_conf: Value =
            serde_json::from_str(&tauri_conf_raw).expect("parse tauri.conf.json");

        let icons = tauri_conf["bundle"]["icon"]
            .as_array()
            .expect("bundle.icon array");
        let icon_strs: Vec<&str> = icons.iter().filter_map(Value::as_str).collect();
        for expected in [
            "icons/32x32.png",
            "icons/128x128.png",
            "icons/128x128@2x.png",
            "icons/icon.icns",
            "icons/icon.ico",
        ] {
            assert!(
                icon_strs.contains(&expected),
                "tauri.conf.json bundle.icon missing {expected}"
            );
        }
        assert_eq!(
            tauri_conf["bundle"]["resources"]["../plugins/waylode/"],
            json!("plugin/")
        );

        let icns = std::fs::read(manifest_dir.join("icons/icon.icns")).expect("read icon.icns");
        assert!(icns.starts_with(b"icns"), "icon.icns missing icns header");

        let read_png_ihdr = |path: &std::path::Path| -> (u32, u32, u8, u8, Vec<u8>) {
            let bytes =
                std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            assert!(
                bytes.len() >= 26,
                "PNG {} too short ({} bytes)",
                path.display(),
                bytes.len()
            );
            assert_eq!(
                &bytes[0..8],
                &PNG_MAGIC,
                "bad PNG magic in {}",
                path.display()
            );
            assert_eq!(
                &bytes[12..16],
                b"IHDR",
                "missing IHDR in {}",
                path.display()
            );
            let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            let bit_depth = bytes[24];
            let color_type = bytes[25];
            (width, height, bit_depth, color_type, bytes)
        };

        for (rel, expected_w, expected_h) in [
            ("icons/32x32.png", 32, 32),
            ("icons/128x128.png", 128, 128),
            ("icons/128x128@2x.png", 256, 256),
            ("icons/icon.png", 512, 512),
        ] {
            let (w, h, _, _, _) = read_png_ihdr(&manifest_dir.join(rel));
            assert_eq!(
                (w, h),
                (expected_w, expected_h),
                "unexpected size for {rel}"
            );
        }

        let (logo_w, logo_h, bit_depth, color_type, logo_bytes) =
            read_png_ihdr(&manifest_dir.join("../plugins/waylode/assets/logo.png"));
        assert_eq!((logo_w, logo_h), (256, 256));
        assert_eq!(bit_depth, 8, "plugin logo must be 8-bit");
        assert_eq!(color_type, 6, "plugin logo must be RGBA");

        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(&logo_bytes) {
            let _ = write!(digest, "{byte:02x}");
        }
        assert!(
            !RETIRED_PLUGIN_LOGO_SHA256S.contains(&digest.as_str()),
            "plugins/waylode/assets/logo.png still matches a retired legacy PNG ({digest})"
        );
    }

    #[test]
    fn session_host_routes_through_session_category_and_preserves_activity_heading() {
        assert_eq!(ACTIVITY_HEADING, "Waylode activity");
        assert_eq!(platform::SESSION_CATEGORY, "gitpulse-session");
        assert_eq!(crate::alerts::NATIVE_PREFIX, "gitpulse.session.");
    }

    struct MockWorkerOps {
        path: std::path::PathBuf,
        on_screen: std::cell::Cell<bool>,
        now: std::cell::Cell<i64>,
        minute: std::cell::Cell<u16>,
        prefs: std::cell::RefCell<Settings>,
        delivered_ids: std::cell::RefCell<Vec<String>>,
        settings_calls: std::cell::Cell<u64>,
        delivered_calls: std::cell::Cell<u64>,
        withdraw_calls: std::cell::Cell<u64>,
        auth_calls: std::cell::Cell<u64>,
        pending_calls: std::cell::Cell<u64>,
    }

    impl MockWorkerOps {
        fn new(path: std::path::PathBuf, prefs: Settings) -> Self {
            Self {
                path,
                on_screen: std::cell::Cell::new(true),
                now: std::cell::Cell::new(1_700_000_000),
                minute: std::cell::Cell::new(600),
                prefs: std::cell::RefCell::new(prefs),
                delivered_ids: std::cell::RefCell::new(Vec::new()),
                settings_calls: std::cell::Cell::new(0),
                delivered_calls: std::cell::Cell::new(0),
                withdraw_calls: std::cell::Cell::new(0),
                auth_calls: std::cell::Cell::new(0),
                pending_calls: std::cell::Cell::new(0),
            }
        }
    }

    impl WorkerOps for MockWorkerOps {
        fn profile_path(&self) -> Option<std::path::PathBuf> {
            Some(self.path.clone())
        }
        fn window_on_screen(&self) -> bool {
            self.on_screen.get()
        }
        fn unix_now(&self) -> Result<i64, WorkbenchError> {
            Ok(self.now.get())
        }
        fn settings(&self) -> Result<Settings, WorkbenchError> {
            self.settings_calls.set(self.settings_calls.get() + 1);
            Ok(self.prefs.borrow().clone())
        }
        fn delivered(&self) -> Result<Vec<String>, WorkbenchError> {
            self.delivered_calls.set(self.delivered_calls.get() + 1);
            Ok(self.delivered_ids.borrow().clone())
        }
        fn withdraw(&self, _delivered: &[String], _now: i64) -> Result<usize, WorkbenchError> {
            self.withdraw_calls.set(self.withdraw_calls.get() + 1);
            Ok(0)
        }
        fn authorization(&self) -> Result<String, WorkbenchError> {
            self.auth_calls.set(self.auth_calls.get() + 1);
            Ok("authorized".into())
        }
        fn local_minute(&self) -> Result<u16, WorkbenchError> {
            Ok(self.minute.get())
        }
        fn pending_list(&self, _minute: u16) -> Result<Vec<Notice>, WorkbenchError> {
            self.pending_calls.set(self.pending_calls.get() + 1);
            Ok(Vec::new())
        }
        fn deliver_notice(
            &self,
            _notice: &Notice,
            _minute: u16,
            _sound: bool,
        ) -> Result<Option<String>, WorkbenchError> {
            Ok(None)
        }
        fn set_authorization(&self, _authorization: String) {}
        fn set_error(&self, _message: String) {}
    }

    #[test]
    fn unchanged_idle_ticks_skip_sqlite_and_os_calls_while_events_and_commits_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE t(v INTEGER); INSERT INTO t(v) VALUES (1);",
        )
        .unwrap();
        drop(conn);

        let ops = MockWorkerOps::new(
            path.clone(),
            Settings {
                enabled: true,
                sound: true,
                background: true,
                quiet_start: None,
                quiet_end: None,
            },
        );
        let mut state = WorkerState::new(true);

        // Initial reconcile runs once.
        state.step(&ops, true);
        assert_eq!(ops.settings_calls.get(), 1);
        assert_eq!(ops.delivered_calls.get(), 1);
        assert_eq!(ops.auth_calls.get(), 1);
        assert_eq!(ops.pending_calls.get(), 1);

        // Consecutive unchanged idle ticks (Timeout -> forced=false) with no
        // tracked delivered banners must skip all SQLite and OS calls.
        for _ in 0..5 {
            state.step(&ops, false);
        }
        assert_eq!(ops.settings_calls.get(), 1);
        assert_eq!(ops.delivered_calls.get(), 1);
        assert_eq!(ops.withdraw_calls.get(), 0);
        assert_eq!(ops.auth_calls.get(), 1);
        assert_eq!(ops.pending_calls.get(), 1);

        // Event::Wake, Event::Activate, and Event::Snooze each reconcile
        // immediately (forced=true) even when workbench.sqlite is unchanged.
        for _event in [
            Event::Wake,
            Event::Activate("gitpulse.0123456789abcdef0123456789abcdef.event-1".into()),
            Event::Snooze("gitpulse.0123456789abcdef0123456789abcdef.event-1".into()),
        ] {
            let before_pending = ops.pending_calls.get();
            state.step(&ops, true);
            assert_eq!(ops.pending_calls.get(), before_pending + 1);
        }

        // External SQLite commit triggers reconciliation on the next idle tick.
        let external = rusqlite::Connection::open(&path).unwrap();
        external.execute("INSERT INTO t(v) VALUES (2)", []).unwrap();
        drop(external);
        let before_pending = ops.pending_calls.get();
        state.step(&ops, false);
        assert_eq!(
            ops.pending_calls.get(),
            before_pending + 1,
            "external commit must trigger reconciliation on next tick"
        );
    }

    #[test]
    fn background_false_blocks_when_hidden_and_deadlines_trigger_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(v INTEGER);")
            .unwrap();
        drop(conn);

        let ops = MockWorkerOps::new(
            path,
            Settings {
                enabled: true,
                sound: true,
                background: false,
                quiet_start: Some(22 * 60),
                quiet_end: Some(7 * 60),
            },
        );
        ops.minute.set(23 * 60); // inside quiet hours
        ops.on_screen.set(true);
        let mut state = WorkerState::new(true);

        state.step(&ops, true);
        assert_eq!(state.was_in_quiet_hours, Some(true));
        assert_eq!(
            state.wait_mode(&ops),
            WaitMode::Timeout(Duration::from_secs(5))
        );

        // When hidden with preferences.background == false and no tracked
        // delivered banners, wait_mode blocks until window show / Event.
        ops.on_screen.set(false);
        assert_eq!(state.wait_mode(&ops), WaitMode::BlockUntilEvent);

        // When window shows again, wait_mode resumes Timeout and quiet-hours
        // exit triggers reconciliation without any DB write.
        ops.on_screen.set(true);
        ops.minute.set(7 * 60 + 1); // outside quiet hours
        let before = ops.pending_calls.get();
        state.step(&ops, false);
        assert_eq!(
            ops.pending_calls.get(),
            before + 1,
            "leaving quiet hours must trigger reconciliation"
        );
        assert_eq!(state.was_in_quiet_hours, Some(false));

        // Snooze deadline reached triggers reconciliation without any DB write.
        state.snooze_deadline = Some(ops.now.get() + 60);
        state.step(&ops, false);
        assert_eq!(ops.pending_calls.get(), before + 1);
        ops.now.set(ops.now.get() + 60);
        state.step(&ops, false);
        assert_eq!(
            ops.pending_calls.get(),
            before + 2,
            "reaching snooze deadline must trigger reconciliation"
        );
    }
}
