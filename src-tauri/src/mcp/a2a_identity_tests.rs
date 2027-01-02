// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who a message is from, who it reaches, and what the caller is told about it, through the tool
//! dispatcher: agents that share a role, asks and their answers, groups, and kickoffs.

use super::a2a::{StandInProcess, TestAncestor};
use super::a2a_tests::{pending_for, send_json, trusted_git_repo};
use super::handle_tool_call;
use crate::engine::agent_bus;
use crate::test_support::refusal_code;
use serde_json::{json, Value};

/// A registered agent with a process of its own, which proves it is the caller.
pub(super) struct Agent {
    process: StandInProcess,
    sid: String,
    pub(super) peer_id: String,
}

impl Agent {
    #[track_caller]
    pub(super) fn join(repo: &str, sid: &str, extra: Value) -> Self {
        let process = StandInProcess::spawn();
        let mut args = json!({
            "repo_path": repo, "provider": "claude", "surface": "terminal",
            "provider_session_id": sid, "pid": process.pid(),
        });
        merge(&mut args, extra);
        let out = call("waylode_agent_register", args);
        let peer_id = out["peer"]["peer_id"]
            .as_str()
            .expect("peer id")
            .to_string();
        Self {
            process,
            sid: sid.to_string(),
            peer_id,
        }
    }

    /// Runs `tool` as this agent.
    fn try_call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let _ancestor = TestAncestor::bind(self.process.pid());
        handle_tool_call(tool, &args)
    }

    #[track_caller]
    pub(super) fn call(&self, tool: &str, args: Value) -> Value {
        match self.try_call(tool, args) {
            Ok(answer) => answer,
            Err(e) => panic!("{tool}: {}", refusal_code(&e)),
        }
    }

    fn pending(&self) -> usize {
        pending_for(&self.sid)
    }
}

fn merge(args: &mut Value, extra: Value) {
    for (key, value) in extra.as_object().expect("object") {
        args[key] = value.clone();
    }
}

#[track_caller]
fn call(tool: &str, args: Value) -> Value {
    match handle_tool_call(tool, &args) {
        Ok(answer) => answer,
        Err(e) => panic!("{tool}: {}", refusal_code(&e)),
    }
}

fn ask(repo: &str, from: &Agent, to: Option<&str>, thread: &str, body: &str) -> Value {
    let mut args = json!({
        "repo_path": repo, "from_agent": from.peer_id, "thread_key": thread,
        "kind": "ask", "body": body,
    });
    if let Some(to) = to {
        args["to_agent"] = json!(to);
    }
    from.call("waylode_inbox_post", args)
}

fn bodies(answer: &Value) -> Vec<&str> {
    answer["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter_map(|m| m["body"].as_str())
        .collect()
}

#[test]
fn agents_that_share_a_role_each_see_what_the_other_wrote() {
    let (_dir, repo) = trusted_git_repo();
    let one = Agent::join(
        &repo,
        "1d000001-0000-4000-8000-000000000001",
        json!({"role": "reviewer", "callsign": "amber-fox", "job_id": "gp-7"}),
    );
    let two = Agent::join(
        &repo,
        "1d000001-0000-4000-8000-000000000002",
        json!({"role": "reviewer"}),
    );
    // Each names itself by the role, which both hold.
    let sent = one.call(
        "waylode_agent_send",
        json!({"repo_path": repo, "from_peer": "reviewer", "to_peer": two.peer_id,
               "body": "please check my reading"}),
    );
    let row = &sent["message"];
    assert_eq!(row["from_agent"], one.peer_id.as_str(), "{sent}");
    assert_eq!(row["from_role"], "reviewer", "{sent}");
    assert_eq!(row["from_callsign"], "amber-fox", "{sent}");
    assert_eq!(row["job_id"], "gp-7", "the sender's job: {sent}");
    assert_eq!(sent["from_peer"], one.peer_id.as_str(), "{sent}");
    assert_eq!(sent["job_id"], "gp-7", "{sent}");

    let read = two.call(
        "waylode_agent_inbox",
        json!({"repo_path": repo, "for_peer": two.peer_id}),
    );
    assert_eq!(bodies(&read), ["please check my reading"], "{read}");
    assert_eq!(read["messages"][0]["from_callsign"], "amber-fox", "{read}");
    // One reviewer reading it does not read it for the other's own mail.
    let other_job = two.call(
        "waylode_agent_peek",
        json!({"repo_path": repo, "for_peer": two.peer_id, "job_id": "gp-8"}),
    );
    assert!(bodies(&other_job).is_empty(), "{other_job}");
}

#[test]
fn a_registration_sets_and_clears_its_labels_and_peers_can_be_filtered_by_them() {
    let (_dir, repo) = trusted_git_repo();
    let sid = "1d000002-0000-4000-8000-000000000001";
    let one = Agent::join(
        &repo,
        sid,
        json!({"role": "planner", "callsign": "Quiet-Owl", "job_id": "gp-8",
               "current_task_id": "GP 9"}),
    );
    let _two = Agent::join(
        &repo,
        "1d000002-0000-4000-8000-000000000002",
        json!({"role": "builder"}),
    );
    let list = |extra: Value| {
        let mut args = json!({"repo_path": repo});
        merge(&mut args, extra);
        call("waylode_agent_peers", args)
    };
    let by_role = list(json!({"role": "Planner"}));
    assert_eq!(by_role["total"], 1, "{by_role}");
    assert_eq!(by_role["peers"][0]["callsign"], "quiet-owl", "{by_role}");
    assert_eq!(by_role["peers"][0]["job_id"], "gp-8", "{by_role}");
    assert_eq!(list(json!({"job_id": "gp-8"}))["total"], 1);
    let nobody = list(json!({"job_id": "other"}));
    assert_eq!(nobody["total"], 0);
    assert!(
        nobody["discovery"]["hints"]
            .to_string()
            .contains("job 'other'"),
        "{nobody}"
    );

    let register = |extra: Value| {
        let mut args = json!({"repo_path": repo, "provider": "claude", "provider_session_id": sid,
                              "surface": "terminal", "pid": one.process.pid()});
        merge(&mut args, extra);
        one.call("waylode_agent_register", args)
    };
    let kept = register(json!({"job_id": ""}));
    assert!(kept["peer"]["job_id"].is_null(), "{kept}");
    assert_eq!(
        (&kept["peer"]["role"], &kept["peer"]["callsign"]),
        (&json!("planner"), &json!("quiet-owl")),
        "what a call leaves out stays: {kept}"
    );
    // With no job of its own, the task it named is its job.
    assert_eq!(list(json!({"job_id": "GP 9"}))["total"], 1);

    let cleared = register(json!({"role": "", "current_task_id": "", "callsign": ""}));
    assert_eq!(
        cleared["peer"]["peer_id"],
        one.peer_id.as_str(),
        "{cleared}"
    );
    assert!(cleared["peer"]["role"].is_null(), "{cleared}");
    assert!(cleared["peer"]["current_task_id"].is_null(), "{cleared}");
    assert_ne!(cleared["peer"]["callsign"], "quiet-owl", "{cleared}");
}

#[test]
fn an_answer_is_addressed_to_the_agent_that_asked_and_reaches_it() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(
        &repo,
        "1d000003-0000-4000-8000-000000000001",
        json!({"role": "lead"}),
    );
    let helper = Agent::join(
        &repo,
        "1d000003-0000-4000-8000-000000000002",
        json!({"callsign": "helper-one"}),
    );
    let asked = ask(
        &repo,
        &asker,
        Some("helper-one"),
        "which-parser",
        "Which parser stays?",
    );
    assert_eq!(asked["to_peer"], helper.peer_id.as_str(), "{asked}");
    assert_eq!(asked["mailbox"]["deposited"], true, "{asked}");
    assert_eq!(asked["message"]["to_agent"], helper.peer_id.as_str());

    let answer = json!({"repo_path": repo, "from_agent": "helper-one",
                        "thread_key": "which-parser", "body": "The new one."});
    let answered = helper.call("waylode_inbox_answer", answer.clone());
    assert_eq!(answered["open_ask"], true, "{answered}");
    assert_eq!(answered["message"]["to_agent"], asker.peer_id.as_str());
    assert_eq!(answered["mailbox"]["deposited"], true, "{answered}");
    let read = asker.call(
        "waylode_agent_inbox",
        json!({"repo_path": repo, "for_peer": asker.peer_id}),
    );
    assert_eq!(bodies(&read), ["The new one."], "{read}");

    let again = helper.call("waylode_inbox_answer", answer);
    assert_eq!(
        again["open_ask"], false,
        "nothing is open any more: {again}"
    );
    assert!(again["note"]
        .as_str()
        .is_some_and(|n| n.contains("no open ask")));
}

/// This build keeps the peer id of an agent that asks as its role, so it can take the ask back.
/// A row an older build left has the role alone, which any agent may take as its own.
#[test]
fn an_ask_made_as_a_role_is_withdrawn_unless_only_the_role_is_on_it() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(
        &repo,
        "1d000004-0000-4000-8000-000000000003",
        json!({"role": "lead"}),
    );
    let withdraw = |name: &str| {
        lead.try_call(
            "waylode_inbox_withdraw",
            json!({"repo_path": repo, "from_agent": name, "thread_key": "t", "reason": "found it"}),
        )
    };
    for name in ["lead", lead.peer_id.as_str()] {
        let asked = lead.call(
            "waylode_inbox_post",
            json!({"repo_path": repo, "from_agent": "lead", "thread_key": "t", "body": "Where?"}),
        );
        assert_eq!(asked["message"]["from_agent"], lead.peer_id.as_str());
        assert!(withdraw(name).is_ok(), "its own ask");
    }

    use crate::engine::agent_bus::{post_thread_message, MessageOrigin};
    post_thread_message(
        &repo,
        MessageOrigin::Agent,
        "lead",
        None,
        Some("t"),
        "ask",
        "Where?",
        None,
    )
    .expect("a row as an older build wrote it");
    for name in ["lead", lead.peer_id.as_str()] {
        let refused = withdraw(name).expect_err("not known to be its own");
        assert!(refused.starts_with("ask_not_yours:"));
        assert!(refused.contains("ask the person to take it back"));
    }
}

#[test]
fn only_the_asker_withdraws_an_ask_and_an_unread_copy_goes_with_it() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(&repo, "1d000004-0000-4000-8000-000000000001", json!({}));
    let helper = Agent::join(&repo, "1d000004-0000-4000-8000-000000000002", json!({}));
    let withdraw = |who: &Agent, thread: &str| {
        who.try_call(
            "waylode_inbox_withdraw",
            json!({"repo_path": repo, "from_agent": who.peer_id, "thread_key": thread,
                   "reason": "found it"}),
        )
    };
    ask(
        &repo,
        &asker,
        Some(&helper.peer_id),
        "t-one",
        "Where is it?",
    );
    assert_eq!(helper.pending(), 1);

    let missing = withdraw(&asker, "t-typo").expect_err("no such ask");
    assert!(missing.contains("ask_not_found:"));
    let foreign = withdraw(&helper, "t-one").expect_err("not its ask");
    assert!(foreign.contains("ask_not_yours:"));
    assert_eq!(helper.pending(), 1);

    let done = withdraw(&asker, "t-one").expect("its own ask");
    assert_eq!(done["undelivered_copies_removed"], 1, "{done}");
    assert_eq!(
        helper.pending(),
        0,
        "nobody is asked for what was taken back"
    );

    // Once read, the recipient is told instead.
    ask(&repo, &asker, Some(&helper.peer_id), "t-two", "And this?");
    helper.call(
        "waylode_agent_inbox",
        json!({"repo_path": repo, "for_peer": helper.peer_id, "ack": true}),
    );
    let told = withdraw(&asker, "t-two").expect("its own ask");
    assert_eq!(told["undelivered_copies_removed"], 0, "{told}");
    assert_eq!(
        told["deliveries"][0]["mailbox"]["deposited"], true,
        "{told}"
    );
    assert_eq!(helper.pending(), 1, "{told}");

    // Also when its mailbox has forgotten the copy it read, which it does after a few minutes.
    let forget = |kind: &str| {
        let session = crate::agent_mailbox::Mailbox::default_root()
            .expect("a mailbox")
            .join(&helper.sid);
        let copies: Vec<_> = std::fs::read_dir(session)
            .expect("the helper's mailbox")
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().starts_with(kind))
            .collect();
        assert!(!copies.is_empty(), "{kind}");
        for copy in copies {
            std::fs::remove_file(copy.path()).expect("removed");
        }
    };
    let read_inbox = || {
        helper.call(
            "waylode_agent_inbox",
            json!({"repo_path": repo, "for_peer": helper.peer_id, "ack": true}),
        )
    };
    read_inbox();
    ask(&repo, &asker, Some(&helper.peer_id), "t-three", "And that?");
    read_inbox();
    forget("c-");
    let told = withdraw(&asker, "t-three").expect("its own ask");
    assert_eq!(
        told["deliveries"][0]["mailbox"]["deposited"], true,
        "{told}"
    );
    assert_eq!(helper.pending(), 1, "{told}");

    // One that ran out unread was shown to nobody, so there is nothing to take back.
    read_inbox();
    ask(&repo, &asker, Some(&helper.peer_id), "t-four", "Anyone?");
    forget("p-");
    let silent = withdraw(&asker, "t-four").expect("its own ask");
    assert_eq!(silent["deliveries"], json!([]), "{silent}");
    assert_eq!(helper.pending(), 0, "{silent}");
}

/// An ask sent to several agents at once is one ask: taking it back empties the mailbox of whoever
/// has not read it and tells whoever has.
#[test]
fn an_ask_sent_to_several_agents_is_withdrawn_from_all_of_them() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(&repo, "1d000023-0000-4000-8000-000000000001", json!({}));
    let helpers: Vec<Agent> = (2..5)
        .map(|n| {
            Agent::join(
                &repo,
                &format!("1d000023-0000-4000-8000-00000000000{n}"),
                json!({"role": "helper"}),
            )
        })
        .collect();
    let pending = || helpers.iter().map(Agent::pending).collect::<Vec<_>>();
    let withdraw = |thread: &str| {
        asker.try_call(
            "waylode_inbox_withdraw",
            json!({"repo_path": repo, "from_agent": asker.peer_id, "thread_key": thread,
                   "reason": "found it"}),
        )
    };
    let ids: Vec<&str> = helpers.iter().map(|h| h.peer_id.as_str()).collect();
    for (thread, to) in [
        ("by-name", json!({"to_peers": ids})),
        ("by-role", json!({"to_peer": "role:helper"})),
    ] {
        let mut args = json!({"repo_path": repo, "from_peer": asker.peer_id, "kind": "ask",
                              "thread_key": thread, "body": "Where is it?"});
        merge(&mut args, to);
        let sent = asker.call("waylode_agent_send", args);
        assert_eq!(sent["delivered_count"], 3, "{sent}");
        assert_eq!(pending(), [1, 1, 1], "{sent}");
        let read = |who: &Agent, ack: bool| {
            who.call(
                "waylode_agent_inbox",
                json!({"repo_path": repo, "for_peer": who.peer_id, "thread_key": thread,
                       "ack": ack}),
            )
        };
        read(&helpers[0], true);

        let done = withdraw(thread).expect("its own ask");
        let ended = done["withdrawn_msg_ids"].as_array().map(Vec::len);
        assert_eq!(ended, Some(3), "{done}");
        assert_eq!(done["undelivered_copies_removed"], 2, "{done}");
        assert_eq!(done["deliveries"].as_array().map(Vec::len), Some(1));
        assert_eq!(done["deliveries"][0]["to_peer"], ids[0], "{done}");
        assert_eq!(pending(), [1, 0, 0], "{done}");
        for helper in &helpers {
            let page = read(helper, true);
            let rows = page["messages"].as_array().expect("messages");
            assert!(rows.iter().any(|m| m["kind"] == "withdraw"), "{page}");
        }
        assert_eq!(pending(), [0, 0, 0]);
        let again = withdraw(thread).expect_err("nothing is open");
        assert!(again.starts_with("ask_not_found:"));
    }
}

/// `count` helpers that the test may send to at once.
fn helpers(repo: &str, sid_prefix: &str, count: usize) -> Vec<Agent> {
    (1..=count)
        .map(|n| Agent::join(repo, &format!("{sid_prefix}-{n:012}"), json!({})))
        .collect()
}

/// More agents than the thread has hops: the copies are one turn, so every one is delivered, and
/// the answer is the next turn.
#[test]
fn a_send_to_seven_agents_reaches_each_and_its_answer_reaches_the_asker() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(&repo, "1d000031-0000-4000-8000-000000000001", json!({}));
    let helpers = helpers(&repo, "1d000031-0000-4000-9000", 7);
    let ids: Vec<&str> = helpers.iter().map(|h| h.peer_id.as_str()).collect();
    for (round, kind) in ["note", "ask"].into_iter().enumerate() {
        let sent = asker.call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": asker.peer_id, "to_peers": ids,
                   "kind": kind, "thread_key": kind, "body": "Where is it?"}),
        );
        assert_eq!(sent["delivered_count"], 7, "{sent}");
        for (helper, copy) in helpers
            .iter()
            .zip(sent["deliveries"].as_array().expect("copies"))
        {
            assert_eq!(copy["mailbox"]["deposited"], true, "{copy}");
            assert_eq!(copy["hop"], 1, "{copy}");
            assert_eq!(helper.pending(), round + 1);
        }
    }
    let answer = helpers[6].call(
        "waylode_inbox_answer",
        json!({"repo_path": repo, "from_agent": helpers[6].peer_id, "thread_key": "ask",
               "body": "Here."}),
    );
    assert_eq!(answer["open_ask"], true, "{answer}");
    assert_eq!(answer["message"]["hop"], 2, "{answer}");
    assert_eq!(answer["mailbox"]["deposited"], true, "{answer}");
    assert_eq!(asker.pending(), 1, "{answer}");
}

/// A copy that could not be stored at first and is sent again once the ask was answered: its agent
/// is not asked, and the sender is told which one that is.
#[test]
fn a_copy_of_an_answered_ask_is_refused_for_the_agent_it_was_for() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(&repo, "1d000033-0000-4000-8000-000000000001", json!({}));
    let helpers = helpers(&repo, "1d000033-0000-4000-9000", 2);
    let send = |to: &[Agent]| {
        let ids: Vec<&str> = to.iter().map(|h| h.peer_id.as_str()).collect();
        asker.call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": asker.peer_id, "to_peers": ids,
                   "msg_id": "where", "kind": "ask", "thread_key": "t", "body": "Where is it?"}),
        )
    };
    assert_eq!(send(&helpers[..1])["ok"], true);
    helpers[0].call(
        "waylode_inbox_answer",
        json!({"repo_path": repo, "from_agent": helpers[0].peer_id, "thread_key": "t",
               "body": "Here."}),
    );

    let again = send(&helpers);
    assert_eq!(again["ok"], false, "{again}");
    let late = &again["deliveries"][1];
    assert_eq!(late["to_peer"], helpers[1].peer_id.as_str(), "{again}");
    let error = late["error"].as_str().expect("why");
    assert_eq!(refusal_code(error), "ask_ended", "{again}");
    assert_eq!(helpers[1].pending(), 0, "{again}");
    let withdrawn = asker.try_call(
        "waylode_inbox_withdraw",
        json!({"repo_path": repo, "from_agent": asker.peer_id, "thread_key": "t",
               "reason": "found it"}),
    );
    let refused = withdrawn.expect_err("nothing is open");
    assert_eq!(refusal_code(&refused), "ask_not_found");
}

/// Sharing a hop is no way past the limit: neither for a send on a thread that has used up its
/// hops, nor for one repeated under the `msg_id` of a turn from before that.
#[test]
fn a_send_to_several_agents_stops_at_the_limit_of_its_thread() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(&repo, "1d000032-0000-4000-8000-000000000001", json!({}));
    let helpers = helpers(&repo, "1d000032-0000-4000-9000", 3);
    let send = |from: &Agent, to: &[&Agent], id: &str| {
        let ids: Vec<&str> = to.iter().map(|h| h.peer_id.as_str()).collect();
        from.call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": from.peer_id, "to_peers": ids, "msg_id": id,
                   "kind": "ask", "thread_key": "t", "body": "Where is it?", "max_hops": 2}),
        )
    };
    let [one, two, three] = helpers.as_slice() else {
        panic!("three helpers");
    };
    assert_eq!(send(&asker, &[one], "first")["delivered_count"], 1);
    assert_eq!(send(one, &[&asker], "back")["delivered_count"], 1);

    for id in ["first", "second"] {
        let sent = send(&asker, &[two, three], id);
        assert_eq!(sent["delivered_count"], 0, "{sent}");
        for copy in sent["deliveries"].as_array().expect("copies") {
            assert_eq!(copy["mailbox"]["reason"], "hop_limit", "{copy}");
        }
    }
    assert_eq!((two.pending(), three.pending()), (0, 0));
}

/// The agent keeps its record when its session changes; the copy stays where it was put.
#[test]
fn a_withdrawn_ask_is_taken_from_the_session_it_was_left_in() {
    let (_dir, repo) = trusted_git_repo();
    let asker = Agent::join(&repo, "1d000021-0000-4000-8000-000000000001", json!({}));
    let helper = Agent::join(&repo, "1d000021-0000-4000-8000-000000000002", json!({}));
    ask(&repo, &asker, Some(&helper.peer_id), "t", "Where is it?");
    assert_eq!(helper.pending(), 1);

    let path = std::path::Path::new(&repo).join(".git/gitpulse/lanes/peers.json");
    let mut peers: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("peers")).expect("json");
    let record = peers["peers"]
        .as_array_mut()
        .expect("peers")
        .iter_mut()
        .find(|p| p["peer_id"] == helper.peer_id.as_str())
        .expect("the helper's record");
    record["provider_session_id"] = json!("1d000021-0000-4000-8000-000000000003");
    std::fs::write(&path, serde_json::to_vec(&peers).expect("json")).expect("written");

    let done = asker.call(
        "waylode_inbox_withdraw",
        json!({"repo_path": repo, "from_agent": asker.peer_id, "thread_key": "t",
               "reason": "found it"}),
    );
    assert_eq!(done["undelivered_copies_removed"], 1, "{done}");
    assert_eq!(helper.pending(), 0, "{done}");
    assert_eq!(done["deliveries"], json!([]), "it was read nowhere: {done}");
}

/// Two agents ask on one thread for a job each, and a person takes both back. Whoever read them by
/// job finds the withdrawal under either.
#[test]
fn a_withdrawal_of_asks_of_several_jobs_is_read_under_each() {
    use crate::engine::agent_bus::{withdraw_open_ask, MessageOrigin};
    let (_dir, repo) = trusted_git_repo();
    let helper = Agent::join(&repo, "1d000022-0000-4000-8000-000000000001", json!({}));
    let read = |job: &str, ack: bool| {
        helper.call(
            "waylode_agent_inbox",
            json!({"repo_path": repo, "for_peer": helper.peer_id, "job_id": job, "ack": ack}),
        )
    };
    for (n, job) in ["build", "docs"].into_iter().enumerate() {
        let asker = Agent::join(
            &repo,
            &format!("1d000022-0000-4000-8000-00000000001{n}"),
            json!({"job_id": job}),
        );
        ask(&repo, &asker, Some(&helper.peer_id), "t", job);
        assert_eq!(bodies(&read(job, true)), [job]);
    }
    let done = withdraw_open_ask(
        &repo,
        MessageOrigin::Person,
        "user",
        "t",
        "not needed",
        Default::default(),
    )
    .expect("a person may");
    assert_eq!(done.withdrawn.len(), 2);
    super::a2a::retract_withdrawn_asks(&repo, &done);
    for job in ["build", "docs"] {
        let page = read(job, false);
        let rows = page["messages"].as_array().expect("messages");
        assert_eq!(rows.len(), 1, "{page}");
        assert_eq!(rows[0]["kind"], "withdraw", "{page}");
    }

    // The mailbox still holds it when the bus has let go of it.
    let bus = std::path::Path::new(&repo).join(".git/gitpulse/lanes/messages.json");
    let held = std::fs::read(&bus).expect("the bus");
    let mut state: Value = serde_json::from_slice(&held).expect("json");
    let rows = state["messages"].as_array_mut().expect("rows");
    let before = rows.len();
    rows.retain(|m| m["kind"] != "withdraw");
    assert_eq!(rows.len() + 1, before);
    std::fs::write(&bus, serde_json::to_vec(&state).unwrap()).unwrap();
    for job in ["build", "docs"] {
        let page = read(job, false);
        let rows = page["messages"].as_array().expect("messages");
        assert_eq!(rows.len(), 1, "{page}");
        assert_eq!(rows[0]["kind"], "withdraw", "{page}");
    }
    std::fs::write(&bus, held).unwrap();

    // The withdrawal of an ask about no job is nothing to a reader of one.
    let asker = Agent::join(&repo, "1d000022-0000-4000-8000-000000000013", json!({}));
    ask(&repo, &asker, Some(&helper.peer_id), "u", "no job");
    let done = withdraw_open_ask(
        &repo,
        MessageOrigin::Person,
        "user",
        "u",
        "not needed",
        Default::default(),
    )
    .expect("a person may");
    assert_eq!(done.withdrawn.len(), 1);
    let page = read("build", false);
    assert_eq!(page["messages"].as_array().map(Vec::len), Some(1), "{page}");
}

/// A session id that is no UUID is only unique with its provider, and a mailbox goes by the id. So
/// an agent of another provider gets neither the session nor what is in its mailbox.
#[test]
fn a_session_id_of_another_providers_agent_opens_none_of_its_mail() {
    let (_dir, repo) = trusted_git_repo();
    let codex = Agent::join(&repo, "shared", json!({"provider": "codex"}));
    let sender = Agent::join(&repo, "1d000023-0000-4000-8000-000000000001", json!({}));
    let sent = sender.call(
        "waylode_agent_send",
        json!({"repo_path": repo, "from_peer": sender.peer_id, "to_peer": codex.peer_id,
               "body": "for codex"}),
    );
    assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");

    let cursor = Agent::join(
        &repo,
        "own",
        json!({"provider": "cursor", "callsign": "front"}),
    );
    let taken = cursor
        .try_call(
            "waylode_agent_register",
            json!({"repo_path": repo, "provider": "cursor", "surface": "terminal",
                   "provider_session_id": "shared"}),
        )
        .expect_err("the session is codex's");
    assert!(taken.contains("peer_takeover_refused"));
    let read = |who: &Agent, name: &str| -> Vec<String> {
        let page = who.call(
            "waylode_agent_inbox",
            json!({"repo_path": repo, "for_peer": name, "provider_session_id": "shared",
                   "ack": false}),
        );
        bodies(&page).into_iter().map(str::to_string).collect()
    };
    for name in ["cursor:shared", cursor.peer_id.as_str(), "front"] {
        assert!(read(&cursor, name).is_empty(), "{name}");
    }
    // Two hosts can still come up with one id, and their hooks register both.
    agent_bus::upsert_peer_with_meta(
        &repo,
        agent_bus::PeerRichUpsert {
            base: agent_bus::PeerUpsert {
                provider: "cursor".into(),
                surface: "terminal".into(),
                provider_session_id: Some("shared".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert!(read(&cursor, "cursor:shared").is_empty());
    assert_eq!(read(&codex, &codex.peer_id), ["for codex"]);
}

/// A codex and a grok agent whose hosts came up with one session id. No agent may register the
/// session of another, so the second record is its hook's.
fn twins(repo: &str) -> (Agent, Agent) {
    let codex = Agent::join(repo, "twin", json!({"provider": "codex"}));
    let process = StandInProcess::spawn();
    agent_bus::upsert_peer_with_meta(
        repo,
        agent_bus::PeerRichUpsert {
            base: agent_bus::PeerUpsert {
                provider: "grok".into(),
                surface: "terminal".into(),
                provider_session_id: Some("twin".into()),
                pid: Some(process.pid()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(process.pid()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    let grok = Agent {
        process,
        sid: "twin".into(),
        peer_id: "grok:twin".into(),
    };
    (codex, grok)
}

/// Where a name is that of two providers' agents, the session given beside it says whose inbox is
/// meant, and where they have the session in common too, nothing does.
#[test]
fn the_session_given_beside_a_shared_name_decides_whose_inbox_is_read() {
    let (_dir, repo) = trusted_git_repo();
    let pane = |provider: &str| json!({"provider": provider, "terminal_session_id": "pane-7"});
    let codex = Agent::join(&repo, "ses-codex", pane("codex"));
    let grok = Agent::join(&repo, "ses-grok", pane("grok"));
    let lead = Agent::join(&repo, "1d000025-0000-4000-8000-000000000001", json!({}));
    for who in [&codex, &grok] {
        lead.call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": lead.peer_id, "to_peer": who.peer_id,
                   "body": format!("for {}", who.sid)}),
        );
    }
    for who in [&codex, &grok] {
        let page = who.call(
            "waylode_agent_inbox",
            json!({"repo_path": repo, "for_peer": "pane-7", "provider_session_id": who.sid,
                   "ack": false}),
        );
        assert_eq!(bodies(&page), [format!("for {}", who.sid)], "{page}");
    }

    let (codex_twin, grok_twin) = twins(&repo);
    for who in [&codex_twin, &grok_twin] {
        let refused = who
            .try_call(
                "waylode_agent_inbox",
                json!({"repo_path": repo, "for_peer": "twin", "provider_session_id": "twin",
                       "ack": false}),
            )
            .expect_err("the twin of either provider could be meant");
        assert!(refused.starts_with("ambiguous_peer:"));
        who.call(
            "waylode_agent_inbox",
            json!({"repo_path": repo, "for_peer": who.peer_id, "provider_session_id": "twin",
                   "ack": false}),
        );
    }
}

/// The hook of a host that Waylode does not know registers the session as "claude", with the
/// process that started it. The agent can still say who it is.
#[test]
fn an_agent_registers_the_session_its_own_hook_could_not_name() {
    let (_dir, repo) = trusted_git_repo();
    let host = StandInProcess::spawn();
    let hook = |provider: &str, sid: &str| agent_bus::PeerRichUpsert {
        base: agent_bus::PeerUpsert {
            provider: provider.into(),
            surface: "external_cli".into(),
            provider_session_id: Some(sid.into()),
            pid: Some(host.pid()),
            proc_start_ns: crate::workbench::process_birth::started_unix_nanos(host.pid()),
            ..Default::default()
        },
        ..Default::default()
    };
    for (provider, sid) in [("claude", "ses_x"), ("codex", "ses_y")] {
        agent_bus::upsert_peer_with_meta(&repo, hook(provider, sid)).unwrap();
    }
    let register = |sid: &str| {
        handle_tool_call(
            "waylode_agent_register",
            &json!({"repo_path": repo, "provider": "grok", "surface": "terminal",
                    "provider_session_id": sid}),
        )
    };
    // An agent seen to run in another process is not the one that hook spoke for.
    let other = StandInProcess::spawn();
    {
        let _ancestor = TestAncestor::bind(other.pid());
        let taken = register("ses_x").expect_err("the session runs in another process");
        assert_eq!(refusal_code(&taken), "peer_takeover_refused");
    }
    // Which process an agent of an unknown host runs in is not known either.
    let _ancestor = TestAncestor::none();
    let own = register("ses_x").expect("its own session");
    assert_eq!(own["peer"]["provider"], "grok", "{own}");
    let taken = register("ses_y").expect_err("the session is codex's");
    assert!(taken.contains("peer_takeover_refused"));
}

#[test]
fn a_role_or_job_selector_reaches_its_members_and_never_the_sender() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(
        &repo,
        "1d000005-0000-4000-8000-000000000001",
        json!({"role": "reviewer", "job_id": "gp-5"}),
    );
    let one = Agent::join(
        &repo,
        "1d000005-0000-4000-8000-000000000002",
        json!({"role": "reviewer", "job_id": "gp-5"}),
    );
    let two = Agent::join(
        &repo,
        "1d000005-0000-4000-8000-000000000003",
        json!({"role": "builder", "job_id": "gp-5"}),
    );
    let send = |to: &str| {
        lead.try_call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": lead.peer_id, "to_peer": to, "body": to}),
        )
    };
    let by_role = send("role:reviewer").expect("one other reviewer");
    assert_eq!(by_role["to_peer"], "role:reviewer", "{by_role}");
    assert_eq!(by_role["delivered_count"], 1, "{by_role}");
    assert_eq!((one.pending(), two.pending(), lead.pending()), (1, 0, 0));
    let by_job = send("job:gp-5").expect("two others on the job");
    assert_eq!(by_job["delivered_count"], 2, "{by_job}");
    assert_eq!(by_job["failed_count"], 0, "{by_job}");
    assert_eq!((one.pending(), two.pending(), lead.pending()), (2, 1, 0));
    send("role:nobody").expect_err("a group with no live member is refused");
}

#[test]
fn a_broadcast_counts_only_the_copies_a_mailbox_took() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d000006-0000-4000-8000-000000000001", json!({}));
    let full = Agent::join(&repo, "1d000006-0000-4000-8000-000000000002", json!({}));
    let open = Agent::join(&repo, "1d000006-0000-4000-8000-000000000003", json!({}));
    let mut n = 0;
    let filled = loop {
        n += 1;
        assert!(n < 200, "a mailbox has a cap");
        let sent = lead.call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": lead.peer_id, "to_peer": full.peer_id,
                   "body": format!("note {n}")}),
        );
        if sent["mailbox"]["deposited"] == false {
            break sent;
        }
    };
    assert_eq!(filled["mailbox"]["reason"], "full", "{filled}");
    let sent = lead.call(
        "waylode_agent_send",
        json!({"repo_path": repo, "from_peer": lead.peer_id, "to_peer": "all",
               "body": "stand-up in five"}),
    );
    assert_eq!(sent["delivered_count"], 1, "{sent}");
    assert_eq!(sent["failed_count"], 1, "{sent}");
    assert_eq!(sent["delivery_outcome"], "partial_delivery", "{sent}");
    assert_eq!(open.pending(), 1);
}

#[test]
fn a_message_to_the_id_of_an_ended_session_waits_in_its_mailbox() {
    let (_dir, repo) = trusted_git_repo();
    let sid = "1d000007-0000-4000-8000-000000000001";
    call(
        "waylode_agent_register",
        json!({"repo_path": repo, "provider": "claude", "surface": "external_cli",
               "provider_session_id": sid, "callsign": "night-watch", "pid": 4_000_000_000u32}),
    );
    for to in [format!("claude:{sid}"), "night-watch".to_string()] {
        let sent = send_json(
            &repo,
            json!({"from_peer": "agy:lead", "to_peer": to, "body": format!("for {to}")}),
        )
        .expect("an exact name is stored for its owner");
        assert_eq!(sent["liveness"], "exited", "{sent}");
        assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
        assert_eq!(sent["delivery_outcome"], "requires_resume", "{sent}");
    }
    assert_eq!(pending_for(sid), 2);
}

#[test]
fn a_post_to_a_name_nobody_has_says_so_and_stays_on_the_bus() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d000008-0000-4000-8000-000000000001", json!({}));
    let posted = ask(&repo, &lead, Some("nobody-here"), "t-lost", "Anyone?");
    assert_eq!(posted["ok"], true, "{posted}");
    assert_eq!(posted["delivery_outcome"], "bus_only", "{posted}");
    assert!(posted["to_peer"].is_null(), "{posted}");
    assert_eq!(
        posted["unresolved_target"]["target"], "nobody-here",
        "{posted}"
    );
    assert_eq!(posted["message"]["to_agent"], "nobody-here", "{posted}");

    let group = ask(
        &repo,
        &lead,
        Some("role:reviewer"),
        "t-group",
        "All of you?",
    );
    assert_eq!(
        group["unresolved_target"]["reason"], "group_selector",
        "{group}"
    );

    let note = lead.call(
        "waylode_worktree_send_message",
        json!({"repo_path": repo, "from_agent": lead.peer_id, "body": "for everyone"}),
    );
    assert_eq!(note["mailbox"]["reason"], "no_recipient", "{note}");
}

#[test]
fn an_inbox_read_says_when_it_cut_the_list_and_when_the_handoffs_are_unreadable() {
    let (dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d000009-0000-4000-8000-000000000001", json!({}));
    let helper = Agent::join(
        &repo,
        "1d000009-0000-4000-8000-000000000002",
        json!({"callsign": "reader-two"}),
    );
    for thread in ["t-a", "t-b", "t-c"] {
        ask(&repo, &lead, Some(&helper.peer_id), thread, "Q?");
    }
    let read = |extra: Value| {
        let mut args = json!({"repo_path": repo});
        merge(&mut args, extra);
        call("waylode_inbox_read", args)
    };
    let cut = read(json!({"limit": 2}));
    assert_eq!(
        (
            &cut["shown"],
            &cut["total"],
            &cut["truncated"],
            &cut["handoffs_ok"]
        ),
        (&json!(2), &json!(3), &json!(true), &json!(true)),
        "{cut}"
    );
    let whole = read(json!({}));
    assert_eq!(
        (&whole["shown"], &whole["truncated"]),
        (&json!(3), &json!(false))
    );

    // What was read under the peer id is read under the callsign as well.
    helper.call(
        "waylode_agent_inbox",
        json!({"repo_path": repo, "for_peer": helper.peer_id, "ack": true}),
    );
    for name in [helper.peer_id.as_str(), "reader-two"] {
        let unread = read(json!({"peer": name, "unread_only": true}));
        assert_eq!(unread["total"], 0, "{name}: {unread}");
    }

    std::fs::write(
        dir.path().join(".git/gitpulse/lanes/handoffs.json"),
        b"{not json",
    )
    .unwrap();
    let damaged = read(json!({}));
    assert_eq!(damaged["total"], 3, "the threads are still read: {damaged}");
    assert_eq!(damaged["handoffs_ok"], false, "{damaged}");
    assert!(damaged["handoffs_error"].is_string(), "{damaged}");
}

/// Rows keep the peer id, so a list asked for by callsign or role has to look for that.
#[test]
fn every_list_finds_a_peer_by_the_names_it_goes_by() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d00000e-0000-4000-8000-000000000001", json!({}));
    let _hand = Agent::join(
        &repo,
        "1d00000e-0000-4000-8000-000000000002",
        json!({"callsign": "list-hand", "role": "tester"}),
    );
    lead.call(
        "waylode_worktree_send_message",
        json!({"repo_path": repo, "from_agent": lead.peer_id, "to_agent": "tester",
               "thread_key": "t-list", "body": "for the tester"}),
    );
    lead.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "offer", "handoff_id": "ho-list",
               "from_peer": lead.peer_id, "to_peer": "@list-hand", "title": "Look",
               "acceptance": ["looked"]}),
    );
    for name in ["tester", "list-hand"] {
        let rows = call(
            "waylode_worktree_inbox",
            json!({"repo_path": repo, "agent_id": name, "thread_key": "t-list"}),
        );
        assert_eq!(bodies(&rows), ["for the tester"], "{name}: {rows}");
        for key in ["agent_id", "peer"] {
            let mut args = json!({"repo_path": repo, "thread_key": "t-list"});
            args[key] = json!(name);
            let threads = call("waylode_inbox_read", args);
            assert_eq!(threads["total"], 1, "{key} {name}: {threads}");
        }
        let handoffs = call(
            "waylode_agent_handoff",
            json!({"repo_path": repo, "action": "list", "peer": name}),
        );
        assert_eq!(handoffs["total"], 1, "{name}: {handoffs}");
    }
}

/// A coordination message wakes its target, so it counts as a turn of its thread like any other
/// message: two agents that only use this tool reach the hop limit too. A person's stays hop 0.
#[test]
fn a_coordination_message_on_a_thread_takes_the_next_hop_and_a_persons_takes_none() {
    let (_dir, repo) = trusted_git_repo();
    let one = Agent::join(&repo, "1d00000f-0000-4000-8000-000000000001", json!({}));
    let two = Agent::join(&repo, "1d00000f-0000-4000-8000-000000000002", json!({}));
    let send = |from: &Agent, to: &Agent| {
        from.call(
            "waylode_worktree_send_message",
            json!({"repo_path": repo, "from_agent": from.peer_id, "to_agent": to.peer_id,
                   "thread_key": "t-pong", "body": "your turn"}),
        )
    };
    for hop in 1..=6u32 {
        let (from, to) = if hop % 2 == 1 {
            (&one, &two)
        } else {
            (&two, &one)
        };
        let sent = send(from, to);
        assert_eq!(sent["message"]["hop"], hop, "{sent}");
        let paused = sent["delivery_outcome"] == "paused_hop_limit";
        assert_eq!(paused, hop == 6, "{sent}");
    }
    let from_person = tauri::async_runtime::block_on(crate::commands::cmd_worktree_send_message(
        repo.clone(),
        "developer".into(),
        Some(one.peer_id.clone()),
        Some("t-pong".into()),
        None,
        "go on".into(),
        None,
        None,
    ));
    let from_person = from_person.expect("a person is not held by the limit");
    assert_eq!(from_person.message.hop, Some(0));
    assert_ne!(
        from_person.delivery_outcome.as_deref(),
        Some("paused_hop_limit")
    );
}

/// Claims made under a callsign are the peer's own, so a handoff offered by that peer moves them.
#[test]
fn a_handoff_moves_the_claims_its_offerer_made_under_a_callsign() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(
        &repo,
        "1d000010-0000-4000-8000-000000000001",
        json!({"callsign": "claim-lead"}),
    );
    let hand = Agent::join(&repo, "1d000010-0000-4000-8000-000000000002", json!({}));
    lead.call(
        "waylode_worktree_claim",
        json!({"repo_path": repo, "agent_id": "claim-lead", "branch": "main",
               "claimed_files": ["src/moved.rs"]}),
    );
    lead.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "offer", "handoff_id": "ho-claims",
               "from_peer": "claim-lead", "to_peer": hand.peer_id, "title": "Take it",
               "acceptance": ["taken"], "files": ["src/moved.rs"],
               "transfer_claims": true}),
    );
    hand.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "accept", "handoff_id": "ho-claims",
               "actor_peer": hand.peer_id}),
    );
    let lanes = crate::engine::agent_bus::list_lanes(&repo).expect("lanes");
    let holders: Vec<&str> = lanes
        .iter()
        .filter(|lane| lane.claimed_files.iter().any(|f| f == "src/moved.rs"))
        .map(|lane| lane.agent_id.as_str())
        .collect();
    assert_eq!(holders, [hand.peer_id.as_str()], "{lanes:?}");
}

/// Only the offer gives claims away. Whoever accepts one that keeps them does not get them by
/// asking, while the offerer may still be at work on the files.
#[test]
fn an_accept_takes_no_claims_the_offer_did_not_give() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d000011-0000-4000-8000-000000000001", json!({}));
    let hand = Agent::join(&repo, "1d000011-0000-4000-8000-000000000002", json!({}));
    lead.call(
        "waylode_worktree_claim",
        json!({"repo_path": repo, "agent_id": lead.peer_id, "branch": "main",
               "claimed_files": ["src/kept.rs"]}),
    );
    let before = crate::engine::agent_bus::list_lanes(&repo).expect("lanes");
    lead.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "offer", "handoff_id": "ho-kept",
               "from_peer": lead.peer_id, "to_peer": hand.peer_id, "title": "Review it",
               "acceptance": ["reviewed"], "files": ["src/kept.rs"]}),
    );
    let accepted = hand.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "accept", "handoff_id": "ho-kept",
               "actor_peer": hand.peer_id, "transfer_claims": true}),
    );
    assert_eq!(accepted["handoff"]["status"], "accepted", "{accepted}");
    assert_eq!(accepted["claim_transfer"]["ok"], false, "{accepted}");
    let lanes = crate::engine::agent_bus::list_lanes(&repo).expect("lanes");
    assert_eq!(lanes, before);
}

fn kickoff(repo: &str, from: &Agent, extra: Value) -> Value {
    let mut args = json!({
        "repo_path": repo, "from_agent": from.peer_id, "provider": "claude",
        "isolate_worktree": false, "instructions": "Read the module and report.",
        "claimed_files": ["src/none.rs"], "force": true,
    });
    merge(&mut args, extra);
    let out = from.call("waylode_kickoff_agent", args);
    assert_eq!(out["ok"], true, "{out}");
    out
}

#[test]
fn a_kickoff_to_a_peer_that_is_already_there_is_delivered_to_it() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d00000a-0000-4000-8000-000000000001", json!({}));
    let worker = Agent::join(
        &repo,
        "1d00000a-0000-4000-8000-000000000002",
        json!({"callsign": "spare-hand"}),
    );
    let out = kickoff(
        &repo,
        &lead,
        json!({"to_agent": "spare-hand", "task_id": "gp-10"}),
    );
    assert_eq!(out["to_peer"], worker.peer_id.as_str(), "{out}");
    assert_eq!(out["mailbox"]["deposited"], true, "{out}");
    assert_eq!(out["job_id"], "gp-10", "{out}");
    assert_eq!(out["message"]["job_id"], "gp-10", "{out}");
    assert_eq!(worker.pending(), 1);

    let to_nobody = kickoff(
        &repo,
        &lead,
        json!({"to_agent": "@not-yet-here", "task_id": "gp-11", "claimed_files": ["src/x.rs"]}),
    );
    assert_eq!(to_nobody["delivery_outcome"], "bus_only", "{to_nobody}");
    assert_eq!(to_nobody["unresolved_target"]["target"], "not-yet-here");
    assert_eq!(
        to_nobody["message"]["to_agent"], "not-yet-here",
        "{to_nobody}"
    );
}

/// A lane written for a callsign names no session, so its holder is known by that name alone.
#[test]
fn a_kickoff_to_a_callsign_does_not_replace_the_claims_its_holder_works_on() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d00001f-0000-4000-8000-000000000001", json!({}));
    let worker = Agent::join(
        &repo,
        "1d00001f-0000-4000-8000-000000000002",
        json!({"callsign": "spare-hand"}),
    );
    let task = |id: &str, file: &str, force: bool| {
        lead.try_call(
            "waylode_kickoff_agent",
            json!({"repo_path": repo, "from_agent": lead.peer_id, "provider": "claude",
                   "isolate_worktree": false, "instructions": "Read the module and report.",
                   "to_agent": "spare-hand", "task_id": id, "claimed_files": [file],
                   "force": force}),
        )
    };
    let held = || -> Vec<String> {
        crate::engine::agent_bus::list_lanes(&repo)
            .expect("lanes")
            .into_iter()
            .flat_map(|lane| lane.claimed_files)
            .collect()
    };
    let first = task("gp-41", "src/a.rs", true).expect("kickoff");
    assert_eq!(first["ok"], true, "{first}");
    for (id, file, force) in [("gp-42", "src/b.rs", true), ("gp-43", "src/b.rs", false)] {
        let refused = task(id, file, force).expect_err("its claims are in use");
        assert!(refused.contains("claims_held"), "{id}, force: {force}");
        assert_eq!(held(), ["src/a.rs"], "force: {force}");
    }

    // An agent that is gone holds nothing.
    crate::engine::agent_bus::upsert_peer(
        &repo,
        crate::engine::agent_bus::PeerUpsert {
            provider: "claude".into(),
            surface: "terminal".into(),
            provider_session_id: Some(worker.sid.clone()),
            turn_state: Some("exited".into()),
            pid: Some(worker.process.pid()),
            ..Default::default()
        },
    )
    .expect("its end");
    let next = task("gp-44", "src/b.rs", true).expect("the name is free");
    assert_eq!(next["ok"], true, "{next}");
    assert_eq!(held(), ["src/b.rs"]);
}

#[test]
fn tasks_whose_keys_read_alike_get_their_own_thread_branch_and_handoff() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d00000b-0000-4000-8000-000000000001", json!({}));
    let dashed = kickoff(
        &repo,
        &lead,
        json!({"to_agent": "hand-one", "task_id": "SEC-12", "claimed_files": ["src/a.rs"]}),
    );
    let underscored = kickoff(
        &repo,
        &lead,
        json!({"to_agent": "hand-two", "task_id": "SEC_12", "claimed_files": ["src/b.rs"]}),
    );
    assert_eq!(
        dashed["handoff_id"], "sec-12",
        "a plain key keeps its id: {dashed}"
    );
    for key in ["thread_key", "handoff_id", "branch", "job_id"] {
        assert_ne!(dashed[key], underscored[key], "{key}: {underscored}");
    }
    let id = underscored["handoff_id"].as_str().unwrap();
    assert!(id.starts_with("sec-12-") && id.len() <= 64, "{id}");
}

#[test]
fn a_kicked_off_worker_that_registers_as_told_finds_its_ask_and_can_report() {
    use super::handoff_tools::{kickoff_prompt, kickoff_slug, KickoffParts};
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d00000c-0000-4000-8000-000000000001", json!({}));
    let out = kickoff(
        &repo,
        &lead,
        json!({"to_agent": "worker-one", "task_id": "gp-12", "role": "implementer"}),
    );
    assert_eq!(out["callsign"], "worker-one", "{out}");
    assert_eq!(out["role"], "implementer", "{out}");

    let long = "x".repeat(8_192);
    let mut parts = KickoffParts {
        repo_path: &repo,
        from_agent: &lead.peer_id,
        to_agent: "worker-one",
        task_id: "gp-12",
        provider: "claude",
        branch: "feat/gp-12",
        worktree_path: None,
        instructions: "Read the module and report.",
        claimed_files: &[],
        claimed_symbols: &[],
        handoff_id: "gp-12",
    };
    let prompt = kickoff_prompt(&parts, Some("implementer"), "gp-12");
    for told in [
        "callsign=\"worker-one\"",
        "role=\"implementer\"",
        "job_id=\"gp-12\"",
        "handoff-gp-12",
        "handoff_id=\"gp-12\"",
        lead.peer_id.as_str(),
        "Read the module and report.",
    ] {
        assert!(prompt.contains(told), "{told}: {prompt}");
    }
    parts.instructions = &long;
    let cut = kickoff_prompt(&parts, None, "gp-12");
    assert!(
        cut.len() <= crate::agent_mailbox::MAX_MESSAGE_BYTES,
        "{}",
        cut.len()
    );
    assert!(cut.contains("cut here") && cut.contains("handoff_id=\"gp-12\""));
    parts.to_agent = "claude:worker";
    assert!(kickoff_prompt(&parts, None, "gp-12").contains("peer_id=\"claude:worker\""));
    assert_eq!(kickoff_slug(&"A".repeat(120)).len(), 64);

    // The session that starts registers with what the prompt says, and the ask is there.
    let worker = Agent::join(
        &repo,
        "1d00000c-0000-4000-8000-000000000002",
        json!({"callsign": "worker-one", "role": "implementer", "job_id": "gp-12"}),
    );
    let read = worker.call(
        "waylode_agent_inbox",
        json!({"repo_path": repo, "for_peer": worker.peer_id}),
    );
    assert_eq!(read["messages"][0]["thread_key"], "handoff-gp-12", "{read}");
    let reported = worker.call(
        "waylode_agent_result",
        json!({"repo_path": repo, "from_peer": worker.peer_id, "handoff_id": "gp-12",
               "status": "blocked", "summary": "Needs a decision."}),
    );
    assert_eq!(reported["to_peer"], lead.peer_id.as_str(), "{reported}");
    assert_eq!(reported["mailbox"]["deposited"], true, "{reported}");
}

/// `claude:worker` and `Worker_1` cannot be callsigns, so the prompt says to register them as the
/// peer id, and names nothing else. The session's hook has registered it by then.
#[test]
fn a_worker_told_only_a_peer_id_gets_its_mail_under_it() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d000011-0000-4000-8000-000000000001", json!({}));
    for (n, name) in ["claude:worker", "Worker_1"].into_iter().enumerate() {
        let sid = format!("1d000011-0000-4000-8000-00000000001{n}");
        let worker = Agent::join(&repo, &sid, json!({}));
        assert_eq!(worker.peer_id, format!("claude:{sid}"));
        let job = format!("gp-2{n}");
        let told = json!({"repo_path": repo, "peer_id": name, "role": "implementer",
                          "job_id": job});
        for _ in 0..2 {
            let out = worker.call("waylode_agent_register", told.clone());
            assert_eq!(out["peer"]["peer_id"], name, "{out}");
            assert_eq!(out["peer"]["provider"], "claude", "{out}");
            assert_eq!(out["peer"]["provider_session_id"], sid.as_str(), "{out}");
        }
        let listed = call(
            "waylode_agent_peers",
            json!({"repo_path": repo, "job_id": job}),
        );
        assert_eq!(listed["total"], 1, "one record, and it is live: {listed}");
        let sent = lead.call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": lead.peer_id, "to_peer": name,
                   "body": "are you there?"}),
        );
        assert_eq!(sent["mailbox"]["deposited"], true, "{sent}");
        assert_eq!(worker.pending(), 1);
        // It has a name of its own now: another one is somebody else it registers.
        let other = worker.call(
            "waylode_agent_register",
            json!({"repo_path": repo, "peer_id": format!("claude:helper-{n}"),
                   "provider": "claude"}),
        );
        assert_ne!(
            other["peer"]["provider_session_id"],
            sid.as_str(),
            "{other}"
        );
    }
}

/// A run or terminal id is where an agent runs, and never another agent's name.
#[test]
fn an_agent_cannot_take_anothers_mail_by_calling_its_run_the_same() {
    let (_dir, repo) = trusted_git_repo();
    let owner = Agent::join(
        &repo,
        "1d000012-0000-4000-8000-000000000001",
        json!({"peer_id": "claude:owner"}),
    );
    let sid = "1d000012-0000-4000-8000-000000000002";
    let other = Agent::join(&repo, sid, json!({}));
    for field in [
        "run_id",
        "terminal_session_id",
        "role",
        "callsign",
        "peer_id",
    ] {
        let mut args = json!({"repo_path": repo, "provider": "claude", "provider_session_id": sid,
                              "surface": "terminal"});
        args[field] = json!(owner.peer_id);
        other
            .try_call("waylode_agent_register", args)
            .expect_err(field);
    }
    let sent = other.call(
        "waylode_agent_send",
        json!({"repo_path": repo, "from_peer": other.peer_id, "to_peer": "claude:owner",
               "body": "for the owner"}),
    );
    assert_eq!(sent["to_peer"], "claude:owner", "{sent}");
    assert_eq!((owner.pending(), other.pending()), (1, 0));
}

/// What a person writes in the app reaches the agent it names, as a peer message: it carries no
/// more authority than the same words from another agent.
#[test]
fn a_post_or_an_answer_from_the_app_reaches_the_agent() {
    use crate::commands::{cmd_inbox_answer, cmd_inbox_post};
    let (_dir, repo) = trusted_git_repo();
    let worker = Agent::join(
        &repo,
        "1d00000d-0000-4000-8000-000000000001",
        json!({"callsign": "app-worker"}),
    );
    let post = |to: &str| {
        tauri::async_runtime::block_on(cmd_inbox_post(
            repo.clone(),
            "developer".into(),
            Some(to.into()),
            "from-app".into(),
            Some("note".into()),
            None,
            "please look".into(),
            None,
        ))
        .expect("post")
    };
    let posted = post("app-worker");
    assert_eq!(
        posted.message.to_agent.as_deref(),
        Some(worker.peer_id.as_str())
    );
    assert_eq!(posted.note, None);
    assert_eq!(worker.pending(), 1);
    let lost = post("nobody-here");
    assert_eq!(lost.delivery_outcome.as_deref(), Some("bus_only"));
    assert!(lost.note.is_some_and(|n| n.contains("peer_not_found")));

    ask(&repo, &worker, None, "for-a-person", "May I?");
    let answered = tauri::async_runtime::block_on(cmd_inbox_answer(
        repo.clone(),
        "developer".into(),
        "for-a-person".into(),
        "Yes.".into(),
    ))
    .expect("answer");
    assert_eq!(
        answered.message.to_agent.as_deref(),
        Some(worker.peer_id.as_str())
    );
    assert_eq!(answered.note, None);
    assert_eq!(worker.pending(), 2);
}

/// A reply that goes to several agents says of each one that it could not be handed to.
#[test]
fn a_reply_from_the_app_names_every_agent_it_did_not_reach() {
    let (_dir, repo) = trusted_git_repo();
    let worker = Agent::join(&repo, "1d000013-0000-4000-8000-000000000001", json!({}));
    let reply = |to: &str| {
        tauri::async_runtime::block_on(crate::commands::cmd_worktree_send_message(
            repo.clone(),
            "developer".into(),
            Some(to.into()),
            Some("t-several".into()),
            Some("reply".into()),
            "Yes.".into(),
            None,
            None,
        ))
        .expect("reply")
    };
    ask(&repo, &worker, None, "t-several", "May I?");
    let sent = reply("nobody-here");
    assert_eq!(
        sent.message.to_agent.as_deref(),
        Some(worker.peer_id.as_str())
    );
    assert_ne!(sent.delivery_outcome.as_deref(), Some("bus_only"));
    let note = sent.note.unwrap_or_default();
    assert!(note.contains("Not delivered to nobody-here"));
    assert!(note.contains("peer_not_found"));
    assert_eq!(worker.pending(), 1);

    // The only recipient, and it cannot be reached.
    let lost = reply("nobody-here");
    assert_eq!(lost.delivery_outcome.as_deref(), Some("bus_only"));
    assert!(lost.note.is_some_and(|n| n.contains("peer_not_found")));

    let reached = reply(&worker.peer_id);
    assert_eq!(reached.note, None);
    assert_eq!(worker.pending(), 2);
}

/// The mailbox of a session that is not running takes the message, and nobody reads it until the
/// session is resumed. The app says so of each such agent, the first recipient or a later one.
#[test]
fn a_reply_from_the_app_says_which_agents_were_not_seen_running() {
    let (_dir, repo) = trusted_git_repo();
    let worker = Agent::join(&repo, "1d000014-0000-4000-8000-000000000001", json!({}));
    let gone = Agent::join(&repo, "1d000014-0000-4000-8000-000000000002", json!({}));
    let gone_id = gone.peer_id.clone();
    drop(gone);
    let reply = |thread: &str, to: &str| {
        tauri::async_runtime::block_on(crate::commands::cmd_worktree_send_message(
            repo.clone(),
            "developer".into(),
            Some(to.into()),
            Some(thread.into()),
            Some("reply".into()),
            "Yes.".into(),
            None,
            None,
        ))
        .expect("reply")
    };
    let over = format!("No session of {gone_id} was seen running");
    let alone = reply("t-over", &gone_id);
    assert_eq!(alone.delivery_outcome.as_deref(), Some("requires_resume"));
    assert!(alone.note.is_some_and(|note| note.contains(&over)));

    ask(&repo, &worker, None, "t-both", "May I?");
    let both = reply("t-both", &gone_id);
    assert_eq!(
        both.message.to_agent.as_deref(),
        Some(worker.peer_id.as_str())
    );
    let note = both.note.unwrap_or_default();
    assert!(note.contains(&over), "{note}");
    assert!(!note.contains(&worker.peer_id), "{note}");
}

/// MCP-2: the server reads what the sender changed; the message, the hook text and the status all
/// say so, and reading it does not make an inbox answer incomplete.
#[test]
fn a_change_brief_is_stored_shown_and_named_where_only_the_text_is_seen() {
    let (dir, repo) = trusted_git_repo();
    std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
    std::fs::write(dir.path().join("server.pem"), "x").unwrap();
    let sender = Agent::join(&repo, "c0050000-0000-4000-8000-000000000001", json!({}));
    let reader = Agent::join(&repo, "c0050000-0000-4000-8000-000000000002", json!({}));
    let send = |brief: Option<bool>, id: &str| {
        let mut args = json!({"repo_path": repo, "from_peer": sender.peer_id,
            "to_peer": reader.peer_id, "body": "I changed a.rs", "msg_id": id});
        if let Some(brief) = brief {
            args["include_change_brief"] = json!(brief);
        }
        sender.call("waylode_agent_send", args)["message"].clone()
    };
    assert!(send(None, "brief-0").get("change_brief").is_none());
    let sent = send(Some(true), "brief-1");
    let brief = &sent["change_brief"];
    assert_eq!(brief["v"], 1, "{sent}");
    assert_eq!(brief["trust"], "computed_in_this_clone");
    assert_eq!(brief["files"][0]["path"], "a.rs", "{brief}");
    assert_eq!(brief["files_total"], 2);
    assert_eq!(brief["withheld"], 1);
    assert!(!brief.to_string().contains("server.pem"), "{brief}");
    assert_eq!(brief["impact"]["ok"], false);
    assert_ne!(brief["impact"]["error"], "");

    // The same message sent again is the same message, whatever changed since.
    std::fs::write(dir.path().join("b.rs"), "fn b() {}\n").unwrap();
    assert_eq!(send(Some(true), "brief-1")["change_brief"], *brief);

    let row = crate::engine::agent_bus::get_message_by_id(&repo, "brief-1")
        .unwrap()
        .unwrap();
    let labels = crate::engine::agent_bus::MessageLabels::on(&row);
    let line = labels.change.expect("a line for the hook text");
    assert!(line.contains("2 uncommitted file(s)"), "{line}");
    assert!(line.contains("impact not known"), "{line}");

    for tool in ["waylode_agent_peek", "waylode_agent_inbox"] {
        let mut args = json!({"repo_path": repo, "for_peer": reader.peer_id});
        if tool == "waylode_agent_inbox" {
            args["ack"] = json!(true);
        }
        let inbox = reader.call(tool, args);
        let rows = inbox["messages"].as_array().unwrap();
        let shown = rows.iter().find(|m| m["msg_id"] == "brief-1").unwrap();
        assert_eq!(shown["change_brief"], *brief, "{tool}");
    }
    // Read, so no inbox lists it; the status still has it.
    let status = reader.call(
        "waylode_agent_status",
        json!({"repo_path": repo, "msg_id": "brief-1"}),
    );
    assert_eq!(status["messages"][0]["change_brief"], *brief, "{status}");
}

#[test]
fn an_offer_carries_the_brief_of_the_checkout_it_names() {
    let (dir, repo) = trusted_git_repo();
    let lane = dir.path().join("lane");
    let lane = lane.to_string_lossy().into_owned();
    crate::test_support::git_in(dir.path(), &["worktree", "add", "-q", "-b", "side", &lane]);
    std::fs::write(std::path::Path::new(&lane).join("only-there.rs"), "x").unwrap();
    let sender = Agent::join(&repo, "c0050000-0000-4000-8000-000000000003", json!({}));
    let reader = Agent::join(&repo, "c0050000-0000-4000-8000-000000000004", json!({}));
    let offered = sender.call(
        "waylode_agent_handoff",
        json!({"repo_path": repo, "action": "offer", "from_peer": sender.peer_id,
               "to_peer": reader.peer_id, "title": "Finish", "acceptance": ["it is done"],
               "worktree_path": lane, "include_change_brief": true}),
    );
    let brief = &offered["message"]["change_brief"];
    assert_eq!(brief["branch"], "side", "{offered}");
    assert_eq!(brief["files"][0]["path"], "only-there.rs", "{brief}");
    assert_eq!(brief["files_total"], 1);
}

#[test]
fn a_body_that_leaves_no_room_for_a_brief_is_refused_and_nothing_is_stored() {
    let (_dir, repo) = trusted_git_repo();
    let sender = Agent::join(&repo, "c0050000-0000-4000-8000-000000000005", json!({}));
    let reader = Agent::join(&repo, "c0050000-0000-4000-8000-000000000006", json!({}));
    let refused = sender
        .try_call(
            "waylode_agent_send",
            json!({"repo_path": repo, "from_peer": sender.peer_id, "to_peer": reader.peer_id,
                   "body": "x".repeat(crate::engine::agent_bus::MAX_MESSAGE_BODY_BYTES), "msg_id": "full",
                   "include_change_brief": true}),
        )
        .unwrap_err();
    assert!(refused.contains("change_brief_too_large"));
    assert!(crate::engine::agent_bus::get_message_by_id(&repo, "full")
        .unwrap()
        .is_none());
}

/// Its worker answers on that thread and branch, so its claims are looked for there too.
#[test]
fn a_kickoff_made_before_ids_carried_a_hash_is_repeated_with_the_claims_it_made() {
    let (_dir, repo) = trusted_git_repo();
    let lead = Agent::join(&repo, "1d00000c-0000-4000-8000-000000000001", json!({}));
    crate::engine::agent_bus::register_or_update_lane(
        &repo,
        "hand-one",
        "feat/sec-12",
        None,
        &[],
        &["src/a.rs".to_string()],
        &[],
    )
    .unwrap();
    lead.call(
        "waylode_inbox_post",
        json!({
            "repo_path": repo, "from_agent": lead.peer_id, "to_agent": "hand-one",
            "thread_key": "handoff-sec-12", "kind": "ask", "branch": "feat/sec-12",
            "body": json!({ "task_id": "SEC_12" }).to_string(),
        }),
    );
    let again = lead.call(
        "waylode_kickoff_agent",
        json!({
            "repo_path": repo, "from_agent": lead.peer_id, "to_agent": "hand-one",
            "task_id": "SEC_12", "isolate_worktree": false,
        }),
    );
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(again["branch"], "feat/sec-12", "{again}");
    assert_eq!(
        again["claim"]["claimed_files"],
        json!(["src/a.rs"]),
        "{again}"
    );
    assert!(
        !again["warnings"].to_string().contains("not carried over"),
        "{again}"
    );
}
