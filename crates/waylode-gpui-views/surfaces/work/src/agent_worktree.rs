// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which agent made a worktree, read from where it lies. Ported from
//! `work/agentWorktree.ts`; the host has the same rule in `engine/worktree.rs`.

/// A tool's directory, and the session under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLayout {
    /// The hidden directory's name without its dot, never empty.
    pub kind: String,
    /// Empty when the path names no session.
    pub slug: String,
}

fn directory_name(segment: &str) -> Option<&str> {
    let name = segment.strip_prefix('.')?;
    // `.git/worktrees` is Git's own, in any case: some disks do not tell them apart.
    let agent = !name.is_empty() && !name.starts_with('.') && !name.eq_ignore_ascii_case("git");
    agent.then_some(name)
}

pub fn agent_layout(path: &str) -> Option<AgentLayout> {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    parts.windows(2).enumerate().find_map(|(at, pair)| {
        let kind = directory_name(pair[0]).filter(|_| pair[1] == "worktrees")?;
        let slug = parts.get(at + 2).copied().unwrap_or_default();
        Some(AgentLayout {
            kind: kind.into(),
            slug: slug.into(),
        })
    })
}

/// A worktree Waylode made for a task.
pub fn is_task_lane(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("gitpulse")
}

pub fn kind_label(kind: &str) -> String {
    let kind = kind.trim();
    if is_task_lane(kind) {
        return "Waylode task".into();
    }
    match kind.to_lowercase().as_str() {
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "grok" => "Grok".into(),
        "agy" => "Antigravity".into(),
        _ => {
            let words = kind.split(|c: char| c == '-' || c == '_' || c.is_whitespace());
            let words = words.filter(|word| !word.is_empty()).map(|word| {
                let mut rest = word.chars();
                let first = rest.next().map(|c| c.to_uppercase().to_string());
                first.unwrap_or_default() + rest.as_str()
            });
            words.collect::<Vec<_>>().join(" ")
        }
    }
}

/// Each kind once, in the order the paths name them.
pub fn kinds_on<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for layout in paths.into_iter().filter_map(agent_layout) {
        if !out.contains(&layout.kind) {
            out.push(layout.kind);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// The corpus the other two copies of the rule are held to.
    #[test]
    fn the_shared_cases_hold() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../src/lib/work/agentWorktree.cases.json"
        );
        let corpus: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let cases = corpus["cases"].as_array().unwrap();
        assert!(cases.len() > 40);
        for case in cases {
            let path = case["path"].as_str().unwrap();
            let got = agent_layout(path);
            let (kind, slug) = got.map_or_else(Default::default, |l| (l.kind, l.slug));
            assert_eq!(kind, case["kind"].as_str().unwrap(), "{path}");
            assert_eq!(slug, case["slug"].as_str().unwrap(), "{path}");
            let lane = case["gitpulse_lane"].as_bool().unwrap_or(false);
            assert_eq!(is_task_lane(&kind), lane, "{path}");
        }
    }

    #[test]
    fn kinds_read_as_names() {
        assert_eq!(kind_label("claude"), "Claude Code");
        assert_eq!(kind_label("GitPulse"), "Waylode task");
        assert_eq!(kind_label("my-own_agent"), "My Own Agent");
        assert_eq!(kind_label(" "), "");
        let paths = [
            "/r/.codex/worktrees/a",
            "/r",
            "/r/.claude/worktrees/b",
            "/r/.codex/worktrees/c",
        ];
        assert_eq!(kinds_on(paths), ["codex", "claude"]);
    }
}
