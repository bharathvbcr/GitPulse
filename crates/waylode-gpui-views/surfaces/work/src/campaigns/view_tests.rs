// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use gpui::TestAppContext;
use serde_json::json;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::SurfaceEvent;

use super::model::tests::{lane, node, race, row};
use super::{CampaignsView, Tab};
use crate::backend::{Host, Scripted};
use crate::wire::*;

fn campaign(status: &str) -> CampaignDagView {
    CampaignDagView {
        id: "c1".into(),
        title: "Auth".into(),
        status: status.into(),
        nodes: vec![node("a", &[]), node("b", &["a"])],
        target_branch: Some("main".into()),
        ..Default::default()
    }
}

fn host() -> Arc<Scripted> {
    let host = Scripted::new();
    let ready = race(
        "ready_for_selection",
        vec![lane("x", "completed"), lane("y", "completed")],
    );
    let matrix = ComparisonMatrix {
        race_id: "race-1".into(),
        title: "Fix".into(),
        recommended_winner_id: Some("x".into()),
        rows: vec![
            row("x", "completed", Some(true)),
            row("y", "completed", None),
        ],
        ..Default::default()
    };
    host.on("campaign_list", [campaign("pending")])
        .on("best_of_n_list", [ready])
        .on("best_of_n_compare", matrix);
    host
}

fn show<'a>(
    host: &Arc<Scripted>,
    tab: Tab,
    cx: &'a mut TestAppContext,
) -> Ui<'a, CampaignsView, SurfaceEvent> {
    let host = Host::scripted(host, "/r");
    open(
        |_| {},
        cx,
        |window, cx| CampaignsView::new(host, tab, window, cx),
    )
}

#[gpui::test]
fn a_campaign_starts_only_after_its_own_tick(cx: &mut TestAppContext) {
    let host = host();
    host.on("campaign_start", campaign("running"));
    let mut ui = show(&host, Tab::Campaigns, cx);
    ui.click("campaign-start-c1");
    assert!(host.calls("campaign_start").is_empty());
    ui.click("campaign-consent-c1");
    // The campaign changes after the tick: it no longer counts.
    let mut other = campaign("pending");
    other.nodes[0].title = "Delete everything".into();
    ui.update(|view, _, cx| view.campaign_updated(other, cx));
    ui.click("campaign-start-c1");
    assert!(host.calls("campaign_start").is_empty());
    ui.click("campaign-consent-c1");
    ui.click("campaign-start-c1");
    let calls = host.calls("campaign_start");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["acknowledged"], json!(true));
    assert_eq!(calls[0]["agreed"]["nodes"][0]["title"], "Delete everything");
    assert!(ui.has("campaigns-notice") && !ui.has("campaign-start-c1"));
}

#[gpui::test]
fn a_new_campaign_is_one_chain_that_ends_in_the_verifier(cx: &mut TestAppContext) {
    let host = host();
    host.on("campaign_create", campaign("pending"));
    let mut ui = show(&host, Tab::Campaigns, cx);
    ui.click("campaign-create");
    assert!(host.calls("campaign_create").is_empty());
    ui.click("campaign-title");
    ui.type_text("Auth");
    ui.click("campaign-add-step");
    ui.click("campaign-create");
    let nodes = host.calls("campaign_create")[0]["nodes"].clone();
    assert_eq!(nodes[1]["id"], "step-3");
    assert_eq!(nodes[2]["depends_on"], json!(["step-3"]));
    assert_eq!(nodes[2]["role"], "verifier");
}

#[gpui::test]
fn a_change_to_the_race_takes_the_consent_away(cx: &mut TestAppContext) {
    let host = host();
    host.on(
        "best_of_n_start",
        race("running", vec![lane("x", "running"), lane("y", "running")]),
    );
    let mut ui = show(&host, Tab::Races, cx);
    ui.click("race-title");
    ui.type_text("Fix");
    ui.click("race-prompt");
    ui.type_text("Fix it");
    ui.click("race-consent");
    ui.click("race-add-candidate");
    ui.click("race-start");
    assert!(host.calls("best_of_n_start").is_empty());
    ui.click("race-consent");
    ui.click("race-start");
    let call = host.calls("best_of_n_start")[0].clone();
    assert_eq!(call["candidates"].as_array().unwrap().len(), 3);
    assert_eq!(call["candidates"][1]["model"], json!(null));
    assert_eq!(call["acknowledged"], json!(true));
}

#[gpui::test]
fn promotion_asks_and_without_ci_asks_twice(cx: &mut TestAppContext) {
    let host = host();
    let done = BestOfNPromoteResponse {
        race: BestOfNRaceView {
            winner_id: Some("y".into()),
            ..race(
                "promoted",
                vec![lane("x", "retired"), lane("y", "promoted")],
            )
        },
        report: PromotionReport {
            winner_id: "y".into(),
            ..Default::default()
        },
    };
    host.on("best_of_n_promote", done);
    let mut ui = show(&host, Tab::Races, cx);
    ui.update(|view, _, cx| view.show_block(1, cx));
    ui.click("race-promote-race-1-y");
    assert!(
        !ui.has("promote"),
        "a lane without a CI pass is not promoted"
    );
    ui.click("race-promote-race-1-x");
    assert!(ui.has("promote") && !ui.has("promote-override"));
    ui.click("promote-cancel");
    ui.click("race-override-race-1-y");
    ui.click("promote-confirm");
    assert!(host.calls("best_of_n_promote").is_empty());
    ui.click("promote-override");
    ui.click("promote-confirm");
    let call = host.calls("best_of_n_promote")[0].clone();
    assert_eq!(
        (&call["candidate_id"], &call["require_ci_pass"]),
        (&json!("y"), &json!(false))
    );
    assert!(!ui.has("promote") && ui.has("campaigns-notice"));
}

#[gpui::test]
fn ending_a_race_asks_with_fresh_counts(cx: &mut TestAppContext) {
    let host = host();
    host.on(
        "best_of_n_cancel",
        race(
            "cancelled",
            vec![lane("x", "retired"), lane("y", "retired")],
        ),
    );
    let mut ui = show(&host, Tab::Races, cx);
    ui.update(|view, _, cx| view.show_block(1, cx));
    host.forget_calls();
    ui.click("race-cancel-race-1");
    assert_eq!(host.order(), ["best_of_n_compare"]);
    ui.click("dialog-cancel");
    assert!(host.calls("best_of_n_cancel").is_empty());
    ui.click("race-cancel-race-1");
    ui.click("dialog-confirm");
    assert_eq!(host.calls("best_of_n_cancel").len(), 1);
    assert!(!ui.has("race-cancel-race-1"));
}

#[gpui::test]
fn the_patch_of_a_lane_is_read_from_its_worktree(cx: &mut TestAppContext) {
    let host = host();
    let file = CommitFileChange {
        path: "a.rs".into(),
        status_code: "M".into(),
        ..Default::default()
    };
    host.on(
        "compare_files",
        CompareFiles {
            files: vec![file],
            ..Default::default()
        },
    )
    .on(
        "compare_diff",
        DiffPayload {
            text: "@@\n+x".into(),
            ..Default::default()
        },
    );
    let mut ui = show(&host, Tab::Races, cx);
    ui.update(|view, _, cx| view.show_block(1, cx));
    ui.click("race-inspect-race-1-x");
    assert_eq!(
        host.calls("compare_diff")[0]["worktree_path"],
        "/repo/races/x"
    );
    ui.update(|view, _, cx| view.show_block(2, cx));
    ui.click("race-file-0");
    assert_eq!(host.calls("compare_diff")[1]["file_path"], "a.rs");
    assert_eq!(host.calls("compare_files").len(), 1);
    // A race that ended closes its patch.
    let over = race("cancelled", vec![lane("x", "retired")]);
    ui.update(|view, window, cx| view.race_updated(over, window, cx));
    assert!(!ui.has("race-files") && !ui.has("race-file-0"));
}

#[gpui::test]
fn a_failed_read_is_not_an_empty_list(cx: &mut TestAppContext) {
    let host = host();
    host.fail("campaign_list", "no file");
    let mut ui = show(&host, Tab::Campaigns, cx);
    assert!(ui.has("campaigns-failed") && !ui.has("campaigns-empty"));
}
