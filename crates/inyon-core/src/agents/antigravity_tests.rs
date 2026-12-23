//! agents/antigravity.test.ts, test for test. Each test's name in the TS file is its doc comment.

use super::*;
use crate::claude::transcript::new_meta;
use crate::test_support::assert_match;
use serde_json::json;

fn kinds(items: &[ChatItem]) -> Vec<String> {
    serde_json::to_value(items).unwrap().as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap().to_owned()).collect()
}

fn args(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

#[test]
fn a_failed_planner_stream_is_not_a_reply_or_goal_completion_and_retry_stays_intact() {
    let mut doc = AntigravityDoc::new();
    doc.apply(&json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-03T06:38:00Z","content":"/goal Suggest a San Diego walk"}));
    doc.apply(&json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"ERROR","created_at":"2026-12-03T06:39:07Z",
        "error":"stream reading error: unexpected EOF","content":"Discarded waterfront draft <!-- GOAL_COMPLETE -->","thinking":"Discarded reasoning",
        "tool_calls":[{"name":"run_command","args":{"CommandLine":"\"echo not-executed\""}}]}));
    let mut meta = new_meta();
    let before = doc.items(&mut meta);
    assert_eq!(kinds(&before), ["goal", "notice"]);
    assert_eq!(meta.goal.as_ref().map(|g| g.met), Some(false));
    assert_eq!(meta.stats.turns, 0);
    // API retry diagnostics are not assistant text or tool results.
    doc.apply(&json!({"step_index":2,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"API error (attempt 1): unexpected EOF"}));
    doc.apply(&json!({"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-03T06:40:05Z",
        "inyon_completed_at":"2026-12-03T06:40:15Z","content":"Visit Balboa Park.\n\n| Stop | Time |\n|---|---|\n| Gardens | 20 min |\n\n$$t=d/v$$\n<!-- GOAL_COMPLETE -->"}));
    let items = doc.items(&mut meta);
    assert_eq!(meta.stats.turns, 1);
    assert_eq!(meta.goal.as_ref().map(|g| g.met), Some(true));
    let wire = serde_json::to_string(&items).unwrap();
    assert!(!wire.contains("Discarded waterfront draft"));
    assert!(!wire.contains("Discarded reasoning"));
    assert!(!wire.contains("not-executed"));
    assert!(wire.contains("| Gardens | 20 min |"));
    assert!(wire.contains("$$t=d/v$$"));
    assert_eq!(kinds(&items).iter().filter(|k| *k == "assistant").count(), 1);
    assert!(items.iter().any(|item| matches!(item, ChatItem::TurnEnd { .. })));
    // Repeated snapshots are stable and do not resurrect the failed draft.
    assert_eq!(doc.items(&mut meta), items);
}

#[cfg(unix)]
#[test]
fn the_probe_switches_from_the_legacy_log_to_complete_records_when_they_appear() {
    use crate::test_support::TempDir;
    use crate::tmux::tmux::{parse_probe, PROBE};
    let home = TempDir::new("inyon-agy-full-");
    let id = "11111111-2222-4333-8444-555555555555";
    let home_str = home.0.to_str().unwrap();
    let legacy = agy_transcript(home_str, id, false);
    let full = agy_transcript(home_str, id, true);
    std::fs::create_dir_all(std::path::Path::new(&legacy).parent().unwrap()).unwrap();
    std::fs::write(&legacy, "diagnostic log").unwrap();
    let section = PROBE.split("echo \"@@AGYFULL\"").nth(1).unwrap().split("echo \"@@AGYTITLE\"").next().unwrap();
    let select = || {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("echo '@@AGYFULL'\n{section}\necho '@@END'"))
            .env("HOME", &home.0)
            .env("agy_ids", format!("{id} ../../other-conversation"))
            .output()
            .unwrap();
        assert!(out.status.success());
        let probe = parse_probe(&String::from_utf8(out.stdout).unwrap(), "", 0, 0.0).unwrap();
        assert!(probe.agy_full_transcripts.len() <= 1);
        agy_transcript(home_str, id, probe.agy_full_transcripts.contains(id))
    };
    assert_eq!(select(), legacy, "older CLI versions still use their only log");
    std::fs::write(&full, "complete log").unwrap();
    assert_eq!(select(), full, "the next probe discovers the complete log");
    std::fs::remove_file(&full).unwrap();
    assert_eq!(select(), legacy);
}

#[test]
fn complete_records_preserve_long_markdown_thinking_and_tool_arguments() {
    let text = format!("{}\n### 2. Waterfront itinerary\n\n| Stop | Time |\n|---|---|\n| Bay | 20 min |\n\n$$t = d/v$$\n", "A long coastal walk. 海边散步。\n".repeat(500)).trim().to_owned();
    let command = format!("printf '%s' '{}'", "waterfront ".repeat(1000));
    let thinking = "Compare the walking times. ".repeat(500).trim().to_owned();
    let mut doc = AntigravityDoc::new();
    doc.apply(&json!({"step_index":0,"type":"PLANNER_RESPONSE","content":"### 2.\n<truncated 379 bytes>","truncated_fields":["content"]}));
    let complete = json!({"step_index":0,"type":"PLANNER_RESPONSE","content":text,"thinking":thinking,
        "tool_calls":[{"name":"run_command","args":{"CommandLine":serde_json::to_string(&command).unwrap()}}]});
    doc.apply(&complete);
    let items = serde_json::to_value(doc.items(&mut new_meta())).unwrap();
    let items = items.as_array().unwrap();
    assert_eq!(items.iter().filter(|i| i["block"]["text"] == text).count(), 1);
    assert!(items.iter().any(|i| i["block"]["type"] == "thinking" && i["block"]["text"] == thinking));
    assert!(items.iter().any(|i| i["block"]["input"]["command"] == command));
    assert!(!serde_json::to_string(items).unwrap().contains("<truncated 379 bytes>"));
    doc.apply(&complete);
    assert_eq!(serde_json::to_value(doc.items(&mut new_meta())).unwrap().as_array().unwrap(), items);
}

#[test]
fn initial_selection_uses_configuration_and_explicit_overrides_only() {
    let select = |argv: &[&str], settings: Value| initial_agy_selection(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>(), &settings);
    assert_match(&select(&["agy", "--mode", "auto"], json!({"model": "Gemini 4 Neon (High)"})), json!({"model": "Gemini 4 Neon", "effort": "high"}));
    assert_match(&select(&["agy", "--model", "Gemini 4 Neon (Low)", "--effort=xhigh"], json!({"model": "other"})), json!({"model": "Gemini 4 Neon", "effort": "xhigh"}));
    assert_match(&select(&["agy", "--model=gemini-4-neon-high"], json!({})), json!({"effort": "high"}));
    for flag in ["--resume=example", "--continue", "-r", "--settings"] {
        assert_eq!(select(&["agy", flag], json!({"model": "Gemini 4 Neon (High)"})), None);
    }
    assert_eq!(select(&["agy"], json!({})), None);
}

/// describe('AntigravityDoc')
mod antigravity_doc {
    use super::*;

    #[test]
    fn current_tools_keep_structured_calls_and_command_stdout() {
        let mut doc = AntigravityDoc::new();
        doc.apply(&json!({"step_index": 0, "type": "PLANNER_RESPONSE", "tool_calls": [
            {"name": "read_file", "args": {"Path": "\"/tmp/waterfront.txt\""}},
            {"name": "run_command", "args": {"CommandLine": "\"printf waterfront\""}},
            {"name": "manage_task", "args": {"Action": "\"status\"", "TaskId": "\"walk/task-1\""}}
        ]}));
        for (idx, content) in [(1, "Take a waterfront walk"), (2, "Created At: x\nCompleted At: y\nCreated At: x\nCompleted At: y\nCommand exited with code 0.\n\nCommand output:\nwaterfront\r\n"), (3, "Task completed")] {
            doc.apply(&json!({"step_index": idx, "type": "GENERIC", "content": content}));
        }
        let items = doc.items(&mut new_meta());
        assert_eq!(kinds(&items), ["assistant", "assistant", "assistant", "tool_result", "tool_result", "tool_result"]);
        assert_match(&items[0], json!({"block": {"type": "tool_use", "name": "Read", "input": {"file_path": "/tmp/waterfront.txt"}}}));
        assert_match(&items[2], json!({"block": {"type": "tool_use", "name": "TaskOutput", "input": {"task_id": "walk/task-1"}}}));
        assert_match(&items[3], json!({"toolUseId": "s0:0", "text": "Take a waterfront walk"}));
        assert_match(&items[4], json!({"toolUseId": "s0:1", "meta": {"stdout": "waterfront"}}));
        assert_match(&items[5], json!({"toolUseId": "s0:2", "text": "Task completed"}));
        // Replaying a rewritten step cannot duplicate tools or results.
        assert_eq!(items, doc.items(&mut new_meta()));
    }

    /// Rows shaped like agy 1.3.3's transcript.jsonl (argument values are JSON-encoded strings)
    fn rows() -> Vec<Value> {
        vec![
            json!({
                "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE", "created_at": "2026-10-10T08:29:09Z",
                "content": "<USER_REQUEST>\nRun `date +%Y` and tell me the output.\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-10-10T13:59:09+05:30.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to Gemini 3.8 Flash (High). No need to comment on this change.\n</USER_SETTINGS_CHANGE>",
            }),
            json!({
                "step_index": 1, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-10-10T08:29:09Z", "input_tokens": 11905, "cache_read_tokens": 0, "output_tokens": 231,
                "thinking": "Run it.",
                "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "\"date +%Y\"", "Cwd": "\"/w\"", "WaitMsBeforeAsync": "5000", "toolAction": "\"Running date\"", "toolSummary": "\"Run date command\"" } }],
            }),
            json!({ "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "DONE", "created_at": "2026-10-10T08:29:14Z", "content": "Created At: 2026-10-10T13:59:14+05:30\nCompleted At: 2026-10-10T13:59:27+05:30\n\nThe command exited with code 0.\nOutput:\n2026\r\n\n" }),
            json!({ "step_index": 3, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-10-10T08:29:27Z", "input_tokens": 12226, "content": "It is 2026." }),
            json!({ "step_index": 4, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE", "created_at": "2026-10-10T08:30:00Z", "content": "<USER_REQUEST>\nRun false\n</USER_REQUEST>" }),
            json!({ "step_index": 5, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE", "created_at": "2026-10-10T08:30:01Z", "input_tokens": 12400, "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "\"false\"" } }] }),
            json!({ "step_index": 6, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "status": "DONE", "created_at": "2026-10-10T08:30:02Z", "content": "<SYSTEM_MESSAGE>server restart</SYSTEM_MESSAGE>" }),
            json!({ "step_index": 7, "source": "MODEL", "type": "GENERIC", "status": "DONE", "created_at": "2026-10-10T08:30:03Z", "content": "Created At: x\nCompleted At: y\n\nThe command exited with code 1.\nOutput:\n" }),
        ]
    }

    /// turns a transcript into chat items
    #[test]
    fn turns_a_transcript_into_chat_items() {
        let mut doc = AntigravityDoc::new();
        for r in rows() {
            doc.apply(&r);
        }
        let mut meta = new_meta();
        let items = doc.items(&mut meta);
        assert_eq!(kinds(&items), ["user", "assistant", "assistant", "tool_result", "assistant", "turn_end", "user", "assistant", "tool_result"]);
        assert_match(&items[0], json!({ "kind": "user", "text": "Run `date +%Y` and tell me the output." }));
        assert_match(&items[1], json!({ "block": { "type": "thinking", "text": "Run it." } }));
        assert_match(
            &items[2],
            json!({ "block": { "type": "tool_use", "id": "s1:0", "name": "Bash", "input": { "command": "date +%Y", "description": "Run date command", "cwd": "/w" } } }),
        );
        assert_match(&items[3], json!({ "toolUseId": "s1:0", "isError": false, "text": "The command exited with code 0.\nOutput:\n2026", "meta": { "stdout": "2026" } }));
        // the system notice in between doesn't take the result's place
        assert_match(&items[8], json!({ "toolUseId": "s5:0", "isError": true }));
        let seqs: Vec<u64> = serde_json::to_value(&items).unwrap().as_array().unwrap().iter().map(|i| i["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, [0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(meta.model.as_deref(), Some("Gemini 3.8 Flash (High)"));
        assert_eq!(meta.stats.context_tokens, Some(Num(12400.0)));
        assert_eq!(meta.stats.turns, 1);
        assert_eq!(meta.stats.started_at.as_deref(), Some("2026-10-10T08:29:09.000Z"));
    }

    /// a step written again replaces the earlier copy
    #[test]
    fn a_step_written_again_replaces_the_earlier_copy() {
        let mut doc = AntigravityDoc::new();
        doc.apply(&json!({ "step_index": 0, "type": "PLANNER_RESPONSE", "content": "Draft" }));
        doc.apply(&json!({ "step_index": 0, "type": "PLANNER_RESPONSE", "content": "Final" }));
        assert_match(&doc.items(&mut new_meta()), json!([{ "block": { "type": "text", "text": "Final" } }]));
    }

    /// /goal opens a goal and the GOAL_COMPLETE marker closes it
    #[test]
    fn goal_opens_a_goal_and_the_goal_complete_marker_closes_it() {
        let mut doc = AntigravityDoc::new();
        doc.apply(&json!({ "step_index": 0, "type": "USER_INPUT", "created_at": "t0", "content": "<USER_REQUEST>\n/goal Reply with ready\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>" }));
        let mut meta = new_meta();
        assert_eq!(kinds(&doc.items(&mut meta)), ["goal"]);
        assert_match(&meta.goal, json!({ "condition": "Reply with ready", "met": false }));
        doc.apply(&json!({ "step_index": 1, "type": "PLANNER_RESPONSE", "created_at": "t1", "input_tokens": 10, "content": "ready\n<!-- GOAL_COMPLETE -->" }));
        let items = doc.items(&mut meta);
        assert_eq!(kinds(&items), ["goal", "assistant", "goal"]);
        assert_eq!(serde_json::to_value(&items[1]).unwrap()["block"]["text"], "ready");
        assert_eq!(meta.goal.map(|g| g.met), Some(true));
    }

    /// a backgrounded command becomes a task, finished by the system message
    #[test]
    fn a_backgrounded_command_becomes_a_task_finished_by_the_system_message() {
        let mut doc = AntigravityDoc::new();
        doc.apply(&json!({ "step_index": 0, "type": "PLANNER_RESPONSE", "created_at": "t0", "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "\"sleep 20; echo hi\"", "toolSummary": "\"Sleep and echo\"" } }] }));
        doc.apply(&json!({ "step_index": 1, "type": "GENERIC", "status": "RUNNING", "created_at": "t1", "content": "Created At: x\nTool is running as a background task with task id: conv/task-2\nTask Description: sleep 20; echo hi\nTask logs are available at: file:///h/.gemini/antigravity-cli/brain/conv/.system_generated/tasks/task-2.log\nYOU MUST…" }));
        let mut meta = new_meta();
        doc.items(&mut meta);
        assert_match(
            &meta.tasks.get("conv/task-2"),
            json!({ "status": "running", "description": "Sleep and echo", "command": "sleep 20; echo hi", "outputFile": "/h/.gemini/antigravity-cli/brain/conv/.system_generated/tasks/task-2.log" }),
        );
        doc.apply(&json!({ "step_index": 2, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "created_at": "t2", "content": "<SYSTEM_MESSAGE>\n[Message] content=Task id \"conv/task-2\" finished with result:\n\nThe command exited with code 0.\nOutput:\nhi\r\n\n\nLog: file:///x.log\n</SYSTEM_MESSAGE>" }));
        let items = doc.items(&mut meta);
        assert_match(&meta.tasks.get("conv/task-2"), json!({ "status": "completed", "summary": "The command exited with code 0.\nOutput:\nhi" }));
        assert_match(items.last().unwrap(), json!({ "kind": "notice", "subtype": "task" }));
    }

    #[test]
    fn canceled_background_tasks_stop_only_after_native_confirmation_and_survive_replay() {
        for spelling in ["canceled", "cancelled"] {
            let mut doc = AntigravityDoc::new();
            for n in 0..5 {
                doc.apply(&json!({ "step_index": n * 2, "type": "PLANNER_RESPONSE", "created_at": "t0", "tool_calls": [{ "name": "run_command", "args": { "CommandLine": "\"sleep 60\"" } }] }));
                doc.apply(&json!({ "step_index": n * 2 + 1, "type": "GENERIC", "created_at": "t1", "content": format!("Tool is running as a background task with task id: conversation/task-{n}\n") }));
            }
            // Asking the CLI to kill a task is not proof that it stopped.
            doc.apply(&json!({ "step_index": 10, "type": "PLANNER_RESPONSE", "tool_calls": [{ "name": "manage_task", "args": { "Action": "\"kill\"", "TaskId": "\"conversation/task-0\"" } }] }));
            let mut meta = new_meta();
            doc.items(&mut meta);
            assert_eq!(meta.tasks.values().filter(|t| t.status == TaskStatus::Running).count(), 5);
            for n in 0..5 {
                doc.apply(&json!({ "step_index": 11 + n, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "created_at": "t2", "content": format!("<SYSTEM_MESSAGE>\n[Message] content=Task id \"conversation/task-{n}\" was {spelling} with result:\nTool execution was canceled\nLog: file:///task-{n}.log\n</SYSTEM_MESSAGE>") }));
            }
            // Incremental updates and a fresh reader must agree; completed tasks cannot reappear.
            for mut state in [meta, new_meta()] {
                let items = doc.items(&mut state);
                assert_eq!(state.tasks.len(), 5);
                assert!(state.tasks.values().all(|t| t.status == TaskStatus::Stopped));
                assert!(state.tasks.values().all(|t| t.ended_at.as_deref() == Some("t2")));
                assert!(state.tasks.values().all(|t| t.summary.as_deref() == Some("Tool execution was canceled")));
                assert_eq!(items.iter().filter(|item| serde_json::to_value(item).unwrap()["subtype"] == "task").count(), 5);
                doc.items(&mut state);
                assert!(state.tasks.values().all(|t| t.status == TaskStatus::Stopped));
            }
        }
    }

    #[test]
    fn background_completion_preserves_failure_and_does_not_finish_other_tasks() {
        let mut doc = AntigravityDoc::new();
        for n in 0..3 {
            doc.apply(&json!({ "step_index": n * 2, "type": "PLANNER_RESPONSE", "tool_calls": [{ "name": "run_command", "args": {} }] }));
            doc.apply(&json!({ "step_index": n * 2 + 1, "type": "GENERIC", "content": format!("Tool is running as a background task with task id: conversation/task-{n}\n") }));
        }
        for (n, code) in [(0, 0), (1, 1)] {
            doc.apply(&json!({ "step_index": 6 + n, "source": "SYSTEM", "type": "SYSTEM_MESSAGE", "created_at": "t2", "content": format!("<SYSTEM_MESSAGE>Task id \"conversation/task-{n}\" finished with result:\nCommand exited with code {code}.\n</SYSTEM_MESSAGE>") }));
        }
        let mut meta = new_meta();
        doc.items(&mut meta);
        assert_eq!(meta.tasks["conversation/task-0"].status, TaskStatus::Completed);
        assert_eq!(meta.tasks["conversation/task-1"].status, TaskStatus::Failed);
        assert_eq!(meta.tasks["conversation/task-2"].status, TaskStatus::Running);
    }

    #[test]
    fn schedule_messages_finish_one_shot_timers_and_cancel_only_matching_conditions() {
        let mut doc = AntigravityDoc::new();
        for (n, condition) in [(0, "none"), (1, "trip/shell"), (2, "trip/other"), (3, "any")] {
            doc.apply(&json!({"step_index":n*2,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"schedule","args":{"DurationSeconds":60,"TimerCondition":condition,"Prompt":"Check the San Diego route"}}]}));
            doc.apply(&json!({"step_index":n*2+1,"type":"GENERIC","content":format!("Tool is running as a background task with task id: trip/timer-{n}\n")}));
        }
        doc.apply(&json!({"step_index":8,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"t2","content":"<SYSTEM_MESSAGE>\n[Message] timestamp=now sender=trip/timer-0 priority=HIGH content=Check the San Diego route\n</SYSTEM_MESSAGE>"}));
        let mut meta = new_meta();
        doc.items(&mut meta);
        assert_eq!(meta.tasks["trip/timer-0"].status, TaskStatus::Completed);
        assert_eq!(meta.tasks["trip/timer-1"].status, TaskStatus::Running);
        assert_eq!(meta.tasks["trip/timer-3"].status, TaskStatus::Stopped);
        doc.apply(&json!({"step_index":9,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"t3","content":"<SYSTEM_MESSAGE>\n[Message] timestamp=now sender=trip/shell priority=HIGH content=The route check is ready\n</SYSTEM_MESSAGE>"}));
        for _ in 0..2 {
            doc.items(&mut meta);
            assert_eq!(meta.tasks["trip/timer-0"].status, TaskStatus::Completed);
            assert_eq!(meta.tasks["trip/timer-1"].status, TaskStatus::Stopped);
            assert_eq!(meta.tasks["trip/timer-2"].status, TaskStatus::Running);
        }
    }

    #[test]
    fn native_task_completion_repairs_history_but_retains_exit_failures_and_notices() {
        let mut doc = AntigravityDoc::new();
        doc.apply(&json!({"step_index":0,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{}}]}));
        doc.apply(&json!({"step_index":1,"type":"GENERIC","inyon_task_completed_at":"t2","content":"Tool is running as a background task with task id: trip/shell\n"}));
        let mut meta = new_meta();
        doc.items(&mut meta);
        assert_eq!(meta.tasks["trip/shell"].status, TaskStatus::Completed);
        doc.apply(&json!({"step_index":2,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"<SYSTEM_MESSAGE>Task id \"trip/shell\" finished with result:\nCommand exited with code 1.\n</SYSTEM_MESSAGE>"}));
        let items = doc.items(&mut meta);
        assert_eq!(meta.tasks["trip/shell"].status, TaskStatus::Failed);
        assert_match(items.last().unwrap(), json!({"kind":"notice","subtype":"task"}));
    }

    /// tool names map to the rows Inyon knows
    #[test]
    fn tool_names_map_to_the_rows_inyon_knows() {
        assert_eq!(map_agy_tool("view_file", &args(json!({ "AbsolutePath": "\"/a.ts\"" }))), ToolCall { name: "Read".into(), input: json!({ "file_path": "/a.ts" }) });
        assert_eq!(
            map_agy_tool("write_to_file", &args(json!({ "TargetFile": "\"/b\"", "CodeContent": "\"hi\\n\"", "Overwrite": "true" }))).input,
            json!({ "file_path": "/b", "content": "hi\n" })
        );
        assert_match(
            &map_agy_tool("replace_file_content", &args(json!({ "TargetFile": "\"/c\"", "TargetContent": "\"a\"", "ReplacementContent": "\"b\"" }))).input,
            json!({ "old_string": "a", "new_string": "b" }),
        );
        assert_eq!(map_agy_tool("replace_file_content", &Map::new()).name, "Edit");
        assert_eq!(map_agy_tool("mystery_tool", &args(json!({ "Foo": "1", "toolAction": "\"x\"" }))), ToolCall { name: "mystery_tool".into(), input: json!({ "Foo": 1 }) });
        assert_eq!(user_text("plain text"), "plain text");
    }
}

/// describe('agyStatus')
mod agy_status_tests {
    use super::*;

    #[test]
    fn effort_survives_payloads_that_only_name_the_selected_variant() {
        let data = json!({"model": {"id": "Gemini 4 Neon (XHigh)", "display_name": "Gemini 4 Neon (XHigh)"}});
        let st = agy_status(&panes(1000.0, data), None, "%7", 990.0, None).unwrap();
        assert_match(&st, json!({"model": "Gemini 4 Neon", "effort": "xhigh"}));
    }

    fn panes(ts: f64, data: Value) -> IndexMap<String, AgyStatusPane> {
        IndexMap::from([("%7".to_owned(), AgyStatusPane { ts, data })])
    }

    /// current CLI cycle_mode beats legacy execution_mode, including returning to default
    #[test]
    fn current_cli_cycle_mode_beats_legacy_execution_mode_including_returning_to_default() {
        let mut pr = panes(1000.0, json!({ "cycle_mode": "default", "execution_mode": "PLAN" }));
        assert_eq!(agy_status(&pr, Some(true), "%7", 990.0, None).unwrap().mode.as_deref(), Some("default"));
        pr.get_mut("%7").unwrap().data["cycle_mode"] = json!("accept-edits");
        assert_eq!(agy_status(&pr, Some(true), "%7", 990.0, None).unwrap().mode.as_deref(), Some("accept-edits"));
        assert_eq!(agy_status(&pr, Some(false), "%7", 990.0, None), None);
    }

    fn payload() -> Value {
        json!({
            "conversation_id": "c1", "conversation_title": "Fix the parser", "version": "1.3.3", "agent_state": "idle", "plan_tier": "Google AI Pro",
            "model": { "id": "gemini-3.8-flash-high", "display_name": "Gemini 3.8 Flash (High)", "effort": "high" },
            "context_window": { "total_input_tokens": 15077, "total_output_tokens": 55, "context_window_size": 1048576, "used_percentage": 1.4 },
            "quota": {
                "gemini-5h": { "remaining_fraction": 0.75, "reset_time": "2026-10-10T12:00:00Z" },
                "gemini-weekly": { "remaining_fraction": 0.9, "reset_time": "2026-10-14T00:00:00Z" },
                "3p-5h": { "remaining_fraction": 0.1 },
            },
            "pending_input_count": 1, "tool_confirmation_pending": false, "execution_mode": "ACCEPT_EDITS",
        })
    }

    /// maps the status line payload
    #[test]
    fn maps_the_status_line_payload() {
        let st = agy_status(&panes(1000.0, payload()), None, "%7", 990.0, Some("c1")).unwrap();
        assert_match(
            &st,
            json!({ "model": "Gemini 3.8 Flash", "modelId": "gemini-3.8-flash-high", "effort": "high", "contextPct": 1.4, "contextUsed": 15077, "contextSize": 1048576, "plan": "Google AI Pro", "title": "Fix the parser", "queued": 1, "mode": "accept-edits" }),
        );
        let five = st.status.five_hour.unwrap();
        assert!((five.pct.0 - 25.0).abs() < 0.005);
        assert_eq!(five.resets_at, Some(Num(date::parse("2026-10-10T12:00:00Z") / 1000.0)));
        assert!((st.status.seven_day.unwrap().pct.0 - 10.0).abs() < 0.005);
    }

    #[test]
    fn empty_context_is_zero_and_missing_percentage_is_calculated() {
        let mut data = payload();
        data["context_window"] = json!({"total_input_tokens": 0, "context_window_size": 100000});
        let st = agy_status(&panes(1000.0, data.clone()), None, "%7", 990.0, Some("c1")).unwrap();
        assert_eq!(st.status.context_used, Some(Num(0.0)));
        assert_eq!(st.status.context_pct, Some(Num(0.0)));
        data["context_window"]["total_input_tokens"] = json!(25000);
        let st = agy_status(&panes(1000.0, data.clone()), None, "%7", 990.0, Some("c1")).unwrap();
        assert_eq!(st.status.context_pct, Some(Num(25.0)));
        data["context_window"]["context_window_size"] = json!(0);
        data["context_window"]["total_input_tokens"] = json!(-1);
        let st = agy_status(&panes(1000.0, data), None, "%7", 990.0, Some("c1")).unwrap();
        assert_eq!(st.status.context_used, None);
        assert_eq!(st.status.context_size, None);
        assert_eq!(st.status.context_pct, None);
    }

    #[test]
    fn quota_follows_model_family_even_without_a_display_name() {
        let mut data = payload();
        data["model"] = json!({"id": "claude-sonnet-4-6"});
        let st = agy_status(&panes(1000.0, data.clone()), None, "%7", 990.0, Some("c1")).unwrap();
        assert_eq!(st.status.five_hour.unwrap().pct, Num(90.0));
        assert_eq!(st.status.seven_day, None);
        data["model"] = json!({});
        let st = agy_status(&panes(1000.0, data), None, "%7", 990.0, Some("c1")).unwrap();
        assert_eq!(st.status.five_hour, None);
        assert_eq!(st.status.seven_day, None);
    }

    #[test]
    fn orchestrator_catalog_labels_keep_their_gemini_quota() {
        // Native 1.5.23 uses a display label even in `id`; all three catalog
        // entries are Gemini. Distinct 3p numbers catch attribution to the wrong pool.
        for model in [
            json!({"id":"Orchestrator (Neon)", "display_name":"Orchestrator (Neon)"}),
            json!({"id":"Orchestrator (Carbon)"}),
            json!({"display_name":"Orchestrator (Argon)"}),
            json!({"id":"gemini-pro-orchestrator-neon", "display_name":"Orchestrator (Neon)"}),
        ] {
            let mut data = payload(); data["model"] = model;
            let st = agy_status(&panes(1000.0, data), Some(true), "%7", 990.0, Some("c1")).unwrap();
            assert!((st.status.five_hour.unwrap().pct.0 - 25.0).abs() < 0.005);
            assert!((st.status.seven_day.unwrap().pct.0 - 10.0).abs() < 0.005);
            assert_eq!(st.status.context_used, Some(Num(15077.0)));
        }
        for model in ["", "Orchestrator", "Orchestrator (Unknown)", "unrelated Neon model"] {
            let mut data = payload(); data["model"] = json!({"id":model,"display_name":model});
            let st = agy_status(&panes(1000.0, data), Some(true), "%7", 990.0, Some("c1")).unwrap();
            assert_eq!(st.status.five_hour, None);
            assert_eq!(st.status.seven_day, None);
        }
        let mut data = payload(); data["model"] = json!({"id":"Orchestrator (Neon)"});
        assert!(agy_status(&panes(1000.0, data.clone()), Some(true), "%7", 990.0, Some("other")).is_none());
        assert!(agy_status(&panes(900.0, data), Some(true), "%7", 990.0, Some("c1")).is_none());
    }

    /// ignores a payload from before the process started, or for another conversation
    #[test]
    fn ignores_a_payload_from_before_the_process_started_or_for_another_conversation() {
        assert_eq!(agy_status(&panes(900.0, payload()), None, "%7", 990.0, Some("c1")), None);
        assert_eq!(agy_status(&panes(1000.0, payload()), None, "%7", 990.0, Some("other")), None);
    }
}

#[test]
fn tags_without_a_request_are_dropped_and_an_unclosed_one_stays() {
    assert_eq!(user_text("<A>x</A>hi <B>y</B>"), "hi");
    assert_eq!(user_text("<OPEN>left <C>z</C>there"), "<OPEN>left there");
    assert_eq!(agy_model_name(Some("Claude Sonnet 4.6 (Thinking)")).as_deref(), Some("Claude Sonnet 4.6 (Thinking)"));
}

/// review: steps keyed by the number itself, as the TS's Map is: 3.5 stays apart from 3, -0 is 0
#[test]
fn fractional_and_huge_step_indexes_keep_their_own_place() {
    let mut doc = AntigravityDoc::new();
    for (i, text) in [(json!(1e300), "huge"), (json!(3.5), "half"), (json!(3), "three"), (json!(-0.0), "minus zero"), (json!(0), "zero")] {
        doc.apply(&json!({ "step_index": i, "type": "PLANNER_RESPONSE", "content": text }));
    }
    let items = doc.items(&mut new_meta());
    assert_match(
        &items,
        json!([
            { "msgId": "s0", "block": { "text": "zero" } },
            { "msgId": "s3", "block": { "text": "three" } },
            { "msgId": "s3.5", "block": { "text": "half" } },
            { "msgId": "s1e+300", "block": { "text": "huge" } },
        ]),
    );
}

/// review: an empty conversation id checks nothing, as in the TS
#[test]
fn an_empty_conversation_id_checks_nothing() {
    let pane = IndexMap::from([("%7".to_owned(), AgyStatusPane { ts: 1000.0, data: json!({ "conversation_id": "c1" }) })]);
    assert!(agy_status(&pane, None, "%7", 990.0, Some("")).is_some());
    assert!(agy_status(&pane, None, "%7", 990.0, Some("c2")).is_none());
}

#[test]
fn finished_agy_replies_close_once_and_use_native_completion_time() {
    let mut doc = AntigravityDoc::new();
    doc.apply(&json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-01T12:00:00Z","content":"Suggest a San Diego walk."}));
    doc.apply(&json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T12:00:01Z","content":"Checking the route.",
        "tool_calls":[{"name":"search_web","args":{"query":"San Diego waterfront"}}]}));
    let mut reply = json!({"step_index":3,"type":"PLANNER_RESPONSE","status":"RUNNING","created_at":"2026-12-01T12:00:10Z","content":"Walk along the bay."});
    doc.apply(&reply);
    assert!(!kinds(&doc.items(&mut new_meta())).contains(&"turn_end".into()));
    reply["status"] = json!("DONE");
    reply["inyon_completed_at"] = json!("2026-12-01T12:00:25.500Z");
    doc.apply(&reply);
    doc.apply(&reply);
    let items = doc.items(&mut new_meta());
    let ends: Vec<_> = items.iter().filter(|i| matches!(i, ChatItem::TurnEnd { .. })).collect();
    assert_eq!(ends.len(), 1);
    assert_match(ends[0], json!({"uuid":"s3:end","durationMs":25500}));
    // A background follow-up must not count the idle gap as work.
    doc.apply(&json!({"step_index":4,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T13:00:00Z",
        "inyon_completed_at":"2026-12-01T13:00:03Z","content":"The route check finished."}));
    assert_match(doc.items(&mut new_meta()).last().unwrap(), json!({"kind":"turn_end","durationMs":3000}));
    // Old logs still get the footer, but never a fabricated duration.
    doc.apply(&json!({"step_index":5,"type":"USER_INPUT","created_at":"2026-12-01T14:00:00Z","content":"Thank you."}));
    doc.apply(&json!({"step_index":6,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:01Z","content":"Enjoy your walk."}));
    assert_match(doc.items(&mut new_meta()).last().unwrap(), json!({"kind":"turn_end","durationMs":0}));
}

#[test]
fn appended_rewind_replaces_the_branch_and_ignores_late_abandoned_results() {
    let mut doc = AntigravityDoc::new();
    let row = |idx, minute, text| json!({"step_index":idx,"type":"USER_INPUT","created_at":format!("2026-12-23T12:{minute:02}:00Z"),"content":text});
    doc.apply(&row(0, 0, "San Diego trip"));
    doc.apply(&row(1, 1, "Old Coronado plan"));
    doc.apply(&row(2, 2, "Abandoned La Jolla plan"));
    // Same-step streaming/status updates do not remove later steps.
    doc.apply(&row(1, 1, "Updated Coronado plan"));
    assert_eq!(doc.items(&mut new_meta()).len(), 3);
    doc.apply(&row(1, 5, "New Balboa Park plan"));
    let text = serde_json::to_string(&doc.items(&mut new_meta())).unwrap();
    assert!(text.contains("New Balboa Park plan"));
    assert!(!text.contains("Abandoned"));
    doc.apply(&row(2, 2, "Abandoned late result"));
    assert_eq!(doc.items(&mut new_meta()).len(), 2);
    doc.apply(&row(2, 6, "New waterfront plan"));
    assert_eq!(doc.items(&mut new_meta()).len(), 3);
    doc.apply(&row(0, 10, "Start another San Diego plan"));
    assert_eq!(doc.items(&mut new_meta()).len(), 1);
}

#[test]
fn cold_projected_rewind_marker_preserves_the_branch_fence() {
    let mut doc = AntigravityDoc::new();
    doc.apply(&json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-23T12:00:00Z","content":"San Diego trip"}));
    doc.apply(&json!({"step_index":1,"type":"USER_INPUT","created_at":"2026-12-23T12:05:00Z","content":"New beach plan","inyon_rewind":true}));
    doc.apply(&json!({"step_index":2,"type":"USER_INPUT","created_at":"2026-12-23T12:02:00Z","content":"Abandoned old plan"}));
    assert_eq!(doc.items(&mut new_meta()).len(), 2);
}

#[test]
fn repeated_rewind_markers_do_not_remove_the_new_branch() {
    let mut doc = AntigravityDoc::new();
    let marker = json!({"step_index":1,"type":"USER_INPUT","created_at":"2026-12-23T12:05:00Z","content":"San Diego beach plan","inyon_rewind":true});
    doc.apply(&marker);
    doc.apply(&json!({"step_index":2,"type":"USER_INPUT","created_at":"2026-12-23T12:06:00Z","content":"Coronado"}));
    doc.apply(&marker);
    assert_eq!(doc.items(&mut new_meta()).len(), 2);
}

#[test]
fn native_rewind_without_new_log_hides_abandoned_tail_and_restores_only_matching_steps() {
    let mut doc = AntigravityDoc::new();
    let stamp = (crate::js::date::parse("2026-12-23T12:00:00Z") / 1000.0) as i64;
    for i in 0..4 {
        doc.apply(&json!({"step_index":i,"type":"USER_INPUT","created_at":"2026-12-23T12:00:00Z","content":format!("San Diego stop {i}")}));
    }
    doc.apply(&json!({"inyon_agy":"native","replace":true,"max":3,"steps":[[0,stamp],[1,stamp],[2,stamp],[3,stamp]]}));
    assert_eq!(doc.items(&mut new_meta()).len(),4);
    doc.apply(&json!({"inyon_agy":"native","replace":false,"max":1,"steps":[]}));
    assert_eq!(doc.items(&mut new_meta()).len(),2);
    // Native DB grows before its log: old text at the reused index must stay hidden.
    doc.apply(&json!({"inyon_agy":"native","replace":false,"max":2,"steps":[[2,stamp+60]]}));
    assert_eq!(doc.items(&mut new_meta()).len(),2);
    doc.apply(&json!({"step_index":2,"type":"USER_INPUT","created_at":"2026-12-23T12:01:00Z","content":"New Coronado plan"}));
    assert_eq!(doc.items(&mut new_meta()).len(),3);
    doc.apply(&json!({"inyon_agy":"native","replace":false,"max":-1,"steps":[]}));
    assert!(doc.items(&mut new_meta()).is_empty());
}

#[test]
fn native_commit_lag_retains_uncommitted_log_records_without_displaying_them() {
    let mut doc = AntigravityDoc::new();
    let stamp = (crate::js::date::parse("2026-12-23T12:00:00Z") / 1000.0) as i64;
    doc.apply(&json!({"step_index":0,"type":"USER_INPUT","created_at":"2026-12-23T12:00:00Z","content":"San Diego trip"}));
    doc.apply(&json!({"inyon_agy":"native","replace":true,"max":-1,"steps":[]}));
    assert!(doc.items(&mut new_meta()).is_empty());
    doc.apply(&json!({"inyon_agy":"native","replace":false,"max":0,"steps":[[0,stamp]]}));
    assert_eq!(doc.items(&mut new_meta()).len(),1);
    doc.apply(&json!({"inyon_agy":"native","replace":true,"max":-2,"steps":[]}));
    assert_eq!(doc.items(&mut new_meta()).len(),1,"invalid native frames cannot clear history");
}
