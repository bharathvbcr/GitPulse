// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a session is, minted once when it spawns (spec 004, `data-model.md`
//! "SessionIdentity" and "SessionObserved"; shared with the isolation lane
//! through `contracts/session-identity.schema.json`).
//!
//! [`SessionIdentity`] is immutable: it records what the spawn owner decided,
//! not what the session later does. [`SessionObserved`] is what Waylode has
//! seen since, and its gate state can only get worse.
//!
//! The launcher is the logical agent the caller asked for. It is never read
//! back from the spawned program: a program called `claude` that the caller
//! launched as a shell is a shell, and an agent binary that was renamed or
//! wrapped (`/usr/bin/env ... ssh ... claude`) is still the agent.
//!
//! This lane only ever mints `isolation: None` and `egress: Open`. The other
//! variants are the contract's v1 names, kept so a record written by the
//! isolation lane parses; the v2 names the isolation lane has proposed are not
//! adopted here (spec "Open - Contract v2").

// The observed-state setters and the unread `observed` half are consumed by the
// mode table (T-16), Insights (T-18), the dock (T-19) and the ledger (T-15),
// which are separate tasks; this one mints and carries the identity.
#![cfg_attr(not(test), allow(dead_code))]

use serde::{Deserialize, Serialize};

/// The logical launcher of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Launcher {
    Claude,
    Agy,
    Codex,
    Manvi,
    Grok,
    Shell,
}

impl Launcher {
    /// The launcher a caller named, by its exact name. A path, a file stem or
    /// anything else is not a name: it is `None`, and the caller decides.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "claude" => Some(Self::Claude),
            "agy" => Some(Self::Agy),
            "codex" => Some(Self::Codex),
            "manvi" => Some(Self::Manvi),
            "grok" => Some(Self::Grok),
            "shell" => Some(Self::Shell),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Manvi => "manvi",
            Self::Grok => "grok",
            Self::Shell => "shell",
        }
    }
}

/// Whether a remote session works in the person's real checkout or a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Workspace {
    Open,
    Snapshot,
}

/// Where the session's process runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Placement {
    Local,
    Ssh {
        runner_id: String,
        host_alias: String,
        /// Hash of the `ssh -G` subset (see `runner::ssh::resolved_target_hash`).
        resolved_target_hash: String,
        /// `SHA256:` fingerprints of the pinned host keys.
        host_key_set: Vec<String>,
        remote_dir: String,
        workspace: Workspace,
        tmux_session: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner_session_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxEngine {
    Seatbelt,
    BwrapLandlock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerRuntime {
    DockerApi,
    AppleContainer,
}

/// What confines the session's process. Evidence comes from the isolation lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Isolation {
    None,
    OsSandbox {
        engine: SandboxEngine,
        profile_id: String,
    },
    Container {
        runtime: ContainerRuntime,
        image_digest: String,
        disposable: bool,
    },
}

/// Where the session's network traffic may go. Evidence comes from the isolation lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Egress {
    Open,
    Proxied { policy_id: String },
}

/// What stands between the agent and its tools. `Enforced` fails closed and
/// the agent's uid cannot remove it, so it is only for hosts Waylode provisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    None,
    Advisory,
    Enforced,
}

/// What the provider itself reports. It unlocks nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderSandbox {
    None,
    Codex,
    ClaudeSrt,
    AgySandbox,
}

/// Minted once at spawn; never changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionIdentity {
    pub session_id: String,
    pub launcher: Launcher,
    pub placement: Placement,
    pub isolation: Isolation,
    pub egress: Egress,
    pub gate: Gate,
    pub provider_sandbox: ProviderSandbox,
    pub minted_at: u64,
}

impl SessionIdentity {
    /// A session this lane spawns: no isolation, open egress, the provider's
    /// own sandbox unreported, and the gate the caller can vouch for.
    pub fn mint(
        session_id: &str,
        launcher: Launcher,
        placement: Placement,
        gate: Gate,
        minted_at: u64,
    ) -> Self {
        Self {
            session_id: session_id.to_owned(),
            launcher,
            placement,
            isolation: Isolation::None,
            egress: Egress::Open,
            gate,
            provider_sandbox: ProviderSandbox::None,
            minted_at,
        }
    }

    /// The identity of a child an agent spawned (rule 1 of the data model).
    ///
    /// The child inherits `placement` exactly. Its `isolation` and `egress`
    /// may only narrow, so the child keeps the parent's unless `requested`
    /// is strictly narrower; and its `gate` cannot be better than the
    /// parent's, so it is the lower of the two.
    pub fn child_of(
        parent: &SessionIdentity,
        session_id: &str,
        launcher: Launcher,
        requested_gate: Gate,
        minted_at: u64,
    ) -> Self {
        Self {
            session_id: session_id.to_owned(),
            launcher,
            placement: parent.placement.clone(),
            isolation: parent.isolation.clone(),
            egress: parent.egress.clone(),
            gate: parent.gate.min(requested_gate),
            provider_sandbox: ProviderSandbox::None,
            minted_at,
        }
    }

    /// Whether the posture is the weaker of `self` and `other` on every axis
    /// the data model makes monotonic: placement equal, isolation and egress
    /// at least as narrow as `other`'s, gate no better.
    #[cfg(test)]
    fn no_wider_than(&self, other: &SessionIdentity) -> bool {
        fn isolation_rank(isolation: &Isolation) -> u8 {
            match isolation {
                Isolation::None => 0,
                Isolation::OsSandbox { .. } => 1,
                Isolation::Container { .. } => 2,
            }
        }
        fn egress_rank(egress: &Egress) -> u8 {
            match egress {
                Egress::Open => 0,
                Egress::Proxied { .. } => 1,
            }
        }
        self.placement == other.placement
            && isolation_rank(&self.isolation) >= isolation_rank(&other.isolation)
            && egress_rank(&self.egress) >= egress_rank(&other.egress)
            && self.gate <= other.gate
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateState {
    Live,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    Connected,
    Reconnecting,
    Detached,
    Ended,
}

/// What Waylode has seen of the session since it spawned.
///
/// `gate_state` only gets worse: once the gate is lost it stays lost for the
/// session's life. `connection` is the live link of an ssh placement (and
/// absent for a local one); it moves freely (a detached tab can be attached
/// again) except out of `Ended`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionObserved {
    pub gate_state: GateState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<Connection>,
}

impl SessionObserved {
    /// What is true at the moment of the spawn.
    pub fn at_spawn(placement: &Placement) -> Self {
        Self {
            gate_state: GateState::Live,
            connection: match placement {
                Placement::Local => None,
                Placement::Ssh { .. } => Some(Connection::Connected),
            },
        }
    }

    /// Records that the gate stopped answering. There is no way back.
    pub fn lose_gate(&mut self) {
        self.gate_state = GateState::Lost;
    }

    /// Records the link's state. Refused (returns `false`) for a local
    /// session, which has no link, and out of `Ended`.
    pub fn set_connection(&mut self, next: Connection) -> bool {
        match self.connection {
            None | Some(Connection::Ended) => false,
            Some(_) => {
                self.connection = Some(next);
                true
            }
        }
    }
}

/// Identity and observed state together: the object the contract describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionPosture {
    pub identity: SessionIdentity,
    pub observed: SessionObserved,
}

impl SessionPosture {
    pub fn new(identity: SessionIdentity) -> Self {
        let observed = SessionObserved::at_spawn(&identity.placement);
        Self { identity, observed }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssh() -> Placement {
        Placement::Ssh {
            runner_id: "r-0123456789ab".into(),
            host_alias: "mini".into(),
            resolved_target_hash: "ab".repeat(32),
            host_key_set: vec!["SHA256:abc".into()],
            remote_dir: ".waylode-runner/worktrees/0123456789abcdef".into(),
            workspace: Workspace::Snapshot,
            tmux_session: "wl-0123456789abcdef".into(),
            runner_session_id: Some("0123456789abcdef".into()),
        }
    }

    /// The example in `contracts/session-identity.schema.json`, verbatim.
    #[test]
    fn the_contract_example_parses_and_round_trips() {
        let example = serde_json::json!({
          "identity": {
            "session_id": "term-1-0",
            "launcher": "agy",
            "placement": { "kind": "local" },
            "isolation": { "kind": "none" },
            "egress": { "kind": "open" },
            "gate": "none",
            "provider_sandbox": "none",
            "minted_at": 1795885000000_u64
          },
          "observed": { "gate_state": "live" }
        });
        let parsed: SessionPosture = serde_json::from_value(example.clone()).unwrap();
        assert_eq!(parsed.identity.launcher, Launcher::Agy);
        assert_eq!(parsed.identity.placement, Placement::Local);
        assert_eq!(serde_json::to_value(&parsed).unwrap(), example);
    }

    #[test]
    fn an_ssh_placement_serialises_to_the_contract_shape() {
        let identity =
            SessionIdentity::mint("term-1-1", Launcher::Claude, ssh(), Gate::Advisory, 7);
        let value = serde_json::to_value(SessionPosture::new(identity)).unwrap();
        let placement = &value["identity"]["placement"];
        assert_eq!(placement["kind"], "ssh");
        assert_eq!(placement["workspace"], "snapshot");
        assert_eq!(placement["host_alias"], "mini");
        assert_eq!(value["observed"]["connection"], "connected");
        assert_eq!(value["identity"]["isolation"]["kind"], "none");
        assert_eq!(value["identity"]["egress"]["kind"], "open");
        let back: SessionPosture = serde_json::from_value(value).unwrap();
        assert!(matches!(back.identity.placement, Placement::Ssh { .. }));
    }

    #[test]
    fn this_lane_mints_no_isolation_and_open_egress() {
        let identity =
            SessionIdentity::mint("term-1-2", Launcher::Shell, Placement::Local, Gate::None, 1);
        assert_eq!(identity.isolation, Isolation::None);
        assert_eq!(identity.egress, Egress::Open);
        assert_eq!(identity.provider_sandbox, ProviderSandbox::None);
    }

    #[test]
    fn a_launcher_is_only_ever_an_exact_name() {
        for name in ["claude", "agy", "codex", "manvi", "grok", "shell"] {
            assert_eq!(Launcher::from_name(name).unwrap().as_str(), name);
        }
        for not_a_name in [
            "/usr/bin/claude",
            "claude.exe",
            "Claude",
            " claude",
            "zsh",
            "",
        ] {
            assert_eq!(Launcher::from_name(not_a_name), None, "{not_a_name:?}");
        }
    }

    #[test]
    fn a_child_inherits_placement_and_can_only_narrow() {
        let mut parent =
            SessionIdentity::mint("term-1-3", Launcher::Claude, ssh(), Gate::Advisory, 1);
        parent.isolation = Isolation::OsSandbox {
            engine: SandboxEngine::Seatbelt,
            profile_id: "p".into(),
        };
        parent.egress = Egress::Proxied {
            policy_id: "e".into(),
        };
        // The child asks for the better gate: it gets the parent's.
        let child =
            SessionIdentity::child_of(&parent, "term-1-4", Launcher::Shell, Gate::Enforced, 2);
        assert_eq!(
            child.placement, parent.placement,
            "placement is inherited exactly"
        );
        assert_eq!(child.gate, Gate::Advisory, "a gate cannot improve");
        assert_eq!(child.isolation, parent.isolation);
        assert_eq!(child.egress, parent.egress);
        assert!(child.no_wider_than(&parent));
        // And it can ask for less.
        let weaker = SessionIdentity::child_of(&parent, "term-1-5", Launcher::Shell, Gate::None, 3);
        assert_eq!(weaker.gate, Gate::None);
        assert!(weaker.no_wider_than(&parent));
    }

    #[test]
    fn a_local_parent_never_gives_a_remote_child_or_the_other_way() {
        let local = SessionIdentity::mint(
            "term-1-6",
            Launcher::Claude,
            Placement::Local,
            Gate::Advisory,
            1,
        );
        let child =
            SessionIdentity::child_of(&local, "term-1-7", Launcher::Shell, Gate::Advisory, 2);
        assert_eq!(child.placement, Placement::Local);
        let remote = SessionIdentity::mint("term-1-8", Launcher::Claude, ssh(), Gate::Advisory, 1);
        let child =
            SessionIdentity::child_of(&remote, "term-1-9", Launcher::Shell, Gate::Advisory, 2);
        assert_eq!(child.placement, ssh());
    }

    #[test]
    fn a_lost_gate_stays_lost_and_a_local_session_has_no_link() {
        let mut observed = SessionObserved::at_spawn(&Placement::Local);
        assert_eq!(observed.connection, None);
        assert!(!observed.set_connection(Connection::Detached));
        observed.lose_gate();
        assert_eq!(observed.gate_state, GateState::Lost);
        observed.lose_gate();
        assert_eq!(observed.gate_state, GateState::Lost);

        let mut remote = SessionObserved::at_spawn(&ssh());
        assert_eq!(remote.connection, Some(Connection::Connected));
        assert!(remote.set_connection(Connection::Detached));
        assert!(remote.set_connection(Connection::Connected), "reattach");
        assert!(remote.set_connection(Connection::Ended));
        assert!(
            !remote.set_connection(Connection::Connected),
            "ended is final"
        );
        assert_eq!(remote.connection, Some(Connection::Ended));
    }

    #[test]
    fn unknown_fields_are_refused() {
        let text = r#"{"session_id":"s","launcher":"claude","placement":{"kind":"local"},
            "isolation":{"kind":"none"},"egress":{"kind":"open"},"gate":"none",
            "provider_sandbox":"none","minted_at":1,"extra":true}"#;
        assert!(serde_json::from_str::<SessionIdentity>(text).is_err());
    }
}
