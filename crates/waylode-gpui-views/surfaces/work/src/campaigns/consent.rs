// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a tick in the consent box starts, ported from `raceConsent.ts`.

use super::model::PROVIDERS;
use crate::wire::{AgreedCampaign, AgreedNode, BestOfNCandidateSpec, CampaignDagView};

/// How long the host lets one step run.
pub const STEP_MINUTES: usize = 15;

const UNASKED: &str = "They work without asking you for permission before each step.";
const DENY_WINS: &str = "Your own deny rules still apply.";

fn program(provider: &str) -> &'static str {
    if provider == "claude" {
        "Claude Code"
    } else {
        "Codex"
    }
}

/// What each program may do unasked in the mode the host starts it in.
fn limits(provider: &str) -> String {
    if provider == "claude" {
        "Claude Code does what your settings already allow and refuses the rest; the local command gate still checks its commands.".into()
    } else {
        "Codex edits files and runs commands in its worktree, and can only ask to go beyond it."
            .into()
    }
}

/// Each provider that starts, with how often.
fn started<'a>(providers: impl Iterator<Item = &'a str> + Clone) -> Vec<(&'static str, usize)> {
    let times = |name: &str| providers.clone().filter(|p| *p == name).count();
    PROVIDERS
        .into_iter()
        .map(|p| (p, times(p)))
        .filter(|(_, n)| *n > 0)
        .collect()
}

fn counted(used: &[(&str, usize)]) -> String {
    let each: Vec<_> = used
        .iter()
        .map(|(p, n)| format!("{n} \u{d7} {}", program(p)))
        .collect();
    each.join(" and ")
}

pub fn race_consent(candidates: &[BestOfNCandidateSpec]) -> String {
    let used = started(candidates.iter().map(|c| c.provider.as_str()));
    let mut parts = vec![
        format!(
            "This starts {} agents at once: {}.",
            candidates.len(),
            counted(&used)
        ),
        UNASKED.into(),
    ];
    parts.extend(used.iter().map(|(p, _)| limits(p)));
    if used.iter().any(|(p, _)| *p == "claude") {
        parts.push(format!(
            "Claude Code may also edit files in its own worktree without asking. {DENY_WINS}"
        ));
    }
    parts.push("Applies to this race only.".into());
    parts.join(" ")
}

pub fn campaign_consent(campaign: &CampaignDagView) -> String {
    let nodes = &campaign.nodes;
    let used = started(nodes.iter().map(|n| n.launcher.as_str()));
    let mut parts = vec![
        format!("This starts up to {} agents, one at a time: {}.", nodes.len(), counted(&used)),
        format!("Each may run for {STEP_MINUTES} minutes. A step that fails stops the campaign, and nothing is run again."),
        UNASKED.into(),
    ];
    parts.extend(used.iter().map(|(p, _)| limits(p)));
    if nodes
        .iter()
        .any(|n| n.launcher == "claude" && n.role == "author")
    {
        parts.push(format!("In author steps Claude Code may also edit files in its own worktree without asking; the verifier step gets no such permission. {DENY_WINS}"));
    }
    parts.push("Waylode commits what an author leaves uncommitted, except with some Git hooks: then you commit it. Nothing lands until you press Land.".into());
    parts.push(
        match campaign.target_branch.as_deref().filter(|b| !b.is_empty()) {
            Some(branch) => format!("Land can only put the result on {branch}."),
            None => "No branch was checked out when this campaign was created, so it cannot start."
                .into(),
        },
    );
    parts.push("Applies to this campaign only.".into());
    parts.join(" ")
}

/// The campaign as shown, which the host compares with what it would start.
pub fn agreed(campaign: &CampaignDagView) -> AgreedCampaign {
    let node = |n: &crate::wire::CampaignNodeView| AgreedNode {
        id: n.id.clone(),
        title: n.title.clone(),
        launcher: n.launcher.clone(),
        role: n.role.clone(),
    };
    AgreedCampaign {
        title: campaign.title.clone(),
        target_branch: campaign.target_branch.clone(),
        nodes: campaign.nodes.iter().map(node).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::tests::node;
    use super::*;

    fn specs(providers: &[&str]) -> Vec<BestOfNCandidateSpec> {
        let spec = |p: &&str| BestOfNCandidateSpec {
            provider: p.to_string(),
            ..Default::default()
        };
        providers.iter().map(spec).collect()
    }

    #[test]
    fn a_race_names_how_many_agents_of_which_program_start() {
        let text = race_consent(&specs(&["claude", "codex", "claude"]));
        for part in [
            "This starts 3 agents at once: 2 \u{d7} Claude Code and 1 \u{d7} Codex.",
            UNASKED,
            "Claude Code does what your settings already allow and refuses the rest",
            "Claude Code may also edit files in its own worktree without asking.",
            DENY_WINS,
            "Codex edits files and runs commands in its worktree",
            "Applies to this race only.",
        ] {
            assert!(text.contains(part), "{part}");
        }
    }

    #[test]
    fn only_the_programs_that_start_are_named() {
        let claude = race_consent(&specs(&["claude", "claude"]));
        assert!(
            claude.contains("2 agents at once: 2 \u{d7} Claude Code.") && !claude.contains("Codex")
        );
        let codex = race_consent(&specs(&["codex", "codex"]));
        for word in ["Claude", "command gate", "deny rules"] {
            assert!(!codex.contains(word), "{word}");
        }
    }

    #[test]
    fn a_campaign_names_its_steps_and_where_it_can_land() {
        let mut campaign = CampaignDagView {
            title: "T".into(),
            nodes: vec![node("a", &[]), node("b", &["a"])],
            target_branch: Some("main".into()),
            ..Default::default()
        };
        campaign.nodes[1].launcher = "codex".into();
        let text = campaign_consent(&campaign);
        assert!(text
            .contains("up to 2 agents, one at a time: 1 \u{d7} Claude Code and 1 \u{d7} Codex."));
        assert!(
            text.contains("15 minutes") && text.contains("Land can only put the result on main.")
        );
        assert!(text.contains("In author steps Claude Code"));
        campaign.target_branch = None;
        campaign.nodes[0].role = "verifier".into();
        let text = campaign_consent(&campaign);
        assert!(text.contains("so it cannot start.") && !text.contains("In author steps"));
        assert_eq!(agreed(&campaign).nodes[1].launcher, "codex");
    }
}
