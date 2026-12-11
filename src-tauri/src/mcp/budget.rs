//! Byte budgets for what one MCP response may carry.
//!
//! The transport writes one JSON-RPC message per line and refuses to write one
//! larger than [`MAX_FRAME_BYTES`], which it can only answer with an error. A
//! tool or resource result that is merely *large* should not cost its caller
//! the answer, so the owners of the large things (tool results here, resource
//! documents in [`super::resources`], ledger pages in [`crate::ledger`]) stay
//! under a budget derived from that one constant, and say when they cut.
//!
//! The budgeting engine itself lives in the shared vendored crate
//! [`devmap_wire_budget`] so GitPulse MCP, DevMap MCP, and DevMap CLI enforce
//! the exact same wire-budgeting, count-reconciliation (`shown + hidden ==
//! total`), cursor-safety, and tool-accurate `retry_guidance` rules.

use serde_json::Value;

use super::MAX_FRAME_BYTES;

pub(super) use devmap_wire_budget::{escaped_len, escaped_prefix, fit_for_tool, TRUNCATION_KEY};
// The bare fitter and its sizing constants are what the budget tests (here and
// in the MCP adversarial suites) drive directly; tool results go through
// `fit_for_tool`.
#[cfg(test)]
pub(super) use devmap_wire_budget::{fit, Fitted, ENVELOPE_RESERVE_BYTES, TEXT_MIRROR_BYTES};

/// What a response with this request id may spend on one tool result.
pub(super) fn tool_budget(id: &Value) -> usize {
    devmap_wire_budget::tool_budget_for_frame(MAX_FRAME_BYTES, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_wire_budget::{compact_len, escaped_compact_len};
    use serde_json::json;

    const MARKER_ENTRIES: usize = 64;

    fn rows(count: usize, size: usize) -> Vec<Value> {
        (0..count)
            .map(|id| json!({ "id": id + 1, "blob": "r".repeat(size) }))
            .collect()
    }

    fn wire(fitted: &Fitted) -> usize {
        escaped_len(&fitted.text) + fitted.structured.as_ref().map_or(0, compact_len)
    }

    #[test]
    fn a_payload_inside_its_budget_is_untouched_compact_json() {
        let payload = json!({ "ok": true, "items": [1, 2, 3] });
        let fitted = fit(true, payload.clone(), 10_000).unwrap();
        assert_eq!(fitted.text, serde_json::to_string(&payload).unwrap());
        assert!(!fitted.text.contains(' '), "compact, not pretty");
        assert_eq!(fitted.structured, Some(payload));
    }

    #[test]
    fn escaping_is_measured_on_the_wire_not_on_the_raw_text() {
        for text in ["\"\"\"\"", "\u{1}\u{1}", "a\\b\n", "é€😀", ""] {
            assert_eq!(
                escaped_len(text),
                serde_json::to_string(text).unwrap().len(),
                "{text:?}"
            );
            // The compact text of a string value is the string with its quotes,
            // and that text is then escaped once more to travel in a text block.
            assert_eq!(
                escaped_compact_len(&json!(text)),
                escaped_len(&serde_json::to_string(text).unwrap())
            );
        }
        let text = "\"é😀\u{1}x".repeat(50);
        let prefix = escaped_prefix(&text, 101);
        assert!(escaped_len(prefix) - 2 <= 101);
        let more = &text[..prefix.len() + text[prefix.len()..].chars().next().unwrap().len_utf8()];
        assert!(escaped_len(more) - 2 > 101, "the prefix is not the longest");
    }

    #[test]
    fn the_largest_list_is_cut_and_its_counts_and_flags_follow() {
        let payload = json!({
            "ok": true,
            "returned": 100,
            "truncated": false,
            "total": 100,
            "events": rows(100, 1000),
            "small": [1, 2, 3],
        });
        let fitted = fit(true, payload, 40_000).unwrap();
        let structured = fitted.structured.unwrap();
        let kept = structured["events"].as_array().unwrap().len();
        assert!((1..100).contains(&kept));
        assert_eq!(structured["returned"], kept);
        assert_eq!(structured["truncated"], true);
        assert_eq!(structured["total"], 100, "the total is never rewritten");
        assert_eq!(structured["small"], json!([1, 2, 3]));
        let cut = &structured[TRUNCATION_KEY];
        assert_eq!(cut["arrays"][0]["pointer"], "/events");
        assert_eq!(cut["arrays"][0]["kept"], kept);
        assert_eq!(cut["arrays"][0]["total"], 100);
        assert!(cut["original_bytes"].as_u64().unwrap() > 100_000);
        assert!(compact_len(&structured) <= 40_000 - escaped_len(&fitted.text));
    }

    #[test]
    fn a_cursor_that_names_the_last_row_follows_the_cut() {
        let payload = json!({
            "returned": 50, "truncated": false, "next_cursor": 50,
            "events": rows(50, 2000),
        });
        let structured = fit(true, payload, 30_000).unwrap().structured.unwrap();
        let kept = structured["events"].as_array().unwrap();
        assert_eq!(structured["next_cursor"], kept.last().unwrap()["id"]);
    }

    #[test]
    fn a_truncated_flag_is_added_only_where_it_cannot_clash() {
        let absent = fit(true, json!({ "xs": rows(20, 1000) }), 9_000).unwrap();
        assert_eq!(absent.structured.unwrap()["truncated"], true);
        let other = json!({ "truncated": "see below", "xs": rows(20, 1000) });
        let kept = fit(true, other, 9_000).unwrap().structured.unwrap();
        assert_eq!(
            kept["truncated"], "see below",
            "a non-bool is not overwritten"
        );
        assert!(kept[TRUNCATION_KEY].is_object());
    }

    #[test]
    fn a_named_flag_beside_the_list_is_set() {
        let payload = json!({
            "evidence": rows(30, 1000), "evidence_truncated": false,
            "gaps": [], "gaps_truncated": false,
        });
        let structured = fit(true, payload, 12_000).unwrap().structured.unwrap();
        assert_eq!(structured["evidence_truncated"], true);
        assert_eq!(structured["gaps_truncated"], false);
        assert_eq!(structured["gaps"], json!([]));
    }

    #[test]
    fn nested_lists_are_reached_and_no_key_is_ever_removed() {
        let payload = json!({
            "a": { "inner": [{ "deep": rows(40, 1000) }] },
            "b": 1,
            "c": { "d": [1, 2] },
        });
        let structured = fit(true, payload, 15_000).unwrap().structured.unwrap();
        assert!(
            structured["a"]["inner"][0]["deep"]
                .as_array()
                .unwrap()
                .len()
                < 40
        );
        assert_eq!(structured["b"], 1);
        assert_eq!(structured["c"]["d"], json!([1, 2]));
        let pointer = structured[TRUNCATION_KEY]["arrays"][0]["pointer"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(pointer, "/a/inner/0/deep");
    }

    #[test]
    fn pointers_escape_the_characters_a_key_may_hold() {
        let payload = json!({ "a/b~c": rows(30, 1000) });
        let structured = fit(true, payload, 8_000).unwrap().structured.unwrap();
        assert_eq!(
            structured[TRUNCATION_KEY]["arrays"][0]["pointer"],
            "/a~1b~0c"
        );
        assert!(structured["a/b~c"].as_array().unwrap().len() < 30);
    }

    #[test]
    fn a_modern_text_mirror_is_bounded_json_of_the_same_shape() {
        let payload = json!({ "ok": true, "events": rows(300, 4000) });
        let fitted = fit(true, payload, 4 * 1024 * 1024 - 1000).unwrap();
        assert!(
            fitted.text.len() <= TEXT_MIRROR_BYTES,
            "{}",
            fitted.text.len()
        );
        let mirror: Value = serde_json::from_str(&fitted.text).unwrap();
        assert!(mirror["events"].is_array());
        assert!(mirror[TRUNCATION_KEY].is_object());
        let structured = fitted.structured.unwrap();
        assert_eq!(structured["events"].as_array().unwrap().len(), 300);
        assert!(structured.get(TRUNCATION_KEY).is_none(), "one full copy");
    }

    #[test]
    fn a_legacy_text_gets_the_whole_budget() {
        let payload = json!({ "ok": true, "events": rows(300, 4000) });
        let fitted = fit(false, payload, 4 * 1024 * 1024 - 1000).unwrap();
        assert!(fitted.structured.is_none());
        let body: Value = serde_json::from_str(&fitted.text).unwrap();
        assert_eq!(body["events"].as_array().unwrap().len(), 300);
        assert!(body.get(TRUNCATION_KEY).is_none());
    }

    #[test]
    fn a_legacy_text_is_measured_escaped() {
        // Every quote in the payload doubles inside the text string.
        let payload = json!({ "xs": Vec::from_fn(40, |_| "\"".repeat(2000)) });
        let fitted = fit(false, payload, 50_000).unwrap();
        assert!(
            escaped_len(&fitted.text) <= 50_000,
            "{}",
            escaped_len(&fitted.text)
        );
        let body: Value = serde_json::from_str(&fitted.text).unwrap();
        assert!(body["xs"].as_array().unwrap().len() < 40);
    }

    #[test]
    fn the_result_never_exceeds_the_budget_for_any_split_point() {
        for count in [2, 3, 7, 64, 500] {
            for budget in [3_000, 10_000, 100_000] {
                let payload = json!({ "events": rows(count, 700), "n": count });
                match fit(true, payload, budget) {
                    Ok(fitted) => assert!(wire(&fitted) <= budget, "{count} rows, {budget}"),
                    Err(message) => assert!(message.contains("budget"), "{message}"),
                }
            }
        }
    }

    #[test]
    fn a_payload_with_no_list_to_cut_is_an_error_naming_size_and_cap() {
        let payload = json!({ "blob": "g".repeat(200_000) });
        let message = match fit(true, payload, 50_000) {
            Ok(_) => panic!("a giant string cannot be shortened by cutting a list"),
            Err(message) => message,
        };
        assert!(message.contains("200"), "{message}");
        assert!(message.contains("50000"), "{message}");
    }

    #[test]
    fn a_list_of_one_giant_element_is_emptied_rather_than_refused() {
        // Nothing smaller than one element can be kept, but the list can go.
        let payload = json!({ "xs": [{ "blob": "g".repeat(200_000) }], "n": 1 });
        let structured = fit(true, payload, 50_000).unwrap().structured.unwrap();
        assert_eq!(structured["xs"], json!([]));
        assert_eq!(structured["n"], 1);
        assert_eq!(structured[TRUNCATION_KEY]["arrays"][0]["kept"], 0);
    }

    #[test]
    fn hundreds_of_lists_converge_in_one_pass_and_the_marker_is_a_counted_sample() {
        let mut flat = Map::new();
        for n in 0..400 {
            flat.insert(
                format!("k{n}"),
                json!(["f".repeat(20_000), "g".repeat(20_000)]),
            );
        }
        let fitted = fit(true, Value::Object(flat), 4 * 1024 * 1024 - 512).unwrap();
        let structured = fitted.structured.unwrap();
        assert_eq!(
            structured.as_object().unwrap().len(),
            400 + 2,
            "no key removed"
        );
        let marker = &structured[TRUNCATION_KEY];
        assert!(marker["arrays"].as_array().unwrap().len() <= MARKER_ENTRIES);
        assert!(marker["arrays_total"].as_u64().unwrap() > MARKER_ENTRIES as u64);
        assert!(
            wire(&Fitted {
                text: fitted.text,
                structured: Some(structured)
            }) <= 4 * 1024 * 1024
        );
    }

    #[test]
    fn a_page_whose_cursor_cannot_be_moved_is_refused_not_cut() {
        // Never `has_more: true` with `next_cursor: null` (a client looping on
        // has_more would restart at page one), and never a cursor that skips
        // the dropped rows: the page is not cut, the call is told to ask less.
        for (has_more, cursor) in [
            (json!(true), json!("opaque")),
            (json!(false), json!("opaque")),
            (json!(false), Value::Null),
        ] {
            let tasks = json!({
                "has_more": has_more, "next_cursor": cursor, "returned": 40,
                "tasks": rows(40, 2000),
            });
            for modern in [true, false] {
                let message = match fit(modern, tasks.clone(), 20_000) {
                    Ok(_) => panic!("a page that cannot be cut was cut (modern={modern})"),
                    Err(message) => message,
                };
                assert!(message.contains("smaller `limit`"), "{message}");
                assert!(message.contains("20000"), "{message}");
            }
        }
        // A numeric cursor over rows without an `id` cannot be moved either.
        let numeric = json!({
            "next_cursor": 40, "truncated": false,
            "xs": Vec::from_fn(40, |_| json!({ "blob": "b".repeat(2000) })),
        });
        assert!(fit(true, numeric, 20_000).is_err());
        // Nor can an emptied page: it would leave a cursor naming no row.
        let ledger = json!({
            "next_cursor": 1, "truncated": false,
            "events": [{ "id": 1, "blob": "b".repeat(100_000) }],
        });
        assert!(fit(true, ledger, 20_000).is_err());
    }

    #[test]
    fn a_page_inside_the_budget_is_whole_and_a_text_mirror_too_big_for_it_says_so() {
        let tasks = json!({
            "has_more": true, "next_cursor": "opaque", "returned": 40,
            "tasks": rows(40, 20_000),
        });
        let fitted = fit(true, tasks.clone(), 4 * 1024 * 1024 - 512).unwrap();
        assert_eq!(fitted.structured.unwrap(), tasks, "the page is whole");
        let mirror: Value = serde_json::from_str(&fitted.text).unwrap();
        assert!(fitted.text.len() <= TEXT_MIRROR_BYTES);
        assert!(
            mirror[TRUNCATION_KEY]["note"]
                .as_str()
                .is_some_and(|note| note.contains("structuredContent")),
            "{mirror}"
        );
        // Legacy has only the text, so the same page is whole in it.
        let legacy = fit(false, tasks.clone(), 4 * 1024 * 1024 - 512).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&legacy.text).unwrap(), tasks);
    }

    /// `gitpulse_get_task` carries up to 256 KiB of logs twice (in the task and
    /// in the brief), each newline escaped twice in the text block. That text
    /// passes its half-budget mirror long before the budget; the call must not
    /// fail for it while `structuredContent` fits whole.
    #[test]
    fn a_long_string_payload_too_big_to_mirror_is_whole_in_structured_content() {
        let payload = json!({ "ok": true, "brief": "x\n".repeat(150_000) });
        let fitted = fit(true, payload.clone(), tool_budget(&json!(1))).unwrap();
        assert_eq!(fitted.structured, Some(payload));
        assert!(
            fitted.text.len() < 1024,
            "the mirror is a note: {}",
            fitted.text
        );
        assert!(fitted.text.contains("structuredContent"));
        // Legacy clients have only the text, and keep the whole budget in it.
        let legacy = fit(
            false,
            json!({ "ok": true, "brief": "x\n".repeat(150_000) }),
            tool_budget(&json!(1)),
        )
        .unwrap();
        assert!(legacy.text.len() > 300_000);
        // Past the budget itself it is an error naming size and cap.
        let message = match fit(true, json!({ "brief": "x\n".repeat(2_500_000) }), 1_000_000) {
            Ok(_) => panic!("a payload past its budget with no list was returned"),
            Err(message) => message,
        };
        assert!(message.contains("1000000"), "{message}");
    }

    #[test]
    fn a_cursor_beside_two_id_bearing_lists_refuses_rather_than_guessing_which_it_pages() {
        let two = json!({
            "next_cursor": 40,
            "events": (1..=40).map(|id| json!({ "id": id, "blob": "b".repeat(2000) })).collect::<Vec<_>>(),
            "others": (1..=40).map(|id| json!({ "id": id, "blob": "b".repeat(2000) })).collect::<Vec<_>>(),
        });
        let message = fit(true, two, 20_000).err().expect("refused");
        assert!(message.contains("smaller `limit`"), "{message}");
        // One id-bearing list and one without ids: the cursor is that one's.
        let one = json!({
            "next_cursor": 40,
            "events": (1..=40).map(|id| json!({ "id": id, "blob": "b".repeat(2000) })).collect::<Vec<_>>(),
            "notes": ["a", "b"],
        });
        let structured = fit(true, one, 40_000).unwrap().structured.unwrap();
        assert!(structured["events"].as_array().unwrap().len() < 40);
    }

    #[test]
    fn a_cut_followable_page_says_more_follows_in_the_flag_it_has() {
        let rows = |n: i64| {
            (1..=n)
                .map(|id| json!({ "id": id, "blob": "b".repeat(2000) }))
                .collect::<Vec<_>>()
        };
        for flag in ["has_more", "truncated"] {
            let page =
                json!({ flag: false, "next_cursor": 40, "returned": 40, "events": rows(40) });
            let structured = fit(true, page, 30_000).unwrap().structured.unwrap();
            let kept = structured["events"].as_array().unwrap();
            assert!(kept.len() < 40);
            assert_eq!(structured[flag], true, "{flag}");
            assert_eq!(structured["next_cursor"], kept.last().unwrap()["id"]);
        }
        // An unrelated flag the page does not have is not invented.
        let page = json!({ "next_cursor": 40, "events": rows(40) });
        let structured = fit(true, page, 30_000).unwrap().structured.unwrap();
        assert!(structured.get("has_more").is_none());
    }

    #[test]
    fn a_page_is_left_alone_while_another_list_in_the_payload_is_cut() {
        let payload = json!({
            "page": { "has_more": true, "next_cursor": "opaque", "tasks": rows(3, 100) },
            "other": rows(60, 2000),
        });
        let structured = fit(true, payload, 30_000).unwrap().structured.unwrap();
        assert_eq!(structured["page"]["tasks"].as_array().unwrap().len(), 3);
        assert_eq!(structured["page"]["next_cursor"], "opaque");
        assert_eq!(structured["page"]["has_more"], true);
        assert!(structured["other"].as_array().unwrap().len() < 60);
        // Every list in an object that holds a cursor belongs to its page: the
        // cursor cannot say which one it pages, so none is cut.
        let one_object = json!({
            "next_cursor": "opaque", "tasks": rows(3, 100), "other": rows(60, 2000),
        });
        assert!(fit(true, one_object, 30_000).is_err());
    }

    #[test]
    fn the_budget_leaves_room_for_the_id_and_the_envelope() {
        let small = tool_budget(&json!(1));
        let long = tool_budget(&json!("x".repeat(1000)));
        assert_eq!(small - long, 1001);
        assert!(small <= MAX_FRAME_BYTES - ENVELOPE_RESERVE_BYTES);
    }

    #[test]
    fn cut_list_recalculates_hidden_so_shown_plus_hidden_equals_total() {
        let payload = json!({
            "total": 40,
            "shown": 40,
            "hidden": 0,
            "truncated": false,
            "items": rows(40, 2000),
        });
        let structured = fit_for_tool(Some("waylode_codeintel_explore"), true, payload, 30_000)
            .unwrap()
            .structured
            .unwrap();
        let kept = structured["items"].as_array().unwrap().len() as u64;
        assert!(kept < 40);
        assert_eq!(structured["shown"].as_u64(), Some(kept));
        assert_eq!(structured["hidden"].as_u64(), Some(40 - kept));
        assert_eq!(structured["truncated"], true);
        let guidance = structured[TRUNCATION_KEY]["retry_guidance"]
            .as_str()
            .expect("retry_guidance present");
        assert!(guidance.contains("`budget`"), "{guidance}");
        assert!(guidance.contains("`limit`"), "{guidance}");
    }

    #[test]
    fn oversized_refusal_for_known_tool_names_real_narrowing_parameters() {
        let payload = json!({ "blob": "x".repeat(200_000) });
        let err = fit_for_tool(Some("waylode_codeintel_status"), true, payload, 10_000)
            .err()
            .expect("refused");
        assert!(err.contains("`summary`"), "{err}");
    }
}
