//! agents/codex.test.ts, test for test. Each test's name in the TS file is its doc comment. The
//! Codex half of agents/discovery.test.ts is here too; codexHistory and it read real files.

use super::*;
use crate::claude::transcript::new_meta;
use crate::test_support::assert_match;
use serde_json::json;

fn rec(t: &str, payload: Value) -> Value {
    json!({ "timestamp": "2026-10-17T17:00:30.000Z", "type": t, "payload": payload })
}

fn item(item: Value) -> Value {
    rec("event_msg", json!({ "type": "item_completed", "thread_id": "t", "turn_id": "turn-1", "item": item }))
}

/// `ev`: a payload as the record type it comes in
fn ev(meta: &mut TranscriptMeta, payload: Value) -> Vec<ChatItem> {
    let t = if payload["type"] == "item_completed" { "event_msg" } else { "response_item" };
    normalize_codex(&json!({ "type": t, "timestamp": "t", "payload": payload }), meta)
}

fn to_json(items: &[ChatItem]) -> Value {
    serde_json::to_value(items).unwrap()
}

/// Codex permission presets are read from current and legacy settings
#[test]
fn codex_permission_presets_are_read_from_current_and_legacy_settings() {
    assert_eq!(codex_permission(&json!({ "permission_profile": { "type": "disabled" } })).as_deref(), Some("full-access"));
    assert_eq!(codex_permission(&json!({ "approvals_reviewer": "auto_review" })).as_deref(), Some("auto-review"));
    assert_eq!(codex_permission(&json!({ "permission_profile": { "type": "managed", "file_system": { "entries": [{ "access": "read" }] } } })).as_deref(), Some("read-only"));
    assert_eq!(codex_permission(&json!({ "permission_profile": { "type": "managed", "file_system": { "entries": [{ "access": "write" }] } } })).as_deref(), Some("default"));
    assert_eq!(codex_permission(&json!({ "thread_settings": { "sandbox_policy": { "type": "read-only" } } })).as_deref(), Some("read-only"));
    assert_eq!(codex_permission(&json!({})), None);
}

/// describe('codex exec scripts')
mod codex_exec_scripts {
    use super::*;

    /// one shell command reads as Bash
    #[test]
    fn one_shell_command_reads_as_bash() {
        let code = "const r = await tools.exec_command({cmd:\"curl -sI https://example.com | head -1\", yield_time_ms:30000});\ntext(r.output);\n";
        assert_eq!(codex_script(code), ("Bash".into(), json!({ "command": "curl -sI https://example.com | head -1" })));
    }

    /// a patch held in a variable reads as ApplyPatch
    #[test]
    fn a_patch_held_in_a_variable_reads_as_applypatch() {
        let code = "const p = \"*** Begin Patch\\n*** Update File: calc.py\\n@@\\n+def subtract(a, b):\\n*** End Patch\";\ntext(await tools.apply_patch(p));\n";
        assert_eq!(codex_script(code), ("ApplyPatch".into(), json!({ "patch": "*** Begin Patch\n*** Update File: calc.py\n@@\n+def subtract(a, b):\n*** End Patch" })));
    }

    /// mixed calls show the script
    #[test]
    fn mixed_calls_show_the_script() {
        assert_eq!(codex_script("await tools.exec_command({cmd:\"ls\"}); await tools.view_image({path:\"a.png\"})").0, "Script");
    }

    /// script output drops the header and reads the exit code
    #[test]
    fn script_output_drops_the_header_and_reads_the_exit_code() {
        let mut meta = new_meta();
        let mut out = |texts: &[&str]| {
            let output: Vec<Value> = texts.iter().map(|t| json!({ "type": "input_text", "text": t })).collect();
            to_json(&normalize_codex(
                &json!({ "type": "response_item", "timestamp": "t", "payload": { "type": "custom_tool_call_output", "call_id": "c1", "output": output } }),
                &mut meta,
            ))[0]
                .clone()
        };
        let ok = out(&["Script completed\nWall time 0.1 seconds\nOutput:\n", "HTTP/2 200\n", "exit_code=0"]);
        assert_eq!(ok["text"], "HTTP/2 200");
        assert_eq!(ok["isError"], false);
        let bad = out(&["Script completed\nWall time 0.1 seconds\nOutput:\n", "curl: (6) Could not resolve host\n", "exit_code=6"]);
        assert_eq!(bad["isError"], true);
        assert_eq!(bad["text"], "curl: (6) Could not resolve host");
    }
}

/// describe('codex terminal title')
mod codex_terminal_title {
    use super::*;

    /// keeps the thread name
    #[test]
    fn keeps_the_thread_name() {
        assert_eq!(codex_title("[!] Action Required | Use gpt-6-luna high | codex", Some("/tmp/qa/codex")), "Use gpt-6-luna high");
        assert_eq!(codex_title("Respond to greeting | custom-tmux", Some("/home/u/custom-tmux")), "Respond to greeting");
        assert_eq!(codex_title("⠋ Working | Fix the parser | app", Some("/src/app")), "Fix the parser");
    }

    #[test]
    fn preserves_unicode_names_while_removing_spinner_prefixes() {
        for name in ["复现AgentLAB测试结果", "确认QQ多设备登录", "修复聊天", "Écrire un test", "Исправить чат"] {
            assert_eq!(codex_title(&format!("{name} | app"), Some("/src/app")), name);
            assert_eq!(codex_title(&format!("⠋ Working | {name} | app"), Some("/src/app")), name);
        }
    }

    /// no thread name yet is no title
    #[test]
    fn no_thread_name_yet_is_no_title() {
        assert_eq!(codex_title("codex", Some("/src/app")), "");
        assert_eq!(codex_title("app", Some("/src/app")), "");
        assert_eq!(codex_title("conversation-verifica...", Some("/work/conversation-verification")), "");
        assert_eq!(codex_title("Compare learning | conversation-verifica...", Some("/work/conversation-verification")), "Compare learning");
        assert_eq!(codex_title("Another conversa...", Some("/work/conversation-verification")), "Another conversa...");
    }
}

/// describe('codex goals')
mod codex_goals {
    use super::*;

    fn set(meta: &mut TranscriptMeta) {
        normalize_codex(&rec("event_msg", json!({ "type": "thread_goal_updated", "goal": { "objective": "Verify goal parsing", "status": "active" } })), meta);
    }

    fn script(meta: &mut TranscriptMeta, input: &str) -> Vec<ChatItem> {
        ev(meta, json!({ "type": "custom_tool_call", "name": "exec", "call_id": "goal-script", "input": input }))
    }

    fn output(meta: &mut TranscriptMeta, raw: Value) -> Vec<ChatItem> {
        ev(meta, json!({ "type": "custom_tool_call_output", "call_id": "goal-script", "output": raw }))
    }

    #[test]
    fn mixed_goal_and_command_results_preserve_the_goal_and_the_commands() {
        let mut meta = new_meta();
        set(&mut meta);
        let call = script(&mut meta, "text(await tools.get_goal({})); text(await tools.exec_command({cmd:\"echo marker\"}));");
        assert_eq!(call.len(), 1, "a goal read must not hide the rest of the script");
        let result = output(&mut meta, json!([
            { "type": "input_text", "text": "Script completed\nWall time 0.1 seconds\nOutput:\n" },
            { "type": "input_text", "text": "{\"goal\":{\"objective\":\"Verify goal parsing\",\"status\":\"active\"},\"remainingTokens\":null}" },
            { "type": "input_text", "text": "{\"exit_code\":0,\"output\":\"marker\"}" },
            { "type": "input_text", "text": "second command output" }
        ]));
        assert_match(&meta.goal, json!({ "condition": "Verify goal parsing", "met": false }));
        assert_eq!(result.len(), 1);
        assert_match(&result, json!([{ "kind": "tool_result", "text": "{\"exit_code\":0,\"output\":\"marker\"}second command output" }]));
    }

    #[test]
    fn goal_updates_are_read_independently_of_other_output_blocks() {
        let mut meta = new_meta();
        set(&mut meta);
        script(&mut meta, "text(await tools.exec_command({cmd:\"echo marker\"})); text(await tools.update_goal({status:\"complete\"}));");
        let result = output(&mut meta, json!([
            { "type": "input_text", "text": "Script completed\nWall time 0.1 seconds\nOutput:\nmarker\n" },
            { "type": "input_text", "text": "{\"remainingTokens\":null, \"goal\":{\"objective\":\"Verify goal parsing\",\"status\":\"complete\"}}" }
        ]));
        assert_match(&meta.goal, json!({ "met": true }));
        assert_match(&result, json!([{ "kind": "goal", "met": true }, { "kind": "tool_result", "text": "marker" }]));
    }

    #[test]
    fn concatenated_json_string_outputs_keep_command_results_after_a_goal() {
        let mut meta = new_meta();
        set(&mut meta);
        script(&mut meta, "text(await tools.get_goal({})); text(await tools.exec_command({cmd:\"echo marker\"}));");
        let result = output(&mut meta, json!("Script completed\nWall time 0.1 seconds\nOutput:\n {\"goal\":{\"objective\":\"Verify goal parsing\",\"status\":\"active\"}}{\"output\":\"marker\"}"));
        assert_match(&meta.goal, json!({ "met": false }));
        assert_match(&result, json!([{ "kind": "tool_result", "text": "{\"output\":\"marker\"}" }]));
    }

    #[test]
    fn missing_malformed_and_unrelated_goal_data_cannot_clear_a_goal() {
        let mut meta = new_meta();
        set(&mut meta);
        for payload in [json!({ "type": "thread_goal_updated" }), json!({ "type": "thread_goal_updated", "goal": {} }), json!({ "type": "thread_goal_updated", "goal": { "status": "active" } })] {
            assert!(normalize_codex(&rec("event_msg", payload), &mut meta).is_empty());
            assert!(meta.goal.is_some());
        }
        script(&mut meta, "text(await tools.get_goal({}));");
        for text in ["{\"goal\":", "{\"goal\":{}}", "{\"error\":\"unavailable\"}"] {
            output(&mut meta, json!([{ "type": "input_text", "text": text }]));
            assert!(meta.goal.is_some());
        }
        script(&mut meta, "text(await tools.exec_command({cmd:\"cat data.json\"}));");
        let result = output(&mut meta, json!([{ "type": "input_text", "text": "{\"goal\":null}" }]));
        assert!(meta.goal.is_some());
        assert_match(&result, json!([{ "kind": "tool_result", "text": "{\"goal\":null}" }]));
    }

    #[test]
    fn only_explicit_null_clears_and_missing_goal_does_not_repeat_the_notice() {
        let mut meta = new_meta();
        set(&mut meta);
        let clear = rec("event_msg", json!({ "type": "thread_goal_updated", "goal": null }));
        assert_match(&normalize_codex(&clear, &mut meta), json!([{ "kind": "notice", "text": "Goal cleared" }]));
        assert!(meta.goal.is_none());
        assert!(normalize_codex(&clear, &mut meta).is_empty());
    }

    #[test]
    fn status_transitions_survive_pause_resume_and_limits_without_becoming_clears() {
        let mut meta = new_meta();
        set(&mut meta);
        for status in ["paused", "active", "blocked", "active", "budget_limited", "active", "usage_limited", "active", "future_state", "complete"] {
            let event = rec("event_msg", json!({ "type": "thread_goal_updated", "goal": { "objective": "Verify goal parsing", "status": status } }));
            let result = normalize_codex(&event, &mut meta);
            assert_match(&result, json!([{ "kind": "goal", "status": status, "met": status == "complete" }]));
            assert_match(&meta.goal, json!({ "status": status, "met": status == "complete" }));
            assert!(normalize_codex(&event, &mut meta).is_empty(), "unchanged bookkeeping must not add duplicate rows");
        }
        assert!(normalize_codex(&rec("event_msg", json!({ "type": "thread_goal_updated", "goal": null })), &mut meta).is_empty());
        assert!(meta.goal.is_none());
    }

    #[test]
    fn direct_goal_tools_update_state_and_pure_bookkeeping_stays_hidden() {
        let mut meta = new_meta();
        for (name, goal, met) in [
            ("create_goal", json!({ "objective": "Verify goal parsing", "status": "active" }), false),
            ("update_goal", json!({ "objective": "Verify goal parsing", "status": "complete" }), true),
        ] {
            assert!(ev(&mut meta, json!({ "type": "function_call", "name": name, "call_id": "direct-goal", "arguments": "{}" })).is_empty());
            let result = ev(&mut meta, json!({ "type": "function_call_output", "call_id": "direct-goal", "output": stringify(&json!({ "goal": goal })) }));
            assert_match(&result, json!([{ "kind": "goal", "met": met }]));
            assert_eq!(meta.goal.as_ref().unwrap().met, met);
        }
        assert!(script(&mut meta, "const state = await tools.get_goal({}); text(state);").is_empty());
        assert!(output(&mut meta, json!([{ "type": "input_text", "text": "{\"goal\":null}" }])).is_empty());
        assert!(meta.goal.is_none(), "clearing a completed goal removes it too");
    }

    /// set from the goal event, met from update_goal output; the bookkeeping call is hidden
    #[test]
    fn set_from_the_goal_event_met_from_update_goal_output_the_bookkeeping_call_is_hidden() {
        let mut meta = new_meta();
        let goal = json!({ "objective": "Create goal.txt", "status": "active" });
        let set = normalize_codex(&json!({ "type": "event_msg", "timestamp": "t1", "payload": { "type": "thread_goal_updated", "goal": goal } }), &mut meta);
        assert_match(&set, json!([{ "kind": "goal", "condition": "Create goal.txt", "met": false }]));
        let call = normalize_codex(
            &json!({ "type": "response_item", "timestamp": "t2", "payload": { "type": "custom_tool_call", "name": "exec", "call_id": "g", "input": "text(await tools.update_goal({status:\"complete\"}));\n" } }),
            &mut meta,
        );
        assert_eq!(call, vec![]);
        let done = json!({ "goal": { "objective": "Create goal.txt", "status": "complete" } });
        let out = json!([{ "type": "input_text", "text": "Script completed\nWall time 0.0 seconds\nOutput:\n" }, { "type": "input_text", "text": stringify(&done) }]);
        let met =
            normalize_codex(&json!({ "type": "response_item", "timestamp": "t3", "payload": { "type": "custom_tool_call_output", "call_id": "g", "output": out } }), &mut meta);
        assert_match(&met, json!([{ "kind": "goal", "condition": "Create goal.txt", "met": true }]));
        assert_match(&meta.goal, json!({ "condition": "Create goal.txt", "met": true }));
    }

    /// Codex's internal goal context is not a user message
    #[test]
    fn codexs_internal_goal_context_is_not_a_user_message() {
        let text = "<codex_internal_context source=\"goal\">\nContinue working toward the active thread goal.\n</codex_internal_context>";
        assert_eq!(
            normalize_codex(
                &json!({ "type": "response_item", "timestamp": "t", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": text }] } }),
                &mut new_meta()
            ),
            vec![]
        );
    }
}

/// describe('codex file changes')
mod codex_file_changes {
    use super::*;

    /// the reported diff becomes the patch result
    #[test]
    fn the_reported_diff_becomes_the_patch_result() {
        assert_eq!(
            serde_json::to_value(unified_hunks("@@ -2 +2,5 @@\n     return a + b\n+\n+\n+def subtract(a, b):\n+    return a - b\n")).unwrap(),
            json!([{ "oldStart": 2, "oldLines": 1, "newStart": 2, "newLines": 5, "lines": ["     return a + b", "+", "+", "+def subtract(a, b):", "+    return a - b"] }])
        );
        let mut meta = new_meta();
        ev(
            &mut meta,
            json!({ "type": "custom_tool_call", "name": "exec", "call_id": "p1", "input": "const p = \"*** Begin Patch\\n*** Update File: a.py\\n@@\\n+x\\n*** End Patch\";\ntext(await tools.apply_patch(p));" }),
        );
        ev(
            &mut meta,
            json!({ "type": "item_completed", "item": { "type": "FileChange", "changes": { "/w/a.py": { "type": "update", "unified_diff": "@@ -1 +1,2 @@\n a\n+x\n" } } } }),
        );
        let r = ev(
            &mut meta,
            json!({ "type": "custom_tool_call_output", "call_id": "p1", "output": [{ "type": "input_text", "text": "Script completed\nWall time 0.1 seconds\nOutput:\n" }, { "type": "input_text", "text": "{}" }] }),
        );
        assert_eq!(to_json(&r)[0]["meta"]["patch"], json!([{ "oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 2, "lines": [" a", "+x"] }]));
    }
}

/// describe('codex rollout matching')
mod codex_rollout_matching {
    use super::*;

    fn row(id: &str, created: f64, mtime: f64, cwd: &str) -> CodexRollout {
        CodexRollout { path: format!("/s/rollout-{id}.jsonl"), id: Some(id.into()), cwd: Some(cwd.into()), created, mtime }
    }
    fn p(pid: i64, started_at: f64) -> CodexProc {
        CodexProc { pid, cwd: Some("/w".into()), started_at, ..Default::default() }
    }
    fn names(e: &[(&str, &str)]) -> HashMap<String, String> {
        e.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }
    fn path(id: &str) -> Option<String> {
        Some(format!("/s/rollout-{id}.jsonl"))
    }

    /// two sessions in one folder each keep their own thread
    #[test]
    fn two_sessions_in_one_folder_each_keep_their_own_thread() {
        let (a, b) = (p(1, 100.0), p(2, 200.0));
        // A's thread was written most recently, B's was created after B started
        let rows = [row("ta", 101.0, 500.0, "/w"), row("tb", 201.0, 400.0, "/w")];
        let both = [a.clone(), b.clone()];
        assert_eq!(pick_codex_rollout(&rows, &a, &both, &names(&[])), path("ta"));
        assert_eq!(pick_codex_rollout(&rows, &b, &both, &names(&[])), path("tb"));
    }

    /// a thread picked with /resume is found by the name Codex shows
    #[test]
    fn a_thread_picked_with_resume_is_found_by_the_name_codex_shows() {
        let (a, b) = (p(1, 1000.0), p(2, 1100.0));
        let n = names(&[("greet", "Respond to greeting")]);
        // made two days earlier, written again since this Codex started
        let rows = [row("greet", 100.0, 1200.0, "/w"), row("other", 150.0, 1150.0, "/w")];
        let titled = CodexProc { title: Some("Respond to greeting".into()), ..a.clone() };
        assert_eq!(pick_codex_rollout(&rows, &titled, std::slice::from_ref(&a), &n), path("greet"));
        assert_eq!(pick_codex_rollout(&rows, &titled, &[a.clone(), b], &n), path("greet"));
        // without the name it can't be told from a thread another Codex is writing
        assert_eq!(pick_codex_rollout(&rows, &a, std::slice::from_ref(&a), &names(&[])), None);
    }

    #[test]
    fn a_resumed_chinese_thread_matches_after_the_hub_restarts() {
        let a = CodexProc { title: Some("复现AgentLAB测试结果 | w".into()), ..p(1, 1000.0) };
        let rows = [row("resumed", 100.0, 1200.0, "/w"), row("other", 150.0, 1250.0, "/w")];
        let names = names(&[("resumed", "复现AgentLAB测试结果"), ("other", "另一个会话")]);
        assert_eq!(pick_codex_rollout(&rows, &a, std::slice::from_ref(&a), &names), path("resumed"));
    }

    #[test]
    fn a_resumed_thread_with_multiple_segments_uses_its_latest_segment() {
        let a = CodexProc { title: Some("分析 Codex 聊天页面空白问题".into()), ..p(41, 1000.0) };
        let rows = [
            row("thread", 100.0, 200.0, "/w"),
            CodexRollout { path: "/s/thread_segment1.jsonl".into(), ..row("thread", 200.0, 300.0, "/w") },
            CodexRollout { path: "/s/thread_segment2.jsonl".into(), ..row("thread", 300.0, 1100.0, "/w") },
        ];
        let n = names(&[("thread", "分析 Codex 聊天页面空白问题")]);
        assert_eq!(pick_codex_rollout(&rows, &a, std::slice::from_ref(&a), &n), Some("/s/thread_segment2.jsonl".into()));
        // Different threads sharing a title remain ambiguous, even if one has more segments.
        let mut ambiguous = rows.to_vec();
        ambiguous.push(row("other", 400.0, 1200.0, "/w"));
        let n = names(&[("thread", "分析 Codex 聊天页面空白问题"), ("other", "分析 Codex 聊天页面空白问题")]);
        assert_eq!(pick_codex_rollout(&ambiguous, &a, std::slice::from_ref(&a), &n), None);
    }

    /// /new in a lone session moves to the new thread
    #[test]
    fn new_in_a_lone_session_moves_to_the_new_thread() {
        let a = p(1, 100.0);
        assert_eq!(pick_codex_rollout(&[row("old", 101.0, 300.0, "/w"), row("new", 400.0, 450.0, "/w")], &a, std::slice::from_ref(&a), &names(&[])), path("new"));
    }

    /// the thread name in the title settles it; a resume id beats everything
    #[test]
    fn the_thread_name_in_the_title_settles_it_a_resume_id_beats_everything() {
        let a = CodexProc { title: Some("Fix parser | w".into()), ..p(1, 100.0) };
        let b = p(2, 200.0);
        let rows = vec![row("ta", 101.0, 300.0, "/w"), row("tb", 201.0, 400.0, "/w")];
        // A ran /new after B started: only the name says which thread is A's
        let mut later = rows.clone();
        later.push(row("ta2", 250.0, 500.0, "/w"));
        let both = [a.clone(), b.clone()];
        assert_eq!(pick_codex_rollout(&later, &a, &both, &names(&[("ta2", "Fix parser")])), path("ta2"));
        assert_eq!(pick_codex_rollout(&rows, &CodexProc { resume: Some("ta".into()), ..b }, &both, &names(&[])), path("ta"));
    }

    /// other folders and threads from before the process started are ignored
    #[test]
    fn other_folders_and_threads_from_before_the_process_started_are_ignored() {
        let a = p(1, 100.0);
        assert_eq!(pick_codex_rollout(&[row("x", 101.0, 900.0, "/elsewhere"), row("old", 50.0, 800.0, "/w")], &a, std::slice::from_ref(&a), &names(&[])), None);
    }
}

/// the model list comes from Codex's cache, without hidden models
#[test]
fn the_model_list_comes_from_codexs_cache_without_hidden_models() {
    use crate::agents::codex_models::parse_codex_models;
    use inyon_protocol::AgentModel;
    let cache = stringify(&json!({ "models": [
        { "slug": "gpt-6-luna", "display_name": "GPT-6-Luna", "description": "Fast and affordable model for easier tasks.", "visibility": "list", "context_window": 272000, "supported_reasoning_levels": [{ "effort": "low" }, { "effort": "max" }], "default_reasoning_level": "low" },
        { "slug": "gpt-reserve", "display_name": "GPT-Reserve", "visibility": "hide" },
    ] }));
    assert_eq!(
        parse_codex_models(&cache),
        Ok(vec![AgentModel {
            id: "gpt-6-luna".into(),
            label: "GPT-6-Luna".into(),
            note: Some("Fast and affordable model for easier tasks".into()),
            context: Some(Num(272000.0)),
            efforts: Some(vec!["low".into(), "max".into()]),
            default_effort: Some("low".into()),
            variants: None,
        }])
    );
}

/// a rewound Codex thread replays the kept part of each earlier segment, oldest first
#[test]
fn a_rewound_codex_thread_replays_the_kept_part_of_each_earlier_segment_oldest_first() {
    use crate::test_support::sandbox::Sandbox;
    use crate::test_support::{host, rt, TempDir};
    let root = TempDir::new("codex-");
    let day = "sessions/2026/10/10";
    let thread = "01a1255b-fbc5-7371-ab05-ee0aa808a95d";
    let seg1 = "01a1258a-bf79-74b3-aa15-73114039987c";
    let seg2 = "01a12590-2495-7421-bf23-e68d82d406bc";
    let line = |n: &str, base: Option<Value>| {
        let mut v = json!({ "type": "event_msg", "payload": { "n": n } });
        if let Some(b) = base {
            v["history_base"] = b;
        }
        stringify(&v) + "\n"
    };
    let meta = |id: &str, offset: usize| line("meta", Some(json!({ "thread_id": id, "end_ordinal_exclusive": 1, "end_byte_offset": offset })));
    let first = line("a", None) + &line("b", None);
    root.write(&format!("{day}/rollout-2026-10-10T15-59-07-{thread}.jsonl"), &(first.clone() + &line("dropped", None)));
    let second = meta(thread, first.len()) + &line("c", None);
    root.write(&format!("{day}/rollout-2026-10-10T16-50-12-{thread}_{seg1}.jsonl"), &(second.clone() + &line("dropped too", None)));
    let last = format!("{day}/rollout-2026-10-10T16-56-05-{thread}_{seg2}.jsonl");
    root.write(&last, &(meta(seg1, second.len()) + &line("d", None)));
    rt::run(|| async {
        Sandbox::install(&root.s());
        let last = root.path(&last).to_string_lossy().into_owned();
        let kept: Vec<String> = codex_history(&host("local", "local"), &last, 0)
            .await
            .unwrap()
            .iter()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["payload"]["n"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(kept, ["a", "b", "meta", "c"]);
    });
}

#[test]
fn codex_history_crosses_more_than_seven_segments_and_rejects_a_broken_chain() {
    use crate::test_support::sandbox::Sandbox;
    use crate::test_support::{host, rt, TempDir};
    let root = TempDir::new("codex-history-");
    let mut previous = String::new();
    let mut previous_bytes = 0;
    let mut last = String::new();
    for n in 0..12 {
        let id = format!("00000000-0000-0000-0000-{n:012}");
        let base = if n == 0 { Value::Null } else { json!({"end_byte_offset": previous_bytes, "thread_id":previous}) };
        // A large metadata line and reordered fields must not hide the history link.
        let header = json!({"type":"session_meta","payload":{"base_instructions":{"text":"x".repeat(210_000)},"history_base":base}});
        let body = stringify(&header) + "\n" + &stringify(&json!({"type":"event_msg","payload":{"n":n}})) + "\n";
        last = format!("sessions/2026/11/03/rollout-{id}.jsonl");
        root.write(&last, &body);
        previous = id;
        previous_bytes = body.len();
    }
    rt::run(|| async {
        Sandbox::install(&root.s());
        let last = root.path(&last).to_string_lossy().into_owned();
        let lines = codex_history(&host("local", "local"), &last, 0).await.unwrap();
        let numbers: Vec<u64> = lines.iter().filter_map(|line| serde_json::from_str::<Value>(line).unwrap()["payload"]["n"].as_u64()).collect();
        assert_eq!(numbers, (0..11).collect::<Vec<_>>());
        std::fs::remove_file(root.path("sessions/2026/11/03/rollout-00000000-0000-0000-0000-000000000005.jsonl")).unwrap();
        assert!(codex_history(&host("local", "local"), &last, 0).await.is_err());
    });
}

#[test]
fn codex_history_reads_mixed_compressed_segments_at_the_uncompressed_rewind_boundary() {
    use crate::test_support::sandbox::Sandbox;
    use crate::test_support::{host, rt, TempDir};
    let root = TempDir::new("codex-zstd-");
    let original = "00000000-0000-0000-0000-000000000001";
    let segment = "00000000-0000-0000-0000-000000000002";
    let record = |text: &str| stringify(&json!({"type":"event_msg","payload":{"message":text}})) + "\n";
    let first = record("San Diego 🌴") + &stringify(&json!({"type":"response_item","payload":{"type":"message","content":[{"type":"input_image","image_url":format!("data:image/png;base64,{}","A".repeat(200_000))}]}})) + "\n";
    let first_file = format!("sessions/2026/12/14/rollout-{original}.jsonl");
    root.write(&first_file, &(first.clone() + &record("discarded after rewind")));
    let compress = |file: &str| {
        let status = std::process::Command::new("zstd").args(["-q", "--rm"]).arg(root.path(file)).status().unwrap();
        assert!(status.success());
    };
    compress(&first_file);
    let header = |id: &str, offset: usize| stringify(&json!({"type":"session_meta","payload":{"history_base":{"thread_id":id,"end_byte_offset":offset}}})) + "\n";
    let middle = header(original, first.len()) + &record("Balboa Park");
    let middle_file = format!("sessions/2026/12/14/rollout-{original}_{segment}.jsonl");
    root.write(&middle_file, &(middle.clone() + &record("also discarded")));
    compress(&middle_file);
    let last = "sessions/2026/12/14/rollout-current.jsonl";
    root.write(last, &(header(segment, middle.len()) + &record("current turn")));
    rt::run(|| async {
        Sandbox::install(&root.s());
        let path = root.path(last).to_string_lossy().into_owned();
        let lines = codex_history(&host("local", "local"), &path, 0).await.unwrap();
        let messages: Vec<String> = lines.iter().filter_map(|line| serde_json::from_str::<Value>(line).ok()?["payload"]["message"].as_str().map(str::to_owned)).collect();
        assert_eq!(messages, ["San Diego 🌴", "Balboa Park"]);
        assert!(lines.iter().map(String::len).sum::<usize>() < 1000);
        assert!(root.path(&format!("{first_file}.zst")).exists());
        assert!(!root.path(&first_file).exists(), "history reading must not extract files");
        assert!(codex_history_body("old.jsonl.zst", "\u{1e}100\n{}\n", 101).is_none());
        assert!(codex_history_body("old.jsonl.zst", "\u{1e}100\n{}\n", 100).is_some());
    });
}

/// From agents/discovery.test.ts: a Codex conversation is found under a home whose path has a space
#[test]
fn a_codex_conversation_is_found_under_a_home_whose_path_has_a_space() {
    use crate::test_support::sandbox::Sandbox;
    use crate::test_support::{host, rt, TempDir};
    let root = TempDir::new("inyon-find-");
    rt::run(|| async {
        let home = root.path("my home").to_string_lossy().into_owned();
        Sandbox::install(&root.s());
        let started_at = (now_ms() / 1000) as f64 - 60.0;
        let rel = "my home/.codex/sessions/2026/10/12/rollout-2026-10-12T00-00-00-abc.jsonl";
        let ts = date::to_iso(now_ms() as f64).unwrap();
        root.write(rel, &(stringify(&json!({ "timestamp": ts, "type": "session_meta", "payload": { "id": "abc", "cwd": "/work/my app" } })) + "\n"));
        let proc = CodexProc { pid: 1, cwd: Some("/work/my app".into()), started_at, ..Default::default() };
        assert_eq!(find_codex_rollout(&host("find", "local"), &home, &proc, &[]).await.unwrap(), Some(root.path(rel).to_string_lossy().into_owned()));
    });
}

#[test]
fn an_idle_resumed_thread_is_found_even_when_its_file_has_not_changed_since_before_startup() {
    use crate::test_support::sandbox::Sandbox;
    use crate::test_support::{host, rt, TempDir};
    let root = TempDir::new("inyon-idle-resume-");
    rt::run(|| async {
        Sandbox::install(&root.s());
        let id = "01a18d9e-fba4-74a2-a098-a77dc8107ce4";
        let rel = format!(".codex/sessions/2026/10/31/rollout-2026-10-31T00-22-48-{id}.jsonl");
        root.write(&rel, &(stringify(&json!({"timestamp":"1970-01-01T00:01:40Z","type":"session_meta","payload":{"id":id,"cwd":"/work"}})) + "\n"));
        std::fs::File::options().write(true).open(root.path(&rel)).unwrap().set_times(
            std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(100))
        ).unwrap();
        root.write(".codex/session_index.jsonl", &(stringify(&json!({"id":id,"thread_name":"确认QQ多设备登录"})) + "\n"));
        let proc = CodexProc { pid:1, cwd:Some("/work".into()), started_at:now_ms() as f64 / 1000.0 - 60.0, title:Some("确认QQ多设备登录 | work".into()), ..Default::default() };
        let h = host("idle-resume", "local");
        let want = Some(root.path(&rel).to_string_lossy().into_owned());
        assert_eq!(find_codex_rollout(&h, &root.s(), &proc, &[]).await.unwrap(), want);
        // /resume in the same TUI overrides the id still present in its startup command.
        let switched = CodexProc { resume: Some("01a18d9e-0000-7000-a000-000000000000".into()), ..proc.clone() };
        assert_eq!(find_codex_rollout(&h, &root.s(), &switched, &[]).await.unwrap(), want);
        // A newer unrelated thread in the same folder must not win over the exact title.
        root.write(".codex/sessions/new/rollout-new.jsonl", &(stringify(&json!({"timestamp":date::to_iso(now_ms() as f64).unwrap(),"payload":{"id":"other","cwd":"/work"}})) + "\n"));
        assert_eq!(find_codex_rollout(&h, &root.s(), &proc, &[]).await.unwrap(), want);
    });
}

/// completed Codex patches accumulate session lines once; failed patches do not
#[test]
fn completed_codex_patches_accumulate_session_lines_once_failed_patches_do_not() {
    let mut meta = new_meta();
    let event = |id: &str, status: &str| json!({ "type": "event_msg", "payload": { "type": "item_completed", "item": { "type": "FileChange", "id": id, "status": status, "changes": { "/tmp/a": { "type": "update", "unified_diff": "@@ -1,2 +1,3 @@\n same\n-old\n+new\n+extra\n" } } } } });
    normalize_codex(&event("a", "completed"), &mut meta);
    normalize_codex(&event("a", "completed"), &mut meta);
    normalize_codex(&event("b", "failed"), &mut meta);
    assert_match(&meta.stats, json!({ "linesAdded": 2, "linesRemoved": 1 }));
    normalize_codex(&event("c", "completed"), &mut meta);
    assert_match(&meta.stats, json!({ "linesAdded": 4, "linesRemoved": 2 }));
}

/// Codex default and nested explicit reasoning effort are preserved
#[test]
fn codex_default_and_nested_explicit_reasoning_effort_are_preserved() {
    let mut meta = new_meta();
    normalize_codex(&json!({ "type": "turn_context", "payload": { "model": "gpt-6.1-sol", "collaboration_mode": { "settings": { "reasoning_effort": "high" } } } }), &mut meta);
    assert_eq!(meta.effort.as_deref(), Some("high"));
    normalize_codex(&json!({ "type": "turn_context", "payload": { "model": "gpt-6.1-sol", "collaboration_mode": { "settings": { "reasoning_effort": null } } } }), &mut meta);
    assert_eq!(meta.effort.as_deref(), Some("default"));
}

/// direct shell commands render input and output without an assistant turn
#[test]
fn direct_shell_commands_render_input_and_output_without_an_assistant_turn() {
    let rows = normalize_codex(
        &json!({ "type": "event_msg", "timestamp": "2026-10-10T12:00:00Z", "payload": { "type": "item_completed", "item": { "type": "CommandExecution", "source": "user_shell", "command": ["/bin/sh", "-lc", "printf hello"], "aggregated_output": "hello" } } }),
        &mut new_meta(),
    );
    assert_match(&rows[0], json!({ "kind": "user", "text": "printf hello", "shell": true }));
    assert_match(&rows[1], json!({ "kind": "command", "name": "!", "output": "hello" }));
}

/// describe('codex records keep their own ids')
mod codex_records_keep_their_own_ids {
    use super::*;

    /// a reply's item id is the app-server's, so a live copy can be matched to it
    #[test]
    fn a_replys_item_id_is_the_app_servers_so_a_live_copy_can_be_matched_to_it() {
        let mut meta = new_meta();
        let a = to_json(&normalize_codex(
            &rec(
                "response_item",
                json!({ "type": "message", "status": "completed", "id": "msg_05b5d60b8898bebc016ad3a9afaa7c81919a0a99b324450b29", "role": "assistant", "content": [{ "type": "output_text", "text": "Hi again!" }], "phase": "final_answer" }),
            ),
            &mut meta,
        ));
        assert_eq!(a[0]["uuid"], "msg_05b5d60b8898bebc016ad3a9afaa7c81919a0a99b324450b29");
        assert_eq!(a[0]["msgId"], a[0]["uuid"]);
        let r = to_json(&normalize_codex(
            &rec("response_item", json!({ "type": "reasoning", "id": "rs_1", "summary": [{ "type": "summary_text", "text": "Thinking it over" }] })),
            &mut meta,
        ));
        assert_eq!(r[0]["uuid"], "rs_1");
        assert_eq!(r[0]["block"], json!({ "type": "thinking", "text": "Thinking it over" }));
    }
}

/// describe('codex turns')
mod codex_turns {
    use super::*;

    /// task_started marks the turn under way; task_complete ends it with its duration
    #[test]
    fn task_started_marks_the_turn_under_way_task_complete_ends_it_with_its_duration() {
        let mut meta = new_meta();
        assert_eq!(
            normalize_codex(&rec("event_msg", json!({ "type": "task_started", "turn_id": "turn-1", "started_at": 1792256430u64, "model_context_window": 258400 })), &mut meta),
            vec![]
        );
        assert_eq!(meta.turn, Some(Turn { id: Some("turn-1".into()), started_at: Num(1792256430000.0) }));
        let out = normalize_codex(
            &rec(
                "event_msg",
                json!({ "type": "task_complete", "turn_id": "turn-1", "last_agent_message": "Hi again!", "started_at": 1792256430u64, "completed_at": 1792256431u64, "duration_ms": 1239, "time_to_first_token_ms": 1104 }),
            ),
            &mut meta,
        );
        assert_match(&out, json!([{ "kind": "turn_end", "durationMs": 1239 }]));
        assert_eq!(meta.turn, None);
        assert_eq!(meta.stats.turns, 1);
    }

    /// a turn that ends with an error says so
    #[test]
    fn a_turn_that_ends_with_an_error_says_so() {
        let out = normalize_codex(
            &rec("event_msg", json!({ "type": "task_complete", "turn_id": "t", "duration_ms": 50, "error": { "message": "Rate limit reached" } })),
            &mut new_meta(),
        );
        assert_match(&out, json!([{ "kind": "notice", "level": "error", "text": "Rate limit reached" }, { "kind": "turn_end", "durationMs": 50 }]));
    }

    /// an interrupted turn is over too
    #[test]
    fn an_interrupted_turn_is_over_too() {
        let mut meta = new_meta();
        normalize_codex(&rec("event_msg", json!({ "type": "task_started", "turn_id": "t", "started_at": 1 })), &mut meta);
        assert_match(&normalize_codex(&rec("event_msg", json!({ "type": "turn_aborted", "turn_id": "t" })), &mut meta), json!([{ "kind": "notice", "subtype": "interrupted" }]));
        assert_eq!(meta.turn, None);
    }
}

/// describe('codex questions')
mod codex_questions {
    use super::*;

    /// request_user_input_async becomes a question card; the reply answers it instead of showing as a bubble
    #[test]
    fn request_user_input_async_becomes_a_question_card_the_reply_answers_it_instead_of_showing_as_a_bubble() {
        let mut meta = new_meta();
        let call = to_json(&normalize_codex(
            &rec(
                "response_item",
                json!({ "type": "function_call", "status": "completed", "id": "fc_q", "name": "request_user_input_async", "arguments": "{\"questions\":[{\"title\":\"Colour\",\"options\":[\"Red\",\"Blue\"]}]}", "call_id": "call_32ce" }),
            ),
            &mut meta,
        ));
        assert_eq!(
            call[0]["block"],
            json!({ "type": "tool_use", "id": "call_32ce", "name": "AskUserQuestion", "input": { "async": true, "questions": [{ "question": "Colour", "options": [{ "label": "Red" }, { "label": "Blue" }] }] } })
        );
        // the async form only acknowledges here
        assert_eq!(
            normalize_codex(&rec("response_item", json!({ "type": "function_call_output", "id": "fco_q", "call_id": "call_32ce", "output": "{\"accepted\":true}" })), &mut meta),
            vec![]
        );
        // Codex sleeps until the answer; nothing to show for that
        assert_eq!(
            normalize_codex(
                &rec(
                    "response_item",
                    json!({ "type": "function_call", "id": "fc_s", "name": "sleep", "namespace": "clock", "arguments": "{\"duration_ms\":3600000}", "call_id": "call_548b" })
                ),
                &mut meta
            ),
            vec![]
        );
        assert_eq!(normalize_codex(&rec("response_item", json!({ "type": "function_call_output", "id": "fco_s", "call_id": "call_548b", "output": "{}" })), &mut meta), vec![]);
        let reply = "<send_user_message_question_reply>\n[{\"answer\":\"Red\",\"question\":\"Colour\",\"questionItemId\":\"[\\\"request_user_input_async\\\",\\\"call_32ce\\\",0]\"}]\n</send_user_message_question_reply>";
        let out = normalize_codex(
            &rec("response_item", json!({ "type": "message", "id": "msg_reply", "role": "user", "content": [{ "type": "input_text", "text": reply }] })),
            &mut meta,
        );
        assert_match(&out, json!([{ "kind": "tool_result", "toolUseId": "call_32ce", "isError": false, "text": "Colour: Red", "meta": { "answers": { "Colour": "Red" } } }]));
    }

    /// the blocking request_user_input gets its answers from the tool output
    #[test]
    fn the_blocking_request_user_input_gets_its_answers_from_the_tool_output() {
        let mut meta = new_meta();
        let args = stringify(
            &json!({ "questions": [{ "id": "q1", "header": "Scope", "question": "Which files?", "options": [{ "label": "All", "description": "Every file" }, { "label": "Some", "description": "" }], "isOther": true }] }),
        );
        normalize_codex(&rec("response_item", json!({ "type": "function_call", "id": "fc", "name": "request_user_input", "arguments": args, "call_id": "call_b" })), &mut meta);
        let output = stringify(&json!({ "answers": { "q1": { "answers": ["All"] } } }));
        let r = normalize_codex(&rec("response_item", json!({ "type": "function_call_output", "id": "fco", "call_id": "call_b", "output": output })), &mut meta);
        assert_match(&r[0], json!({ "kind": "tool_result", "toolUseId": "call_b", "text": "Which files?: All", "meta": { "answers": { "Which files?": "All" } } }));
    }
}

/// describe('codex plans')
mod codex_plans {
    use super::*;

    /// a proposed plan is a plan card, not a tagged message
    #[test]
    fn a_proposed_plan_is_a_plan_card_not_a_tagged_message() {
        let mut meta = new_meta();
        let text = "<proposed_plan>\n## Add a Folder File List to README\n\n### Steps\n1. Add a section.\n</proposed_plan>";
        let a = to_json(&normalize_codex(
            &rec(
                "response_item",
                json!({ "type": "message", "id": "msg_plan", "role": "assistant", "content": [{ "type": "output_text", "text": text }], "phase": "final_answer" }),
            ),
            &mut meta,
        ));
        assert_eq!(
            a[0]["block"],
            json!({ "type": "tool_use", "id": "msg_plan", "name": "ExitPlanMode", "input": { "plan": "## Add a Folder File List to README\n\n### Steps\n1. Add a section." } })
        );
        assert_eq!(normalize_codex(&item(json!({ "type": "Plan", "id": "turn-1-plan", "text": "## Add…" })), &mut meta), vec![]);
    }
}

/// describe('codex scripts with several steps')
mod codex_scripts_with_several_steps {
    use super::*;

    const PATCH_SCRIPT: &str = "const r = await tools.apply_patch(\"*** Begin Patch\\n*** Update File: notes2.txt\\n@@\\n three\\n+four\\n*** End Patch\");\ntext(r);\n";

    fn step(tool: &str, arg: Option<&str>) -> ScriptStep {
        ScriptStep { tool: tool.into(), arg: arg.map(str::to_owned) }
    }

    /// a patch followed by a command reads as a script with both steps
    #[test]
    fn a_patch_followed_by_a_command_reads_as_a_script_with_both_steps() {
        let code = "const r = await tools.apply_patch(\"*** Begin Patch\\n*** Add File: a.txt\\n+a\\n*** End Patch\");\nconst t = await tools.exec_command({cmd:\"bun test\", yield_time_ms: 30000});\ntext(r + t.output);\n";
        let (name, input) = codex_script(code);
        assert_eq!(name, "Script");
        assert_eq!(
            input["steps"],
            json!([{ "tool": "apply_patch", "arg": "*** Begin Patch\n*** Add File: a.txt\n+a\n*** End Patch" }, { "tool": "exec_command", "arg": "bun test" }])
        );
        assert_eq!(
            script_steps("await tools.view_image({path:\"shot.png\"}); await tools.write_stdin({session_id: 3, chars: \"y\\n\"}); tools.mystery(42)"),
            vec![step("view_image", Some("shot.png")), step("write_stdin", Some("y\n")), step("mystery", None)]
        );
    }

    /// the diffs Codex reported go with the script output, whatever the script was
    #[test]
    fn the_diffs_codex_reported_go_with_the_script_output_whatever_the_script_was() {
        let mut meta = new_meta();
        ev(
            &mut meta,
            json!({ "type": "custom_tool_call", "id": "ctc_1", "name": "exec", "call_id": "call_1", "input": "await tools.apply_patch(\"*** Begin Patch\\n*** Add File: a.txt\\n+a\\n*** End Patch\"); const t = await tools.exec_command({cmd:\"cat a.txt\"}); text(t.output)" }),
        );
        ev(
            &mut meta,
            json!({ "type": "item_completed", "item": { "type": "FileChange", "id": "exec-1", "status": "completed", "changes": { "/w/a.txt": { "type": "add", "content": "a\n" } } } }),
        );
        let r = ev(
            &mut meta,
            json!({ "type": "custom_tool_call_output", "id": "ctco_1", "call_id": "call_1", "output": [{ "type": "input_text", "text": "Script completed\nWall time 0.1 seconds\nOutput:\n" }, { "type": "input_text", "text": "a\n" }] }),
        );
        assert_match(
            &r[0],
            json!({ "kind": "tool_result", "toolUseId": "call_1", "text": "a", "meta": { "patch": [{ "oldStart": 0, "oldLines": 0, "newStart": 1, "newLines": 1, "lines": ["+a"] }] } }),
        );
        assert_match(&meta.stats, json!({ "linesAdded": 1 }));
    }

    /// a script still running when it answers is finished by the wait that reads its cell
    #[test]
    fn a_script_still_running_when_it_answers_is_finished_by_the_wait_that_reads_its_cell() {
        let mut meta = new_meta();
        let call = to_json(&ev(&mut meta, json!({ "type": "custom_tool_call", "id": "ctc_2", "name": "exec", "call_id": "call_361a", "input": PATCH_SCRIPT })));
        assert_eq!(call[0]["block"]["name"], "ApplyPatch");
        // approval pending: the script hasn't finished when its output line is written
        assert_eq!(
            ev(
                &mut meta,
                json!({ "type": "custom_tool_call_output", "id": "ctco_2", "call_id": "call_361a", "output": "Script running with cell ID 8\nWall time 31.0 seconds\nOutput:\n" })
            ),
            vec![]
        );
        ev(
            &mut meta,
            json!({ "type": "item_completed", "item": { "type": "FileChange", "id": "exec-65b8", "status": "completed", "changes": { "/w/notes2.txt": { "type": "update", "unified_diff": "@@ -3 +3,2 @@\n three\n+four\n" } } } }),
        );
        assert_eq!(
            ev(&mut meta, json!({ "type": "function_call", "id": "fc_w", "name": "wait", "arguments": "{\"cell_id\":\"8\",\"yield_time_ms\":30000}", "call_id": "call_6f1b" })),
            vec![]
        );
        let r = ev(
            &mut meta,
            json!({ "type": "function_call_output", "id": "fco_w", "call_id": "call_6f1b", "output": [{ "type": "input_text", "text": "Script completed\nWall time 0.0 seconds\nOutput:\n" }, { "type": "input_text", "text": "{}" }] }),
        );
        assert_match(
            &r[0],
            json!({ "kind": "tool_result", "toolUseId": "call_361a", "isError": false, "meta": { "patch": [{ "oldStart": 3, "oldLines": 1, "newStart": 3, "newLines": 2, "lines": [" three", "+four"] }] } }),
        );
    }
}

/// describe('codex sub-agents')
mod codex_sub_agents {
    use super::*;

    /// spawn, activity and the message back are listed and shown
    #[test]
    fn spawn_activity_and_the_message_back_are_listed_and_shown() {
        let mut meta = new_meta();
        let child = "01a14ae4-8cfb-7252-9639-34db58c5b1c9";
        let args = stringify(
            &json!({ "task_name": "pong_only", "fork_turns": "none", "message": "gAAAAABq068-Nm8JQY-ZkjyflSH4UWwPULkZEMWxdyRXFnUiFRmABLWf1b6hvrb0teOqmIUvFkNCnPPueIaAwrY0rDoGQAJOJRibh9YvCePKmuJ6r4-0D9gnde95yS1FOYTePwmC4qncvLXGKrdZ4KKNUfiT0kAmjj7R9rrlwj0Gaxj4l-qbXA8=" }),
        );
        let spawn = to_json(&normalize_codex(
            &rec("response_item", json!({ "type": "function_call", "id": "fc_sp", "name": "spawn_agent", "namespace": "collaboration", "arguments": args, "call_id": "call_2d3" })),
            &mut meta,
        ));
        assert_match(&spawn[0]["block"], json!({ "type": "tool_use", "id": "call_2d3", "name": "spawn_agent", "input": { "task_name": "pong_only", "message": "[encrypted]" } }));
        normalize_codex(
            &item(json!({ "type": "SubAgentActivity", "model": "gpt-6-luna", "id": "call_2d3", "kind": "started", "agent_thread_id": child, "agent_path": "/root/pong_only" })),
            &mut meta,
        );
        assert_match(&meta.subagents.values().collect::<Vec<_>>(), json!([{ "toolUseId": child, "type": "codex", "description": "pong_only", "status": "running" }]));
        let waited = to_json(&normalize_codex(
            &rec(
                "response_item",
                json!({ "type": "function_call", "id": "fc_wa", "name": "wait_agent", "namespace": "collaboration", "arguments": "{\"timeout_ms\":30000}", "call_id": "call_c74" }),
            ),
            &mut meta,
        ));
        assert_eq!(waited[0]["block"]["name"], "wait_agent");
        normalize_codex(
            &item(json!({ "type": "SubAgentActivity", "id": "subagent-completed-x", "kind": "completed", "agent_thread_id": child, "agent_path": "/root/pong_only" })),
            &mut meta,
        );
        assert_eq!(meta.subagents[child].status, SubagentStatus::Done);
        let msg = normalize_codex(
            &rec(
                "response_item",
                json!({ "type": "agent_message", "id": "amsg_1", "author": "/root/pong_only", "recipient": "/root", "content": [{ "type": "input_text", "text": "Message Type: FINAL_ANSWER\nTask name: /root\nSender: /root/pong_only\nPayload:\npong" }] }),
            ),
            &mut meta,
        );
        assert_match(&msg[0], json!({ "kind": "notice", "subtype": "task", "level": "info", "text": "pong_only: pong" }));
    }
}

/// a record without an id gets the same id on every read, and two records get two
#[test]
fn a_record_without_an_id_gets_the_same_id_on_every_read_and_two_records_get_two() {
    let said = |text: &str, ts: &str| json!({ "timestamp": ts, "type": "response_item", "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": text }] } });
    let id_of = |e: Value| normalize_codex(&e, &mut new_meta()).first().map(|i| i.uuid().to_owned());
    let t0 = "2026-01-12T09:00:00.000Z";
    let first = id_of(said("Done.", t0));
    assert!(first.is_some());
    assert_eq!(id_of(said("Done.", t0)), first);
    assert_ne!(id_of(said("Done, and the tests pass.", t0)), first);
    assert_ne!(id_of(said("Done.", "2026-01-12T09:00:01.000Z")), first);
    // a record with its own id keeps it
    let mut own = said("Done.", t0);
    own["payload"]["id"] = json!("msg_1");
    assert_eq!(id_of(own).as_deref(), Some("msg_1"));
    // and the hash is the TS one, integer keys and big numbers included (worked out with bun)
    let mut odd = said("Done.", t0);
    odd["payload"]["2"] = json!("x");
    odd["payload"]["é"] = json!(1.5e21);
    assert_eq!(id_of(odd).as_deref(), Some("2026-01-12T09:00:00.000Z:message:6953a93e"));
}

#[test]
fn the_status_reads_the_last_token_count_and_drops_what_is_stale() {
    let line = |v: Value| stringify(&v);
    let out = [
        "1792000000".to_owned(),
        line(json!({ "type": "turn_context", "timestamp": "2026-10-17T17:00:00.000Z", "payload": { "model": "gpt-6", "effort": "high", "permission_profile": { "type": "disabled" } } })),
        line(json!({ "type": "event_msg", "timestamp": "2026-10-17T17:00:30.000Z", "payload": { "type": "token_count", "info": { "model_context_window": 1000, "last_token_usage": { "input_tokens": 400, "output_tokens": 100 } }, "rate_limits": { "primary": { "used_percent": 10, "window_minutes": 300 } } } })),
        line(json!({ "type": "compacted", "timestamp": "2026-10-17T17:01:00.000Z", "payload": {} })),
    ]
    .join("\n");
    let (status, permission) = codex_status(&out);
    let st = status.unwrap();
    assert_eq!(permission.as_deref(), Some("full-access"));
    assert_eq!((st.model_id.as_deref(), st.effort.as_deref()), (Some("gpt-6"), Some("high")));
    assert_eq!(st.context_pct, None);
    assert_eq!(st.stale.as_ref().unwrap().context, Some(StaleContext::Compacted));
    // auth.json is older than the count: the limits stand
    assert!(st.five_hour.is_some());
    let newer = out.replacen("1792000000", "1892000000", 1);
    let st = codex_status(&newer).0.unwrap();
    assert_eq!(st.five_hour, None);
    assert_eq!(st.stale.unwrap().limits, Some(StaleLimits::Account));
}

#[test]
fn rollouts_and_names_are_read_from_the_listing() {
    let out = "1700000100\t/s/rollout-a.jsonl\t{\"timestamp\":\"2026-10-17T17:00:00.000Z\",\"type\":\"session_meta\",\"payload\":{\"id\":\"a\",\"cwd\":\"/w/\\u00e9\"\n1700000200\t/s/rollout-b.jsonl\tcut off\n---\n{\"id\":\"a\",\"thread_name\":\"Old\"}\n{\"id\":\"a\",\"thread_name\":\"New\"}\nnot json";
    let (rows, names) = codex_rollouts(out);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].id.as_deref(), rows[0].cwd.as_deref(), rows[0].created), (Some("a"), Some("/w/é"), 1_792_256_400.0));
    assert_eq!((rows[1].id.as_deref(), rows[1].created), (None, 1_700_000_200.0));
    assert_eq!(names["a"], "New");
    assert_eq!(
        codex_history_base("{\"payload\":{\"history_base\":{\"thread_id\":\"01a1255b-fbc5-7371-ab05-ee0aa808a95d\",\"end_ordinal_exclusive\":1,\"end_byte_offset\":42}}}"),
        Some(("01a1255b-fbc5-7371-ab05-ee0aa808a95d".into(), 42))
    );
}

/// review: `if (tier)` in the TS: an empty service tier leaves `fast` unset
#[test]
fn an_empty_service_tier_says_nothing_about_speed() {
    let line = |v: Value| stringify(&v);
    let status = |tier: &str| {
        let out = [
            "0".to_owned(),
            line(json!({ "type": "event_msg", "timestamp": "2026-10-17T17:00:00.000Z", "payload": { "type": "thread_settings_applied", "thread_settings": { "service_tier": tier } } })),
            line(json!({ "type": "event_msg", "timestamp": "2026-10-17T17:00:30.000Z", "payload": { "type": "token_count", "info": { "model_context_window": 1000 } } })),
        ]
        .join("\n");
        codex_status(&out).0.unwrap().fast
    };
    assert_eq!(status(""), None);
    assert_eq!(status("default"), Some(false));
    assert_eq!(status(FAST_TIERS[0]), Some(true));
    assert_eq!(status("priority"), Some(true));
}

#[test]
fn latest_codex_settings_survive_older_tail_records_and_fast_can_turn_off() {
    let setting = |time: &str, tier: &str, effort: &str| stringify(&json!({"timestamp":time,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"service_tier":tier,"model":"gpt-6-astra","reasoning_effort":effort}}}));
    let recent = setting("2026-11-11T12:00:00Z", "priority", "xhigh");
    let old = setting("2026-11-11T11:00:00Z", "default", "low");
    let context = stringify(&json!({"timestamp":"2026-11-11T11:01:00Z","type":"turn_context","payload":{"model":"gpt-6-sol","effort":"high"}}));
    let usage = stringify(&json!({"timestamp":"2026-11-11T12:00:01Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":1000}}}));
    let output = format!("0\n{context}\n{recent}\n{old}\n{context}\n{usage}");
    let st = codex_status(&output).0.unwrap();
    assert_eq!((st.model_id.as_deref(), st.effort.as_deref(), st.fast), (Some("gpt-6-astra"), Some("xhigh"), Some(true)));
    let off = setting("2026-11-11T12:01:00Z", "default", "high");
    let st = codex_status(&format!("{output}\n{off}")).0.unwrap();
    assert_eq!((st.effort.as_deref(), st.fast), (Some("high"), Some(false)));
    let st = codex_status(&format!("0\n{recent}")).0.unwrap();
    assert_eq!((st.model_id.as_deref(), st.fast), (Some("gpt-6-astra"), Some(true)), "settings are known even before the first usage event");
    assert!(st.context_used.is_none());
}

/// review: a thread name that isn't a string is kept as it is in the TS and never equals a title
#[test]
fn a_thread_name_that_is_not_a_string_never_matches_the_pane_title() {
    let out = "1700000100\t/s/rollout-a.jsonl\t{\"payload\":{\"id\":\"a\",\"cwd\":\"/w\"\n1700000100\t/s/rollout-b.jsonl\t{\"payload\":{\"id\":\"b\",\"cwd\":\"/w\"\n---\n{\"id\":\"a\",\"thread_name\":\"5\"}\n{\"id\":\"a\",\"thread_name\":5}\n{\"id\":\"b\",\"thread_name\":7}";
    let (rows, names) = codex_rollouts(out);
    assert_eq!((names.get("a"), names.get("b")), (None, None));
    let proc = |title: &str| CodexProc { pid: 1, cwd: Some("/w".into()), started_at: 1_700_000_000.0, resume: None, title: Some(title.into()) };
    // with no name to go by, the title picks what any other title would
    let by_title = pick_codex_rollout(&rows, &proc("5"), &[], &names);
    assert_eq!(by_title, pick_codex_rollout(&rows, &proc("nothing"), &[], &names));
}

/// review: hunk numbers and turn starts keep the TS number, past u32 and fractional
#[test]
fn hunk_numbers_past_u32_and_fractional_turn_starts_keep_their_value() {
    let h = &unified_hunks("@@ -99999999999,2 +5000000000 @@\n ctx")[0];
    assert_eq!((h.old_start, h.old_lines, h.new_start, h.new_lines), (Num(99_999_999_999.0), Num(2.0), Num(5_000_000_000.0), Num(1.0)));
    let mut meta = new_meta();
    normalize_codex(&rec("event_msg", json!({ "type": "task_started", "turn_id": "t", "started_at": 1792256430.1234 })), &mut meta);
    assert_eq!(meta.turn.unwrap().started_at, Num(1792256430123.4));
}

/// review: answers are a plain object in the TS, so integer-like keys come first (from bun)
#[test]
fn answers_keep_the_order_a_javascript_object_gives_them() {
    let mut meta = new_meta();
    let args = stringify(&json!({ "questions": [{ "id": "q", "question": "Name?" }, { "id": "7", "question": "3" }] }));
    normalize_codex(&rec("response_item", json!({ "type": "function_call", "id": "fc", "name": "request_user_input", "arguments": args, "call_id": "call_b" })), &mut meta);
    let output = r#"{"answers":{"q":{"answers":["A"]},"7":{"answers":["B"]}}}"#;
    let r = normalize_codex(&rec("response_item", json!({ "type": "function_call_output", "id": "fco", "call_id": "call_b", "output": output })), &mut meta);
    let r = serde_json::to_value(&r[0]).unwrap();
    assert_eq!(stringify(&json!([r["text"], r["meta"]["answers"]])), r#"["3: B\nName?: A",{"3":"B","Name?":"A"}]"#);
    let list = stringify(&json!([
        { "answer": "A", "question": "Name?", "questionItemId": "[\"request_user_input_async\",\"call_x\",0]" },
        { "answer": "B", "question": "2", "questionItemId": "[\"request_user_input_async\",\"call_x\",1]" },
    ]));
    let reply = format!("<send_user_message_question_reply>\n{list}\n</send_user_message_question_reply>");
    let o = normalize_codex(&rec("response_item", json!({ "type": "message", "id": "m", "role": "user", "content": [{ "type": "input_text", "text": reply }] })), &mut meta);
    let o = serde_json::to_value(&o[0]).unwrap();
    // serde_json keeps insertion order, so the wire order is the map's own
    assert_eq!(serde_json::to_string(&json!([o["text"], o["meta"]["answers"]])).unwrap(), r#"["2: B\nName?: A",{"2":"B","Name?":"A"}]"#);
}

/// review: `\u` takes four UTF-16 units, so an astral character after it counts as two
#[test]
fn a_u_escape_takes_four_utf16_units() {
    // parseInt("😀ab", 16) is NaN, which fromCharCode writes as "\0"; the quote after is the end
    assert_eq!(js_string("\"\\u😀ab\" tail", 0).as_deref(), Some("\0"));
    assert_eq!(js_string("x = '\\u00e9t\\u00E9'", 4).as_deref(), Some("été"));
    assert_eq!(js_string("\"a\\nb\\\"c\"", 0).as_deref(), Some("a\nb\"c"));
    assert_eq!(js_string("\"open", 0), None);
}

#[test]
fn folder_guesses_cannot_claim_a_thread_resumed_in_another_pane() {
    let blank = CodexProc { pid: 1, cwd: Some("/work".into()), started_at: 100.0, title: Some("work".into()), ..Default::default() };
    let resumed = CodexProc { pid: 41, started_at: 1000.0, title: Some("Fix chat history | work".into()), ..blank.clone() };
    let rows = vec![
        CodexRollout { path: "/s/original.jsonl".into(), id: Some("thread".into()), cwd: Some("/work".into()), created: 500.0, mtime: 1100.0 },
        CodexRollout { path: "/s/segment.jsonl".into(), id: Some("thread".into()), cwd: Some("/work".into()), created: 600.0, mtime: 1200.0 },
    ];
    let names = HashMap::from([("thread".into(), "Fix chat history".into())]);
    let peers = [blank.clone(), resumed.clone()];
    assert_eq!(pick_codex_rollout(&rows, &resumed, &peers, &names), Some("/s/segment.jsonl".into()));
    assert_eq!(pick_codex_rollout(&rows, &blank, &peers, &names), None);
    let resumed_by_id = CodexProc { title: None, resume: Some("thread".into()), ..resumed };
    assert_eq!(pick_codex_rollout(&rows, &blank, &[blank.clone(), resumed_by_id], &HashMap::new()), None);
}

#[test]
fn only_a_nameless_zero_context_footer_confirms_a_blank_codex_thread() {
    let lines = vec!["› An unsent draft".into(), "  GPT-6-Astra xhigh · ~ · Full Access · Context \u{1b}[32m0%\u{1b}[0m used · weekly 63% left".into(), "  ? for shortcuts".into()];
    assert!(codex_empty_conversation(&lines, "work", Some("/work")));
    assert!(codex_empty_conversation(&lines, "codex", Some("/work")));
    assert!(codex_empty_conversation(&lines, "conversation-verifica...", Some("/work/conversation-verification")));
    assert!(!codex_empty_conversation(&lines, "Small conversation | work", Some("/work")));
    assert!(!codex_empty_conversation(&["Context 56% used".into()], "work", Some("/work")));
    assert!(!codex_empty_conversation(&[], "work", Some("/work")));
    let mut output = vec!["Quoted output: Context 0% used".into()];
    output.extend((0..10).map(|_| "more conversation output".into()));
    assert!(!codex_empty_conversation(&output, "work", Some("/work")));
}

#[test]
fn windows_native_footer_requires_a_current_composer_and_live_id() {
    let a = "00000000-0000-0000-0000-000000000001".to_owned();
    let b = "00000000-0000-0000-0000-000000000002".to_owned();
    let screen = |id: &str| vec![format!("Quoted old ID {a}"), "› Ask Codex to do anything".into(), "".into(), format!("  {id} · GPT-6-Astra high · ~\\work"), "? for shortcuts".into()];
    assert_eq!(codex_footer_thread(&screen(&b), &[a.clone(), b.clone()]), Some(b.clone()));
    assert_eq!(codex_footer_thread(&screen(&a), &[a.clone(), b.clone()]), Some(a.clone()));
    assert_eq!(codex_footer_thread(&["› Draft".into(), format!("  {a} …")], std::slice::from_ref(&a)), Some(a.clone()));
    assert_eq!(codex_footer_thread(&screen(&b), std::slice::from_ref(&a)), None);
    let mut quoted = screen(&a);
    quoted.push("› New unsent prompt".into());
    assert_eq!(codex_footer_thread(&quoted, std::slice::from_ref(&a)), None);
    assert_eq!(codex_footer_thread(&[format!("{a} · GPT-6-Astra high")], std::slice::from_ref(&a)), None);
}

#[test]
fn ephemeral_side_identity_requires_its_native_footer_and_close_hint() {
    let id = "00000000-0000-0000-0000-000000000002";
    let mut lines = vec!["› Ask a follow-up question".into(), format!("  {id} · GPT-6-Astra high"), "  ← for agents · Side from main thread · ⌃/ to switch · ⌃c to close".into()];
    assert_eq!(codex_side_thread(&lines).as_deref(), Some(id));
    assert_eq!(codex_footer_thread(&lines, &[]), None);
    lines.pop();
    assert_eq!(codex_side_thread(&lines), None);
    lines.insert(0, "Side from main thread · ⌃/ to switch · ⌃c to close".into());
    assert_eq!(codex_side_thread(&lines), None, "quoted text above the composer is not a side footer");
}

#[test]
fn native_footer_identity_survives_wrapped_and_multiline_drafts() {
    let id = "00000000-0000-0000-0000-000000000001".to_owned();
    for marker in ["›", "»", "!"] {
        for hint in ["  ? for shortcuts", "  tab to queue message"] {
            let mut lines = vec![format!("{marker} 请比较这两种方案，先不要执行。")];
            lines.extend((0..24).map(|_| "  A long wrapped draft with an apostrophe: customer's choice.".into()));
            lines.extend(["".into(), "  第二段：请保留换行。".into(), "".into(), format!("  {id} · GPT-6-Astra high · Full Access"), hint.into(), "".into()]);
            assert_eq!(codex_footer_thread(&lines, std::slice::from_ref(&id)), Some(id.clone()));
        }
    }
}

#[test]
fn bordered_codex_composer_keeps_the_native_thread_and_excludes_its_rule_from_input() {
    use crate::claude::screen::{parse_screen, parse_psmux_screen};
    use inyon_protocol::AgentKind;
    let id = "00000000-0000-4000-8000-000000000001".to_owned();
    let old = "00000000-0000-4000-8000-000000000002".to_owned();
    let rule = "─".repeat(103);
    let mut lines = vec!["An earlier San Diego answer.".into(), rule.clone(), "› Suggest a quiet San Diego walk.".into(), rule.clone(),
        format!("  {id} · GPT-6.2-Astra high · weekly 23% left · ~\\work · San Diego"),
        "  afternoon walks · Full Access".into(), "  ← for agents · ? for shortcuts".into()];
    assert_eq!(codex_footer_thread(&lines, &[old.clone(), id.clone()]), Some(id.clone()));
    assert_eq!(codex_footer_thread(&lines, std::slice::from_ref(&old)), None);
    for state in [parse_screen(&lines, Some(103), AgentKind::Codex), parse_psmux_screen(&lines, Some(103), AgentKind::Codex)] {
        assert_eq!(state.input_visible, Some(true));
        assert_eq!(state.draft.as_deref(), Some("Suggest a quiet San Diego walk."));
        assert_eq!(state.model.as_deref(), Some("GPT-6.2-Astra"));
    }
    // A pasted rule and UUID are content; only the live native footer identifies
    // the conversation. Keep draft whitespace/lines while removing the UI rule.
    lines.splice(3..3, [format!("  {old} · GPT-6.2-Astra high"), "  ──────────".into(), "  Please keep this quoted text.".into()]);
    assert_eq!(codex_footer_thread(&lines, &[old, id.clone()]), Some(id));
    let state = parse_screen(&lines, Some(103), AgentKind::Codex);
    assert!(state.draft.unwrap().contains("──────────"));
    lines.push("› A newer input box without a footer".into());
    assert!(codex_footer_thread(&lines, &[]).is_none());
    // A border alone cannot make an arbitrary model/ID row into an input box.
    let no_prompt = vec!["An answer, not an input box.".into(), rule, "  GPT-6.2-Astra high".into()];
    assert!(parse_screen(&no_prompt, Some(103), AgentKind::Codex).input_visible != Some(true));
}

#[test]
fn numbered_drafts_keep_the_live_footer_thread_identity() {
    let id = "00000000-0000-0000-0000-000000000001".to_owned();
    let lines = vec!["› 1. 这个入口现在overview里没有，加一下，加到Macbook的overview里面".into(), "".into(),
        format!("  {id} · GPT-6-Astra high · Full Access"), "  ← for agents · ? for shortcuts".into()];
    assert_eq!(codex_footer_thread(&lines, std::slice::from_ref(&id)), Some(id));
}

#[test]
fn draft_ids_never_override_the_actual_codex_footer() {
    let old = "00000000-0000-0000-0000-000000000001".to_owned();
    let current = "00000000-0000-0000-0000-000000000002".to_owned();
    let draft = vec!["› Explain this quoted footer:".into(), format!("  {old} · GPT-6-Astra high"), "".into()];
    for footer in [format!("  {current} · GPT-6-Astra high"), format!("  {current} …")] {
        let mut lines = draft.clone();
        lines.extend([footer, "  ? for shortcuts".into()]);
        assert_eq!(codex_footer_thread(&lines, &[old.clone(), current.clone()]), Some(current.clone()));
        assert_eq!(codex_footer_thread(&lines, std::slice::from_ref(&old)), None, "the current footer must still have a live writer lock");
    }
    let mut hidden = draft.clone();
    hidden.extend(["  GPT-6-Astra high · Full Access".into(), "  ? for shortcuts".into()]);
    assert_eq!(codex_footer_thread(&hidden, std::slice::from_ref(&old)), None, "a UUID in the draft is not a configured footer");
    let picker = vec!["Select an option".into(), "› 1. First".into(), format!("  {old} · GPT-6-Astra high"), "  enter select · esc back".into()];
    assert_eq!(codex_footer_thread(&picker, std::slice::from_ref(&old)), None, "a highlighted menu item is not a composer");
}

#[test]
fn windows_native_id_footer_keeps_the_title_separate_from_permissions() {
    let lines = ["› Draft", "  00000000-0000-0000-0000-000000000001 · GPT-6-Astra high · ~\\work · Coffee ideas · Full Access · weekly 15% left"].map(str::to_owned);
    assert_eq!(codex_psmux_footer_title(&lines, Some(r"C:\work")).as_deref(), Some("Coffee ideas"));
    assert_eq!(codex_footer_title(&lines, Some(r"C:\work")), None, "other platforms keep their original parser");
    assert_eq!(codex_psmux_footer_title(&[lines[0].clone(), lines[1].replace("Coffee ideas · ", "")], Some(r"C:\work")).as_deref(), Some(""));
}

#[test]
fn windows_codex_short_footer_identifies_new_and_resumed_threads() {
    let cwd = Some(r"C:\Users\74122\LYR_GPT");
    let blank: Vec<String> = [">_ OpenAI Codex (v0.166.0)", r"~\LYR_GPT", "", "› An unsent draft", "", r"GPT-6-Astra xhigh · ~\LYR_GPT", "? for shortcuts"].iter().map(|s| s.to_string()).collect();
    assert_eq!(codex_footer_title(&blank, cwd).as_deref(), Some(""));
    assert!(codex_empty_conversation(&blank, "", cwd));
    assert!(!codex_empty_conversation(&blank, "A named conversation", cwd));
    assert_eq!(codex_footer_title(&blank, Some(r"C:\Users\74122\QYY_GPT")), None);
    let mut conversation = blank.clone();
    conversation.insert(2, "• A real answer".into());
    assert!(!codex_empty_conversation(&conversation, "", cwd));
    let resumed = vec![r"GPT-6-Astra xhigh · ~\LYR_GPT · 解释训练集与测试集区别".into(), "? for shortcuts".into()];
    assert_eq!(codex_footer_title(&resumed, cwd).as_deref(), Some("解释训练集与测试集区别"));
    assert_eq!(codex_title(r"解释训练集与测试集区别 | LYR_GPT", cwd), "解释训练集与测试集区别");
    assert_eq!(codex_footer_title(&[r"GPT-6-Astra xhigh · ~\LYR_GPT · Full Access".into()], cwd), None);
    assert_eq!(codex_footer_title(&[r"GPT-6-Astra xhigh · ~\LYR_GPT · A truncated…".into()], cwd), None);
    assert!(!codex_empty_conversation(&[r"GPT-6-Astra xhigh · ~\LYR_GPT".into()], "", cwd));
    let mut configured = blank.clone();
    configured.insert(2, "• Model changed to gpt-6-astra high for this session only".into());
    configured.extend((0..6).map(|_| "\u{1b}[0m".into()));
    assert_eq!(codex_footer_title(&configured, cwd).as_deref(), Some(""));
    assert!(codex_empty_conversation(&configured, "", cwd));
    configured.insert(2, "⢸⣿⣿⣇ ⠸⣿⣿⣷⣦⣼⣿⣿      ⢸⣿⣿⠻⢿⣿⣿⡇ ⠘⣿⣿⣿".into());
    assert!(codex_empty_conversation(&configured, "", cwd));
    let mut answered = configured.clone();
    answered.insert(2, "› Draw a logo".into());
    assert!(!codex_empty_conversation(&answered, "", cwd), "a previous user prompt is still conversation content");
    configured.insert(3, "• Model changed to an ordinary answer".into());
    assert!(!codex_empty_conversation(&configured, "", cwd));
}

#[test]
fn current_codex_title_wins_over_a_startup_resume_flag_after_an_in_process_switch() {
    let proc = CodexProc { pid: 1, cwd: Some("/work".into()), started_at: 1000.0, resume: Some("old".into()), title: Some("Explain overfitting | work".into()) };
    let rows = vec![
        CodexRollout { path: "/s/old.jsonl".into(), id: Some("old".into()), cwd: Some("/work".into()), created: 100.0, mtime: 1100.0 },
        CodexRollout { path: "/s/new.jsonl".into(), id: Some("new".into()), cwd: Some("/work".into()), created: 1200.0, mtime: 1300.0 },
    ];
    let names = HashMap::from([("old".into(), "Available assistance".into()), ("new".into(), "Explain overfitting".into())]);
    assert_eq!(pick_codex_rollout(&rows, &proc, std::slice::from_ref(&proc), &names), Some("/s/new.jsonl".into()));
    // Native /resume can also select a thread older than the current process.
    let older = CodexRollout { created: 50.0, ..rows[1].clone() };
    assert_eq!(pick_codex_rollout(&[rows[0].clone(), older], &proc, std::slice::from_ref(&proc), &names), Some("/s/new.jsonl".into()));
}

#[test]
fn an_active_thread_identity_follows_rewinds_without_claiming_a_same_folder_fork() {
    use crate::test_support::sandbox::Sandbox;
    use crate::test_support::{host, rt, TempDir};
    let root = TempDir::new("codex-identity-");
    let parent = "00000000-0000-0000-0000-000000000001";
    let child = "00000000-0000-0000-0000-000000000002";
    let day = ".codex/sessions/2026/11/04";
    let original = format!("{day}/rollout-2026-11-04T00-00-00-{parent}.jsonl");
    let segment = format!("{day}/rollout-2026-11-04T00-01-00-{parent}_00000000-0000-0000-0000-000000000003.jsonl");
    let fork = format!("{day}/rollout-2026-11-04T00-02-00-{child}.jsonl");
    for path in [&original, &segment, &fork] { root.write(path, "{}\n"); }
    rt::run(|| async {
        Sandbox::install(&root.s());
        let h = host("local", "local");
        assert_eq!(find_codex_thread_rollout(&h, &root.s(), parent).await.unwrap(), Some(root.path(&segment).to_string_lossy().into_owned()));
        assert_eq!(find_codex_thread_rollout(&h, &root.s(), child).await.unwrap(), Some(root.path(&fork).to_string_lossy().into_owned()));
        assert_eq!(find_codex_thread_rollout(&h, &root.s(), "00000000-0000-0000-0000-000000000004").await.unwrap(), None);
    });
}

#[test]
fn long_codex_user_input_remains_complete_for_copy_and_receipts() {
    let text = "中文 customer's \"quote\" with spaces; ".repeat(1600);
    let mut meta = new_meta();
    let rows = normalize_codex(&rec("response_item", json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]})), &mut meta);
    assert!(matches!(&rows[0], inyon_protocol::ChatItem::User { text: saved, .. } if saved == &text));
}

#[test]
fn split_side_focus_selects_one_composer_and_never_replays_parent_context() {
    use unicode_width::UnicodeWidthStr;
    let main = "00000000-0000-0000-0000-000000000001".to_owned();
    let side = "00000000-0000-0000-0000-000000000002".to_owned();
    let frame = |focused: bool| {
        let row = |l: &str, r: &str| format!("{l}{}│{r}", " ".repeat(72 - l.width()));
        vec![
            row("  表 │ table", "  seaside │ park"), row("› Main draft", "› Ask a follow-up question"),
            row(&format!("  {main} · GPT-6"), &format!("  {side} · GPT-6")),
            if focused { row("", "  Side from main thread · ^/ to switch · ^c to archive") }
            else { row("  ? for shortcuts · ^/ for side     Goal paused", "") }
        ]
    };
    let mut right = frame(true);
    select_split_column(&mut right, 75);
    assert_eq!(codex_side_thread(&right), Some(side.clone()));
    assert_eq!(right[0], "  seaside │ park");
    let mut left = frame(false);
    select_split_column(&mut left, 2);
    assert_eq!(codex_side_thread(&left), None);
    assert_eq!(codex_footer_thread(&left, &[main.clone(), side.clone()]), Some(main.clone()));
    let header = json!({"payload":{"thread_source":"tui_side_chat","id":side,"session_id":side,
        "history_base":{"thread_id":main,"end_byte_offset":123456}}});
    assert_eq!(codex_history_base(&header.to_string()), None);
}

#[test]
fn async_question_status_outlives_turn_and_partial_replies_but_not_a_new_prompt() {
    use crate::test_support::{sh, TempDir};
    let dir = TempDir::new("inyon-async-question-status-");
    let path = dir.path("rollout with spaces.jsonl").to_string_lossy().into_owned();
    let user = |text: &str| rec("response_item", json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]}));
    let ask = |id: &str, titles: &[&str]| rec("response_item", json!({"type":"function_call","name":"request_user_input_async","call_id":id,
        "arguments":json!({"questions":titles.iter().map(|title| json!({"title":title})).collect::<Vec<_>> ()}).to_string()}));
    let reply = |id: &str, index: usize, title: &str| user(&format!("<send_user_message_question_reply>\n{}\n</send_user_message_question_reply>",
        json!([{"questionItemId":json!(["request_user_input_async",id,index]).to_string(),"question":title,"answer":"Balboa Park"}])));
    let mut rows = vec![user("Plan a walk in San Diego"), ask("q", &["Which park?", "What time?"]),
        rec("response_item", json!({"type":"function_call_output","call_id":"q","output":"{\"accepted\":true}"})),
        rec("event_msg", json!({"type":"task_complete","turn_id":"t"}))];
    let check = |rows: &[Value], expected: usize| {
        let text = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
        assert_eq!(codex_pending_questions(&text), expected);
        dir.write("rollout with spaces.jsonl", &text);
        let out = sh(&codex_status_command(&path), None, &[]).1;
        assert_eq!(codex_pending_questions(&out), expected, "{out}");
        assert!(!out.contains("unrelated command output"));
    };
    check(&rows, 2);
    // Output and finishing another turn cannot answer the question. Question records
    // still work outside the 400 KB token-count tail without shipping command output.
    rows.push(rec("response_item", json!({"type":"function_call_output","call_id":"other","output":format!("unrelated command output{}", "x".repeat(450000))})));
    rows.push(user("<environment_context>San Diego</environment_context>"));
    check(&rows, 2);
    rows.push(reply("unrelated", 0, "Which park?")); check(&rows, 2);
    rows.push(reply("q", 0, "Which park?")); check(&rows, 1);
    rows.push(reply("q", 0, "Which park?")); check(&rows, 1);
    rows.push(reply("q", 1, "What time?")); check(&rows, 0);
    rows.push(ask("next", &["Which beach?"])); check(&rows, 1);
    rows.push(user("Skip the question and suggest a cafe instead.")); check(&rows, 0);
    // Quoted tool names in a prompt are never interpreted as a real question.
    rows.push(user(r#"An example: {"name":"request_user_input_async","call_id":"fake"}"#)); check(&rows, 0);
}
