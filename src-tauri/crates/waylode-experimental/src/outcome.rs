//! Standalone `RunOutcome` classification enum matching `waylode_lib::github::outcome::RunOutcome`.

use serde::{Deserialize, Serialize};

/// How a CI workflow run stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    InFlight,
    Passed,
    Failed,
    Cancelled,
    NeedsPerson,
    #[default]
    Unknown,
}

impl RunOutcome {
    /// Whether the run ended in a verdict worth announcing.
    pub fn is_verdict(self) -> bool {
        matches!(self, Self::Passed | Self::Failed | Self::Cancelled)
    }
}
