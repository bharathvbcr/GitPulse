//! Upstream GPUI defect tracking and platform screen-reader feature-gate status.
//!
//! Every deferred Windows UIA or Linux AT-SPI screen-reader parity item is
//! represented here as an explicit risk tied to its upstream issue, never as a
//! completed requirement.

use serde::{Deserialize, Serialize};

/// Upstream `zed-industries/gpui` issues tracked by Stage 1 evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UpstreamIssueId {
    Gpui274,
    Gpui200,
    Gpui201,
    Gpui224,
    Gpui223,
    Gpui109,
    Gpui73,
    Gpui67,
}

impl UpstreamIssueId {
    /// All 8 upstream issues required by the Stage 1 acceptance criteria.
    pub const ALL: [Self; 8] = [
        Self::Gpui274,
        Self::Gpui200,
        Self::Gpui201,
        Self::Gpui224,
        Self::Gpui223,
        Self::Gpui109,
        Self::Gpui73,
        Self::Gpui67,
    ];

    /// Numeric GitHub issue ID in `zed-industries/gpui`.
    pub const fn number(self) -> u32 {
        match self {
            Self::Gpui274 => 274,
            Self::Gpui200 => 200,
            Self::Gpui201 => 201,
            Self::Gpui224 => 224,
            Self::Gpui223 => 223,
            Self::Gpui109 => 109,
            Self::Gpui73 => 73,
            Self::Gpui67 => 67,
        }
    }

    /// Canonical GitHub issue URL.
    pub const fn url(self) -> &'static str {
        match self {
            Self::Gpui274 => "https://github.com/zed-industries/gpui/issues/274",
            Self::Gpui200 => "https://github.com/zed-industries/gpui/issues/200",
            Self::Gpui201 => "https://github.com/zed-industries/gpui/issues/201",
            Self::Gpui224 => "https://github.com/zed-industries/gpui/issues/224",
            Self::Gpui223 => "https://github.com/zed-industries/gpui/issues/223",
            Self::Gpui109 => "https://github.com/zed-industries/gpui/issues/109",
            Self::Gpui73 => "https://github.com/zed-industries/gpui/issues/73",
            Self::Gpui67 => "https://github.com/zed-industries/gpui/issues/67",
        }
    }

    /// Short description of the upstream defect.
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Gpui274 => {
                "Editable text fields do not expose value, selection, or caret bounds to AccessKit"
            }
            Self::Gpui200 => "Cached views drop accessibility nodes and reset focus to the window",
            Self::Gpui201 => {
                "gpui_macos reports AXWindow as the focused accessibility element instead of the focused control"
            }
            Self::Gpui224 => {
                "gpui_linux static text exposes no AT-SPI Text interface, breaking screen-reader browse mode"
            }
            Self::Gpui223 => {
                "gpui_linux accessible window frame lacks bounds and X11 screen coordinates ignore window position"
            }
            Self::Gpui109 => {
                "macOS menu bar items flicker or fail to stay open with Japanese and CJK IMEs"
            }
            Self::Gpui73 => "macOS keyboard input source HUD does not display outside text inputs",
            Self::Gpui67 => {
                "Linux X11 dead-key sequences produce wrong characters such as ć instead of ç"
            }
        }
    }

    /// Affected desktop platforms.
    pub const fn platform(self) -> &'static str {
        match self {
            Self::Gpui274 | Self::Gpui200 => "macos, windows, linux",
            Self::Gpui201 | Self::Gpui109 | Self::Gpui73 => "macos",
            Self::Gpui224 | Self::Gpui223 | Self::Gpui67 => "linux",
        }
    }
}

/// Pass / fail status logged by the Stage 1 terminal pane probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefectStatus {
    /// Mitigated or verified passing under Stage 1 facade guardrails.
    Pass,
    /// Open upstream GPUI 0.3.0 defect; not resolved without an upstream fix or
    /// policy-approved patch.
    Fail,
}

impl std::fmt::Display for DefectStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pass => write!(f, "PASS"),
            Self::Fail => write!(f, "FAIL"),
        }
    }
}

/// Structured probe result for a single upstream GPUI issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefectProbeResult {
    pub issue: UpstreamIssueId,
    pub issue_number: u32,
    pub url: String,
    pub platform: String,
    pub summary: String,
    pub status: DefectStatus,
    pub feature_gate: String,
    pub detail: String,
}

impl DefectProbeResult {
    /// Constructs a probe result for an upstream issue.
    pub fn new(
        issue: UpstreamIssueId,
        status: DefectStatus,
        feature_gate: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            issue,
            issue_number: issue.number(),
            url: issue.url().to_string(),
            platform: issue.platform().to_string(),
            summary: issue.summary().to_string(),
            status,
            feature_gate: feature_gate.into(),
            detail: detail.into(),
        }
    }
}

/// Compile-time feature-gate status for platform screen-reader parity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformA11ySupport {
    pub macos_baseline_enabled: bool,
    pub windows_uia_parity_enabled: bool,
    pub windows_uia_blocking_issues: Vec<u32>,
    pub linux_atspi_parity_enabled: bool,
    pub linux_atspi_blocking_issues: Vec<u32>,
}

impl PlatformA11ySupport {
    /// Returns the compile-time feature-gate posture for this build.
    pub fn current() -> Self {
        Self {
            macos_baseline_enabled: true,
            windows_uia_parity_enabled: cfg!(feature = "windows-uia-parity"),
            windows_uia_blocking_issues: vec![UpstreamIssueId::Gpui274.number()],
            linux_atspi_parity_enabled: cfg!(feature = "linux-atspi-parity"),
            linux_atspi_blocking_issues: vec![
                UpstreamIssueId::Gpui224.number(),
                UpstreamIssueId::Gpui223.number(),
                UpstreamIssueId::Gpui274.number(),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_build_defers_windows_uia_and_linux_atspi_parity() {
        let support = PlatformA11ySupport::current();
        assert!(support.macos_baseline_enabled);
        assert_eq!(
            support.windows_uia_parity_enabled,
            cfg!(feature = "windows-uia-parity")
        );
        assert_eq!(
            support.linux_atspi_parity_enabled,
            cfg!(feature = "linux-atspi-parity")
        );
        assert_eq!(support.windows_uia_blocking_issues, vec![274]);
        assert_eq!(support.linux_atspi_blocking_issues, vec![224, 223, 274]);
    }

    #[test]
    fn all_eight_tracked_issues_have_unique_numbers() {
        let mut nums: Vec<u32> = UpstreamIssueId::ALL.iter().map(|i| i.number()).collect();
        nums.sort_unstable();
        nums.dedup();
        assert_eq!(nums.len(), 8);
    }
}
