// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which task a worktree is working on.
//!
//! A binding is not a setting stored in a config file — it is an *event*, and
//! it lives in the ledger with everything else. That choice buys two things a
//! settings file would not: the binding is timestamped, so a later audit can
//! say which task a commit was made under rather than which task the worktree
//! is bound to *now*; and it survives the same crash the rest of the history
//! survives.
//!
//! Resolution is "the most recent bind or unbind for this path wins". An
//! unbind is recorded rather than deleting the bind, for the same reason: the
//! work that happened while the binding held really did happen under it.
//!
//! That history is read two ways. [`binding_at`] is the live gate's question,
//! "what holds now". [`binding_as_of`] and [`BindingHistory`] answer "what held
//! at that moment", which is what a replayed event needs: a transcript call
//! from before a rebind is stamped with the task that was bound when it ran.
//! "What holds now" is ordered by insertion sequence within a ledger and the
//! as-of read by time; see "Worktree binding authority" in `ARCHITECTURE.md`,
//! which also says who may write a binding.

use super::{append, ActorKind, Draft, LedgerError, Outcome};

/// The action name a binding event carries.
pub const BIND: &str = "worktree.bind";
/// The action name an unbinding event carries.
pub const UNBIND: &str = "worktree.unbind";
/// A sibling worktree's bind, imported as history only. No binding read
/// matches this action, so it can never set a binding.
pub const BIND_IMPORTED: &str = "worktree.bind.imported";
/// A sibling worktree's unbind, imported as history only.
pub const UNBIND_IMPORTED: &str = "worktree.unbind.imported";

/// The authoritative action an imported binding action stands for; any other
/// action is its own base.
pub(super) fn base_action(action: &str) -> &str {
    match action {
        BIND_IMPORTED => BIND,
        UNBIND_IMPORTED => UNBIND,
        other => other,
    }
}

/// The history-only spelling of a bind or unbind action.
pub(super) fn imported_action(action: &str) -> Option<&'static str> {
    match action {
        BIND => Some(BIND_IMPORTED),
        UNBIND => Some(UNBIND_IMPORTED),
        _ => None,
    }
}

/// The error code for a checkout path that no longer exists on disk.
pub const MISSING_WORKTREE: &str = "missing_worktree";

/// The error code for a resolution Git never started, because the spawn gate
/// deferred it under load. A refusal to look, not a verdict on the checkout.
pub const DEFERRED_WORKTREE: &str = "deferred_worktree";

/// The authenticated repository-wide address behind one binding lookup.
///
/// The ledger and DevCouncil task store live at `anchor`; `worktree` remains
/// the checkout whose mutations the task constrains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingAddress {
    pub anchor: String,
    pub worktree: String,
}

struct FamilyAddress {
    address: BindingAddress,
    members: Vec<std::path::PathBuf>,
}

impl From<crate::engine::worktree::WorktreeFamily> for FamilyAddress {
    fn from(family: crate::engine::worktree::WorktreeFamily) -> Self {
        FamilyAddress {
            address: BindingAddress {
                anchor: family.anchor.to_string_lossy().into_owned(),
                worktree: family.worktree.to_string_lossy().into_owned(),
            },
            members: family.members,
        }
    }
}

/// The error code for a family resolution that failed with `message`.
///
/// One classifier for both halves of resolution — the metadata admission and
/// the `git worktree list` authentication — so a failure reads the same
/// whichever half caught it.
fn classify(repo_path: &str, worktree_path: &str, message: String) -> LedgerError {
    // A checkout that is no longer on disk is neither untrusted nor
    // broken: it was removed or moved. Named first and on its own,
    // because "could not resolve this worktree's task binding" read as
    // a policy failure and was rendered as a hard harness block on a
    // worktree that had simply been deleted. `try_exists` answers
    // `Ok(false)` only for a definite absence; a path that could not
    // be examined (permissions) is left to the codes below.
    if [repo_path, worktree_path]
        .iter()
        .any(|path| std::path::Path::new(path).try_exists().ok() == Some(false))
    {
        return LedgerError::new(MISSING_WORKTREE, message);
    }
    // Trust first, and not merely for tidiness: resolution runs Git,
    // so an untrusted checkout fails before anything about the
    // worktree has been examined. Reading that refusal as one of the
    // verdicts below would report a repository we never looked at as
    // one we looked at and rejected.
    let code = if crate::repository_trust::refused(&message) {
        "untrusted_worktree"
    } else if crate::engine::process::is_deferred_under_load(&message) {
        // The same shape as trust: Git never ran, because the spawn gate
        // declined to start it under load. Nothing about the worktree was
        // examined, so it is neither invalid nor unrelated, and asking
        // again once load falls may well answer.
        DEFERRED_WORKTREE
    } else if message.contains("does not belong")
        || message.contains("not registered")
        || message.contains("different repository")
    {
        "unrelated_worktree"
    } else {
        "invalid_worktree"
    };
    LedgerError::new(code, message)
}

/// The family address for a caller that writes the ledger or migrates it
/// (`bind`, `unbind`, `adopt_ledger`, the consolidating status): needs a
/// person's approval of the repository.
fn resolve_address(repo_path: &str, worktree_path: &str) -> Result<FamilyAddress, LedgerError> {
    crate::engine::worktree::resolve_worktree_family(repo_path, worktree_path)
        .map(FamilyAddress::from)
        .map_err(|message| classify(repo_path, worktree_path, message.into_message()))
}

/// [`resolve_address`] for a caller that only reads: an inert repository is
/// admitted too.
fn resolve_address_readonly(
    repo_path: &str,
    worktree_path: &str,
) -> Result<FamilyAddress, LedgerError> {
    crate::engine::worktree::resolve_worktree_family_git_safe(repo_path, worktree_path)
        .map(FamilyAddress::from)
        .map_err(|message| classify(repo_path, worktree_path, message.into_message()))
}

/// Admits the pair from metadata, or `Ok(None)` when no checkout of the
/// repository holds a ledger — so there is no binding to find, and nothing to
/// consolidate either.
///
/// That answer costs no Git: a binding is a ledger event, and the repository's
/// own metadata names every checkout a ledger could live in. Anything short
/// of that — a ledger somewhere, or a family the metadata cannot account for —
/// goes on to `git worktree list`, which alone authenticates membership. A
/// hand-written gitfile pointing into a repository with no ledger anywhere is
/// therefore answered "unbound" rather than "not registered": with no ledger,
/// no checkout of it is bound.
fn admit_with_ledger(
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<crate::engine::worktree::AdmittedPair>, LedgerError> {
    admit_with_ledger_by(
        repo_path,
        worktree_path,
        crate::engine::worktree::admit_worktree_pair,
    )
}

/// [`admit_with_ledger`] for the read-only binding lookup: an inert repository
/// is admitted too.
fn admit_with_ledger_readonly(
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<crate::engine::worktree::AdmittedPair>, LedgerError> {
    admit_with_ledger_by(
        repo_path,
        worktree_path,
        crate::engine::worktree::admit_worktree_pair_git_safe,
    )
}

fn admit_with_ledger_by(
    repo_path: &str,
    worktree_path: &str,
    admit: fn(
        &str,
        &str,
    ) -> Result<crate::engine::worktree::AdmittedPair, crate::ipc_error::CommandError>,
) -> Result<Option<crate::engine::worktree::AdmittedPair>, LedgerError> {
    let pair = admit(repo_path, worktree_path)
        .map_err(|message| classify(repo_path, worktree_path, message.into_message()))?;
    let no_ledger = pair.metadata_checkouts().is_some_and(|checkouts| {
        !checkouts
            .iter()
            .any(|checkout| super::is_initialised(&checkout.to_string_lossy()))
    });
    Ok((!no_ledger).then_some(pair))
}

fn authenticate(
    repo_path: &str,
    worktree_path: &str,
    pair: crate::engine::worktree::AdmittedPair,
) -> Result<FamilyAddress, LedgerError> {
    pair.authenticate()
        .map(FamilyAddress::from)
        .map_err(|message| classify(repo_path, worktree_path, message.into_message()))
}

fn address(repo_path: &str, worktree_path: &str) -> Result<BindingAddress, LedgerError> {
    let family = resolve_address(repo_path, worktree_path)?;
    super::consolidate_worktree_ledgers(&family.address.anchor, &family.members)?;
    Ok(family.address)
}

/// Repository-wide address for a checkout, used by the gate and ledger IPC so
/// writers and readers cannot choose different databases for sibling paths.
pub fn repository_address(repo_path: &str) -> Result<BindingAddress, LedgerError> {
    address(repo_path, repo_path)
}

/// [`repository_address`] for a read-only caller: the same anchor, without the
/// legacy consolidation, which imports rows into (and so creates) the anchor
/// database. Rows a sibling still holds are not visible through it, which a
/// read-only status says; running the migration to make the answer complete
/// is not a read's call to make.
pub fn repository_address_readonly(repo_path: &str) -> Result<BindingAddress, LedgerError> {
    resolve_address_readonly(repo_path, repo_path).map(|family| family.address)
}

/// Status is the one family entrypoint that can still return a useful object
/// when an old sibling ledger is unreadable. Reads and binding resolution fail
/// closed; status names the canonical destination and loudly marks it degraded.
#[cfg(test)]
pub(crate) fn repository_status(repo_path: &str) -> Result<super::LedgerStatus, LedgerError> {
    let family = resolve_address(repo_path, repo_path)?;
    match super::consolidate_worktree_ledgers(&family.address.anchor, &family.members) {
        Ok(_) => {
            let mut status = super::status(&family.address.anchor);
            super::set_history_only_bindings(
                &mut status,
                super::history_only_binding_count(&family.address.anchor),
            );
            note_history_only_bindings(&mut status);
            Ok(status)
        }
        Err(error) => {
            let mut status = super::status(&family.address.anchor);
            status.recording = false;
            status.recording_state = super::STATE_UNKNOWN.to_string();
            status.error = format!("legacy worktree ledger could not be consolidated: {error}");
            status.error_code = "legacy_migration_failed".to_string();
            super::set_history_only_bindings(
                &mut status,
                super::history_only_binding_count(&family.address.anchor),
            );
            Ok(status)
        }
    }
}

/// Combined status and event tail under one repository resolution and legacy
/// consolidation pass, backing `cmd_ledger_sync`.
pub(crate) fn repository_sync(
    repo_path: &str,
    cursor: i64,
    limit: u32,
    newest: bool,
) -> Result<super::LedgerSync, LedgerError> {
    let family = resolve_address(repo_path, repo_path)?;
    match super::consolidate_worktree_ledgers(&family.address.anchor, &family.members) {
        Ok(_) => {
            let mut status = super::status(&family.address.anchor);
            super::set_history_only_bindings(
                &mut status,
                super::history_only_binding_count(&family.address.anchor),
            );
            note_history_only_bindings(&mut status);
            let events = if newest {
                super::tail_newest(&family.address.anchor, cursor, limit)?
            } else {
                super::tail(&family.address.anchor, cursor, limit)?
            };
            Ok(super::LedgerSync { status, events })
        }
        Err(error) => {
            let mut status = super::status(&family.address.anchor);
            status.recording = false;
            status.recording_state = super::STATE_UNKNOWN.to_string();
            status.error = format!("legacy worktree ledger could not be consolidated: {error}");
            status.error_code = "legacy_migration_failed".to_string();
            super::set_history_only_bindings(
                &mut status,
                super::history_only_binding_count(&family.address.anchor),
            );
            Ok(super::LedgerSync {
                status,
                events: Vec::new(),
            })
        }
    }
}

/// Adopts the repository's ledger after its identity record refused it for
/// sitting in another directory than the one it was anchored in (a cross-device
/// move, a restore, a copy whose source is gone). A person's action: `confirm`
/// must be an approval the person gave, `actor` names who gave it, and the
/// caller has already checked repository trust. Returns the earlier locations
/// the ledger now accepts. See `anchor::adopt` for the rule and the audit row.
pub(crate) fn adopt_ledger(
    repo_path: &str,
    actor: &str,
    confirm: &dyn Fn(&[String]) -> bool,
) -> Result<Vec<String>, LedgerError> {
    let family = resolve_address(repo_path, repo_path)?;
    super::anchor::adopt(&family.address.anchor, actor, confirm)
}

/// [`repository_status`] for a caller that must not create or migrate anything.
///
/// Two things are skipped relative to the creating path: the legacy
/// consolidation (which *imports rows* into the anchor database, and is a
/// migration, not a read), and the open-to-probe in [`super::status`]. Both
/// were reachable from tools annotated `readOnlyHint: true`.
pub(crate) fn repository_status_readonly(
    repo_path: &str,
) -> Result<super::LedgerStatus, LedgerError> {
    let family = resolve_address_readonly(repo_path, repo_path)?;
    Ok(readonly_status_of(&family, Some(repo_path)))
}

/// Read-only freshness of `repo_path`'s ledger scoped to the currently active
/// members of its authenticated worktree family.
pub(crate) fn repository_freshness_readonly(
    repo_path: &str,
) -> Result<super::Freshness, LedgerError> {
    let family = resolve_address_readonly(repo_path, repo_path)?;
    let keys = family_member_keys(&family, Some(repo_path));
    if keys.is_empty() {
        Ok(super::freshness_readonly(&family.address.anchor))
    } else {
        Ok(super::freshness::freshness_readonly_for_members(
            &family.address.anchor,
            &keys,
        ))
    }
}

fn family_member_keys(
    family: &FamilyAddress,
    raw_repo_path: Option<&str>,
) -> std::collections::HashSet<String> {
    use std::path::Path;
    if family.members.is_empty() {
        return std::collections::HashSet::new();
    }
    let anchor = Path::new(&family.address.anchor);
    let named = [anchor, Path::new(&family.address.worktree)];
    family
        .members
        .iter()
        .map(|member| -> &Path { member.as_ref() })
        .chain(named)
        .chain(raw_repo_path.map(Path::new))
        .flat_map(|worktree| super::WorktreeKey::of(anchor, worktree).spellings())
        .collect()
}

fn readonly_status_of(family: &FamilyAddress, raw_repo_path: Option<&str>) -> super::LedgerStatus {
    let mut status = super::status_readonly(&family.address.anchor);
    if status.recording_state == super::STATE_READABLE {
        let keys = family_member_keys(family, raw_repo_path);
        if !keys.is_empty() {
            status.freshness =
                super::freshness::freshness_readonly_for_members(&family.address.anchor, &keys);
        }
    }
    // A repository whose siblings still carry pre-consolidation ledgers has
    // rows this read cannot see. Saying so beats silently under-reporting, and
    // beats running the migration from a read to make the number right.
    if status.recording_state == super::STATE_READABLE && legacy_unconsolidated(family) {
        status.error = LEGACY_UNCONSOLIDATED_MESSAGE.to_string();
        status.error_code = LEGACY_UNCONSOLIDATED_CODE.to_string();
    }
    note_history_only_bindings(&mut status);
    status
}

/// The `error_code` of a ledger holding sibling bind/unbind rows as history only.
pub(crate) const HISTORY_ONLY_BINDINGS_CODE: &str = "binding_rows_history_only";

/// The `error_code` of a ledger whose history-only binding count could not be read.
pub(crate) const HISTORY_ONLY_UNKNOWN_CODE: &str = "binding_rows_unchecked";

/// Says how many sibling bind/unbind rows were imported as history only: a
/// binding that did not take effect must not do so silently.
///
/// The error slot takes the notice when it is free or holds only the
/// legacy-unconsolidated caveat (which the message then keeps); a real failure
/// keeps the slot. The count is also its own field
/// (`LedgerStatus::history_only_bindings`, set by the caller), so it reaches
/// every surface next to a failure.
fn note_history_only_bindings(status: &mut super::LedgerStatus) {
    let count = status.history_only_bindings;
    // A count that could not be read is not a zero: say the check failed rather
    // than staying quiet as if there were nothing to report.
    let (notice, code) = if status.history_only_bindings_unknown {
        (
            "the count of bind/unbind rows written by sibling worktrees and kept as history \
             only could not be checked: the ledger could not be read for it. Do not read its \
             0 as none."
                .to_string(),
            HISTORY_ONLY_UNKNOWN_CODE,
        )
    } else if count == 0 {
        return;
    } else {
        (
            format!(
                "{count} bind/unbind row(s) written by sibling worktrees were kept as history only: \
                 only GitPulse and the bind/unbind commands writing the primary ledger can set a \
                 binding, so those rows set none. Rebind the worktree in GitPulse if one was meant."
            ),
            HISTORY_ONLY_BINDINGS_CODE,
        )
    };
    match status.error_code.as_str() {
        "" => {
            status.error = notice;
            status.error_code = code.to_string();
        }
        LEGACY_UNCONSOLIDATED_CODE => {
            status.error = format!("{notice} {}", status.error);
            status.error_code = code.to_string();
        }
        _ => {}
    }
}

/// The `error_code` of a read that cannot see rows a sibling worktree's own
/// ledger still holds.
pub(crate) const LEGACY_UNCONSOLIDATED_CODE: &str = "legacy_ledger_unconsolidated";

/// What that read says about itself. One text for every surface that carries
/// the caveat: the status facets, the ledger tool and the ledger resource.
pub(crate) const LEGACY_UNCONSOLIDATED_MESSAGE: &str =
    "a sibling worktree still holds its own ledger; open this repository in GitPulse to \
     consolidate. Events recorded there are not included here.";

/// Whether a member of the family other than the anchor still holds
/// unconsolidated events in its own ledger, which the read-only paths do not
/// consolidate. Siblings already imported in `ledger_family_imports` (or empty)
/// return `false` even when their sqlite file remains on disk.
fn legacy_unconsolidated(family: &FamilyAddress) -> bool {
    super::has_unconsolidated_legacy_events(&family.address.anchor, &family.members).unwrap_or(true)
}

/// [`repository_address_readonly`] with the legacy-unconsolidated caveat, from
/// the one family resolution: `Some` carries [`LEGACY_UNCONSOLIDATED_MESSAGE`]
/// when rows exist that the anchor's ledger does not include.
pub(crate) fn repository_read_target(
    repo_path: &str,
) -> Result<(BindingAddress, Option<&'static str>), LedgerError> {
    let family = resolve_address_readonly(repo_path, repo_path)?;
    let caveat = legacy_unconsolidated(&family).then_some(LEGACY_UNCONSOLIDATED_MESSAGE);
    Ok((family.address, caveat))
}

fn validate_task(anchor: &str, task_id: &str) -> Result<(), LedgerError> {
    if task_id.trim().is_empty() {
        return Err(LedgerError::new(
            "no_task",
            "a binding must name a task; use unbind() to clear one",
        ));
    }
    if task_id.contains('\0') || task_id.chars().any(char::is_control) {
        return Err(LedgerError::new(
            "invalid_task",
            "a binding task id cannot contain control characters",
        ));
    }
    if super::redact::text(task_id) != task_id {
        return Err(LedgerError::new(
            "sensitive_task",
            "a binding task id cannot contain credential-shaped data",
        ));
    }

    // Repositories without DevCouncil are allowed to carry a future/external
    // task label. Once its store exists, however, that store is authoritative:
    // accepting an unknown id would make the UI claim a scope the gate cannot
    // load, silently falling back to an unbound posture.
    if !crate::tasks::store_path(anchor).exists() {
        return Ok(());
    }
    match crate::tasks::scope(anchor, task_id) {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(LedgerError::new(
            "unknown_task",
            format!("DevCouncil task '{task_id}' does not exist in this repository"),
        )),
        Err(error) => Err(LedgerError::new(
            "task_store_failed",
            format!("could not verify DevCouncil task '{task_id}': {error}"),
        )),
    }
}

/// Binds `worktree_path` to `task_id`, recording it as an event.
pub fn bind(repo_path: &str, worktree_path: &str, task_id: &str) -> Result<i64, LedgerError> {
    bind_with(repo_path, worktree_path, task_id, |_| None)
}

/// [`bind`] that runs `before` once the pair is resolved and the task
/// validated, and records the `detail_json` it returns on the bind row.
///
/// For work that must precede the row, such as catching up what happened under
/// the old binding. `before` runs with no ledger lock held, and whatever it
/// does, the bind is written.
pub fn bind_with(
    repo_path: &str,
    worktree_path: &str,
    task_id: &str,
    before: impl FnOnce(&BindingAddress) -> Option<String>,
) -> Result<i64, LedgerError> {
    let address = address(repo_path, worktree_path)?;
    validate_task(&address.anchor, task_id)?;
    let detail_json = before(&address);
    let anchor = address.anchor.clone();
    let row = append(Draft {
        repo_path: address.anchor,
        worktree_path: Some(address.worktree.clone()),
        task_id: Some(task_id.to_string()),
        action: BIND.to_string(),
        object: Some(address.worktree),
        actor_kind: Some(ActorKind::Human),
        outcome: Some(Outcome::Ok),
        detail_json,
        ..Default::default()
    })?;
    close_fresh_family_window(&anchor);
    Ok(row)
}

/// The row is written: if this write created the family's ledger, no sibling
/// ledger can be a legacy one, so record that. A failure leaves the window open
/// (and is logged); it never undoes the binding.
fn close_fresh_family_window(anchor: &str) {
    if let Err(error) = super::settle_fresh_family(anchor) {
        log::warn!(target: "ledger", "could not record the family's initial pass: {error}");
    }
}

/// Clears whatever `worktree_path` was bound to.
pub fn unbind(repo_path: &str, worktree_path: &str) -> Result<i64, LedgerError> {
    unbind_with(repo_path, worktree_path, |_| None)
}

/// [`unbind`] with the same `before` hook as [`bind_with`].
pub fn unbind_with(
    repo_path: &str,
    worktree_path: &str,
    before: impl FnOnce(&BindingAddress) -> Option<String>,
) -> Result<i64, LedgerError> {
    let address = address(repo_path, worktree_path)?;
    let detail_json = before(&address);
    let anchor = address.anchor.clone();
    let row = append(Draft {
        repo_path: address.anchor,
        worktree_path: Some(address.worktree.clone()),
        action: UNBIND.to_string(),
        object: Some(address.worktree),
        actor_kind: Some(ActorKind::Human),
        outcome: Some(Outcome::Ok),
        detail_json,
        ..Default::default()
    })?;
    close_fresh_family_window(&anchor);
    Ok(row)
}

/// What the ledger holds for one worktree by its place, read while git still has
/// it there, for [`BeforeMove::follow`].
pub(crate) struct BeforeMove {
    anchor: String,
    keys: Vec<String>,
    /// Its task, and the spelling of the old place that is bound to it.
    bound: Option<(String, String)>,
}

/// `None` when the repository has no ledger. `places` are the spellings of the
/// worktree's place.
pub(crate) fn before_move(
    repo_path: &str,
    places: &[String],
) -> Result<Option<BeforeMove>, LedgerError> {
    let anchor = repository_address_readonly(repo_path)?.anchor;
    if !super::is_initialised(&anchor) {
        return Ok(None);
    }
    let root = std::path::Path::new(&anchor);
    let mut keys: Vec<String> = places
        .iter()
        .flat_map(|place| super::WorktreeKey::of(root, std::path::Path::new(place)).spellings())
        .collect();
    keys.sort();
    keys.dedup();
    let mut bound = None;
    for place in places {
        let address = BindingAddress {
            anchor: anchor.clone(),
            worktree: place.clone(),
        };
        if let Some(found) = binding_at(&address)? {
            bound = Some((found.task_id, place.clone()));
            break;
        }
    }
    Ok(Some(BeforeMove {
        anchor,
        keys,
        bound,
    }))
}

impl BeforeMove {
    /// Gives the worktree now at `worktree_path` what was kept for its old
    /// place. The binding is recorded again rather than rewritten, and the old
    /// place is unbound: a worktree made there later is a new one.
    pub(crate) fn follow(&self, worktree_path: &str) -> Result<(), LedgerError> {
        super::rekey_worktree(
            &self.anchor,
            &self.keys,
            std::path::Path::new(worktree_path),
        )?;
        let Some((task, old)) = &self.bound else {
            return Ok(());
        };
        bind_with(&self.anchor, worktree_path, task, |_| {
            Some(serde_json::json!({ "moved_from": old }).to_string())
        })?;
        append(Draft {
            repo_path: self.anchor.clone(),
            worktree_path: Some(old.clone()),
            action: UNBIND.to_string(),
            object: Some(old.clone()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            detail_json: Some(serde_json::json!({ "moved_to": worktree_path }).to_string()),
            ..Default::default()
        })?;
        Ok(())
    }
}

/// The task `worktree_path` is bound to, if any.
///
/// Finds the newest bind/unbind naming this path with one indexed query.
/// Precedence is insertion order in the anchor ledger. Legacy sibling rows are
/// placed in that order when imported (older ones lose to newer ones by their
/// `(ts_utc, ulid)` key), and a sibling's post-anchor rows are not bindings.
pub fn resolve(repo_path: &str, worktree_path: &str) -> Result<Option<String>, LedgerError> {
    Ok(resolve_binding(repo_path, worktree_path)?.map(|binding| binding.task_id))
}

/// [`resolve`] for a read-only tool (`waylode_change_context`). A repository a
/// person approved resolves exactly as [`resolve`] does; an inert one (Git and
/// reads only) is resolved by the lookup that never consolidates or creates
/// anything, because [`resolve`] migrates legacy sibling ledgers.
pub fn resolve_for_read(
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<String>, LedgerError> {
    if crate::repository_trust::require(std::path::Path::new(repo_path)).is_ok() {
        return resolve(repo_path, worktree_path);
    }
    Ok(resolve_binding_readonly(repo_path, worktree_path)?.map(|binding| binding.task_id))
}

/// A resolved binding together with the authenticated locations it connects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedBinding {
    pub task_id: String,
    pub anchor: String,
    pub worktree: String,
}

/// Resolves a binding for a family whose own ledger does not exist yet: the
/// newest bind or unbind across the siblings' old ledgers, read-only. A legacy
/// binding must still be enforced after an upgrade, but resolving it is a
/// read, and a read must not create or migrate the family ledger.
fn newest_sibling_binding(family: FamilyAddress) -> Result<Option<ResolvedBinding>, LedgerError> {
    let stored_worktree = super::redact::text(&family.address.worktree);
    let mut newest: Option<super::NewestBinding> = None;
    for member in &family.members {
        let member = member.to_string_lossy();
        if member.as_ref() == family.address.anchor || !super::is_initialised(&member) {
            continue;
        }
        let found =
            super::newest_binding_readonly(&member, &family.address.worktree, &stored_worktree)?;
        if let Some(found) = found {
            if newest.as_ref().is_none_or(|(key, _)| found.0 > *key) {
                newest = Some(found);
            }
        }
    }
    Ok(newest
        .and_then(|(_, task)| task)
        .map(|task_id| ResolvedBinding {
            task_id,
            anchor: family.address.anchor,
            worktree: family.address.worktree,
        }))
}

pub(crate) fn resolve_binding(
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<ResolvedBinding>, LedgerError> {
    let Some(pair) = admit_with_ledger(repo_path, worktree_path)? else {
        return Ok(None);
    };
    let family = authenticate(repo_path, worktree_path, pair)?;
    // A ledger only in a sibling checkout is read where it is: consolidating
    // would create the anchor database to import it into, and resolving a
    // binding is a read.
    if !super::is_initialised(&family.address.anchor) {
        return newest_sibling_binding(family);
    }
    super::consolidate_worktree_ledgers(&family.address.anchor, &family.members)?;
    binding_at(&family.address)
}

/// The binding at an address [`repository_address`] already resolved and
/// consolidated.
///
/// The app's gate resolves the family once per gated action and hands that one
/// answer to both the scope lookup and the ledger row it records, rather than
/// resolving it again for each.
pub(crate) fn binding_at(address: &BindingAddress) -> Result<Option<ResolvedBinding>, LedgerError> {
    // A binding *is* a ledger event, so a repository with no ledger has none —
    // and scanning for one would open the database, which creates it. That put
    // `.devcouncil/` into a fresh checkout on a `gitpulse_change_context` call,
    // a tool annotated `readOnlyHint: true`. `Ok(None)` here is the same answer
    // the scan would have reached, without the side effect.
    if !super::is_initialised(&address.anchor) {
        return Ok(None);
    }
    let stored_worktree = super::redact::text(&address.worktree);
    // Imported rows receive new integer cursors in the anchor database, and the
    // import itself decides whether a legacy row outranks the one in force
    // (`import_legacy_page`), so the newest by insertion is the answer.
    let newest = super::latest_binding(&address.anchor, &address.worktree, &stored_worktree)?;
    Ok(newest.flatten().map(|task_id| ResolvedBinding {
        task_id,
        anchor: address.anchor.clone(),
        worktree: address.worktree.clone(),
    }))
}

/// Resolves task bindings for multiple worktrees against an anchor that
/// [`repository_address`] has already authenticated and consolidated.
///
/// Costs zero extra Git processes and one SQLite connection pass for the whole
/// batch. Unbound worktrees are omitted from the returned map.
pub(crate) fn resolve_bindings_at_anchor(
    anchor: &str,
    worktree_paths: &[String],
) -> Result<std::collections::HashMap<String, String>, LedgerError> {
    if worktree_paths.is_empty() || !super::is_initialised(anchor) {
        return Ok(std::collections::HashMap::new());
    }
    let batch: Vec<(String, String, String)> = worktree_paths
        .iter()
        .map(|path| {
            let canonical = std::fs::canonicalize(path)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| path.clone());
            let stored = super::redact::text(&canonical);
            (path.clone(), canonical, stored)
        })
        .collect();
    super::latest_bindings_batch(anchor, &batch)
}

/// What held for a worktree at a moment, as far as the ledger can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskAtTime {
    /// The newest bind at or before the moment names this task.
    Bound(String),
    /// The newest row at or before the moment is an unbind: a decided state
    /// with no task.
    Unbound,
    /// Nothing decides it: no bind or unbind at or before the moment, a
    /// moment that is not trusted or not exact enough, or a history that could
    /// not be read. Never the binding that holds now.
    Unresolved,
}

impl TaskAtTime {
    /// The task, for a [`TaskAtTime::Bound`] moment.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            TaskAtTime::Bound(task) => Some(task),
            _ => None,
        }
    }

    /// The `task_basis` an event records: `bound`, `unbound` or `unresolved`.
    pub fn basis(&self) -> &'static str {
        match self {
            TaskAtTime::Bound(_) => "bound",
            TaskAtTime::Unbound => "unbound",
            TaskAtTime::Unresolved => "unresolved",
        }
    }
}

/// The binding at `address` as of `at_ms` (epoch milliseconds): the newest bind
/// or unbind inserted last among those stamped at or before it. A row exactly
/// at `at_ms` counts. Ordered by insertion like [`binding_at`], which this
/// agrees with at any moment after the last row.
///
/// One indexed query for one question. A pass with many calls to answer reads
/// [`BindingHistory`] once instead.
pub fn binding_as_of(address: &BindingAddress, at_ms: u64) -> Result<TaskAtTime, LedgerError> {
    if !super::is_initialised(&address.anchor) {
        return Ok(TaskAtTime::Unresolved);
    }
    let stored_worktree = super::redact::text(&address.worktree);
    let found = super::binding_as_of(
        &address.anchor,
        &address.worktree,
        &stored_worktree,
        &super::ids::iso8601_utc(at_ms),
    )?;
    Ok(match found {
        Some(Some(task)) => TaskAtTime::Bound(task),
        Some(None) => TaskAtTime::Unbound,
        None => TaskAtTime::Unresolved,
    })
}

/// One worktree's bind and unbind rows, read once, answering "what held at
/// this moment" for any number of moments.
///
/// "Held at a moment" follows the same order as the live gate
/// (`binding_order!` in the ledger, insertion order): the row inserted last
/// among those stamped at or before the moment. So the history and the gate
/// cannot name different tasks, and a stepped-back clock reorders neither.
///
/// Departed worktrees resolve from their own path's rows with no family
/// authentication: a bind row exists only for a path that was authenticated
/// when it was bound, so this widens whose events can be attributed, not
/// who can act.
#[derive(Debug, Clone, Default)]
pub struct BindingHistory {
    /// Oldest insertion first.
    rows: Vec<super::BindingRow>,
    /// `suffix_min[i]` is the smallest `ts_utc` among `rows[i..]`. It never
    /// decreases with `i`, so the last row stamped at or before a moment is
    /// found by one binary search.
    suffix_min: Vec<String>,
    /// Every row's `ts_utc`, ascending, for the reflog's whole-second check.
    by_time: Vec<String>,
    /// The read failed: every answer is `Unresolved`.
    unreadable: bool,
}

/// The spelling [`bind`] stores a worktree's path under: the canonical one,
/// `\\?\C:\...` on Windows. A caller that holds the plain spelling a transcript
/// or a shell reported (`C:\...`, `C:/...`) reads the rows the bind wrote only
/// when asking for this one. A worktree that has been removed cannot be
/// canonicalised, so its canonical spelling is derived from the text. Elsewhere
/// a path has one spelling and is returned as given.
fn bound_spelling(worktree: &str) -> String {
    if !cfg!(windows) {
        return worktree.to_string();
    }
    let canonical = super::canonical_repo(worktree);
    verbatim_spelling(&canonical).unwrap_or(canonical)
}

/// `path` as `std::fs::canonicalize` spells it on Windows: `\\?\C:\dir` for a
/// drive path, `\\?\UNC\server\share` for a share, with `\` for every
/// separator. `None` for a path that is already verbatim, a device path, or
/// not absolute: those have no other spelling to derive.
fn verbatim_spelling(path: &str) -> Option<String> {
    if path.starts_with(r"\\?\") {
        return None;
    }
    let text = path.replace('/', "\\");
    if let Some(share) = text.strip_prefix(r"\\") {
        let device = share.starts_with(".\\") || share.starts_with('?');
        return (!share.is_empty() && !device).then(|| format!(r"\\?\UNC\{share}"));
    }
    let bytes = text.as_bytes();
    let is_drive_path = bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && bytes.get(2) == Some(&b'\\');
    if !is_drive_path {
        return None;
    }
    let trimmed = if text.len() > 3 {
        text.trim_end_matches('\\')
    } else {
        &text
    };
    Some(format!(r"\\?\{trimmed}"))
}

impl BindingHistory {
    fn from_rows(rows: Vec<super::BindingRow>) -> Self {
        let mut suffix_min: Vec<String> = Vec::with_capacity(rows.len());
        for row in rows.iter().rev() {
            let smallest = match suffix_min.last() {
                Some(later) if later < &row.ts_utc => later.clone(),
                _ => row.ts_utc.clone(),
            };
            suffix_min.push(smallest);
        }
        suffix_min.reverse();
        let mut by_time: Vec<String> = rows.iter().map(|row| row.ts_utc.clone()).collect();
        by_time.sort_unstable();
        Self {
            rows,
            suffix_min,
            by_time,
            unreadable: false,
        }
    }

    /// The history of `worktree` in the ledger at `anchor`. A repository with
    /// no ledger has none, and is not created by asking.
    pub fn load(anchor: &str, worktree: &str) -> Result<Self, LedgerError> {
        if !super::is_initialised(anchor) {
            return Ok(Self::default());
        }
        let stored_worktree = super::redact::text(worktree);
        Ok(Self::from_rows(super::binding_history(
            anchor,
            &bound_spelling(worktree),
            &stored_worktree,
        )?))
    }

    /// A history that could not be read: it decides nothing.
    pub const fn unreadable() -> Self {
        Self {
            rows: Vec::new(),
            suffix_min: Vec::new(),
            by_time: Vec::new(),
            unreadable: true,
        }
    }

    /// What held at `at_ms`, exact to the millisecond.
    pub fn as_of(&self, at_ms: u64) -> TaskAtTime {
        // Nothing to order against: most worktrees were never bound, and this
        // runs once per call of a corpus.
        if self.unreadable || self.rows.is_empty() {
            return TaskAtTime::Unresolved;
        }
        let at = super::ids::iso8601_utc(at_ms);
        // The last row stamped at or before `at` is the last index whose
        // suffix still holds such a row.
        match self
            .suffix_min
            .partition_point(|smallest| smallest.as_str() <= at.as_str())
        {
            0 => TaskAtTime::Unresolved,
            newest => match &self.rows[newest - 1].task_id {
                Some(task) => TaskAtTime::Bound(task.clone()),
                None => TaskAtTime::Unbound,
            },
        }
    }

    /// What held at some moment of the whole second starting at `second_ms`,
    /// for a source that records only seconds (the reflog). A bind or unbind
    /// anywhere in `[second_ms, second_ms + 999]` leaves the order of the two
    /// undecidable, so it is `Unresolved`.
    pub fn as_of_second(&self, second_ms: u64) -> TaskAtTime {
        let from = super::ids::iso8601_utc(second_ms);
        let to = super::ids::iso8601_utc(second_ms.saturating_add(999));
        let start = self
            .by_time
            .partition_point(|ts| ts.as_str() < from.as_str());
        if self
            .by_time
            .get(start)
            .is_some_and(|ts| ts.as_str() <= to.as_str())
        {
            return TaskAtTime::Unresolved;
        }
        self.as_of(second_ms)
    }
}

/// [`resolve_binding`] for the agent hook, which must not write.
///
/// The hook is a fresh process on every Bash call and every file edit an
/// agent makes, so whatever this costs is paid per tool call. It answers the
/// same question with the same fail-closed outcomes — missing, untrusted,
/// unrelated or invalid checkouts, a foreign row, an unreadable ledger — but:
///
/// * a repository with no ledger in any checkout costs no Git at all;
/// * the ledger is read through a read-only connection: no directory or file
///   chmod, no WAL or synchronous pragma, no schema DDL, no cached handle;
/// * legacy sibling ledgers are never migrated from here. If one holds an
///   unimported row the import would keep as a bind or unbind, the binding
///   cannot be ruled out, so the lookup refuses (`legacy_ledger_unconsolidated`)
///   until GitPulse — which consolidates whenever it resolves the repository —
///   has run there. Unimported rows that cannot set a binding (anything but a
///   bind or unbind, or one the import keeps as history only) do not refuse:
///   the anchor already holds the answer consolidation would give.
pub(crate) fn resolve_binding_readonly(
    repo_path: &str,
    worktree_path: &str,
) -> Result<Option<ResolvedBinding>, LedgerError> {
    let Some(pair) = admit_with_ledger_readonly(repo_path, worktree_path)? else {
        return Ok(None);
    };
    let family = authenticate(repo_path, worktree_path, pair)?;
    if let Some(source) =
        super::unconsolidated_legacy_ledger(&family.address.anchor, &family.members)?
    {
        return Err(LedgerError::new(
            "legacy_ledger_unconsolidated",
            format!(
                "the worktree ledger at {} holds bind/unbind history not yet consolidated \
                 into this repository's ledger, so its task binding cannot be ruled out; open this \
                 repository in GitPulse to consolidate it",
                source.display()
            ),
        ));
    }
    let address = family.address;
    if !super::is_initialised(&address.anchor) {
        return Ok(None);
    }
    let stored_worktree = super::redact::text(&address.worktree);
    let newest =
        super::latest_binding_readonly(&address.anchor, &address.worktree, &stored_worktree)?;
    Ok(newest.flatten().map(|task_id| ResolvedBinding {
        task_id,
        anchor: address.anchor,
        worktree: address.worktree,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::ledger::tail;
    use crate::test_support::git_in;

    fn git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp repository");
        git_in(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join("seed.txt"), "seed").expect("seed repository");
        git_in(dir.path(), &["add", "seed.txt"]);
        git_in(dir.path(), &["commit", "-m", "seed"]);
        dir
    }

    fn linked_worktree_named(repo: &std::path::Path, name: &str) -> (tempfile::TempDir, String) {
        let parent = tempfile::tempdir().expect("worktree parent");
        let path = parent.path().join(name);
        git_in(
            repo,
            &[
                "worktree",
                "add",
                "--detach",
                path.to_str().expect("utf8 worktree path"),
            ],
        );
        crate::test_support::trust_repo(&path);
        let canonical = path
            .canonicalize()
            .expect("canonical worktree")
            .to_string_lossy()
            .into_owned();
        (parent, canonical)
    }

    fn linked_worktree(repo: &std::path::Path) -> (tempfile::TempDir, String) {
        linked_worktree_named(repo, "task-worktree")
    }

    fn repo() -> (tempfile::TempDir, String) {
        let dir = git_repo();
        let path = dir.path().to_str().unwrap().to_string();
        (dir, path)
    }

    fn note(repo: &str) -> crate::ledger::Draft {
        crate::ledger::Draft {
            repo_path: repo.to_owned(),
            action: "test.note".to_owned(),
            ..Default::default()
        }
    }

    fn unfinished(why: &str) -> crate::ledger::freshness::CatchUpRecord {
        crate::ledger::freshness::CatchUpRecord {
            truncated: true,
            error: why.to_owned(),
            ..Default::default()
        }
    }

    /// A repository with a portable id: its worktrees' keys are not digests of
    /// their paths. A pass that did not finish in a live worktree is said; one
    /// of a worktree that is gone is not held against the others.
    #[test]
    fn an_unfinished_pass_is_reported_for_live_worktrees_of_a_repository_with_an_id() {
        let (_dir, path) = repo();
        let (_parent, live) = linked_worktree_named(std::path::Path::new(&path), "live");
        let (_other, gone) = linked_worktree_named(std::path::Path::new(&path), "gone");
        crate::portable_repo_id::ensure_for_checkout(std::path::Path::new(&path)).unwrap();
        let anchor = resolve_address(&path, &path).unwrap().address.anchor;
        let root = std::path::Path::new(&anchor);
        let key = crate::ledger::WorktreeKey::of(root, std::path::Path::new(&live));
        assert!(key.legacy.is_some(), "{key:?}");
        crate::ledger::append(note(&anchor)).unwrap();
        let now = crate::ledger::ids::now_millis();
        let record = |worktree: &str, why: &str| {
            crate::ledger::freshness::record_catch_up(&anchor, worktree, &unfinished(why), now)
                .unwrap();
        };
        record(&gone, "the gone one");
        git_in(root, &["worktree", "remove", "--force", &gone]);
        let covered = repository_freshness_readonly(&path)
            .unwrap()
            .catch_up
            .unwrap();
        assert!(!covered.truncated, "{covered:?}");
        assert_eq!(covered.stale_worktrees, 1, "{covered:?}");
        record(&live, "the live one");
        let covered = repository_freshness_readonly(&path)
            .unwrap()
            .catch_up
            .unwrap();
        assert!(covered.truncated, "{covered:?}");
        assert!(covered.error.contains("the live one"), "{covered:?}");
    }

    /// Progress recorded before a repository had its portable id is found and
    /// carried on afterwards, by every reader and writer of the per-worktree
    /// tables, whether or not the rows were moved in one go in between.
    #[test]
    fn progress_survives_the_change_to_portable_worktree_keys() {
        for moved_at_once in [false, true] {
            let (_dir, path) = repo();
            let (_parent, lane) = linked_worktree_named(std::path::Path::new(&path), "lane");
            let root = std::path::Path::new(&path);
            let advance = |file: &str, from: Option<u64>, to: u64| {
                let advance = crate::ledger::TranscriptAdvance {
                    file_key: file.to_owned(),
                    from,
                    to,
                    fingerprint: None,
                    parser_state: None,
                    drafts: vec![note(&path)],
                };
                crate::ledger::advance_transcripts(&path, &lane, vec![advance]).unwrap()
            };
            let mark = |unix: i64| crate::ledger::ReflogWatermark {
                unix,
                oid: "a".repeat(40),
                msg_hash: "h".to_owned(),
                ordinal: 0,
            };
            let settle = |unix: i64| {
                let row = crate::ledger::ReflogRow {
                    draft: None,
                    ordinal: 0,
                    mark: mark(unix),
                    untimed: false,
                };
                crate::ledger::record_reflog_batch(&path, &lane, "HEAD", vec![row]).unwrap();
            };
            let watermark = || crate::ledger::reflog_watermark(&path, &lane, "HEAD").unwrap();
            let progress = || crate::ledger::transcript_progress(&path, &lane).unwrap();

            assert_eq!(advance("f", None, 10), 1);
            settle(1);
            crate::ledger::freeze_transcript_baseline(&path, &lane, "2026-01-01").unwrap();

            crate::portable_repo_id::ensure_for_checkout(root).unwrap();
            if moved_at_once {
                crate::ledger::migrate_ledger_to_portable(&path, &[std::path::Path::new(&lane)])
                    .unwrap();
            }
            assert_eq!(watermark(), Some(mark(1)));
            assert_eq!(progress().offsets.get("f"), Some(&10));
            assert_eq!(progress().baseline.as_deref(), Some("2026-01-01"));

            assert_eq!(advance("f", Some(10), 20), 1, "catch-up goes on");
            assert_eq!(advance("g", None, 5), 1);
            settle(2);
            assert_eq!(watermark(), Some(mark(2)));
            let now = progress();
            assert_eq!(now.offsets.get("f"), Some(&20));
            assert_eq!(now.offsets.get("g"), Some(&5));
            assert_eq!(
                crate::ledger::freeze_transcript_baseline(&path, &lane, "2027-01-01").unwrap(),
                "2026-01-01",
                "the first baseline stands"
            );
            crate::ledger::forget_transcripts(&path, &lane, &["f".to_owned()]).unwrap();
            assert_eq!(progress().offsets.len(), 1);
        }
    }

    /// Regression (ft-9cfa5374 adversarial review, medium): the `does not
    /// belong` verdict quotes the worktree path, and the deferral arm of
    /// `classify` is tested before the unrelated arm with a bare substring
    /// match, so a worktree whose path contains the gate's marker reads as a
    /// deferral. Expected `unrelated_worktree`; actual `deferred_worktree`.
    #[test]
    fn a_hostile_worktree_path_cannot_make_an_unrelated_verdict_read_as_deferred() {
        let (_dir, path) = repo();
        let message = format!(
            "Worktree '{path}/x deferred under load after 1s' does not belong to repository '{path}'"
        );
        let error = classify(&path, &path, message);
        assert_eq!(error.code, "unrelated_worktree", "{error}");
    }

    /// The messages the spawn gate produces when it declines to start Git, in
    /// every wording it has: shed at once (`0.000s`, background work) and
    /// refused after waiting out the rate budget (any duration).
    fn gate_deferrals() -> Vec<String> {
        use crate::engine::process::{refusal_message, Refusal};
        vec![
            refusal_message("git worktree", Refusal::Shed).into_message(),
            refusal_message(
                "git worktree",
                Refusal::Refused {
                    waited: std::time::Duration::from_millis(2_013),
                },
            )
            .into_message(),
            "git worktree deferred under load after 0.000s: background work is shed while the \
             git spawn rate budget is low"
                .to_string(),
        ]
    }

    /// A load-shed `git worktree list` is a refusal to look, not a verdict.
    #[test]
    fn a_deferred_resolution_is_not_reported_as_an_invalid_worktree() {
        let (_dir, path) = repo();
        for message in gate_deferrals() {
            let error = classify(&path, &path, message.clone());
            assert_eq!(error.code, DEFERRED_WORKTREE, "{message}");
            assert!(
                crate::engine::process::is_deferred_under_load(&error.message),
                "the cause stays in the message: {error}"
            );
        }
    }

    /// The sibling arms keep their codes: a deferral must not swallow a real
    /// verdict, and a verdict must not be mistaken for a deferral.
    #[test]
    fn real_verdicts_keep_their_codes_beside_the_deferral_code() {
        let (dir, path) = repo();
        assert_eq!(
            classify(&path, &path, "fatal: not a git repository".into()).code,
            "invalid_worktree"
        );
        assert_eq!(
            classify(
                &path,
                &path,
                "worktree does not belong to this repository".into()
            )
            .code,
            "unrelated_worktree"
        );
        // A timeout is the hang it says it is, never a deferral.
        assert_eq!(
            classify(&path, &path, "git worktree timed out after 5.000s".into()).code,
            "invalid_worktree"
        );
        // A path with nothing on disk is the absence it is, even when the
        // message that came with it was a deferral.
        let gone = dir.path().join("deleted-worktree");
        let gone = gone.to_str().expect("utf8 path");
        assert_eq!(
            classify(gone, gone, gate_deferrals().remove(0)).code,
            MISSING_WORKTREE
        );
    }

    /// End to end through the real resolver: a spawn gate that sheds the read
    /// yields the deferral code, and what the hook's scope lookup
    /// (`resolve_binding`, then `scope_for`'s match on `error.code`) sees is
    /// unchanged in kind: neither `untrusted_worktree` nor the missing-path
    /// code, so it still takes the same `_ =>` arm as before. The one visible
    /// difference is the bracketed code in the error's text.
    #[test]
    fn the_hooks_scope_lookup_still_sees_a_failure_it_does_not_special_case() {
        let (_dir, path) = repo();
        // Only a checkout whose repository holds a ledger reaches the
        // worktree listing (read in-process, behind the same gate as a spawn);
        // without one the lookup answers "unbound" from metadata, which is not
        // what this pins.
        bind(&path, &path, "TASK-1").unwrap();
        let (_linked_parent, linked) = linked_worktree(std::path::Path::new(&path));
        let error =
            crate::engine::process::with_forced_deferral(|| resolve_binding(&path, &linked))
                .expect_err("a shed read must not resolve");
        assert_eq!(error.code, DEFERRED_WORKTREE, "{error}");
        assert_ne!(error.code, "untrusted_worktree");
        assert_ne!(error.code, MISSING_WORKTREE);
        assert!(
            error
                .to_string()
                .contains("gix worktree list deferred under load"),
            "the text the hook shows still carries the gate's own sentence: {error}"
        );

        // The hook's own reading of that failure, end to end: the deferred
        // code reaches it unchanged and it still refuses exactly as before
        // (hard `task.scope_unavailable`, rendered as Deny). CARD 13's hook
        // half changes this; until it lands, this is the pinned behavior.
        let judged = crate::engine::process::with_forced_deferral(|| {
            crate::harness::check_command_in_scope(
                crate::harness::sidecar::Lane::Shared,
                &linked,
                "ls",
            )
        });
        assert_eq!(judged.verdict.rule, "task.scope_unavailable", "{judged:?}");
        assert_eq!(judged.verdict.severity, "hard", "{judged:?}");
        let output = crate::hooks::command_gate_decision(&judged);
        let hook = output
            .hook_specific_output
            .expect("a decision, not silence");
        assert_eq!(
            hook.permission_decision,
            Some(crate::hooks::PermissionDecision::Deny)
        );
        let reason = hook.permission_decision_reason.expect("a reason");
        assert!(reason.contains("task.scope_unavailable"), "{reason}");
        assert!(reason.contains("[deferred_worktree]"), "{reason}");
    }

    /// A checkout nobody let us open is not a broken checkout.
    ///
    /// Resolution runs Git, so an untrusted repository fails at admission —
    /// before a single fact about the worktree has been established. The
    /// classifier used to fall through to `invalid_worktree`, and the app's
    /// diagnostics duly told the user that six valid worktrees were invalid
    /// when the only thing wrong was that they had not been trusted yet.
    #[test]
    fn an_untrusted_checkout_is_not_reported_as_an_invalid_one() {
        let (dir, path) = repo();
        crate::repository_trust::revoke(&path).expect("revoke fixture trust");

        let error = repository_address(&path).expect_err("an untrusted checkout must not resolve");
        assert_eq!(
            error.code, "untrusted_worktree",
            "a refusal to look was reported as a verdict: {error}"
        );
        assert!(
            crate::repository_trust::refused(&error.message),
            "and it must still carry the refusal the user has to act on: {error}"
        );

        // The sibling arms still mean what they did: a directory that is not a
        // repository at all is `invalid_worktree` whether or not trust is in
        // play, so the new arm cannot be swallowing them.
        let plain = dir.path().join("not-a-repository");
        std::fs::create_dir(&plain).expect("plain directory");
        let invalid = repository_address(plain.to_str().expect("utf8 path"))
            .expect_err("a non-repository must not resolve");
        assert_eq!(invalid.code, "invalid_worktree", "{invalid}");

        // And a path with nothing on disk is the absence it is.
        let gone = dir.path().join("deleted-worktree");
        let missing = repository_address(gone.to_str().expect("utf8 path"))
            .expect_err("a missing path must not resolve");
        assert_eq!(missing.code, MISSING_WORKTREE, "{missing}");
        assert!(!gone.exists(), "resolving it must not create it");
    }

    #[test]
    fn zz_characterize_a_read_creates_the_state_directory() {
        let (dir, repo) = repo();
        let state = dir.path().join(".devcouncil");
        println!(
            "CHARACTERIZE before read: .devcouncil exists = {}",
            state.exists()
        );
        let status = repository_status(&repo).expect("status");
        println!(
            "CHARACTERIZE after repository_status: .devcouncil exists = {}, recording = {}",
            state.exists(),
            status.recording
        );
        let mut created: Vec<String> = std::fs::read_dir(&state)
            .map(|entries| {
                entries
                    .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        created.sort();
        println!("CHARACTERIZE files written into the repository: {created:?}");
    }

    #[test]
    fn an_unbound_worktree_resolves_to_nothing() {
        let (_d, repo) = repo();
        assert_eq!(resolve(&repo, &repo).unwrap(), None);
    }

    #[test]
    fn a_binding_resolves_to_its_task() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        assert_eq!(resolve(&repo, &repo).unwrap(), Some("TASK-1".into()));
    }

    #[test]
    fn the_newest_binding_wins() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        bind(&repo, &repo, "TASK-2").unwrap();
        assert_eq!(resolve(&repo, &repo).unwrap(), Some("TASK-2".into()));
    }

    #[test]
    fn unbinding_clears_it_without_erasing_the_history() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        unbind(&repo, &repo).unwrap();
        assert_eq!(resolve(&repo, &repo).unwrap(), None);

        // The bind is still on the record: work done while it held was done
        // under that task, and an unbind does not retract that.
        let events = tail(&repo, 0, 100).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].action, BIND);
        assert_eq!(events[0].task_id.as_deref(), Some("TASK-1"));
    }

    #[test]
    fn bindings_are_per_worktree() {
        let (main, repo) = repo();
        let (_parent, worktree) = linked_worktree(main.path());
        bind(&repo, &repo, "TASK-1").unwrap();
        bind(&repo, &worktree, "TASK-2").unwrap();
        unbind(&repo, &repo).unwrap();
        assert_eq!(resolve(&repo, &repo).unwrap(), None);
        assert_eq!(resolve(&repo, &worktree).unwrap(), Some("TASK-2".into()));
    }

    #[test]
    fn a_binding_must_name_a_task() {
        let (_d, repo) = repo();
        assert_eq!(bind(&repo, &repo, "").unwrap_err().code, "no_task");
    }

    #[test]
    fn resolution_survives_a_restart() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        super::super::tests_support::reset_registry_for(&repo);
        assert_eq!(resolve(&repo, &repo).unwrap(), Some("TASK-1".into()));
    }

    /// Resolution runs on every gated mutation and once per worktree per Work
    /// refresh. It paged the whole ledger, 1000 rows per query, holding the
    /// app-wide ledger lock for each page; it is one query now.
    #[test]
    fn a_binding_lookup_is_one_ledger_query_however_long_the_history() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        for i in 0..2500 {
            append(Draft {
                repo_path: repo.clone(),
                action: format!("git.commit{i}"),
                actor_kind: Some(ActorKind::Human),
                outcome: Some(Outcome::Ok),
                ..Default::default()
            })
            .unwrap();
        }
        let reads = || super::super::tests::LEDGER_READS.with(std::cell::Cell::get);
        let before = reads();
        assert_eq!(resolve(&repo, &repo).unwrap(), Some("TASK-1".into()));
        assert_eq!(reads() - before, 1, "one query, not one per 1000 rows");
    }

    /// The query must stay on its partial index: without it, every lookup is
    /// a scan of the whole events table under the ledger lock.
    #[test]
    fn the_binding_query_uses_its_index() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        let plan = super::super::with_conn(&repo, |conn| {
            let mut stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT action, task_id FROM events
                     WHERE action IN ('worktree.bind', 'worktree.unbind')
                       AND worktree_path IN (?1, ?2)
                     ORDER BY ts_utc DESC, ulid DESC
                     LIMIT 1",
                )
                .unwrap();
            let rows = stmt
                .query_map(rusqlite::params!["a", "b"], |row| row.get::<_, String>(3))
                .unwrap();
            Ok(rows.map(Result::unwrap).collect::<Vec<_>>().join(" | "))
        })
        .unwrap();
        assert!(plan.contains("idx_events_binding"), "{plan}");
        assert_eq!(
            (BIND, UNBIND),
            ("worktree.bind", "worktree.unbind"),
            "the query and the index spell these as literals"
        );
    }

    /// A row naming another repository refused every binding read when the
    /// lookup paged through `tail`; the single query keeps that refusal.
    #[test]
    fn a_foreign_row_still_refuses_binding_resolution() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        super::super::with_conn(&repo, |conn| {
            conn.execute(
                "UPDATE events SET repo_path = '/somewhere/else' WHERE id = (SELECT MIN(id) FROM events)",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        let error = resolve(&repo, &repo).expect_err("a foreign row refuses the read");
        assert_eq!(error.code, "repository_mismatch");
    }

    /// The foreign-row probe must seek the repository index. The `NOT IN` it
    /// replaced scanned the whole index on every gated mutation.
    #[test]
    fn the_foreign_row_probe_seeks_its_index() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        let plan = super::super::with_conn(&repo, |conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "EXPLAIN QUERY PLAN SELECT 1 FROM events WHERE {} LIMIT 1",
                    super::super::foreign_row_sql(3)
                ))
                .unwrap();
            let rows = stmt
                .query_map(rusqlite::params!["a", "b", "c"], |row| {
                    row.get::<_, String>(3)
                })
                .unwrap();
            Ok(rows.map(Result::unwrap).collect::<Vec<_>>().join(" | "))
        })
        .unwrap();
        assert!(plan.contains("SEARCH"), "{plan}");
        assert!(!plan.contains("SCAN"), "{plan}");
    }

    /// The probes cover both sides of the two spellings and the gap between
    /// them, not only paths that sort below the repository.
    #[test]
    fn a_foreign_row_sorting_after_the_repository_still_refuses() {
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        super::super::with_conn(&repo, |conn| {
            conn.execute(
                "UPDATE events SET repo_path = repo_path || '~elsewhere'
                 WHERE id = (SELECT MIN(id) FROM events)",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        let error = resolve(&repo, &repo).expect_err("a foreign row refuses the read");
        assert_eq!(error.code, "repository_mismatch");
    }

    #[test]
    fn resolution_pages_past_the_first_window() {
        // The newest binding is at the END of an append-only log, so a scan
        // that stopped after one page would return a stale task forever.
        let (_d, repo) = repo();
        bind(&repo, &repo, "TASK-1").unwrap();
        for i in 0..1200 {
            append(Draft {
                repo_path: repo.clone(),
                action: format!("git.commit{i}"),
                actor_kind: Some(ActorKind::Human),
                outcome: Some(Outcome::Ok),
                ..Default::default()
            })
            .unwrap();
        }
        bind(&repo, &repo, "TASK-2").unwrap();
        assert_eq!(resolve(&repo, &repo).unwrap(), Some("TASK-2".into()));
    }

    /// A caller must not be able to write a task binding for a path belonging
    /// to a different repository. That would make a UI selection in repo A
    /// manufacture policy context for repo B.
    #[test]
    fn binding_refuses_a_worktree_from_an_unrelated_repository() {
        let repo = git_repo();
        let unrelated = git_repo();
        let error = bind(
            repo.path().to_str().expect("utf8 repository"),
            unrelated.path().to_str().expect("utf8 repository"),
            "TASK-1",
        )
        .expect_err("an unrelated repository is not this repository's worktree");
        assert_eq!(error.code, "unrelated_worktree");
    }

    #[test]
    fn unbinding_refuses_a_worktree_from_an_unrelated_repository() {
        let repo = git_repo();
        let unrelated = git_repo();
        let error = unbind(
            repo.path().to_str().expect("utf8 repository"),
            unrelated.path().to_str().expect("utf8 repository"),
        )
        .expect_err("an unrelated repository is not this repository's worktree");
        assert_eq!(error.code, "unrelated_worktree");
    }

    #[test]
    fn resolving_refuses_a_worktree_from_an_unrelated_repository() {
        let repo = git_repo();
        let unrelated = git_repo();
        let error = resolve(
            repo.path().to_str().expect("utf8 repository"),
            unrelated.path().to_str().expect("utf8 repository"),
        )
        .expect_err("an unrelated repository is not this repository's worktree");
        assert_eq!(error.code, "unrelated_worktree");
    }

    #[test]
    fn binding_refuses_an_unregistered_directory_that_points_at_the_same_git_dir() {
        let repo = git_repo();
        let impostor = tempfile::tempdir().expect("impostor directory");
        std::fs::write(
            impostor.path().join(".git"),
            format!("gitdir: {}\n", repo.path().join(".git").display()),
        )
        .expect("impostor gitfile");
        crate::test_support::trust_repo(impostor.path());

        let error = bind(
            repo.path().to_str().expect("utf8 repository"),
            impostor.path().to_str().expect("utf8 impostor"),
            "TASK-1",
        )
        .expect_err("a shared git-dir pointer is not a registered worktree");
        assert_eq!(error.code, "unrelated_worktree");
    }

    /// Once a DevCouncil store exists, a free-form id is not a harmless label:
    /// it selects the scope the mutation gate will enforce. Unknown ids must
    /// therefore be rejected at the bind boundary.
    #[test]
    fn binding_refuses_an_unknown_task_when_the_store_exists() {
        let repo = git_repo();
        let repo_path = repo.path().to_str().expect("utf8 repository");
        let db = crate::tasks::store_path(repo_path);
        std::fs::create_dir_all(db.parent().expect("store parent")).expect("store directory");
        let _store = dc_store::Store::open(&db).expect("task store");

        let error = bind(repo_path, repo_path, "TASK-DOES-NOT-EXIST")
            .expect_err("an existing store must authenticate the task id");
        assert_eq!(error.code, "unknown_task");
    }

    #[test]
    fn binding_refuses_a_task_id_that_redaction_would_change() {
        let repo = git_repo();
        let repo_path = repo.path().to_str().expect("utf8 repository");
        let error = bind(repo_path, repo_path, "password=opaque-secret")
            .expect_err("a stored task id must remain the id the caller selected");
        assert_eq!(error.code, "sensitive_task");
        assert_eq!(resolve(repo_path, repo_path).expect("binding lookup"), None);
    }

    #[test]
    fn a_binding_resolves_when_the_worktree_path_itself_is_redacted_on_disk() {
        let repo = git_repo();
        let (_worktree_parent, worktree) =
            linked_worktree_named(repo.path(), "password=opaque-secret");
        let repo_path = repo.path().to_str().expect("utf8 repository");
        assert_ne!(super::super::redact::text(&worktree), worktree);

        bind(repo_path, &worktree, "TASK-REDACTED-PATH").expect("bind redacted path");
        assert_eq!(
            resolve(&worktree, &worktree).expect("resolve redacted path"),
            Some("TASK-REDACTED-PATH".to_string())
        );
    }

    /// WorktreesPanel binds from the repository tab while mutations are later
    /// guarded from the linked worktree's own tab. Both viewpoints must resolve
    /// the same event, or the UI shows a binding that the gate never consults.
    #[test]
    fn a_linked_worktree_resolves_a_binding_recorded_from_the_main_checkout() {
        let repo = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        let repo_path = repo.path().to_str().expect("utf8 repository");

        bind(repo_path, &worktree, "TASK-1").expect("bind linked worktree");

        assert_eq!(
            resolve(&worktree, &worktree).expect("resolve from target worktree"),
            Some("TASK-1".into())
        );
    }

    /// Before the family ledger existed, opening a linked checkout wrote its
    /// rows into `<linked>/.devcouncil/ledger.sqlite`. Switching readers to the
    /// primary checkout must not silently strand that already-durable history,
    /// and repeated family resolution must not duplicate the imported row.
    #[test]
    fn legacy_linked_ledger_rows_are_imported_once_into_the_family_anchor() {
        let repo = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        let repo_path = repo.path().to_str().expect("utf8 repository");

        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            action: "git.commit".to_string(),
            object: Some("legacy linked action".to_string()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy linked ledger row");

        let first = repository_address(repo_path).expect("first family resolution");
        let first_rows = tail(&first.anchor, 0, 100).expect("family ledger after import");
        assert_eq!(first_rows.len(), 1, "the legacy row must remain visible");
        assert_eq!(first_rows[0].repo_path, first.anchor);
        assert_eq!(
            first_rows[0].worktree_path.as_deref(),
            Some(worktree.as_str())
        );

        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            action: "git.push".to_string(),
            object: Some("later legacy action".to_string()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("later legacy linked ledger row");

        let second = repository_address(repo_path).expect("incremental family resolution");
        let second_rows = tail(&second.anchor, 0, 100).expect("family ledger after update");
        assert_eq!(
            second_rows.len(),
            2,
            "rows appended after the first migration must not be missed"
        );
        assert_eq!(second_rows[0].ulid, first_rows[0].ulid);

        let third = repository_address(repo_path).expect("repeated family resolution");
        let third_rows = tail(&third.anchor, 0, 100).expect("family ledger after retry");
        assert_eq!(third_rows.len(), 2, "ULID-based import must be idempotent");
        assert_eq!(third_rows, second_rows);
    }

    #[test]
    fn a_legacy_linked_binding_is_enforced_after_family_consolidation() {
        let repo = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            task_id: Some("TASK-LEGACY".to_string()),
            action: BIND.to_string(),
            object: Some(worktree.clone()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy binding row");

        assert_eq!(
            resolve(&worktree, &worktree).expect("resolve consolidated binding"),
            Some("TASK-LEGACY".to_string())
        );
    }

    #[test]
    fn equal_local_cursors_from_two_legacy_siblings_preserve_both_rows() {
        let repo = git_repo();
        let (_first_parent, first) = linked_worktree(repo.path());
        let (_second_parent, second) = linked_worktree(repo.path());
        for (worktree, action) in [(&first, "git.commit"), (&second, "git.push")] {
            append(Draft {
                repo_path: worktree.clone(),
                worktree_path: Some(worktree.clone()),
                action: action.to_string(),
                actor_kind: Some(ActorKind::Human),
                outcome: Some(Outcome::Ok),
                ..Default::default()
            })
            .expect("legacy sibling row");
            assert_eq!(
                tail(worktree, 0, 10).expect("source ledger")[0].id,
                1,
                "each old database owns an independent integer cursor"
            );
        }

        let repo_path = repo.path().to_str().expect("utf8 repository");
        let address = repository_address(repo_path).expect("family consolidation");
        let rows = tail(&address.anchor, 0, 10).expect("family ledger");
        assert_eq!(rows.len(), 2, "neither source-local id may be dropped");
        assert_ne!(rows[0].ulid, rows[1].ulid);
        assert_eq!(
            rows.iter()
                .filter_map(|event| event.worktree_path.as_deref())
                .collect::<std::collections::HashSet<_>>(),
            std::collections::HashSet::from([first.as_str(), second.as_str()])
        );
    }

    #[test]
    fn redaction_colliding_source_labels_keep_distinct_migration_markers() {
        let repo = git_repo();
        let worktree_parent = tempfile::tempdir().expect("worktree parent");
        let create = |name: &str| {
            let path = worktree_parent.path().join(name);
            git_in(
                repo.path(),
                &[
                    "worktree",
                    "add",
                    "--detach",
                    path.to_str().expect("utf8 worktree"),
                ],
            );
            path.canonicalize()
                .expect("canonical worktree")
                .to_string_lossy()
                .into_owned()
        };
        let first = create("password=alpha");
        let second = create("password=beta");
        assert_eq!(
            super::super::redact::text(&first),
            super::super::redact::text(&second),
            "the fixture must exercise a redacted-label collision"
        );
        for (worktree, action) in [(&first, "git.commit"), (&second, "git.push")] {
            append(Draft {
                repo_path: worktree.clone(),
                worktree_path: Some(worktree.clone()),
                action: action.to_string(),
                actor_kind: Some(ActorKind::Human),
                outcome: Some(Outcome::Ok),
                ..Default::default()
            })
            .expect("legacy sibling row");
        }

        let repo_path = repo.path().to_str().expect("utf8 repository");
        let address = repository_address(repo_path).expect("family consolidation");
        let rows = tail(&address.anchor, 0, 10).expect("family ledger");
        assert_eq!(
            rows.len(),
            2,
            "opaque source keys must not collapse redaction-equivalent paths"
        );
        super::super::with_conn(&address.anchor, |conn| {
            let marker_count: i64 = conn
                .query_row(
                    // Source markers: the family's own pass row is not one.
                    "SELECT COUNT(*) FROM ledger_family_imports
                     WHERE source_key != 'family-initial-pass'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| LedgerError::new("fixture_failed", error.to_string()))?;
            assert_eq!(marker_count, 2);
            Ok(())
        })
        .expect("migration markers");
    }

    #[test]
    fn invalid_legacy_attribution_is_bounded_to_its_authenticated_source() {
        let repo = git_repo();
        let unrelated = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        let unrelated_path = unrelated
            .path()
            .canonicalize()
            .expect("canonical unrelated")
            .to_string_lossy()
            .into_owned();
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(unrelated_path.clone()),
            action: "git.commit".to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy ordinary row");
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(unrelated_path),
            task_id: Some("TASK-UNRELATED".to_string()),
            action: BIND.to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy invalid binding");

        let repo_path = repo.path().to_str().expect("utf8 repository");
        let address = repository_address(repo_path).expect("family consolidation");
        let rows = tail(&address.anchor, 0, 10).expect("family rows");
        let ordinary = rows
            .iter()
            .find(|event| event.action == "git.commit")
            .expect("ordinary row");
        assert_eq!(
            ordinary.worktree_path.as_deref(),
            Some(super::super::redact::text(&worktree).as_str())
        );
        let binding = rows
            .iter()
            .find(|event| event.action == BIND)
            .expect("binding row retained as history");
        assert_eq!(binding.worktree_path, None, "invalid authority stays inert");
    }

    #[test]
    fn importing_an_older_legacy_bind_does_not_override_a_newer_unbind() {
        let repo = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        let repo_path = repo.path().to_str().expect("utf8 repository");
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            task_id: Some("TASK-OLD".to_string()),
            action: BIND.to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("older legacy bind");
        append(Draft {
            repo_path: repo_path.to_string(),
            worktree_path: Some(worktree.clone()),
            action: UNBIND.to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("newer family unbind");

        assert_eq!(
            resolve(repo_path, &worktree).expect("resolve after consolidation"),
            None
        );
    }

    #[test]
    fn an_unreadable_legacy_ledger_is_loud_and_blocks_binding_reads() {
        let repo = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        let state = std::path::Path::new(&worktree).join(".devcouncil");
        std::fs::create_dir_all(&state).expect("legacy state directory");
        std::fs::write(state.join("ledger.sqlite"), b"not a sqlite database")
            .expect("corrupt legacy ledger");
        let repo_path = repo.path().to_str().expect("utf8 repository");

        let status = repository_status(repo_path).expect("family status");
        assert!(!status.recording);
        assert_eq!(status.error_code, "legacy_migration_failed");
        assert!(status.error.contains("legacy worktree ledger"));

        let error = repository_address(repo_path)
            .expect_err("history and binding reads must fail instead of omitting legacy state");
        assert_eq!(error.code, "legacy_read_failed");
    }

    #[test]
    fn a_legacy_ulid_collision_with_different_payload_is_not_silently_deduplicated() {
        let repo = git_repo();
        let (_worktree_parent, worktree) = linked_worktree(repo.path());
        let repo_path = repo.path().to_str().expect("utf8 repository");
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            action: "git.commit".to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy row");
        let legacy = tail(&worktree, 0, 10).expect("legacy source").remove(0);
        super::super::with_conn(repo_path, |conn| {
            conn.execute(
                "INSERT INTO events (
                     ulid, ts_utc, schema_version, repo_path, worktree_path,
                     actor_kind, action, outcome
                 ) VALUES (?1, ?2, 1, ?3, ?4, 'human', 'git.push', 'ok')",
                rusqlite::params![legacy.ulid, legacy.ts_utc, repo_path, worktree],
            )
            .map_err(|error| LedgerError::new("fixture_failed", error.to_string()))?;
            Ok(())
        })
        .expect("conflicting anchor row");

        let error = repository_address(repo_path)
            .expect_err("different events sharing an identity must stop migration");
        assert_eq!(error.code, "legacy_ulid_conflict");
        let status = repository_status(repo_path).expect("degraded family status");
        assert!(!status.recording);
        assert_eq!(status.error_code, "legacy_migration_failed");
        assert!(status.error.contains("legacy_ulid_conflict"));
    }

    fn transcript_draft(worktree: &str, key: &str) -> Draft {
        Draft {
            repo_path: worktree.to_string(),
            worktree_path: Some(worktree.to_string()),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude-code".to_string()),
            session_id: Some("S".to_string()),
            action: "session.edit".to_string(),
            outcome: Some(Outcome::Ok),
            detail_json: Some(
                serde_json::json!({"source": "transcript", crate::ledger::TRANSCRIPT_ROW_KEY: key})
                    .to_string(),
            ),
            ..Default::default()
        }
    }

    fn advance(repo: &str, key: &str, from: Option<u64>) -> i64 {
        super::super::advance_transcripts(
            repo,
            repo,
            vec![super::super::TranscriptAdvance {
                file_key: "f".to_string(),
                from,
                to: 1,
                fingerprint: None,
                parser_state: None,
                drafts: vec![transcript_draft(repo, key)],
            }],
        )
        .expect("advance")
    }

    fn stored_keys(repo: &str) -> Vec<String> {
        tail(repo, 0, 100)
            .expect("rows")
            .iter()
            .filter_map(|e| {
                e.detail_json
                    .as_deref()
                    .and_then(super::super::transcript_row_of)
            })
            .collect()
    }

    #[test]
    fn a_ulid_held_by_a_different_transcript_identity_is_counted_and_never_overwritten() {
        let repo = git_repo();
        let repo_path = repo.path().to_str().expect("utf8 repository");
        assert_eq!(advance(repo_path, "aa:0:0:01", None), 1);
        // Force the collision: the row held under that ulid now names another line.
        super::super::with_conn(repo_path, |conn| {
            conn.execute(
                "UPDATE events SET detail_json = json_set(detail_json, '$.transcript_row', 'bb:0:0:02')",
                [],
            )
            .map_err(|e| LedgerError::new("fixture_failed", e.to_string()))?;
            Ok(())
        })
        .expect("tamper");
        let dropped = repository_status(repo_path).expect("status").dropped;
        super::super::forget_transcripts(repo_path, repo_path, &["f".to_string()]).expect("forget");
        assert_eq!(advance(repo_path, "aa:0:0:01", None), 0, "nothing recorded");
        assert_eq!(
            repository_status(repo_path).expect("status").dropped,
            dropped + 1,
            "the lost row is a counted failed write"
        );
        assert_eq!(
            stored_keys(repo_path),
            ["bb:0:0:02"],
            "nothing overwritten, nothing added"
        );
    }

    #[test]
    fn one_transcript_row_in_two_sibling_ledgers_consolidates_once_whatever_its_ts_utc() {
        let repo = git_repo();
        let (_parent, worktree) = linked_worktree(repo.path());
        let repo_path = repo.path().to_str().expect("utf8 repository");
        assert_eq!(advance(&worktree, "aa:0:0:01", None), 1);
        let legacy = tail(&worktree, 0, 10).expect("legacy source").remove(0);
        // The anchor read the same line itself, a moment later.
        super::super::with_conn(repo_path, |conn| {
            conn.execute(
                "INSERT INTO events (
                     ulid, ts_utc, schema_version, repo_path, worktree_path,
                     actor_kind, actor_id, session_id, action, outcome, detail_json
                 ) VALUES (?1, '2030-01-01T00:00:00.000Z', 1, ?2, ?3, 'agent',
                           'claude-code', 'S', 'session.edit', 'ok', ?4)",
                rusqlite::params![
                    legacy.ulid,
                    super::super::canonical_repo(repo_path),
                    worktree,
                    legacy.detail_json
                ],
            )
            .map_err(|e| LedgerError::new("fixture_failed", e.to_string()))?;
            Ok(())
        })
        .expect("anchor row");
        repository_address(repo_path).expect("consolidation must not fail on a repeated row");
        let status = repository_status(repo_path).expect("status");
        assert!(status.recording, "{status:?}");
        assert_eq!(stored_keys(repo_path), ["aa:0:0:01"]);
    }

    #[test]
    fn a_colliding_transcript_row_in_a_sibling_ledger_is_counted_and_consolidation_goes_on() {
        let repo = git_repo();
        let (_parent, worktree) = linked_worktree(repo.path());
        let repo_path = repo.path().to_str().expect("utf8 repository");
        assert_eq!(advance(&worktree, "aa:0:0:01", None), 1);
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            action: "git.commit".to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("another legacy row");
        let legacy = tail(&worktree, 0, 10).expect("legacy source").remove(0);
        super::super::with_conn(repo_path, |conn| {
            conn.execute(
                "INSERT INTO events (
                     ulid, ts_utc, schema_version, repo_path, worktree_path,
                     actor_kind, actor_id, session_id, action, outcome, detail_json
                 ) VALUES (?1, ?2, 1, ?3, ?4, 'agent', 'claude-code', 'S',
                           'session.edit', 'ok', ?5)",
                rusqlite::params![
                    legacy.ulid,
                    legacy.ts_utc,
                    super::super::canonical_repo(repo_path),
                    worktree,
                    serde_json::json!({crate::ledger::TRANSCRIPT_ROW_KEY: "bb:0:0:02"}).to_string()
                ],
            )
            .map_err(|e| LedgerError::new("fixture_failed", e.to_string()))?;
            Ok(())
        })
        .expect("colliding anchor row");
        repository_address(repo_path).expect("a collision must not fail the consolidation");
        let status = repository_status(repo_path).expect("status");
        assert!(status.recording, "{status:?}");
        assert!(status.dropped >= 1, "{status:?}");
        assert_eq!(stored_keys(repo_path), ["bb:0:0:02"]);
        let actions: Vec<String> = tail(repo_path, 0, 100)
            .expect("rows")
            .into_iter()
            .map(|e| e.action)
            .collect();
        assert!(actions.iter().any(|a| a == "git.commit"), "{actions:?}");
    }

    #[test]
    fn resolving_a_binding_never_creates_the_main_ledger_for_a_sibling_that_has_one() {
        let repo = git_repo();
        let (_parent, sibling) = linked_worktree(repo.path());
        append(Draft {
            repo_path: sibling.clone(),
            worktree_path: Some(sibling.clone()),
            action: "git.commit".to_string(),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("sibling ledger row");
        let main = repo.path().to_str().expect("utf8 repository");
        assert!(
            !super::super::is_initialised(main),
            "fixture: main has no ledger"
        );

        assert_eq!(resolve(main, main).expect("resolve"), None);
        assert_eq!(resolve(main, &sibling).expect("resolve sibling"), None);
        append(Draft {
            repo_path: sibling.clone(),
            worktree_path: Some(sibling.clone()),
            task_id: Some("TASK-OLD".to_string()),
            action: BIND.to_string(),
            object: Some(sibling.clone()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy binding");
        assert_eq!(
            resolve(main, &sibling).expect("resolve legacy binding"),
            Some("TASK-OLD".to_string()),
            "a legacy binding must still be enforced"
        );
        assert!(
            !repo
                .path()
                .join(".devcouncil")
                .join("ledger.sqlite")
                .exists(),
            "a read created or migrated the main ledger"
        );
    }
}

/// The agent hook's binding lookup ([`resolve_binding_readonly`]): what it
/// costs, what it must not touch, and that it still fails closed.
#[cfg(test)]
mod readonly_tests {
    use super::*;
    use crate::engine::process::spawn_log;
    use crate::test_support::git_in;

    pub(super) fn fresh_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_in(dir.path(), &["init", "-b", "main"]);
        std::fs::write(dir.path().join("seed.txt"), "seed").unwrap();
        git_in(dir.path(), &["add", "seed.txt"]);
        git_in(dir.path(), &["commit", "-m", "seed"]);
        dir
    }

    pub(super) fn canonical(dir: &std::path::Path) -> String {
        dir.canonicalize()
            .expect("canonical path")
            .to_string_lossy()
            .into_owned()
    }

    pub(super) fn linked(repo: &std::path::Path) -> (tempfile::TempDir, String) {
        let parent = tempfile::tempdir().expect("worktree parent");
        let path = parent.path().join("task-worktree");
        git_in(
            repo,
            &["worktree", "add", "--detach", path.to_str().expect("utf8")],
        );
        crate::test_support::trust_repo(&path);
        (parent, canonical(&path))
    }

    /// Git children spawned in `cwd` by `f`, by argument vector.
    pub(super) fn spawned_by<T>(cwd: &str, f: impl FnOnce() -> T) -> (T, Vec<Vec<String>>) {
        let cwd = std::path::Path::new(cwd);
        let before = spawn_log::spawns_in(cwd).len();
        let value = f();
        let spawned = spawn_log::spawns_in(cwd).into_iter().skip(before).collect();
        (value, spawned)
    }

    pub(super) fn record(repo: &str) {
        crate::ledger::append(crate::ledger::Draft {
            repo_path: repo.to_string(),
            action: "git.commit".into(),
            actor_kind: Some(crate::ledger::ActorKind::Human),
            outcome: Some(crate::ledger::Outcome::Ok),
            ..Default::default()
        })
        .expect("ledger row");
    }

    /// An uninitialised ledger has no binding: answering that must cost no
    /// Git, from the main checkout or a linked worktree, and create nothing.
    /// Both lookups take the shortcut — the app's too, since with no ledger
    /// there is nothing for it to consolidate either.
    #[test]
    fn an_uninitialised_ledger_costs_zero_git_spawns() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        assert!(!super::super::is_initialised(&repo));

        for path in [&repo, &worktree] {
            let (readonly, spawned) = spawned_by(path, || resolve_binding_readonly(path, path));
            assert_eq!(readonly.expect("hook lookup"), None);
            assert!(
                spawned.is_empty(),
                "the hook lookup spawned git: {spawned:?}"
            );

            let (app, spawned) = spawned_by(path, || resolve_binding(path, path));
            assert_eq!(app.expect("app lookup"), None);
            assert!(
                spawned.is_empty(),
                "the app lookup spawned git: {spawned:?}"
            );
        }
        assert!(
            !super::super::is_initialised(&repo) && !super::super::is_initialised(&worktree),
            "a lookup created a ledger"
        );
        assert!(!dir.path().join(".devcouncil").exists());
    }

    /// The shortcut is a necessary condition, never a verdict on its own: a
    /// ledger anywhere in the family — here only in a linked sibling — sends
    /// the lookup on to the authenticated worktree listing.
    #[test]
    fn a_ledger_in_any_checkout_is_not_shortcut() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        record(&worktree);

        // The authenticated listing, by either route: it is read in-process,
        // so it leaves nothing in the spawn log.
        use crate::engine::worktree::read_log;
        let listings = || read_log::reads_of(read_log::Kind::Listing, std::path::Path::new(&repo));
        let before = listings();
        let _ = resolve_binding_readonly(&repo, &repo);
        assert!(
            listings() > before,
            "a sibling's ledger must not be answered from metadata"
        );
    }

    /// A fresh hook process (no cached connection) reads the binding without
    /// any of the creating path's writes: no read-write open, no chmod, no
    /// WAL pragma, no schema DDL. Each has an observable proxy, set up before
    /// the lookup so the creating path would visibly undo it.
    #[cfg(unix)]
    #[test]
    fn the_readonly_lookup_does_not_chmod_pragma_or_ddl() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        bind(&repo, &repo, "TASK-RO").expect("bind");
        crate::ledger::tests_support::reset_registry_for(&repo);

        let db = crate::ledger::ledger_path(&repo);
        {
            let conn = rusqlite::Connection::open(&db).expect("fixture connection");
            let mode: String = conn
                .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
                .expect("leave WAL");
            assert_eq!(mode, "delete");
            conn.execute_batch("DROP INDEX idx_events_task")
                .expect("drop an index the schema DDL recreates");
        }
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        let opens = crate::ledger::tests_support::write_opens();

        let resolved = resolve_binding_readonly(&repo, &repo).expect("hook lookup");
        assert_eq!(resolved.map(|b| b.task_id).as_deref(), Some("TASK-RO"));

        assert_eq!(
            crate::ledger::tests_support::write_opens(),
            opens,
            "the hook lookup opened the ledger read-write"
        );
        let mode = std::fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o644,
            "the hook lookup chmodded the ledger to {mode:o}"
        );
        let conn =
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            journal, "delete",
            "the hook lookup switched the journal to WAL"
        );
        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_events_task'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index, 0, "the hook lookup ran the schema DDL");
    }

    /// A ledger file whose creator died before its schema holds no binding;
    /// the read-only reader cannot add the schema, and must not fail closed
    /// on every command for want of it.
    #[test]
    fn a_ledger_without_a_schema_is_unbound() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let db = crate::ledger::ledger_path(&repo);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::File::create(&db).unwrap();
        assert_eq!(resolve_binding_readonly(&repo, &repo).unwrap(), None);
    }

    /// Legacy sibling history is never migrated from the hook. Until GitPulse
    /// has consolidated it the binding cannot be ruled out, so the lookup
    /// refuses; afterwards it reads the consolidated binding. Sources persist
    /// after import, so "consolidated" is the anchor's marker, not absence.
    #[test]
    fn legacy_sibling_history_fails_closed_until_consolidated() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            task_id: Some("TASK-LEGACY".to_string()),
            action: BIND.to_string(),
            object: Some(worktree.clone()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy binding row");

        let error = resolve_binding_readonly(&worktree, &worktree)
            .expect_err("unimported legacy history must not read as unbound");
        assert_eq!(error.code, "legacy_ledger_unconsolidated", "{error}");
        assert!(
            !super::super::is_initialised(&repo),
            "the hook lookup consolidated (created the anchor ledger)"
        );

        repository_address(&repo).expect("GitPulse consolidates");
        let resolved = resolve_binding_readonly(&worktree, &worktree).expect("consolidated");
        assert_eq!(resolved.map(|b| b.task_id).as_deref(), Some("TASK-LEGACY"));

        // Later rows in the sibling's own ledger are unimported again, but
        // none of them can set a binding: a commit never could, and once the
        // family's initial pass is over a sibling's bind is imported as
        // history only. So they no longer refuse every command in every
        // checkout; the answer is the one consolidation gives.
        record(&worktree);
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            task_id: Some("TASK-LATER".to_string()),
            action: BIND.to_string(),
            object: Some(worktree.clone()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("a sibling bind after the initial pass");
        let before = resolve_binding_readonly(&worktree, &worktree)
            .expect("rows that cannot set a binding must not refuse");
        assert_eq!(
            before.as_ref().map(|b| b.task_id.as_str()),
            Some("TASK-LEGACY")
        );
        repository_address(&repo).expect("GitPulse consolidates again");
        let after = resolve_binding_readonly(&worktree, &worktree).expect("consolidated");
        assert_eq!(
            before, after,
            "the read-only answer differs from the consolidated one"
        );
    }

    /// The refusal is for history that could decide the binding, not for any
    /// unimported row. A sibling ledger holding only rows the import can never
    /// turn into a binding answers now what GitPulse answers after
    /// consolidating it — even before the family's initial pass, when a
    /// sibling's bind rows would still count.
    #[test]
    fn unimported_history_that_cannot_bind_answers_as_consolidation_would() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        record(&worktree);

        let before = resolve_binding_readonly(&worktree, &worktree)
            .expect("a sibling holding no binding row must not refuse");
        assert_eq!(before, None);
        assert!(
            !super::super::is_initialised(&repo),
            "the hook lookup consolidated (created the anchor ledger)"
        );

        repository_address(&repo).expect("GitPulse consolidates");
        let after = resolve_binding_readonly(&worktree, &worktree).expect("consolidated");
        assert_eq!(
            before, after,
            "the read-only answer differs from the consolidated one"
        );
    }

    /// A sibling ledger that shrank below its import marker was replaced, and
    /// consolidation re-reads it from the start under its recorded legacy
    /// bound, so a bind or unbind inside that bound may still set a binding:
    /// the lookup keeps refusing until GitPulse has re-read it.
    #[test]
    fn a_replaced_sibling_with_a_binding_row_inside_its_legacy_bound_refuses() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        append(Draft {
            repo_path: worktree.clone(),
            worktree_path: Some(worktree.clone()),
            task_id: Some("TASK-LEGACY".to_string()),
            action: BIND.to_string(),
            object: Some(worktree.clone()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("legacy binding row");
        record(&worktree);
        record(&worktree);
        repository_address(&repo).expect("GitPulse consolidates");
        resolve_binding_readonly(&worktree, &worktree).expect("consolidated");

        let conn = rusqlite::Connection::open(crate::ledger::ledger_path(&worktree))
            .expect("open the sibling ledger");
        conn.execute("DELETE FROM events WHERE id > 1", [])
            .expect("shrink the sibling below its marker");
        drop(conn);

        let error = resolve_binding_readonly(&worktree, &worktree)
            .expect_err("a re-read source may hold a binding row within its bound");
        assert_eq!(error.code, "legacy_ledger_unconsolidated", "{error}");
    }

    #[test]
    fn a_consolidated_sibling_left_on_disk_does_not_raise_legacy_unconsolidated() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        record(&worktree);
        record(&worktree);
        repository_address(&repo).expect("GitPulse consolidates sibling into family store");
        let legacy_path = crate::ledger::ledger_path(&worktree);
        assert!(legacy_path.exists(), "sibling legacy ledger stays on disk");

        assert!(resolve_binding_readonly(&worktree, &worktree)
            .expect("already-imported sibling must not trigger legacy_ledger_unconsolidated")
            .is_none());
    }

    /// The one outcome the zero-spawn shortcut changes, pinned so a later
    /// tightening meets a test rather than a surprise: a directory claiming a
    /// repository's git dir without being registered, where *no* checkout has
    /// a ledger, is answered unbound — membership is never checked, because
    /// with no ledger no checkout of that repository can be bound. Once a
    /// ledger exists the same directory is refused (see below).
    #[test]
    fn an_unregistered_gitfile_into_a_ledgerless_repository_is_unbound() {
        let other = fresh_repo();
        let other_repo = canonical(other.path());
        let forged_parent = tempfile::tempdir().unwrap();
        let forged = forged_parent.path().join("forged");
        std::fs::create_dir(&forged).unwrap();
        // Joined as a path: `other_repo` is canonical, `\\?\C:\...` on Windows,
        // where `/` is no separator, so a textual `/.git` named no directory.
        std::fs::write(
            forged.join(".git"),
            format!(
                "gitdir: {}\n",
                std::path::Path::new(&other_repo).join(".git").display()
            ),
        )
        .unwrap();
        crate::test_support::trust_repo(&forged);
        let forged = canonical(&forged);
        assert_eq!(
            resolve_binding_readonly(&other_repo, &forged).expect("no ledger, no binding"),
            None
        );
        assert!(!super::super::is_initialised(&other_repo));
    }

    /// Fail-closed outcomes survive the read-only path, each under the code
    /// the gate sorts it by: Untrusted, Missing, and Broken (a foreign row,
    /// an unregistered gitfile into a repository that has a ledger).
    #[test]
    fn the_readonly_lookup_keeps_every_fail_closed_outcome() {
        // Untrusted, with and without a ledger.
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        crate::repository_trust::revoke(&repo).expect("revoke");
        let error = resolve_binding_readonly(&repo, &repo).expect_err("untrusted");
        assert_eq!(error.code, "untrusted_worktree", "{error}");
        crate::test_support::trust_repo(dir.path());
        bind(&repo, &repo, "TASK-1").expect("bind");
        crate::repository_trust::revoke(&repo).expect("revoke");
        let error = resolve_binding_readonly(&repo, &repo).expect_err("untrusted");
        assert_eq!(error.code, "untrusted_worktree", "{error}");
        crate::test_support::trust_repo(dir.path());

        // Missing.
        let (_parent, worktree) = linked(dir.path());
        std::fs::remove_dir_all(&worktree).expect("delete worktree");
        let error = resolve_binding_readonly(&worktree, &worktree).expect_err("missing");
        assert_eq!(error.code, MISSING_WORKTREE, "{error}");
        assert!(!std::path::Path::new(&worktree).exists());

        // Broken: a row attributed to another repository.
        super::super::with_conn(&repo, |conn| {
            conn.execute(
                "UPDATE events SET repo_path = '/somewhere/else' WHERE id = (SELECT MIN(id) FROM events)",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        let error = resolve_binding_readonly(&repo, &repo).expect_err("foreign row");
        assert_eq!(error.code, "repository_mismatch", "{error}");

        // Broken: a directory claiming the repository's git dir without being
        // a registered worktree, once a ledger exists to be read.
        let other = fresh_repo();
        let other_repo = canonical(other.path());
        record(&other_repo);
        let forged_parent = tempfile::tempdir().unwrap();
        let forged = forged_parent.path().join("forged");
        std::fs::create_dir(&forged).unwrap();
        std::fs::write(
            forged.join(".git"),
            format!(
                "gitdir: {}\n",
                std::path::Path::new(&other_repo).join(".git").display()
            ),
        )
        .unwrap();
        crate::test_support::trust_repo(&forged);
        let forged = canonical(&forged);
        let error =
            resolve_binding_readonly(&other_repo, &forged).expect_err("unregistered checkout");
        assert_eq!(error.code, "unrelated_worktree", "{error}");
    }
}

/// What a ledger read costs once the family is known: the worktree list and the
/// sibling-ledger consolidation are paid when something changed, not on every
/// status, tail and task view.
#[cfg(test)]
mod family_cost_tests {
    use super::readonly_tests::{canonical, fresh_repo, linked, record, spawned_by};
    use super::*;
    use crate::ledger::tests_support::sibling_opens;

    /// A repository with `count` linked worktrees that each still hold their own
    /// pre-family ledger, as an upgraded install does.
    fn family_with_legacy_ledgers(
        count: usize,
    ) -> (tempfile::TempDir, String, Vec<(tempfile::TempDir, String)>) {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let siblings: Vec<_> = (0..count).map(|_| linked(dir.path())).collect();
        for (_, worktree) in &siblings {
            record(worktree);
        }
        (dir, repo, siblings)
    }

    /// The audit's slow command: `cmd_ledger_status` reached
    /// `repository_status`, which ran `git worktree list`, then a
    /// `git hash-object` and a database open per sibling, every time.
    #[test]
    fn a_warm_status_spawns_no_git_and_opens_no_sibling_ledger() {
        let (_dir, repo, _siblings) = family_with_legacy_ledgers(3);

        let cold = repository_status(&repo).expect("cold status imports the siblings");
        assert!(cold.recording, "{}", cold.error);

        let opens = sibling_opens();
        let (warm, spawned) = spawned_by(&repo, || repository_status(&repo));
        let warm = warm.expect("warm status");
        assert!(warm.recording, "{}", warm.error);
        assert!(spawned.is_empty(), "a warm status spawned git: {spawned:?}");
        assert_eq!(
            sibling_opens(),
            opens,
            "a warm status reopened a sibling ledger"
        );
    }

    /// The same for every other read that resolves the family: the ledger tail,
    /// the task view and the gate's lookups all go through `repository_address`.
    #[test]
    fn a_warm_address_and_binding_lookup_cost_no_git_and_no_sibling_open() {
        let (_dir, repo, siblings) = family_with_legacy_ledgers(3);
        let worktree = &siblings[0].1;
        repository_address(&repo).expect("cold address imports the siblings");
        let opens = sibling_opens();
        let (address, spawned) = spawned_by(&repo, || repository_address(&repo));
        address.expect("warm address");
        assert!(
            spawned.is_empty(),
            "a warm address spawned git: {spawned:?}"
        );

        let (resolved, spawned) = spawned_by(&repo, || resolve_binding(&repo, worktree));
        assert_eq!(resolved.expect("warm binding lookup"), None);
        assert!(spawned.is_empty(), "a warm lookup spawned git: {spawned:?}");
        assert_eq!(sibling_opens(), opens, "a warm read reopened a sibling");
    }

    fn hash_objects(spawned: &[Vec<String>]) -> usize {
        spawned
            .iter()
            .filter(|argv| argv.iter().any(|arg| arg == "hash-object"))
            .count()
    }

    /// `git hash-object --stdin` asked directly, the authority a key must equal.
    fn real_key(repo: &str, source: &str) -> String {
        use crate::procguard::LockedSpawn;
        use std::io::Write;
        use std::process::Stdio;
        let mut command = std::process::Command::new("git");
        crate::test_support::pin_git(&mut command);
        let mut child = command
            .args(["hash-object", "--stdin"])
            .current_dir(repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn_locked()
            .expect("git hash-object");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(source.as_bytes())
            .expect("write");
        let out = child.wait_with_output().expect("output");
        String::from_utf8(out.stdout)
            .expect("utf8")
            .trim()
            .to_string()
    }

    /// Siblings that keep writing are imported again on every pass (their
    /// stamp moved), and each pass used to spawn a `git hash-object` per
    /// sibling to re-derive a key it had already derived. Once a sibling has
    /// been imported, a later pass in the same process spawns none.
    #[test]
    fn a_second_consolidation_pass_over_moved_siblings_spawns_no_hash_object() {
        let (_dir, repo, siblings) = family_with_legacy_ledgers(3);
        let (first, spawned) = spawned_by(&repo, || repository_address(&repo));
        first.expect("first pass");
        // Was 3 ("one key per never-seen sibling") while a never-seen source
        // was keyed by spawning `git hash-object`. That number encoded the
        // spawn, not a requirement: the key is the same, computed in process
        // from the repository's declared object format, so the pin is now 0.
        assert_eq!(
            hash_objects(&spawned),
            0,
            "a never-seen sibling was keyed by spawning git: {spawned:?}"
        );

        for (_, worktree) in &siblings {
            record(worktree);
        }
        let (second, spawned) = spawned_by(&repo, || repository_address(&repo));
        let second = second.expect("second pass");
        let rows = crate::ledger::tail(&second.anchor, 0, 100).expect("tail");
        assert_eq!(rows.len(), 6, "the moved siblings were not imported again");
        assert_eq!(
            hash_objects(&spawned),
            0,
            "a second pass spawned git to re-key a known sibling: {spawned:?}"
        );
    }

    /// ft-5d772b44 AC4: git children per first consolidation pass over a farm of
    /// siblings that hold ledger rows. Before the in-process key it was one
    /// `git hash-object` per never-seen sibling (3 for 3, 4 for 4); it is now
    /// asserted to be none, for every farm size.
    #[test]
    fn a_first_consolidation_pass_spawns_no_hash_object_whatever_the_farm_size() {
        /// The documented old count: one `git hash-object --stdin` per sibling.
        const BEFORE_SPAWNS_PER_SIBLING: usize = 1;
        const AFTER_SPAWNS: usize = 0;
        for siblings in [3usize, 4] {
            let (_dir, repo, _siblings) = family_with_legacy_ledgers(siblings);
            let (first, spawned) = spawned_by(&repo, || repository_address(&repo));
            first.expect("first pass");
            let after = hash_objects(&spawned);
            eprintln!(
                "hash-object children, first pass over {siblings} siblings: before={} after={after}",
                siblings * BEFORE_SPAWNS_PER_SIBLING
            );
            assert_eq!(after, AFTER_SPAWNS, "{spawned:?}");
        }
    }

    /// A hook is a process of its own with no memo to warm, so the keys must
    /// come from what the anchor persisted. After the first pass, a process
    /// that starts empty spawns no `git hash-object` for any sibling, whether
    /// it consolidates them or only asks whether one is unconsolidated.
    #[test]
    fn a_cold_process_takes_the_sibling_keys_from_the_persisted_rows() {
        let (_dir, repo, siblings) = family_with_legacy_ledgers(3);
        repository_address(&repo).expect("first pass");
        for (_, worktree) in &siblings {
            record(worktree);
        }
        crate::ledger::tests_support::forget_family_keys();

        let (address, spawned) = spawned_by(&repo, || repository_address(&repo));
        let address = address.expect("cold pass");
        let rows = crate::ledger::tail(&address.anchor, 0, 100).expect("tail");
        assert_eq!(rows.len(), 6);
        assert_eq!(
            hash_objects(&spawned),
            0,
            "a cold consolidation re-keyed a persisted sibling: {spawned:?}"
        );

        for (_, worktree) in &siblings {
            record(worktree);
        }
        crate::ledger::tests_support::forget_family_keys();
        let members: Vec<std::path::PathBuf> = siblings
            .iter()
            .map(|(_, worktree)| std::path::PathBuf::from(worktree))
            .collect();
        let (pending, spawned) = spawned_by(&repo, || {
            crate::ledger::unconsolidated_legacy_ledger(&address.anchor, &members)
        });
        pending.expect("cold readonly check");
        assert_eq!(
            hash_objects(&spawned),
            0,
            "a cold readonly check re-keyed a persisted sibling: {spawned:?}"
        );
    }

    /// rv1116-hook-hash-object. A sibling the anchor has never imported has no
    /// row and no stored label, so the read-only check (asked by the agent hook
    /// on every tool call, in a process with no memo) fell through to
    /// `git hash-object --stdin` for it: a linked worktree that records before
    /// the next consolidation cost one child per tool call, and under a
    /// saturated spawn budget the child was refused and every hook failed with
    /// `legacy_source_key_failed`. On 32294f44 this check counts 1 hash-object.
    #[test]
    fn a_sibling_never_imported_costs_the_readonly_check_no_git() {
        let (dir, repo, mut siblings) = family_with_legacy_ledgers(2);
        let address = repository_address(&repo).expect("first pass");
        let fresh = linked(dir.path());
        record(&fresh.1);
        siblings.push(fresh);
        crate::ledger::tests_support::forget_family_keys();
        let members: Vec<std::path::PathBuf> = siblings
            .iter()
            .map(|(_, worktree)| std::path::PathBuf::from(worktree))
            .collect();

        let (pending, spawned) = spawned_by(&repo, || {
            crate::ledger::unconsolidated_legacy_ledger(&address.anchor, &members)
        });
        assert_eq!(
            pending.expect("the readonly check answers without git"),
            None,
            "a git.commit row can set no binding, so nothing is pending"
        );
        assert!(
            spawned.is_empty(),
            "the readonly check spawned git for a never-imported sibling: {spawned:?}"
        );
    }

    /// The read-only lookup finds an imported sibling's row by its path alone,
    /// under the very key Git gave it, so it can never miss a row the memo or a
    /// stored label would have found (which would read imported rows as pending).
    #[test]
    fn the_readonly_lookup_finds_each_imported_row_by_its_path() {
        let (_dir, repo, siblings) = family_with_legacy_ledgers(3);
        repository_address(&repo).expect("first pass");
        for (_, worktree) in &siblings {
            let by_key = crate::ledger::with_conn(&repo, |conn| {
                conn.query_row(
                    "SELECT source_cursor, source_label FROM ledger_family_imports
                     WHERE source_key = ?1",
                    [real_key(&repo, worktree)],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )
                .map_err(|error| LedgerError::new("query_failed", error.to_string()))
            })
            .expect("the row Git's key names");
            assert_eq!(
                crate::ledger::tests_support::row_by_path(&repo, worktree),
                Some(by_key),
                "{worktree}"
            );
        }
    }

    /// The same in a SHA-256 repository, whose sources Git names with 64-digit
    /// ids: the 64-digit name is the one the lookup must find.
    #[test]
    fn the_readonly_lookup_finds_a_sha256_repository_s_rows_by_path() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(
            dir.path(),
            &["init", "-b", "main", "--object-format=sha256"],
        );
        std::fs::write(dir.path().join("seed.txt"), "seed").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "seed.txt"]);
        crate::test_support::git_in(dir.path(), &["commit", "-m", "seed"]);
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        record(&worktree);
        repository_address(&repo).expect("GitPulse consolidates");
        let key = real_key(&repo, &worktree);
        assert_eq!(
            key.len(),
            64,
            "git names a SHA-256 repository's source in 64 digits"
        );
        let by_key = crate::ledger::with_conn(&repo, |conn| {
            conn.query_row(
                "SELECT source_cursor, source_label FROM ledger_family_imports
                 WHERE source_key = ?1",
                [&key],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|error| LedgerError::new("query_failed", error.to_string()))
        })
        .expect("the row Git's 64-digit key names");
        assert_eq!(
            crate::ledger::tests_support::row_by_path(&repo, &worktree),
            Some(by_key)
        );
    }

    /// The key is what Git's own `hash-object --stdin` returns: persisted rows
    /// are keyed by it, so no path to a key may disagree with it.
    #[test]
    fn a_sibling_key_is_the_object_id_git_gives_the_path() {
        let (_dir, repo, siblings) = family_with_legacy_ledgers(2);
        repository_address(&repo).expect("first pass");
        let anchor = std::path::Path::new(&repo);
        for (_, worktree) in &siblings {
            let want = real_key(&repo, worktree);
            let hashed = crate::ledger::tests_support::hashed_key(anchor, worktree);
            assert_eq!(hashed, want, "a freshly hashed key differs from git's");
            let stored = crate::ledger::tests_support::stored_key(&repo, worktree);
            assert_eq!(
                stored.as_deref(),
                Some(want.as_str()),
                "a persisted key differs from git's"
            );
        }
    }

    /// A repository of each object format, with a linked worktree of it.
    fn repo_in_format(format: &str) -> (tempfile::TempDir, String, tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(
            dir.path(),
            &["init", "-b", "main", &format!("--object-format={format}")],
        );
        std::fs::write(dir.path().join("seed.txt"), "seed").unwrap();
        crate::test_support::git_in(dir.path(), &["add", "seed.txt"]);
        crate::test_support::git_in(dir.path(), &["commit", "-m", "seed"]);
        let repo = canonical(dir.path());
        let (parent, worktree) = linked(dir.path());
        (dir, repo, parent, worktree)
    }

    /// ft-5d772b44 AC2: the in-process key equals `git hash-object --stdin` in
    /// a SHA-1 and a SHA-256 repository, asked from the main checkout and from a
    /// linked worktree (whose `.git` is a pointer file, with `commondir`), so
    /// every stored `ledger_family_imports.source_key` still matches.
    #[test]
    fn the_in_process_key_equals_git_hash_object_in_both_formats_and_from_a_linked_worktree() {
        for (format, digits) in [("sha1", 40usize), ("sha256", 64)] {
            let (_dir, repo, _parent, worktree) = repo_in_format(format);
            for checkout in [&repo, &worktree] {
                for source in [worktree.as_str(), repo.as_str(), "", "a path with spaces/é"] {
                    let want = real_key(checkout, source);
                    assert_eq!(want.len(), digits, "{format}: git's own width");
                    let got = crate::ledger::tests_support::in_process_key(
                        std::path::Path::new(checkout),
                        source,
                    );
                    assert_eq!(
                        got.as_deref(),
                        Some(want.as_str()),
                        "{format} {checkout} {source:?}"
                    );
                }
            }
        }
    }

    /// Every doubt about the object format falls to Git: no key is computed
    /// when the format is unknown, the config is unreadable or a pointer is
    /// malformed, and the key family_source_key then returns is still Git's.
    #[test]
    fn an_undeterminable_object_format_is_left_to_git() {
        let (_dir, repo, _parent, worktree) = repo_in_format("sha1");
        let key = |at: &str| {
            crate::ledger::tests_support::in_process_key(std::path::Path::new(at), "source")
        };
        assert!(key(&repo).is_some(), "control: the format is readable");

        // An unknown format value.
        let config = std::path::Path::new(&repo).join(".git/config");
        let original = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            &config,
            format!("{original}[extensions]\n\tobjectformat = md5\n"),
        )
        .unwrap();
        assert_eq!(key(&repo), None, "an unknown format must not be keyed");
        std::fs::write(&config, &original).unwrap();
        assert!(key(&repo).is_some(), "control restored");

        // An unreadable config.
        // (An absent config is not this case: Git reads it as SHA-1.)
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
        assert_eq!(key(&repo), None, "an unreadable config must not be keyed");
        std::fs::remove_dir(&config).unwrap();
        std::fs::write(&config, &original).unwrap();

        // A malformed commondir pointer in a linked worktree.
        let pointer =
            std::fs::read_to_string(std::path::Path::new(&worktree).join(".git")).unwrap();
        let git_dir =
            std::path::PathBuf::from(pointer.trim().strip_prefix("gitdir:").unwrap().trim());
        assert!(
            key(&worktree).is_some(),
            "control: the linked worktree resolves"
        );
        std::fs::write(git_dir.join("commondir"), "../does-not-exist\n").unwrap();
        assert_eq!(
            key(&worktree),
            None,
            "a dangling commondir must not be keyed"
        );
        std::fs::write(git_dir.join("commondir"), "\n").unwrap();
        assert_eq!(key(&worktree), None, "an empty commondir must not be keyed");

        // No repository at all.
        let bare_dir = tempfile::tempdir().unwrap();
        assert_eq!(key(bare_dir.path().to_str().unwrap()), None);
    }

    /// Gating consolidation on change must not turn into never consolidating:
    /// a row a sibling writes after a warm read is imported by the next one.
    #[test]
    fn a_row_a_sibling_writes_after_a_warm_read_is_still_imported() {
        let (_dir, repo, siblings) = family_with_legacy_ledgers(2);
        let before = repository_address(&repo).expect("cold address");
        let imported = crate::ledger::tail(&before.anchor, 0, 100)
            .expect("tail")
            .len();
        assert_eq!(imported, 2);
        // Warm, and a no-op.
        repository_address(&repo).expect("warm address");

        record(&siblings[1].1);

        let after = repository_address(&repo).expect("address after the sibling grew");
        let rows = crate::ledger::tail(&after.anchor, 0, 100).expect("tail");
        assert_eq!(rows.len(), 3, "the sibling's new row was skipped");
    }

    /// The data-migration case: a sibling that had no ledger when the verdict
    /// was cached, and starts one afterwards, is a first-time import.
    #[test]
    fn a_sibling_ledger_that_appears_after_a_warm_read_is_imported_once() {
        let dir = fresh_repo();
        let repo = canonical(dir.path());
        let (_parent, worktree) = linked(dir.path());
        // A warm read over a family with no sibling ledger: nothing to import.
        record(&repo);
        repository_address(&repo).expect("first address");
        repository_address(&repo).expect("second address");

        record(&worktree);

        let address = repository_address(&repo).expect("address after first sibling ledger");
        let rows = crate::ledger::tail(&address.anchor, 0, 100).expect("tail");
        assert_eq!(rows.len(), 2, "the first-time sibling import was skipped");
        repository_address(&repo).expect("and again");
        let rows = crate::ledger::tail(&address.anchor, 0, 100).expect("tail");
        assert_eq!(rows.len(), 2, "the import must stay idempotent");
    }

    /// A worktree added after a warm read joins the family: the cached
    /// resolution must not freeze the member list.
    #[test]
    fn a_worktree_added_after_a_warm_read_joins_the_family() {
        let (dir, repo, _siblings) = family_with_legacy_ledgers(1);
        repository_address(&repo).expect("warm address");
        let (_late_parent, late) = linked(dir.path());
        record(&late);

        let address = repository_address(&repo).expect("address after a worktree was added");
        let rows = crate::ledger::tail(&address.anchor, 0, 100).expect("tail");
        assert_eq!(
            rows.len(),
            2,
            "the new worktree's ledger was never consolidated"
        );
        assert_eq!(
            resolve(&late, &late).expect("a binding lookup from the new worktree"),
            None
        );
    }

    /// Remembering the family must not turn a forged checkout into a member: a
    /// directory whose gitfile points at the repository's git dir is not in the
    /// registry, warm cache or not.
    #[test]
    fn a_forged_checkout_is_refused_after_a_warm_read() {
        let (dir, repo, _siblings) = family_with_legacy_ledgers(1);
        repository_address(&repo).expect("warm address");
        let impostor = tempfile::tempdir().expect("impostor directory");
        std::fs::write(
            impostor.path().join(".git"),
            format!("gitdir: {}\n", dir.path().join(".git").display()),
        )
        .expect("impostor gitfile");
        crate::test_support::trust_repo(impostor.path());

        let error = bind(&repo, &canonical(impostor.path()), "TASK-1")
            .expect_err("a forged checkout must not resolve");
        assert_eq!(error.code, "unrelated_worktree", "{error}");
    }

    /// A worktree removed after a warm read leaves the family: it can no longer
    /// be addressed, and the cached member list must not authenticate it.
    #[test]
    fn a_worktree_removed_after_a_warm_read_is_no_longer_authenticated() {
        let (dir, repo, siblings) = family_with_legacy_ledgers(1);
        let gone = siblings[0].1.clone();
        repository_address(&gone).expect("warm address from the worktree");

        // The fixture wrote `gone`'s legacy ledger through this process's
        // connection registry, which keeps it open. An install's legacy ledger
        // is read and closed, never held, and on Windows a held database is a
        // file `git worktree remove` cannot delete ("Invalid argument").
        crate::ledger::tests_support::reset_registry_for(&gone);
        crate::test_support::git_in(dir.path(), &["worktree", "remove", "--force", &gone]);

        let error = repository_address(&gone).expect_err("a removed worktree must not resolve");
        assert_eq!(error.code, MISSING_WORKTREE, "{error}");
        repository_address(&repo).expect("the repository itself still resolves");
    }
}

#[cfg(test)]
mod history_tests;

#[cfg(test)]
mod adversarial_tests;
#[cfg(test)]
mod authority_tests;

#[cfg(test)]
mod adversarial2_tests;
