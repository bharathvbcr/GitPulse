// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::campaigns::dag::{
    CampaignDag, CampaignNode, NodeRole, MAX_CAMPAIGN_STEPS, MAX_RECORD_BYTES,
};
use crate::campaigns::runner::CampaignAgentRun;

fn secret() -> String {
    format!("ghp_{}", "a1B2".repeat(9))
}

fn used(id: &str, name: &str, input: &Value) -> String {
    json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[
        {"type":"tool_use","id":id,"name":name,"input":input}]}})
    .to_string()
}

fn answered(id: &str, is_error: Option<bool>, content: &Value) -> String {
    let mut block = json!({"type":"tool_result","tool_use_id":id,"content":content});
    if let Some(is_error) = is_error {
        block["is_error"] = json!(is_error);
    }
    json!({"type":"user","message":{"content":[block]}}).to_string()
}

fn run(reply: Result<String, StepFailure>, trace: AgentTrace) -> CampaignAgentRun {
    CampaignAgentRun {
        reply,
        still_running: None,
        trace,
    }
}

fn outcomes(trace: &AgentTrace) -> Vec<(&str, ToolCallOutcome, Option<u64>)> {
    trace
        .calls
        .iter()
        .map(|c| (c.id.as_str(), c.outcome, c.latency_ms))
        .collect()
}

#[test]
fn calls_are_timed_from_use_to_result_and_one_without_a_result_is_unfinished() {
    let mut seen = TraceCollector::new(true);
    seen.feed(&used("a", "Bash", &json!({"command":"ls"})), 100);
    seen.feed(&used("b", "Bash", &json!({"command":"false"})), 110);
    // The host may say a call again; it is still one.
    seen.feed(&used("b", "Bash", &json!({"command":"false"})), 111);
    seen.feed(
        &answered("b", Some(true), &json!([{"type":"text","text":"exit 1"}])),
        160,
    );
    seen.feed(&answered("a", None, &json!("files")), 350);
    seen.feed(&used("c", "Read", &json!({"file_path":"x"})), 400);
    seen.feed(&answered("nobody", Some(false), &json!("x")), 401);
    seen.feed("not json", 402);
    seen.feed(
        r#"{"type":"assistant","parent_tool_use_id":"c","message":{"content":[{"type":"tool_use","id":"d","name":"Grep","input":{}}]}}"#,
        // A clock that went back gives no time rather than a wrong one.
        500,
    );
    seen.feed(&answered("d", Some(false), &json!("")), 450);
    let trace = seen.trace();
    assert_eq!(
        outcomes(&trace),
        [
            ("a", ToolCallOutcome::Ok, Some(250)),
            ("b", ToolCallOutcome::Failed, Some(50)),
            ("c", ToolCallOutcome::Unfinished, None),
            ("d", ToolCallOutcome::Ok, None),
        ]
    );
    assert_eq!(trace.calls[1].error.as_deref(), Some("exit 1"));
    assert_eq!(trace.calls[0].error, None, "a good answer is not kept");
    assert_eq!(
        trace.calls.iter().map(|c| c.subagent).collect::<Vec<_>>(),
        [false, false, false, true]
    );
}

#[test]
fn what_codex_does_not_say_about_a_call_is_unknown_and_not_ok() {
    let mut seen = TraceCollector::new(false);
    // A file change is announced and then done, both as a call of one id.
    seen.feed(
        &used("e", "Edit", &json!({"files":["a"],"changes":[]})),
        100,
    );
    seen.feed(
        &used("e", "Edit", &json!({"files":["a"],"file_path":"a"})),
        130,
    );
    seen.feed(
        &used("f", "Edit", &json!({"files":["b"],"file_path":"b"})),
        140,
    );
    seen.feed(&used("m", "search", &json!({})), 150);
    seen.feed(&answered("m", None, &json!("{}")), 155);
    assert_eq!(
        outcomes(&seen.trace()),
        [
            ("e", ToolCallOutcome::Unknown, Some(30)),
            ("f", ToolCallOutcome::Unknown, None),
            ("m", ToolCallOutcome::Unknown, Some(5)),
        ]
    );
}

#[test]
fn a_thousand_calls_are_kept_to_the_first_and_the_last_with_a_count() {
    let mut seen = TraceCollector::new(true);
    for n in 0..1000u64 {
        let id = format!("t{n}");
        seen.feed(&used(&id, "Bash", &json!({"command": n})), n);
        seen.feed(&answered(&id, Some(false), &json!("")), n + 1);
    }
    let trace = seen.trace();
    assert_eq!(trace.calls.len(), FIRST_CALLS + LAST_CALLS);
    assert_eq!(trace.calls_dropped, 1000 - 256);
    assert_eq!(trace.calls[FIRST_CALLS - 1].seq, 64);
    assert_eq!(trace.calls[FIRST_CALLS].seq, 1000 - 192 + 1);
    assert_eq!(trace.calls[255].seq, 1000);
    assert!(trace.calls.iter().all(|c| c.latency_ms == Some(1)));
}

#[test]
fn a_secret_across_the_cut_of_a_long_answer_is_neither_shown_nor_kept() {
    use crate::mavi::wire::{prepare, MAX_RESULT_TEXT};
    let body = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
    for before_the_cut in 0..=40 {
        let said = format!(
            "{} ghp_{body} {}",
            "x".repeat(MAX_RESULT_TEXT - before_the_cut - 1),
            "y".repeat(900)
        );
        let line = prepare(answered("t", Some(true), &json!(said))).text;
        let mut seen = TraceCollector::new(true);
        seen.feed(&used("t", "Bash", &json!({"command": "make"})), 1);
        seen.feed(&line, 2);
        let error = seen.trace().calls[0].error.clone().expect("an error");
        for at in 0..=body.len() - 8 {
            let piece = &body[at..at + 8];
            assert!(!line.contains(piece), "shown, {before_the_cut}");
            assert!(!error.contains(piece), "kept, {before_the_cut}");
        }
    }
}

#[test]
fn a_secret_is_redacted_before_a_text_is_cut_and_the_digest_is_of_the_whole_prompt() {
    let secret = secret();
    let mut seen = TraceCollector::new(true);
    // So placed that a cut made first would leave half of it.
    let pad = "x".repeat(MAX_CALL_TEXT_BYTES / 2 - 60);
    for at in 0..40 {
        let command = format!("{pad}{} {secret} {}", "y".repeat(at), "z".repeat(900));
        seen.feed(&used("t", "Bash", &json!({"command": command})), 1);
        seen.feed(&answered("t", Some(true), &json!(command)), 2);
    }
    seen.feed(
        &used("p", "Login", &json!({"password": "hunter2-correct"})),
        3,
    );
    let trace = seen.trace();
    assert!(trace.redactions >= 80, "{}", trace.redactions);

    let dir = tempfile::tempdir().unwrap();
    let key = TraceKey::fixed(1);
    let prompt = format!(
        "{}{secret}{}",
        "a".repeat(MAX_PROMPT_BYTES / 2 - 30),
        "b".repeat(MAX_PROMPT_BYTES)
    );
    let mut evidence =
        NodeEvidence::before_launch(Some(&key), dir.path(), &prompt, &"0".repeat(40));
    evidence.add_run(
        Some(&key),
        &run(Ok(format!("The token is {secret}.")), trace),
    );
    let kept = serde_json::to_string(&evidence).unwrap();
    assert!(!kept.contains(&secret[..12]), "{kept}");
    assert!(!kept.contains("hunter2"), "{kept}");
    assert!(evidence.prompt_truncated && evidence.tools[0].args_truncated);
    assert!(evidence.prompt.as_ref().unwrap().len() <= MAX_PROMPT_BYTES);
    let inputs = InputSet::from_json(&evidence.inputs);
    assert_eq!(
        inputs.get(InputKind::Prompt),
        Some(key.digest("prompt", &[prompt.as_bytes()]).as_str())
    );
}

#[test]
fn memory_that_changed_shows_and_memory_that_could_not_be_read_is_missing() {
    let key = TraceKey::fixed(1);
    let dir = tempfile::tempdir().unwrap();
    let read = || {
        let evidence = NodeEvidence::before_launch(Some(&key), dir.path(), "p", &"0".repeat(40));
        (InputSet::from_json(&evidence.inputs), evidence.gaps)
    };
    let (none, _) = read();
    assert!(none.get(InputKind::Memory).is_some(), "no file is a fact");
    std::fs::write(dir.path().join("CLAUDE.md"), "Be brief.").unwrap();
    let (brief, gaps) = read();
    assert_eq!(none.same(&brief, InputKind::Memory), Some(false));
    assert!(gaps[0].contains("files they import"), "{gaps:?}");
    assert_eq!(brief.same(&read().0, InputKind::Memory), Some(true));

    #[cfg(unix)]
    {
        // The usual link between the two names is read for what it is.
        std::os::unix::fs::symlink("CLAUDE.md", dir.path().join("AGENTS.md")).unwrap();
        let (linked, _) = read();
        assert_eq!(brief.same(&linked, InputKind::Memory), Some(false));
        std::fs::remove_file(dir.path().join("AGENTS.md")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.path().join("AGENTS.md")).unwrap();
        let (elsewhere, gaps) = read();
        assert_eq!(elsewhere.get(InputKind::Memory), None);
        assert!(gaps[0].contains("AGENTS.md"), "{gaps:?}");
        std::fs::remove_file(dir.path().join("AGENTS.md")).unwrap();
    }
    std::fs::write(
        dir.path().join("AGENTS.md"),
        vec![b'a'; MAX_MEMORY_BYTES + 1],
    )
    .unwrap();
    assert_eq!(read().0.get(InputKind::Memory), None);

    let without = NodeEvidence::before_launch(None, dir.path(), "p", &"0".repeat(40));
    let inputs = InputSet::from_json(&without.inputs);
    assert_eq!(inputs.missing().len(), InputKind::ALL.len() - 1);
    assert!(without.gaps[0].contains("no digest"), "{:?}", without.gaps);
}

#[test]
fn what_the_agent_says_of_itself_first_is_what_it_ran_on() {
    let tools = |names: &[&str]| {
        let names: Vec<Value> = names.iter().map(|n| json!(n)).collect();
        tool_names_digest(&names)
    };
    assert_eq!(tools(&["Bash", "Read"]), tools(&["Read", "Bash"]));
    assert_ne!(tools(&["Bash", "Read"]), tools(&["BashRead"]));

    let mut seen = TraceCollector::new(true);
    seen.status(&json!({"conversation_id":null,"model":null,"mode":"preapproved"}));
    seen.status(&json!({"conversation_id":"c-1","model":"asked","mode":"other"}));
    let early = seen.trace();
    assert_eq!(early.session_id.as_deref(), Some("c-1"));
    assert_eq!(early.permission_mode.as_deref(), Some("preapproved"));
    for (model, names) in [("opus", tools(&["Bash"])), ("later", tools(&["Other"]))] {
        seen.feed(
            &json!({"type":"system","subtype":"init","session_id":"s-1","model":model,
                "permissionMode":"dontAsk",(TOOL_NAMES_KEY):names})
            .to_string(),
            1,
        );
    }
    seen.feed(
        r#"{"type":"mavi_truncated","original_type":"assistant","bytes":9}"#,
        2,
    );
    let trace = seen.trace();
    let key = TraceKey::fixed(1);
    let mut evidence = NodeEvidence::begun();
    evidence.add_run(Some(&key), &run(Ok("done".into()), trace));
    assert_eq!(evidence.session_id.as_deref(), Some("s-1"));
    let inputs = InputSet::from_json(&evidence.inputs);
    assert_eq!(inputs.get(InputKind::Model), Some("opus"));
    assert_eq!(inputs.get(InputKind::PermissionMode), Some("dontAsk"));
    assert_eq!(
        inputs.get(InputKind::ToolSchema),
        Some(
            key.digest("tool_schema", &[tools(&["Bash"]).as_bytes()])
                .as_str()
        )
    );
    let gaps = evidence.gaps.join("\n");
    assert!(gaps.contains("tool names, not schemas"), "{gaps}");
    assert!(gaps.contains("1 of the agent's lines"), "{gaps}");

    // A backend that lists no tools leaves them missing, and nothing claims otherwise.
    let mut silent = NodeEvidence::begun();
    silent.add_run(Some(&key), &run(Ok("done".into()), early));
    assert!(InputSet::from_json(&silent.inputs)
        .missing()
        .contains(&InputKind::ToolSchema));
    assert!(silent.gaps.is_empty(), "{:?}", silent.gaps);
}

/// Names a later version may add must not make a campaign unreadable here.
#[test]
fn evidence_of_a_later_version_is_still_read() {
    let evidence: NodeEvidence = serde_json::from_value(json!({
        "schema": 9, "failure_stage": "moonlight", "new_field": {"a": 1},
        "tools": [{"seq": 1, "tool": "X", "outcome": "paused"}],
    }))
    .unwrap();
    assert_eq!(evidence.failure_stage, Some(FailureStage::Other));
    assert_eq!(evidence.tools[0].outcome, ToolCallOutcome::Unknown);
    for stage in [
        FailureStage::ProgramRefusal,
        FailureStage::StillRunning,
        FailureStage::VerdictUnreadable,
    ] {
        assert_eq!(json!(stage), stage.as_str());
    }
}

#[test]
fn the_row_of_a_cancelled_step_says_so_also_without_evidence() {
    let node = |id: &str, status| {
        let mut node = CampaignNode::new(id, "t", vec![], "claude", NodeRole::Author);
        node.status = status;
        node
    };
    let mut sup = CampaignDagSupervisor::new(CampaignDag {
        id: "c".into(),
        title: "C".into(),
        repo_path: "/r".into(),
        base_oid: "0".repeat(40),
        max_concurrency: 1,
        nodes: vec![
            node("bare", NodeStatus::Cancelled),
            node("kept", NodeStatus::Cancelled),
            node("failed", NodeStatus::Failed),
        ],
        created_at_ms: 1,
        updated_at_ms: 1,
    })
    .unwrap();
    sup.evidence_mut("kept").failure_stage = Some(FailureStage::Interrupted);
    let stage = |index| {
        let draft = step_draft(&sup, index).unwrap();
        let detail: Value = serde_json::from_str(draft.detail_json.as_deref().unwrap()).unwrap();
        detail["failure_stage"].clone()
    };
    assert_eq!(stage(0), "cancelled");
    assert_eq!(stage(1), "cancelled");
    assert_eq!(stage(2), Value::Null);
}

/// The caps are of bytes as they are, and the record writes them as JSON.
#[test]
fn the_longest_campaign_with_the_worst_text_still_fits_its_record() {
    let worst = "\"\\\n\u{1}".repeat(40_000);
    let key = TraceKey::fixed(1);
    let dir = tempfile::tempdir().unwrap();
    let mut seen = TraceCollector::new(true);
    for n in 0..400 {
        let id = format!("{n}{}", "\"".repeat(400));
        seen.feed(
            &used(&id, &worst[..800], &json!({"command": worst[..2000]})),
            1,
        );
        seen.feed(&answered(&id, Some(true), &json!(worst[..2000])), 2);
    }
    let mut evidence = NodeEvidence::before_launch(Some(&key), dir.path(), &worst, &"0".repeat(40));
    evidence.add_run(Some(&key), &run(Ok(worst.clone()), seen.trace()));
    assert_eq!(evidence.tools.len(), 256);

    let nodes: Vec<CampaignNode> = (0..MAX_CAMPAIGN_STEPS)
        .map(|n| CampaignNode::new(format!("n{n}"), "t", vec![], "claude", NodeRole::Author))
        .collect();
    let mut sup = CampaignDagSupervisor::new(CampaignDag {
        id: "c".into(),
        title: "C".into(),
        repo_path: "/r".into(),
        base_oid: "0".repeat(40),
        max_concurrency: 1,
        nodes,
        created_at_ms: 1,
        updated_at_ms: 1,
    })
    .unwrap();
    for n in 0..MAX_CAMPAIGN_STEPS {
        *sup.evidence_mut(&format!("n{n}")) = evidence.clone();
    }
    let size = serde_json::to_string_pretty(&sup).unwrap().len();
    assert!(size < MAX_RECORD_BYTES / 2, "{size}");

    let slim = evidence.without_texts("no room");
    assert!(slim.prompt.is_none() && slim.reply.is_none() && slim.tools.is_empty());
    assert_eq!(slim.tools_dropped, 400);
    assert_eq!(slim.inputs, evidence.inputs, "digests are kept");
    assert!(slim.gaps.last().unwrap().contains("no room"));
}
