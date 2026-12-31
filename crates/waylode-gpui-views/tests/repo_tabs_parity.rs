// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Runs the corpus `src/lib/repos/repoTabsParityFixtures.test.ts` writes, so
//! the native repository strip and the Svelte one lay out the same tabs.

/// The test home, set up before `main`: the crate can link the app library,
/// whose stores would otherwise be the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::collections::BTreeMap;

use serde_json::{json, Value};
use waylode_gpui_views::repo_tabs::color::{initials, TabColor};
use waylode_gpui_views::repo_tabs::logo::rank_candidates;
use waylode_gpui_views::repo_tabs::model::{
    disambiguate_labels, family_labels, family_of, group_name, normalize_repo_path, ItemKey,
    RepoTab, StripItem, StripState,
};

fn corpus() -> Value {
    serde_json::from_str(include_str!("../fixtures/repo-tabs-parity-fixtures.json"))
        .expect("corpus is JSON")
}

fn array<'a>(value: &'a Value, name: &str) -> &'a Vec<Value> {
    value[name]
        .as_array()
        .unwrap_or_else(|| panic!("{name} is not a list"))
}

fn text(value: &Value) -> String {
    value.as_str().expect("text").to_string()
}

fn flag(value: &Value) -> bool {
    value.as_bool().expect("flag")
}

fn number(value: &Value) -> usize {
    value.as_u64().expect("number") as usize
}

fn texts<C: FromIterator<String>>(value: &Value, name: &str) -> C {
    array(value, name).iter().map(text).collect()
}

fn state(input: &Value) -> StripState {
    let tab = |tab: &Value| RepoTab {
        id: text(&tab["id"]),
        path: text(&tab["path"]),
        label: text(&tab["label"]),
        group: tab["group"].as_str().map(str::to_string),
        family: tab["family"].as_str().map(str::to_string),
        family_root: tab["familyRoot"].as_str().map(str::to_string),
        pinned: flag(&tab["pinned"]),
        active: flag(&tab["active"]),
        dirty: flag(&tab["dirty"]),
        conflicts: number(&tab["conflicts"]),
        terminals: number(&tab["terminals"]),
        ..RepoTab::default()
    };
    StripState {
        tabs: array(input, "tabs").iter().map(tab).collect(),
        collapsed_groups: texts(input, "collapsed"),
        inactive_collapsed_groups: texts(input, "inactiveCollapsed"),
        expanded_groups: texts(input, "expandedGroups"),
        collapse_inactive: flag(&input["collapseInactive"]),
        keep_active_shells: flag(&input["keepActiveShells"]),
        stacking: flag(&input["stacking"]),
        expanded_stacks: texts(input, "expandedStacks"),
        last_used: array(input, "lastUsed")
            .iter()
            .map(|pair| (text(&pair[0]), text(&pair[1])))
            .collect(),
        case_insensitive_paths: flag(&input["caseInsensitive"]),
        ..StripState::default()
    }
}

fn answer(state: &StripState, moving: bool) -> Value {
    let layout = state.layout();
    let id = |tab: &usize| state.tabs[*tab].id.clone();
    let ids = |tabs: &[usize]| tabs.iter().map(id).collect::<Vec<_>>();
    let items = layout.items.iter().map(|item| match item {
        StripItem::Tab { tab, stack } => json!({ "tab": id(tab), "stack": stack }),
        StripItem::Stack(head) => {
            let (name, primary) = state.checkout_name(head, head.current);
            json!({
                "stack": head.key,
                "root": head.root,
                "label": head.label,
                "members": ids(&head.members),
                "current": id(&head.current),
                "name": name,
                "primary": primary,
                "expanded": head.expanded,
                "active": head.has_active,
                "dirty": head.dirty,
                "conflicts": head.conflicts,
                "terminals": head.terminals,
            })
        }
        StripItem::Group(head) => json!({
            "group": head.name,
            "count": head.count,
            "collapsed": head.collapsed,
            "active": head.has_active,
            "dirty": head.dirty,
            "conflicts": head.conflicts,
            "terminals": head.terminals,
            "inactiveHidden": head.inactive_hidden,
            "pinned": head.pinned,
            "hidesActive": head.hides_active,
        }),
    });
    let stacks = layout.stacks.iter().cloned().map(ItemKey::Stack);
    let tabs = state.tabs.iter().map(|tab| ItemKey::Tab(tab.id.clone()));
    let units: Vec<ItemKey> = stacks.chain(tabs).collect();
    let name = |key: &ItemKey| match key {
        ItemKey::Tab(id) => json!(["tab", id]),
        ItemKey::Stack(id) | ItemKey::Group(id) => json!(["stack", id]),
    };
    let moves = units.iter().map(|unit| {
        json!({
            "unit": name(unit),
            "left": state.moved_by(unit, false),
            "right": state.moved_by(unit, true),
            "start": state.moved_to_edge(unit, false),
            "end": state.moved_to_edge(unit, true),
        })
    });
    let mut drops = Vec::new();
    for source in &units {
        for target in &units {
            for before in [true, false] {
                if let Some(plan) = state.plan_drop(source, target, before) {
                    drops.push(json!({
                        "source": name(source), "target": name(target), "before": before,
                        "order": plan.order, "regroups": plan.group.is_some(),
                        "group": plan.group.flatten(),
                    }));
                }
            }
        }
    }
    let mut answer = json!({
        "items": items.collect::<Vec<_>>(),
        "order": ids(&layout.order),
        "stops": ids(&layout.stops),
    });
    if moving {
        answer["moves"] = moves.collect();
        answer["drops"] = drops.into();
    }
    answer
}

#[test]
fn tiles_and_logos_are_chosen_the_same_way() {
    let corpus = corpus();
    for row in array(&corpus, "names") {
        let name = text(&row[0]);
        let color = TabColor::of_name(&name).label().to_lowercase();
        assert_eq!(json!([name, initials(&name), color]), *row);
    }
    let logos = array(&corpus, "logos");
    assert!(logos.len() > 300);
    for case in logos {
        let paths: Vec<String> = texts(case, "paths");
        let limit = paths.len().max(4);
        assert_eq!(json!(rank_candidates(&paths, limit)), case["ranked"]);
    }
}

#[test]
fn strips_are_laid_out_as_the_svelte_strip_does() {
    let corpus = corpus();
    let strips = array(&corpus, "strips");
    assert!(strips.len() >= 300, "only {} strips", strips.len());
    for (at, strip) in strips.iter().enumerate() {
        let state = state(&strip["input"]);
        assert_eq!(
            answer(&state, strip["expected"].get("moves").is_some()),
            strip["expected"],
            "strip {at}: {}",
            strip["input"]
        );
    }
}

#[test]
fn names_and_paths_are_read_the_same_way() {
    let corpus = corpus();
    for pair in array(&corpus, "paths") {
        assert_eq!(
            json!(normalize_repo_path(&text(&pair[0]))),
            pair[1],
            "{pair}"
        );
    }
    for pair in array(&corpus, "groups") {
        assert_eq!(json!(group_name(&text(&pair[0]))), pair[1], "{pair}");
    }
    for case in array(&corpus, "families") {
        let family = family_of(&text(&case[0]), flag(&case[1]));
        assert_eq!(json!(family), case[2], "{case}");
    }
}

#[test]
fn labels_tell_repositories_apart_the_same_way() {
    let corpus = corpus();
    for case in array(&corpus, "labels") {
        let paths: Vec<&str> = array(case, "paths")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let tabs: BTreeMap<_, _> = disambiguate_labels(&paths).into_iter().collect();
        assert_eq!(json!(tabs), case["tabs"], "{paths:?}");
        let families: BTreeMap<_, _> = family_labels(&paths).into_iter().collect();
        assert_eq!(json!(families), case["families"], "{paths:?}");
    }
}
