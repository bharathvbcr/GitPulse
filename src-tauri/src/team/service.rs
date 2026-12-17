//! Orchestration layer for Team Space lifecycle, signed roster management,
//! kill switch enforcement, and Git-native orphan-ref Space backlogs.
//!
//! All Space operations are gated behind the opt-in `team_space.enabled`
//! setting in `tools.json` and operate 100% locally/offline with zero cloud
//! relay dependency.

use super::backlog_cache::SpaceBacklogCache;
use super::backlog_git::{
    backlog_ref_name, commit_backlog_snapshot, fetch_backlog_ref, merge_backlog_refs,
    push_backlog_ref, read_tree_snapshot, repo_git_identity_fallback, resolve_ref_oid,
    task_commit_history, BacklogTreeSnapshot, CommitMetadata,
};
use super::backlog_schema::{apply_tombstone, build_task_record};
use super::enforce::{self, Paths};
use super::roster::{
    decode_and_verify_signed_invite, encode_signed_invite, parse_invite_input,
    sign_roster_manifest, validate_assignee_against_roster, verify_roster_manifest,
    SignedInvitePayload, SIGNED_INVITE_PREFIX,
};
use super::state::{
    self, decode_verifying_key, encode_verifying_key, format_unix_rfc3339, is_valid_account,
    is_valid_id, iso_now_utc, load_or_create_identity_key, random_hex, unix_now_secs,
    verifying_key_fingerprint, Accepted, Attachment, InviteRecord, SpaceRecord, TeamState, PAUSED,
    RUNNING,
};
use super::types::{
    RosterMember, SignedRosterManifest, SpaceBacklogFieldResolution, SpaceBacklogListResult,
    SpaceBacklogLocalBinding, SpaceBacklogMergeResult, SpaceBacklogSyncResult, SpaceRole,
    SpaceTaskHistoryEntry, SpaceTaskInput, SpaceTaskRecord, TeamAttachment, TeamSpace,
    TeamSpaceDevice, TeamSpaceDeviceMember, TeamSpaceInvite, TeamSpaceInviteBundle,
    TeamSpaceJoinResult, TeamSpaceMember, TeamSpaceMemberRemoval, TeamSpaceRoster, TeamSpaceState,
    TeamStatus, TeamSwitch,
};
use crate::engine::git_cli::validate_repo_git_safe;
use crate::tool_config::{self, TeamSpaceSettings};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const DEFAULT_INVITE_TTL_SECS: u64 = 7 * 86_400;
const MAX_INVITE_TTL_SECS: u64 = 30 * 86_400;

/// Process-wide registry of per-config-dir locks so concurrent `TeamService`
/// instances (including `pause_space` and `backlog_push`) serialize on the
/// same synchronization boundary instead of racing on `team-state.json`.
fn lock_for_config_dir(dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(canonical)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Coordinates Team Space state, signed roster manifests, kill switch, and
/// Git-native Space backlogs within a config directory.
pub struct TeamService {
    config_dir: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl TeamService {
    /// Creates a `TeamService` rooted at an explicit directory (used in tests
    /// and by [`Self::global`]).
    pub fn in_dir(config_dir: PathBuf) -> Self {
        let lock = lock_for_config_dir(&config_dir);
        Self { config_dir, lock }
    }

    /// Resolves the per-user Waylode config directory for Team Space state.
    pub fn global() -> Result<Self, String> {
        let dir = tool_config::default_config_dir()
            .ok_or_else(|| "Waylode config directory is unavailable".to_string())?;
        Ok(Self::in_dir(dir))
    }

    fn state_path(&self) -> PathBuf {
        self.config_dir.join(state::FILE_NAME)
    }

    fn is_enabled(&self) -> bool {
        tool_config::team_space_settings_in(&self.config_dir).enabled
    }

    fn require_enabled(&self) -> Result<(), String> {
        if !self.is_enabled() {
            return Err(
                "Team Space is opt-in and currently disabled. Enable Team Space to manage Spaces and shared backlogs."
                    .to_string(),
            );
        }
        Ok(())
    }

    /// Toggles the opt-in Team Space gate in `tools.json`.
    pub fn set_enabled(&self, enabled: bool) -> Result<TeamStatus, String> {
        tool_config::set_team_space_settings(TeamSpaceSettings { enabled })?;
        Ok(self.status())
    }

    fn load_state_unlocked(&self) -> Result<TeamState, String> {
        match state::load(&self.state_path()) {
            Ok(Some(st)) => Ok(st),
            Ok(None) => Ok(TeamState::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn save_state_unlocked(&self, st: &TeamState) -> Result<(), String> {
        state::save(&self.state_path(), st).map_err(|e| e.to_string())
    }

    /// Ensures this host has a stable Ed25519 identity keypair, device id, and
    /// local canonical account identifier.
    fn ensure_local_identity_unlocked(
        &self,
        st: &mut TeamState,
    ) -> Result<(ed25519_dalek::SigningKey, String, String, String), String> {
        let signing_key = load_or_create_identity_key(&self.config_dir)?;
        let fp = verifying_key_fingerprint(&signing_key.verifying_key());
        let account = st
            .local_account
            .clone()
            .unwrap_or_else(|| format!("local:{}", &fp[..16]));
        let device_id = st
            .device_id
            .clone()
            .unwrap_or_else(|| format!("dev-{}", &fp[..12]));
        let login = st.local_login.clone().unwrap_or_else(|| {
            std::env::var("USER")
                .or_else(|_| std::env::var("USERNAME"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "local-member".to_string())
        });
        st.local_account = Some(account.clone());
        st.device_id = Some(device_id.clone());
        st.local_login = Some(login.clone());
        Ok((signing_key, account, login, device_id))
    }

    /// Local Team Space status: never touches the network and never returns an error.
    pub fn status(&self) -> TeamStatus {
        let enabled = self.is_enabled();
        let identity_fp = load_or_create_identity_key(&self.config_dir)
            .ok()
            .map(|k| verifying_key_fingerprint(&k.verifying_key()));
        match state::load(&self.state_path()) {
            Ok(Some(st)) => {
                let attachments = st
                    .attachments
                    .iter()
                    .map(|a| TeamAttachment {
                        path: a.path.clone(),
                        space_id: a.space_id.clone(),
                    })
                    .collect();
                let spaces = st
                    .spaces
                    .iter()
                    .map(|(space_id, rec)| {
                        let (
                            sw_state,
                            seq,
                            reason,
                            verified,
                            unverified_reason,
                            signer_device,
                            accepted_at,
                        ) = match &rec.accepted {
                            Some(acc) => (
                                if acc.is_paused() { PAUSED } else { RUNNING },
                                acc.seq,
                                acc.reason.clone(),
                                acc.verified,
                                acc.unverified_reason.clone(),
                                acc.signer_device.clone(),
                                Some(acc.accepted_at),
                            ),
                            None => (RUNNING, 0, None, true, None, None, None),
                        };
                        TeamSpaceState {
                            space_id: space_id.clone(),
                            state: sw_state,
                            seq,
                            reason,
                            verified,
                            unverified_reason,
                            signer_device,
                            accepted_at,
                            checked_at: rec.checked_at,
                            last_error: rec.last_error.clone(),
                            enforce_pause_lock: rec.enforce_pause_lock,
                            quorum_required: rec.quorum_required,
                            require_peer_review: rec.require_peer_review,
                        }
                    })
                    .collect();
                TeamStatus {
                    build: "present",
                    enabled,
                    device_id: st.device_id,
                    local_account: st.local_account,
                    identity_fingerprint: identity_fp,
                    problem: None,
                    attachments,
                    spaces,
                }
            }
            Ok(None) => TeamStatus {
                build: "present",
                enabled,
                device_id: None,
                local_account: None,
                identity_fingerprint: identity_fp,
                problem: None,
                attachments: Vec::new(),
                spaces: Vec::new(),
            },
            Err(error) => TeamStatus {
                build: "present",
                enabled,
                device_id: None,
                local_account: None,
                identity_fingerprint: identity_fp,
                problem: Some(error.to_string()),
                attachments: Vec::new(),
                spaces: Vec::new(),
            },
        }
    }

    /// Re-reads local Team Space state and returns fresh status.
    pub fn refresh(&self) -> Result<TeamStatus, String> {
        self.require_enabled()?;
        Ok(self.status())
    }

    /// Lists all Team Spaces known to this machine.
    pub fn list_spaces(&self) -> Result<Vec<TeamSpace>, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let st = self.load_state_unlocked()?;
        Ok(st
            .spaces
            .iter()
            .map(|(space_id, rec)| to_team_space(space_id, rec))
            .collect())
    }

    /// Creates a new Team Space with this host's verified Ed25519 identity as
    /// `owner` and pins its public key in `team-state.json`.
    pub fn create_space(&self, name: &str, require_grants: bool) -> Result<TeamSpace, String> {
        self.require_enabled()?;
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > 80
            || trimmed.chars().any(char::is_control)
        {
            return Err("Space name must be 1..=80 printable characters".to_string());
        }
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, account, login, _device_id) =
            self.ensure_local_identity_unlocked(&mut st)?;
        let space_id = format!("spc_{}", random_hex(8)?);
        let pub_b64 = encode_verifying_key(&signing_key.verifying_key());
        let now_iso = iso_now_utc();

        let mut pinned = BTreeMap::new();
        pinned.insert(account.clone(), pub_b64.clone());

        let mut members = BTreeMap::new();
        members.insert(
            account.clone(),
            RosterMember {
                account: account.clone(),
                login,
                role: SpaceRole::Owner.as_str().to_string(),
                public_key_b64: Some(pub_b64),
                joined_at: now_iso,
            },
        );

        let rec = SpaceRecord {
            name: trimmed.to_string(),
            require_grants,
            pinned_identities: pinned,
            local_role: Some(SpaceRole::Owner.as_str().to_string()),
            members,
            roster_version: 1,
            checked_at: Some(unix_now_secs()),
            ..SpaceRecord::default()
        };
        let out = to_team_space(&space_id, &rec);
        st.spaces.insert(space_id, rec);
        self.save_state_unlocked(&st)?;
        Ok(out)
    }

    /// Mints an invite code and trust-anchored `waylode://space/join` URI with
    /// the admin's Ed25519 identity fingerprint.
    pub fn create_invite(
        &self,
        space_id: &str,
        ttl_seconds: Option<u64>,
    ) -> Result<TeamSpaceInviteBundle, String> {
        self.require_enabled()?;
        if !is_valid_id(space_id) {
            return Err(format!("Invalid space_id '{space_id}'"));
        }
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, account, _, _) = self.ensure_local_identity_unlocked(&mut st)?;
        self.require_admin_role(&st, space_id)?;

        let ttl = ttl_seconds
            .unwrap_or(DEFAULT_INVITE_TTL_SECS)
            .clamp(60, MAX_INVITE_TTL_SECS);
        let now = unix_now_secs();
        let expires_at = now + ttl as i64;
        let invite_id = format!("inv_{}", random_hex(10)?);
        let pub_b64 = encode_verifying_key(&signing_key.verifying_key());
        let fp = verifying_key_fingerprint(&signing_key.verifying_key());
        let space_name = st
            .spaces
            .get(space_id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| space_id.to_string());

        let token = encode_signed_invite(
            &SignedInvitePayload {
                v: 1,
                id: invite_id.clone(),
                space_id: space_id.to_string(),
                space_name,
                role: SpaceRole::Developer.as_str().to_string(),
                target_account: None,
                created_by: account.clone(),
                admin_public_key_b64: pub_b64.clone(),
                created_at: now,
                expires_at,
            },
            &signing_key,
        )?;

        st.invites.insert(
            invite_id,
            InviteRecord {
                code: token.clone(),
                space_id: space_id.to_string(),
                role: SpaceRole::Developer.as_str().to_string(),
                target_account: None,
                created_by: account,
                admin_public_key_b64: pub_b64,
                admin_fingerprint: fp.clone(),
                created_at: now,
                expires_at,
                consumed: false,
            },
        );
        self.save_state_unlocked(&st)?;

        let invite_uri = format!("waylode://space/join?code={token}&admin_fp={fp}");
        Ok(TeamSpaceInviteBundle {
            space_id: space_id.to_string(),
            code: token,
            expires_at: Some(format_unix_rfc3339(expires_at)),
            admin_fingerprint: Some(fp),
            invite_uri: Some(invite_uri),
        })
    }

    /// Joins a Team Space using an invite code, signed offline token (`wli1.`),
    /// or full `waylode://space/join?code=...&admin_fp=...` URI. When `admin_fp`
    /// is provided, verifies the admin's Ed25519 identity fingerprint and pins
    /// the verified admin public key in `team-state.json`.
    pub fn join_space(
        &self,
        code: &str,
        admin_fp: Option<&str>,
    ) -> Result<TeamSpaceJoinResult, String> {
        self.require_enabled()?;
        let (parsed_code, parsed_fp) = parse_invite_input(code, admin_fp);
        if parsed_code.is_empty() {
            return Err("Invite code must not be empty".to_string());
        }
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, account, login, _) = self.ensure_local_identity_unlocked(&mut st)?;

        let (
            invite_key,
            space_id,
            space_name,
            role,
            target_account,
            created_by,
            admin_public_key_b64,
            computed_fp,
            created_at,
            expires_at,
        ) = if parsed_code.starts_with(SIGNED_INVITE_PREFIX) {
            let (payload, fp) = decode_and_verify_signed_invite(&parsed_code)?;
            if st
                .invites
                .get(&payload.id)
                .is_some_and(|existing| existing.consumed)
            {
                return Err("Invite code has already been used".to_string());
            }
            if unix_now_secs() > payload.expires_at {
                return Err("Invite code has expired".to_string());
            }
            (
                payload.id,
                payload.space_id,
                payload.space_name,
                payload.role,
                payload.target_account,
                payload.created_by,
                payload.admin_public_key_b64,
                fp,
                payload.created_at,
                payload.expires_at,
            )
        } else {
            let invite = st
                .invites
                .get(&parsed_code)
                .cloned()
                .ok_or_else(|| "Invite code not found or invalid".to_string())?;
            if invite.consumed {
                return Err("Invite code has already been used".to_string());
            }
            if unix_now_secs() > invite.expires_at {
                return Err("Invite code has expired".to_string());
            }
            let admin_key = decode_verifying_key(&invite.admin_public_key_b64)?;
            let fp = verifying_key_fingerprint(&admin_key);
            if fp != invite.admin_fingerprint {
                return Err("Invite admin public key does not match its fingerprint".to_string());
            }
            let s_name = st
                .spaces
                .get(&invite.space_id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| invite.space_id.clone());
            (
                parsed_code.clone(),
                invite.space_id,
                s_name,
                invite.role,
                invite.target_account,
                invite.created_by,
                invite.admin_public_key_b64,
                fp,
                invite.created_at,
                invite.expires_at,
            )
        };

        if let Some(expected_fp) = parsed_fp.as_deref() {
            if !expected_fp.eq_ignore_ascii_case(&computed_fp) {
                return Err(
                    "Admin identity fingerprint mismatch: refusing to join untrusted Space"
                        .to_string(),
                );
            }
        }

        let rec = st
            .spaces
            .entry(space_id.clone())
            .or_insert_with(|| SpaceRecord {
                name: space_name.clone(),
                ..SpaceRecord::default()
            });
        rec.pinned_identities
            .insert(created_by.clone(), admin_public_key_b64.clone());

        let member_account = target_account.clone().unwrap_or(account);
        if !rec.members.contains_key(&member_account) {
            rec.members.insert(
                member_account.clone(),
                RosterMember {
                    account: member_account,
                    login,
                    role: role.clone(),
                    public_key_b64: Some(encode_verifying_key(&signing_key.verifying_key())),
                    joined_at: iso_now_utc(),
                },
            );
            rec.roster_version = rec.roster_version.saturating_add(1).max(1);
        }
        if rec.local_role.is_none() {
            rec.local_role = Some(role.clone());
        }

        let out_space = to_team_space(&space_id, rec);
        st.invites.insert(
            invite_key,
            InviteRecord {
                code: parsed_code,
                space_id,
                role,
                target_account,
                created_by: created_by.clone(),
                admin_public_key_b64,
                admin_fingerprint: computed_fp.clone(),
                created_at,
                expires_at,
                consumed: true,
            },
        );
        self.save_state_unlocked(&st)?;

        Ok(TeamSpaceJoinResult {
            space: out_space,
            pinned_admin_account: Some(created_by),
            pinned_admin_fingerprint: Some(computed_fp),
        })
    }

    /// Lists Space members (`cmd_team_list_members`).
    pub fn list_members(&self, space_id: &str) -> Result<Vec<TeamSpaceMember>, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let st = self.load_state_unlocked()?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        Ok(rec
            .members
            .values()
            .map(|m| TeamSpaceMember {
                account: m.account.clone(),
                login: m.login.clone(),
                role: m.role.clone(),
                joined_at: Some(m.joined_at.clone()),
                device_count: 1,
            })
            .collect())
    }

    /// Lists deduplicated Space members (`cmd_team_list_space_members`).
    pub fn list_space_members(&self, space_id: &str) -> Result<Vec<TeamSpaceDeviceMember>, String> {
        let members = self.list_members(space_id)?;
        Ok(members
            .into_iter()
            .map(|m| TeamSpaceDeviceMember {
                account: m.account,
                login: m.login,
                role: m.role,
            })
            .collect())
    }

    /// Returns the combined member & device roster plus signed manifest metadata
    /// (`cmd_team_list_space_roster`).
    pub fn list_space_roster(&self, space_id: &str) -> Result<TeamSpaceRoster, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, local_account, _, device_id) =
            self.ensure_local_identity_unlocked(&mut st)?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;

        let members: Vec<TeamSpaceMember> = rec
            .members
            .values()
            .map(|m| TeamSpaceMember {
                account: m.account.clone(),
                login: m.login.clone(),
                role: m.role.clone(),
                joined_at: Some(m.joined_at.clone()),
                device_count: 1,
            })
            .collect();

        let devices: Vec<TeamSpaceDevice> = rec
            .members
            .values()
            .map(|m| TeamSpaceDevice {
                device_id: if m.account == local_account {
                    device_id.clone()
                } else {
                    format!("dev-{}", m.account)
                },
                account: m.account.clone(),
                login: m.login.clone(),
                role: m.role.clone(),
                name: format!("{}'s workstation", m.login),
                kind: "desktop".to_string(),
                has_x25519_key: false,
                certified: m.public_key_b64.is_some(),
            })
            .collect();

        let manifest =
            self.build_signed_manifest_for_space(space_id, rec, &local_account, &signing_key);
        let manifest_verified = manifest.as_ref().is_ok_and(|m| {
            verify_roster_manifest(m, space_id, &rec.pinned_identities).is_verified()
        });

        Ok(TeamSpaceRoster {
            space_id: space_id.to_string(),
            members,
            devices,
            manifest_version: rec.roster_version,
            manifest_verified,
            signer_account: manifest.ok().map(|m| m.signer_account),
        })
    }

    /// Invites a teammate to a Space as an admin, adds them to the Space roster,
    /// increments the signed roster manifest version, and re-signs any attached
    /// repository's orphan backlog ref manifest.
    pub fn invite_member(
        &self,
        space_id: &str,
        target: &str,
        role: Option<&str>,
    ) -> Result<TeamSpaceInvite, String> {
        self.require_enabled()?;
        let target_clean = target.trim();
        if !is_valid_account(target_clean) {
            return Err(format!("Invalid target member identifier '{target}'"));
        }
        let parsed_role = match role {
            Some(r) => SpaceRole::parse(r).ok_or_else(|| format!("Invalid Space role '{r}'"))?,
            None => SpaceRole::Developer,
        };

        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, local_account, _, _) = self.ensure_local_identity_unlocked(&mut st)?;
        self.require_admin_role(&st, space_id)?;

        let rec = st
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        if let Some(limit) = rec.seat_limit {
            if rec.members.len() as u32 >= limit && !rec.members.contains_key(target_clean) {
                return Err("seat_limit_exceeded: Space has reached its seat limit".to_string());
            }
        }

        let now = unix_now_secs();
        let now_iso = format_unix_rfc3339(now);
        rec.members.insert(
            target_clean.to_string(),
            RosterMember {
                account: target_clean.to_string(),
                login: target_clean.to_string(),
                role: parsed_role.as_str().to_string(),
                public_key_b64: None,
                joined_at: now_iso,
            },
        );
        rec.roster_version = rec.roster_version.saturating_add(1);

        let space_name = rec.name.clone();
        let invite_id = format!("inv_{}", random_hex(8)?);
        let expires_at = now + DEFAULT_INVITE_TTL_SECS as i64;
        let pub_b64 = encode_verifying_key(&signing_key.verifying_key());
        let fp = verifying_key_fingerprint(&signing_key.verifying_key());
        let token = encode_signed_invite(
            &SignedInvitePayload {
                v: 1,
                id: invite_id.clone(),
                space_id: space_id.to_string(),
                space_name,
                role: parsed_role.as_str().to_string(),
                target_account: Some(target_clean.to_string()),
                created_by: local_account.clone(),
                admin_public_key_b64: pub_b64.clone(),
                created_at: now,
                expires_at,
            },
            &signing_key,
        )?;
        st.invites.insert(
            invite_id,
            InviteRecord {
                code: token.clone(),
                space_id: space_id.to_string(),
                role: parsed_role.as_str().to_string(),
                target_account: Some(target_clean.to_string()),
                created_by: local_account.clone(),
                admin_public_key_b64: pub_b64,
                admin_fingerprint: fp,
                created_at: now,
                expires_at,
                consumed: false,
            },
        );
        self.save_state_unlocked(&st)?;
        self.sync_signed_roster_to_attached_repos(&st, space_id, &local_account, &signing_key);

        Ok(TeamSpaceInvite {
            space_id: space_id.to_string(),
            account: Some(target_clean.to_string()),
            code: Some(token),
            role: parsed_role.as_str().to_string(),
            expires_at: Some(format_unix_rfc3339(expires_at)),
        })
    }

    /// Removes a member from a Space as an admin and re-signs the roster manifest.
    pub fn remove_member(
        &self,
        space_id: &str,
        account: &str,
    ) -> Result<TeamSpaceMemberRemoval, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, local_account, _, _) = self.ensure_local_identity_unlocked(&mut st)?;
        self.require_admin_role(&st, space_id)?;

        if account == local_account {
            return Err("Cannot remove the active local Space owner/admin".to_string());
        }
        let rec = st
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        let removed = rec.members.remove(account).is_some();
        if !removed {
            return Err(format!(
                "Member '{account}' not found in Space '{space_id}'"
            ));
        }
        rec.roster_version = rec.roster_version.saturating_add(1);
        let member_count = Some(rec.members.len() as u32);
        let seat_limit = rec.seat_limit;
        self.save_state_unlocked(&st)?;
        self.sync_signed_roster_to_attached_repos(&st, space_id, &local_account, &signing_key);

        Ok(TeamSpaceMemberRemoval {
            space_id: space_id.to_string(),
            account: account.to_string(),
            removed,
            member_count,
            seat_limit,
        })
    }

    /// Updates a Space member's role as an admin and re-signs the roster manifest.
    pub fn set_member_role(
        &self,
        space_id: &str,
        account: &str,
        role: &str,
    ) -> Result<TeamSpaceMember, String> {
        self.require_enabled()?;
        let parsed =
            SpaceRole::parse(role).ok_or_else(|| format!("Invalid Space role '{role}'"))?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, local_account, _, _) = self.ensure_local_identity_unlocked(&mut st)?;
        self.require_admin_role(&st, space_id)?;

        let rec = st
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        let member = rec
            .members
            .get_mut(account)
            .ok_or_else(|| format!("Member '{account}' not found in Space '{space_id}'"))?;
        member.role = parsed.as_str().to_string();
        let out = TeamSpaceMember {
            account: member.account.clone(),
            login: member.login.clone(),
            role: member.role.clone(),
            joined_at: Some(member.joined_at.clone()),
            device_count: 1,
        };
        rec.roster_version = rec.roster_version.saturating_add(1);
        self.save_state_unlocked(&st)?;
        self.sync_signed_roster_to_attached_repos(&st, space_id, &local_account, &signing_key);
        Ok(out)
    }

    /// Attaches a local repository to a Space so its orphan ref
    /// (`refs/waylode/space/<space_id>/backlog`) can host the Space backlog.
    pub fn attach_repository(
        &self,
        repo_path: &str,
        space_id: &str,
        _break_glass_token: Option<&str>,
    ) -> Result<TeamAttachment, String> {
        self.require_enabled()?;
        if !is_valid_id(space_id) {
            return Err(format!("Invalid space_id '{space_id}'"));
        }
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let (key, root) = enforce::repo_key(&canonical)
            .ok_or_else(|| format!("Could not resolve Git common dir for '{repo_path}'"))?;

        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        if !st.spaces.contains_key(space_id) {
            return Err(format!("Space '{space_id}' not found"));
        }

        // Pause-lock check when switching away from a paused space.
        if let Some(prev_space) = st.space_for(&key) {
            if prev_space != space_id && st.is_space_paused(prev_space) {
                if let Some(prev_rec) = st.spaces.get(prev_space) {
                    let is_admin = prev_rec
                        .local_role
                        .as_deref()
                        .and_then(SpaceRole::parse)
                        .is_some_and(SpaceRole::can_admin);
                    if prev_rec.enforce_pause_lock && !is_admin {
                        return Err(format!(
                            "Repository is pause-locked to paused Space '{prev_space}'"
                        ));
                    }
                }
            }
        }

        st.attachments.retain(|a| a.repo != key);
        let display_path = root.to_string_lossy().into_owned();
        st.attachments.push(Attachment {
            repo: key,
            path: display_path.clone(),
            space_id: space_id.to_string(),
            attached_at: unix_now_secs(),
        });
        self.save_state_unlocked(&st)?;

        Ok(TeamAttachment {
            path: display_path,
            space_id: space_id.to_string(),
        })
    }

    /// Detaches a local repository from its Space.
    pub fn detach_repository(
        &self,
        repo_path: &str,
        _break_glass_token: Option<&str>,
    ) -> Result<(), String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let (key, _) = enforce::repo_key(&canonical)
            .ok_or_else(|| format!("Could not resolve Git common dir for '{repo_path}'"))?;

        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        if let Some(prev_space) = st.space_for(&key) {
            if st.is_space_paused(prev_space) {
                if let Some(prev_rec) = st.spaces.get(prev_space) {
                    let is_admin = prev_rec
                        .local_role
                        .as_deref()
                        .and_then(SpaceRole::parse)
                        .is_some_and(SpaceRole::can_admin);
                    if prev_rec.enforce_pause_lock && !is_admin {
                        return Err(format!(
                            "Repository is pause-locked to paused Space '{prev_space}'"
                        ));
                    }
                }
            }
        }
        st.attachments.retain(|a| a.repo != key);
        self.save_state_unlocked(&st)?;
        Ok(())
    }

    /// Pauses a Space as an admin (activates the Space kill switch).
    pub fn pause_space(&self, space_id: &str, reason: Option<&str>) -> Result<TeamSwitch, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (_, _, _, device_id) = self.ensure_local_identity_unlocked(&mut st)?;
        self.require_admin_role(&st, space_id)?;

        let rec = st
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        let next_seq = rec.accepted.as_ref().map_or(1, |a| a.seq + 1);
        let sanitized_reason = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(state::MAX_REASON_CHARS).collect::<String>());
        let now = unix_now_secs();
        rec.accepted = Some(Accepted {
            state: PAUSED.to_string(),
            seq: next_seq,
            reason: sanitized_reason,
            verified: true,
            unverified_reason: None,
            signer_device: Some(device_id),
            accepted_at: now,
        });
        rec.checked_at = Some(now);
        self.save_state_unlocked(&st)?;

        Ok(TeamSwitch {
            space_id: space_id.to_string(),
            state: PAUSED,
            seq: next_seq,
            applied: true,
        })
    }

    /// Resumes a paused Space as an admin.
    pub fn resume_space(&self, space_id: &str) -> Result<TeamSwitch, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (_, _, _, device_id) = self.ensure_local_identity_unlocked(&mut st)?;
        self.require_admin_role(&st, space_id)?;

        let rec = st
            .spaces
            .get_mut(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        let next_seq = rec.accepted.as_ref().map_or(1, |a| a.seq + 1);
        let now = unix_now_secs();
        rec.accepted = Some(Accepted {
            state: RUNNING.to_string(),
            seq: next_seq,
            reason: None,
            verified: true,
            unverified_reason: None,
            signer_device: Some(device_id),
            accepted_at: now,
        });
        rec.checked_at = Some(now);
        self.save_state_unlocked(&st)?;

        Ok(TeamSwitch {
            space_id: space_id.to_string(),
            state: RUNNING,
            seq: next_seq,
            applied: true,
        })
    }

    // ── Git-native Space Backlog Operations ──────────────────────────────────

    /// Indexes `refs/waylode/space/<space_id>/backlog` in `repo_path` into the
    /// isolated `space-backlog-cache.sqlite` and returns all cached Space tasks.
    pub fn backlog_list(
        &self,
        repo_path: &str,
        space_id: &str,
        include_tombstoned: bool,
    ) -> Result<SpaceBacklogListResult, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let (repo_key, _) = enforce::repo_key(&canonical)
            .ok_or_else(|| format!("Could not resolve Git common dir for '{repo_path}'"))?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let st = self.load_state_unlocked()?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        let cache = SpaceBacklogCache::open_in(&self.config_dir)?;
        cache.sync_and_list(
            &canonical,
            &repo_key,
            space_id,
            &rec.pinned_identities,
            include_tombstoned,
        )
    }

    /// Creates or updates a Space task on `refs/waylode/space/<space_id>/backlog`
    /// without touching the working tree, index, source branches, or
    /// `workbench.sqlite`. Validates the assignee against the signed Space
    /// roster manifest before committing.
    pub fn backlog_upsert_task(
        &self,
        repo_path: &str,
        space_id: &str,
        input: SpaceTaskInput,
    ) -> Result<SpaceTaskRecord, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let (repo_key, _) = enforce::repo_key(&canonical)
            .ok_or_else(|| format!("Could not resolve Git common dir for '{repo_path}'"))?;

        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (signing_key, local_account, local_login, _) =
            self.ensure_local_identity_unlocked(&mut st)?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?
            .clone();

        let role = rec
            .local_role
            .as_deref()
            .and_then(SpaceRole::parse)
            .unwrap_or(SpaceRole::Developer);
        if !role.can_edit_backlog() {
            return Err(format!(
                "Role '{}' is read-only and cannot modify Space backlog tasks",
                role.as_str()
            ));
        }

        let ref_name = backlog_ref_name(space_id)?;
        let current_oid = resolve_ref_oid(&canonical, &ref_name)?;
        let mut snapshot = match current_oid.as_deref() {
            Some(oid) => read_tree_snapshot(&canonical, oid)?,
            None => BacklogTreeSnapshot::default(),
        };

        // Ensure signed roster manifest is present and up-to-date.
        let manifest = match &snapshot.roster {
            Some(existing_manifest) if existing_manifest.version >= rec.roster_version => {
                existing_manifest.clone()
            }
            _ => {
                let signed = self.build_signed_manifest_for_space(
                    space_id,
                    &rec,
                    &local_account,
                    &signing_key,
                )?;
                snapshot.roster = Some(signed.clone());
                signed
            }
        };

        // Validate assignee against the signed Space roster manifest BEFORE commit.
        let assignee_opt = input
            .assignee
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        validate_assignee_against_roster(
            assignee_opt,
            &manifest,
            space_id,
            &rec.pinned_identities,
        )?;

        let task_uid = match input.task_uid.as_deref().map(str::trim) {
            Some(uid) if !uid.is_empty() => uid.to_string(),
            _ => format!("tsk_{}", random_hex(8)?),
        };
        let existing = snapshot.tasks.get(&task_uid).cloned();
        let now_iso = iso_now_utc();
        let record = build_task_record(
            space_id,
            &task_uid,
            &input,
            &local_account,
            &now_iso,
            existing.as_ref(),
        )?;

        let action = if existing.is_some() {
            "update"
        } else {
            "create"
        };
        let subject = format!(
            "{} task {}: {}",
            if existing.is_some() {
                "Update"
            } else {
                "Create"
            },
            task_uid,
            record.title
        );
        snapshot.tasks.insert(task_uid.clone(), record.clone());

        let (author_name, author_email) =
            self.verified_commit_author(&canonical, &local_account, &local_login);
        let _commit_oid = commit_backlog_snapshot(
            &canonical,
            &ref_name,
            &snapshot,
            current_oid.as_deref(),
            None,
            &CommitMetadata {
                space_id,
                action,
                task_uid: Some(&task_uid),
                subject: &subject,
                author_name: &author_name,
                author_email: &author_email,
                roster_account: &local_account,
            },
        )?;

        // Refresh isolated cache; Git commit is already durable so a transient
        // cache error should not fail the operation or trigger duplicate retries.
        if let Ok(cache) = SpaceBacklogCache::open_in(&self.config_dir) {
            let _ = cache.sync_and_list(
                &canonical,
                &repo_key,
                space_id,
                &rec.pinned_identities,
                true,
            );
        }

        Ok(record)
    }

    /// Archives or deletes a Space task by writing an explicit tombstone to
    /// `tasks/<task_uid>.json` on the orphan backlog ref.
    pub fn backlog_tombstone_task(
        &self,
        repo_path: &str,
        space_id: &str,
        task_uid: &str,
        tombstone_state: &str,
        reason: Option<&str>,
    ) -> Result<SpaceTaskRecord, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let (repo_key, _) = enforce::repo_key(&canonical)
            .ok_or_else(|| format!("Could not resolve Git common dir for '{repo_path}'"))?;

        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (_, local_account, local_login, _) = self.ensure_local_identity_unlocked(&mut st)?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?
            .clone();
        Self::require_backlog_edit_role(&rec)?;

        let ref_name = backlog_ref_name(space_id)?;
        let current_oid = resolve_ref_oid(&canonical, &ref_name)?
            .ok_or_else(|| format!("No backlog ref found for Space '{space_id}'"))?;
        let mut snapshot = read_tree_snapshot(&canonical, &current_oid)?;
        let existing = snapshot
            .tasks
            .get(task_uid)
            .ok_or_else(|| format!("Space task '{task_uid}' not found"))?;

        let now_iso = iso_now_utc();
        let updated = apply_tombstone(existing, tombstone_state, &local_account, &now_iso, reason)?;
        let subject = format!(
            "{} task {}: {}",
            if updated
                .tombstone
                .as_ref()
                .is_some_and(|t| t.state == "deleted")
            {
                "Delete"
            } else {
                "Archive"
            },
            task_uid,
            updated.title
        );
        snapshot.tasks.insert(task_uid.to_string(), updated.clone());

        let (author_name, author_email) =
            self.verified_commit_author(&canonical, &local_account, &local_login);
        let _commit_oid = commit_backlog_snapshot(
            &canonical,
            &ref_name,
            &snapshot,
            Some(&current_oid),
            None,
            &CommitMetadata {
                space_id,
                action: tombstone_state,
                task_uid: Some(task_uid),
                subject: &subject,
                author_name: &author_name,
                author_email: &author_email,
                roster_account: &local_account,
            },
        )?;

        if let Ok(cache) = SpaceBacklogCache::open_in(&self.config_dir) {
            let _ = cache.sync_and_list(
                &canonical,
                &repo_key,
                space_id,
                &rec.pinned_identities,
                true,
            );
        }
        Ok(updated)
    }

    /// Returns the auditable Git commit history and field diffs for one Space task.
    pub fn backlog_task_history(
        &self,
        repo_path: &str,
        space_id: &str,
        task_uid: &str,
        limit: Option<usize>,
    ) -> Result<Vec<SpaceTaskHistoryEntry>, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        task_commit_history(&canonical, space_id, task_uid, limit.unwrap_or(50))
    }

    /// Merges a divergent commit or ref (`theirs_ref_or_oid`) into
    /// `refs/waylode/space/<space_id>/backlog` using field-level 3-way merge.
    pub fn backlog_merge_ref(
        &self,
        repo_path: &str,
        space_id: &str,
        theirs_ref_or_oid: &str,
        resolutions: Option<Vec<SpaceBacklogFieldResolution>>,
        expected_ours_oid: Option<&str>,
    ) -> Result<SpaceBacklogMergeResult, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let (repo_key, _) = enforce::repo_key(&canonical)
            .ok_or_else(|| format!("Could not resolve Git common dir for '{repo_path}'"))?;
        let theirs_oid = resolve_ref_oid(&canonical, theirs_ref_or_oid)?
            .ok_or_else(|| format!("Could not resolve merge target '{theirs_ref_or_oid}'"))?;

        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let mut st = self.load_state_unlocked()?;
        let (_, local_account, local_login, _) = self.ensure_local_identity_unlocked(&mut st)?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?
            .clone();
        Self::require_backlog_edit_role(&rec)?;

        let (author_name, author_email) =
            self.verified_commit_author(&canonical, &local_account, &local_login);
        let now_iso = iso_now_utc();
        let result = merge_backlog_refs(
            &canonical,
            space_id,
            &theirs_oid,
            &rec.pinned_identities,
            &local_account,
            &author_name,
            &author_email,
            &now_iso,
            resolutions.as_deref(),
            expected_ours_oid,
        )?;

        if result.merged {
            if let Ok(cache) = SpaceBacklogCache::open_in(&self.config_dir) {
                let _ = cache.sync_and_list(
                    &canonical,
                    &repo_key,
                    space_id,
                    &rec.pinned_identities,
                    true,
                );
            }
        }
        Ok(result)
    }

    /// Pushes `refs/waylode/space/<space_id>/backlog` to a Git remote.
    /// **Fails closed** when the Space kill switch is paused, local state is
    /// unusable, or the local role is read-only. Serialized under the same
    /// config-dir lock as `pause_space` so a confirmed pause blocks subsequent
    /// push startup.
    pub fn backlog_push(
        &self,
        repo_path: &str,
        space_id: &str,
        remote: Option<&str>,
    ) -> Result<SpaceBacklogSyncResult, String> {
        self.require_enabled()?;
        let _guard = self.lock.lock().map_err(|_| "TeamService lock poisoned")?;
        let paths = Paths::from_config_dir(Some(&self.config_dir));
        let verdict = enforce::check_space(&paths, space_id);
        if let Some(reason) = enforce::refusal(&verdict) {
            return Err(reason);
        }
        let st = self.load_state_unlocked()?;
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        Self::require_backlog_edit_role(rec)?;

        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let remote_name = remote.unwrap_or("origin").trim();
        let ref_name = backlog_ref_name(space_id)?;
        let pushed_oid = push_backlog_ref(&canonical, space_id, remote_name)?;
        Ok(SpaceBacklogSyncResult {
            space_id: space_id.to_string(),
            remote: remote_name.to_string(),
            ref_name,
            remote_oid: Some(pushed_oid.clone()),
            local_oid: Some(pushed_oid),
            status: "pushed".to_string(),
            merge: None,
            extra: BTreeMap::new(),
        })
    }

    /// Fetches `refs/waylode/space/<space_id>/backlog` from a Git remote and
    /// runs the field-level three-way merge driver against the local orphan ref.
    pub fn backlog_fetch_and_merge(
        &self,
        repo_path: &str,
        space_id: &str,
        remote: Option<&str>,
    ) -> Result<SpaceBacklogSyncResult, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let remote_name = remote.unwrap_or("origin").trim();
        let ref_name = backlog_ref_name(space_id)?;
        let remote_oid = fetch_backlog_ref(&canonical, space_id, remote_name)?;

        let Some(theirs_oid) = remote_oid else {
            let local_oid = resolve_ref_oid(&canonical, &ref_name)?;
            return Ok(SpaceBacklogSyncResult {
                space_id: space_id.to_string(),
                remote: remote_name.to_string(),
                ref_name,
                remote_oid: None,
                local_oid,
                status: "up_to_date".to_string(),
                merge: None,
                extra: BTreeMap::new(),
            });
        };

        let merge = self.backlog_merge_ref(repo_path, space_id, &theirs_oid, None, None)?;
        let status = if merge.merged {
            if merge.fast_forward {
                "fast_forward"
            } else {
                "merged"
            }
        } else {
            "conflict"
        };
        Ok(SpaceBacklogSyncResult {
            space_id: space_id.to_string(),
            remote: remote_name.to_string(),
            ref_name,
            remote_oid: Some(theirs_oid),
            local_oid: merge
                .commit_oid
                .clone()
                .or_else(|| Some(merge.ours_oid.clone())),
            status: status.to_string(),
            merge: Some(merge),
            extra: BTreeMap::new(),
        })
    }

    /// Explicitly binds a Space task to a local working branch when the user
    /// chooses to start local work.
    pub fn backlog_bind_local_branch(
        &self,
        space_id: &str,
        task_uid: &str,
        repo_path: &str,
        branch_name: &str,
    ) -> Result<SpaceBacklogLocalBinding, String> {
        self.require_enabled()?;
        let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.message().to_string())?;
        let cache = SpaceBacklogCache::open_in(&self.config_dir)?;
        cache.bind_local_branch(
            space_id,
            task_uid,
            &canonical.to_string_lossy(),
            branch_name,
        )
    }

    /// Unbinds a Space task from its local working branch.
    pub fn backlog_unbind_local_branch(
        &self,
        space_id: &str,
        task_uid: &str,
    ) -> Result<(), String> {
        self.require_enabled()?;
        let cache = SpaceBacklogCache::open_in(&self.config_dir)?;
        cache.unbind_local_branch(space_id, task_uid)
    }

    // ── Internal helpers ─────────────────────────────────────────────────────

    fn require_backlog_edit_role(rec: &SpaceRecord) -> Result<(), String> {
        let role = rec
            .local_role
            .as_deref()
            .and_then(SpaceRole::parse)
            .unwrap_or(SpaceRole::Developer);
        if !role.can_edit_backlog() {
            return Err(format!(
                "Role '{}' is read-only and cannot modify Space backlog tasks",
                role.as_str()
            ));
        }
        Ok(())
    }

    fn require_admin_role(&self, st: &TeamState, space_id: &str) -> Result<(), String> {
        let rec = st
            .spaces
            .get(space_id)
            .ok_or_else(|| format!("Space '{space_id}' not found"))?;
        let is_admin = rec
            .local_role
            .as_deref()
            .and_then(SpaceRole::parse)
            .is_some_and(SpaceRole::can_admin);
        if !is_admin {
            return Err(format!(
                "Admin or owner role is required for this action in Space '{space_id}'"
            ));
        }
        Ok(())
    }

    fn build_signed_manifest_for_space(
        &self,
        space_id: &str,
        rec: &SpaceRecord,
        signer_account: &str,
        signing_key: &ed25519_dalek::SigningKey,
    ) -> Result<SignedRosterManifest, String> {
        let members: Vec<RosterMember> = rec.members.values().cloned().collect();
        sign_roster_manifest(
            space_id,
            &rec.name,
            rec.roster_version.max(1),
            &iso_now_utc(),
            signer_account,
            members,
            signing_key,
        )
    }

    fn sync_signed_roster_to_attached_repos(
        &self,
        st: &TeamState,
        space_id: &str,
        local_account: &str,
        signing_key: &ed25519_dalek::SigningKey,
    ) {
        let Some(rec) = st.spaces.get(space_id) else {
            return;
        };
        let Ok(manifest) =
            self.build_signed_manifest_for_space(space_id, rec, local_account, signing_key)
        else {
            return;
        };
        let Ok(ref_name) = backlog_ref_name(space_id) else {
            return;
        };
        let local_login = st.local_login.as_deref().unwrap_or("local-member");
        for att in &st.attachments {
            if att.space_id != space_id {
                continue;
            }
            let repo = Path::new(&att.path);
            if !repo.is_dir() {
                continue;
            }
            let Ok(current_oid) = resolve_ref_oid(repo, &ref_name) else {
                continue;
            };
            let mut snapshot = match current_oid.as_deref() {
                Some(oid) => {
                    // Never substitute an empty snapshot when an existing ref
                    // cannot be read — doing so would drop all existing tasks.
                    let Ok(existing) = read_tree_snapshot(repo, oid) else {
                        continue;
                    };
                    existing
                }
                None => BacklogTreeSnapshot::default(),
            };
            snapshot.roster = Some(manifest.clone());
            let (author_name, author_email) =
                self.verified_commit_author(repo, local_account, local_login);
            let _ = commit_backlog_snapshot(
                repo,
                &ref_name,
                &snapshot,
                current_oid.as_deref(),
                None,
                &CommitMetadata {
                    space_id,
                    action: "roster_update",
                    task_uid: None,
                    subject: &format!("Update signed Space roster (v{})", manifest.version),
                    author_name: &author_name,
                    author_email: &author_email,
                    roster_account: local_account,
                },
            );
        }
    }

    fn verified_commit_author(
        &self,
        repo: &Path,
        local_account: &str,
        local_login: &str,
    ) -> (String, String) {
        let (git_name, git_email) = repo_git_identity_fallback(repo);
        let name = git_name.unwrap_or_else(|| local_login.to_string());
        let email = git_email.unwrap_or_else(|| format!("{local_account}@waylode.local"));
        (name, email)
    }
}

fn to_team_space(space_id: &str, rec: &SpaceRecord) -> TeamSpace {
    TeamSpace {
        space_id: space_id.to_string(),
        name: rec.name.clone(),
        role: rec
            .local_role
            .clone()
            .unwrap_or_else(|| SpaceRole::Developer.as_str().to_string()),
        require_grants: rec.require_grants,
        seat_limit: rec.seat_limit,
        member_count: Some(rec.members.len() as u32),
        billing_status: None,
        current_period_end: None,
    }
}
