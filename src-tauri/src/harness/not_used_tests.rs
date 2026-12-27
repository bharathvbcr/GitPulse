// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The sentences about a program that is not used, where they are read: an agent gets no
//! folder and no process number, the person in the app gets the reason.

use super::{HarnessError, PolicyVerdict, ScopedVerdict};
use crate::engine::process::{not_startable, program_to_start};
use crate::ipc_error::{IpcError, IpcErrorKind};
use crate::tool_install::companion::CompanionResolveError;

/// Each sentence as its producer makes it, and what the person must be able to read.
fn sentences(top: &std::path::Path) -> Vec<(&'static str, String, String)> {
    use std::os::unix::fs::PermissionsExt;
    let (repo, tools) = (top.join("repo42"), top.join("repo42/tools"));
    std::fs::create_dir_all(repo.join(".git/objects")).unwrap();
    std::fs::create_dir_all(repo.join(".git/refs")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(&tools).unwrap();
    let agent = tools.join("agent-under-test");
    std::fs::write(&agent, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let folder = tools.display().to_string();
    let home = top.join("home");
    let program = program_to_start(
        "agent-under-test",
        Some(tools.as_os_str()),
        Some(home.as_os_str()),
        &repo,
    );
    let companion = CompanionResolveError::OnlyInProject {
        bin_name: "devmap".into(),
        folder: tools,
    };
    vec![
        (
            "agent-under-test",
            not_startable(program.as_ref()).expect("only inside"),
            folder.clone(),
        ),
        ("devmap", companion.into_message(), folder),
        (
            "manvi",
            super::sidecar::server_not_used(4711),
            "process 4711".into(),
        ),
    ]
}

#[test]
fn an_agent_reads_no_folder_and_no_process_and_the_person_does() {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path().canonicalize().unwrap();
    for (name, said, reason) in sentences(&top) {
        let neutral = format!("Waylode didn't use the {name} it found. The app shows why.");
        assert_eq!(said, neutral);

        // An answer over MCP, in both of its forms.
        for modern in [false, true] {
            let answer = crate::mcp::tool_exec_error(modern, format!("Failed to spawn: {said}"));
            let text = answer["content"][0]["text"].as_str().unwrap().to_owned();
            assert!(text.contains(&neutral), "{text}");
            assert_neutral(&text);
        }
        // The reason of a hook, for a check that could not judge.
        let error = HarnessError::Unavailable(said.clone());
        let judged = ScopedVerdict {
            verdict: PolicyVerdict::unchecked("git push", &error),
            bound: false,
            unscoped: None,
        };
        let output = crate::hooks::command_gate_decision(&judged);
        let reason_of_hook = output.system_message.expect("a failed gate speaks");
        assert!(reason_of_hook.contains(&neutral), "{reason_of_hook}");
        assert_neutral(&reason_of_hook);

        // The app, by each of its two kinds of error.
        let shown = IpcError::new(IpcErrorKind::Unclassified, format!("Not started: {said}"));
        assert!(shown.message.contains(&reason), "{}", shown.message);
        let error = crate::workbench::WorkbenchError::new("unavailable", said);
        let shown = serde_json::to_value(&error).unwrap();
        assert!(
            shown["message"].as_str().unwrap().contains(&reason),
            "{shown}"
        );
    }
}

fn assert_neutral(text: &str) {
    assert!(!text.contains(['/', '\\']), "a path: {text}");
    assert!(
        !text.contains(|c: char| c.is_ascii_digit()),
        "a number: {text}"
    );
}
