//! claude/draft-sent.test.ts and claude/watcher-limits.test.ts. The TS spies on the registry; here
//! the machine is put in this thread's registry instead.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::json;

use super::*;
use crate::claude::transcript::Base;
use crate::test_support::fake::{ok, Fake};
use crate::test_support::rt::{run, wait};
use crate::test_support::{assert_match, machine};

/// A subscriber that keeps what it's sent.
#[derive(Default)]
struct Phone {
    got: RefCell<Vec<ServerMsg>>,
}

impl Subscriber for Phone {
    fn send(&self, msg: &ServerMsg) {
        self.got.borrow_mut().push(msg.clone());
    }
}

impl Phone {
    fn drafts(&self) -> Vec<(String, DraftSource)> {
        self.got
            .borrow()
            .iter()
            .filter_map(|m| match m {
                ServerMsg::ChatDraft { text, source, .. } => Some((text.clone(), *source)),
                _ => None,
            })
            .collect()
    }
}

fn agy_test_reader(id: &str) -> (Rc<ChatWatcher>, Rc<Fake>, Rc<Phone>) {
    let fake = Fake::install(|_, _, _| ok(""));
    machine(id, "ssh", json!([{ "id":"%9", "agent": {
        "kind":"antigravity", "pid":7, "state":"idle", "sessionId":"trip",
        "transcriptPath":"/home/test/.gemini/antigravity-cli/brain/trip/.system_generated/logs/transcript_full.jsonl"
    }}])).borrow_mut().hold_polls();
    let w = watchers().get(id, "%9");
    let phone = Rc::new(Phone::default());
    w.subscribe(phone.clone());
    (w, fake, phone)
}

fn agy_test_stream(fake: &Fake) -> crate::test_support::fake::OpenStream {
    fake.streams.borrow().iter().rev().find(|s| s.cmd.contains("--framed")).unwrap().clone()
}

fn agy_test_line(stream: &crate::test_support::fake::OpenStream, index: usize, content: &str) {
    stream.line(&json!({"step_index": index, "type":"USER_INPUT", "content":content, "created_at":"2026-12-21T12:00:00Z"}).to_string());
}

fn agy_test_ready(stream: &crate::test_support::fake::OpenStream, offset: u64) {
    stream.line(&json!({"inyon_agy":"ready", "cursor":{"offset":offset,"sha256":"test-checkpoint","dev":1,"ino":2}}).to_string());
}

fn reset_texts(phone: &Phone) -> Vec<String> {
    phone.got.borrow().iter().filter_map(|m| match m {
        ServerMsg::ChatReset { items, .. } => Some(serde_json::to_string(items).unwrap()), _ => None,
    }).collect()
}

#[test]
fn agy_initial_history_is_atomic_and_cached_preview_never_replays_old_fragments() {
    run(|| async {
        let (w, fake, phone) = agy_test_reader("agy-atomic");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&stream, 0, "Older San Diego plan");
        wait(3000).await;
        assert!(reset_texts(&phone).is_empty(), "no partial history, even after the former empty timer");
        agy_test_line(&stream, 1, "Latest Coronado plan");
        agy_test_ready(&stream, 500);
        assert_eq!(reset_texts(&phone).len(), 1);
        assert!(reset_texts(&phone)[0].contains("Latest Coronado plan"));
        assert!(load_chat("agy-atomic:%9").is_some(), "first complete snapshot is saved immediately");
        watchers().stop("agy-atomic:%9");
        watchers().clear_parked();
        let fresh = watchers().get("agy-atomic", "%9");
        let reader = Rc::new(Phone::default());
        fresh.subscribe(reader.clone());
        wait(20).await;
        assert!(reset_texts(&reader).last().unwrap().contains("Latest Coronado plan"));
        let next = agy_test_stream(&fake);
        next.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&next, 0, "Older San Diego plan");
        wait(1200).await;
        assert!(reset_texts(&reader).iter().all(|s| s.contains("Latest Coronado plan")));
        agy_test_line(&next, 1, "Latest Coronado plan");
        agy_test_line(&next, 2, "Newest Balboa Park plan");
        agy_test_ready(&next, 700);
        assert!(reset_texts(&reader).last().unwrap().contains("Newest Balboa Park plan"));
        assert_eq!(fresh.items().len(), 3);
        assert!(w.st.borrow().stopped);
        watchers().stop("agy-atomic:%9");
    });
}

#[test]
fn agy_parked_reopen_and_lost_stream_resume_only_committed_records() {
    run(|| async {
        let (w, fake, _) = agy_test_reader("agy-resume");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&stream, 0, "San Diego waterfront");
        agy_test_ready(&stream, 500);
        watchers().stop("agy-resume:%9");
        let fresh = watchers().get("agy-resume", "%9");
        wait(20).await;
        let resumed = agy_test_stream(&fake);
        assert!(resumed.cmd.contains(r#""offset":500"#), "carry the verified checkpoint across closing");
        resumed.line(r#"{"inyon_agy":"begin"}"#);
        agy_test_ready(&resumed, 500);
        agy_test_line(&resumed, 1, "Uncommitted La Jolla plan");
        assert_eq!(fresh.items().len(), 1);
        resumed.exited.resolve(1);
        wait(1100).await;
        let retried = agy_test_stream(&fake);
        assert!(retried.cmd.contains(r#""offset":500"#));
        assert_eq!(fresh.st.borrow().agy.as_ref().unwrap().doc.borrow().items(&mut new_meta()).len(), 1);
        retried.line(r#"{"inyon_agy":"begin"}"#);
        agy_test_line(&retried, 1, "Final La Jolla plan");
        agy_test_ready(&retried, 800);
        assert_eq!(fresh.items().len(), 2);
        let wire = serde_json::to_string(&fresh.items()).unwrap();
        assert!(wire.contains("Final La Jolla plan"));
        assert!(!wire.contains("Uncommitted"));
        // An old stream cannot overwrite a newer generation or a stopped reader.
        agy_test_ready(&stream, 999);
        assert_eq!(fresh.st.borrow().agy.as_ref().unwrap().cursor["offset"], 800);
        assert!(w.st.borrow().stopped);
        watchers().stop("agy-resume:%9");
    });
}

#[test]
fn agy_rewrite_keeps_previous_view_until_complete_then_removes_obsolete_steps() {
    run(|| async {
        let (w, fake, phone) = agy_test_reader("agy-rewrite");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&stream, 0, "Old trip");
        agy_test_line(&stream, 1, "Obsolete step");
        agy_test_ready(&stream, 500);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&stream, 0, "New San Diego trip");
        wait(1000).await;
        assert_eq!(w.items().len(), 2);
        assert!(reset_texts(&phone).last().unwrap().contains("Obsolete step"));
        agy_test_ready(&stream, 200);
        assert_eq!(w.items().len(), 1);
        assert!(!reset_texts(&phone).last().unwrap().contains("Obsolete step"));
        stream.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_ready(&stream, 0);
        assert!(w.items().is_empty());
        assert!(load_chat("agy-rewrite:%9").is_none(), "an empty committed file must not resurrect its old disk preview");
        watchers().stop("agy-rewrite:%9");
    });
}

#[test]
fn agy_appended_rewind_removes_old_tail_atomically_and_survives_reopen() {
    run(|| async {
        let (w, fake, phone) = agy_test_reader("agy-rewind");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&stream, 0, "San Diego trip");
        agy_test_line(&stream, 1, "Old Coronado plan");
        agy_test_line(&stream, 2, "Abandoned La Jolla plan");
        agy_test_ready(&stream, 500);
        stream.line(&json!({"step_index":1,"type":"USER_INPUT","created_at":"2026-12-21T12:05:00Z","content":"New Balboa Park plan"}).to_string());
        assert_eq!(w.items().len(), 3, "keep previous complete snapshot until ready");
        agy_test_ready(&stream, 700);
        assert_eq!(w.items().len(), 2);
        let current = reset_texts(&phone).pop().unwrap();
        assert!(current.contains("New Balboa Park plan"));
        assert!(!current.contains("Abandoned"));
        watchers().stop("agy-rewind:%9");
        let fresh = watchers().get("agy-rewind", "%9");
        let reader = Rc::new(Phone::default());
        fresh.subscribe(reader.clone());
        wait(20).await;
        let next = agy_test_stream(&fake);
        next.line(r#"{"inyon_agy":"begin"}"#);
        agy_test_line(&next, 2, "Abandoned late result");
        agy_test_ready(&next, 900);
        assert_eq!(fresh.items().len(), 2);
        assert!(reset_texts(&reader).iter().all(|s| !s.contains("Abandoned")));
        watchers().stop("agy-rewind:%9");
    });
}

#[test]
fn agy_empty_rewind_does_not_redisplay_the_old_prefix_after_reload() {
    run(|| async {
        let (w, fake, _phone) = agy_test_reader("agy-first-rewind");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        agy_test_line(&stream, 0, "San Diego parks");
        agy_test_ready(&stream, 50);
        assert_eq!(w.items().len(), 1);
        w.remember_empty_agy(7, "trip", "2026-12-21T12:00:00Z");
        watchers().reload("agy-first-rewind", "%9").unwrap();
        wait(20).await;
        let fresh = watchers().get("agy-first-rewind", "%9");
        let next = agy_test_stream(&fake);
        next.line(r#"{"inyon_agy":"reset"}"#);
        agy_test_line(&next, 0, "San Diego parks");
        agy_test_ready(&next, 50);
        assert!(fresh.items().is_empty());
        next.line(r#"{"step_index":0,"type":"USER_INPUT","created_at":"2026-12-21T12:01:00Z","content":"San Diego beaches"}"#);
        agy_test_ready(&next, 100);
        assert_eq!(fresh.items().len(), 1);
        watchers().stop("agy-first-rewind:%9");
    });
}

#[test]
fn agy_database_only_rewind_updates_chat_and_reopened_cache_without_log_input() {
    run(|| async {
        let (w, fake, phone) = agy_test_reader("agy-native-rewind");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        for i in 0..3 { agy_test_line(&stream,i,&format!("San Diego stop {i}")); }
        let stamp = (crate::js::date::parse("2026-12-21T12:00:00Z") / 1000.0) as i64;
        stream.line(&json!({"inyon_agy":"native","replace":true,"max":2,"steps":[[0,stamp],[1,stamp],[2,stamp]]}).to_string());
        agy_test_ready(&stream,500);
        assert_eq!(w.items().len(),3);
        stream.line(&json!({"inyon_agy":"native","replace":false,"max":0,"steps":[]}).to_string());
        assert_eq!(w.items().len(),3,"only ready publishes the native change");
        agy_test_ready(&stream,500); // Same log cursor; no new agent output.
        assert_eq!(w.items().len(),1);
        assert!(!reset_texts(&phone).last().unwrap().contains("San Diego stop 2"));
        watchers().stop("agy-native-rewind:%9");
        watchers().clear_parked();
        let fresh = watchers().get("agy-native-rewind","%9");
        let reader = Rc::new(Phone::default());
        fresh.subscribe(reader.clone());
        wait(20).await;
        assert!(reset_texts(&reader).iter().all(|s| !s.contains("San Diego stop 2")));
        let next = agy_test_stream(&fake);
        next.line(r#"{"inyon_agy":"reset"}"#);
        for i in 0..3 { agy_test_line(&next,i,&format!("San Diego stop {i}")); }
        next.line(&json!({"inyon_agy":"native","replace":true,"max":0,"steps":[[0,stamp]]}).to_string());
        agy_test_ready(&next,500);
        assert_eq!(fresh.items().len(),1);
        assert!(reset_texts(&reader).iter().all(|s| !s.contains("San Diego stop 2")));
        watchers().stop("agy-native-rewind:%9");
    });
}

#[test]
fn agy_earlier_pages_extend_past_the_memory_window_without_another_remote_read() {
    run(|| async {
        let (w, fake, phone) = agy_test_reader("agy-pages");
        wait(20).await;
        let stream = agy_test_stream(&fake);
        stream.line(r#"{"inyon_agy":"reset"}"#);
        for i in 0..4100 { agy_test_line(&stream, i, &format!("San Diego stop {i}")); }
        agy_test_ready(&stream, 900000);
        assert_eq!(w.items().len(), KEEP);
        assert_eq!(w.items()[0].seq(), 100);
        let streams = fake.streams.borrow().len();
        let sub: Sub = phone.clone();
        w.more(&sub, 100).await;
        assert_eq!(w.items()[0].seq(), 0);
        assert_eq!(fake.streams.borrow().len(), streams);
        assert!(phone.got.borrow().iter().any(|m| matches!(m,
            ServerMsg::ChatMore { items, has_more:false, .. } if items.first().is_some_and(|i| i.seq()==0))));
        watchers().stop("agy-pages:%9");
    });
}

const KEY: &str = "draft-test:%9";

#[test]
fn agy_failed_stream_replaces_the_draft_for_existing_and_reconnected_chat_subscribers() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        machine("agy-retry", "local", json!([{"id":"%9","agent":{"kind":"antigravity","pid":7,"state":"working"}}])).borrow_mut().hold_polls();
        let w = watchers().get("agy-retry", "%9");
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        let mut doc = AntigravityDoc::new();
        let mut meta = crate::claude::transcript::new_meta();
        doc.apply(&json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"RUNNING","content":"Unfinished San Diego draft"}));
        w.publish_snapshot(doc.items(&mut meta));
        assert!(serde_json::to_string(&w.items()).unwrap().contains("Unfinished San Diego draft"));
        doc.apply(&json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"ERROR","error":"unexpected EOF","content":"Unfinished San Diego draft"}));
        doc.apply(&json!({"step_index":3,"type":"PLANNER_RESPONSE","status":"DONE","content":"Spend the morning in Balboa Park."}));
        w.publish_snapshot(doc.items(&mut meta));
        let last = phone.got.borrow().iter().rev().find_map(|m| match m {
            ServerMsg::ChatReset { items, .. } => Some(serde_json::to_string(items).unwrap()), _ => None,
        }).unwrap();
        assert!(!last.contains("Unfinished San Diego draft"));
        assert!(last.contains("Spend the morning in Balboa Park."));
        let reconnected = Rc::new(Phone::default());
        w.subscribe(reconnected.clone());
        let wire = serde_json::to_string(&*reconnected.got.borrow()).unwrap();
        assert!(!wire.contains("Unfinished San Diego draft"));
        assert!(wire.contains("Spend the morning in Balboa Park."));
        watchers().stop("agy-retry:%9");
    });
}

#[test]
fn codex_native_goal_overrides_history_and_rejects_old_reader_updates() {
    run(|| async {
        let fake = Fake::install(|_, _, _| ok("0 1"));
        let id = "11111111-1111-4111-8111-111111111111";
        let path = format!("/home/test/.codex/sessions/rollout-2026-01-01T00-00-00-{id}.jsonl");
        machine("native-goal", "local", json!([{ "id":"%9", "agent": {
            "kind":"codex", "pid":7, "state":"idle", "sessionId":id, "transcriptPath":path
        }}])).borrow_mut().hold_polls();
        let w = ChatWatcher::new("native-goal", "%9", None, false);
        wait(30).await;
        let command = crate::agents::codex_goal::watch_command(&path, id).unwrap();
        let stream = fake.streams.borrow().iter().find(|s| s.cmd == command).unwrap().clone();
        let message = |thread: &str, status: &str| serde_json::to_string(&json!({"threadId":thread,"goal":{"condition":"Verify status","status":status,"met":status=="complete","ts":"2026-01-01T00:00:00Z"}})).unwrap();
        for status in ["active", "paused", "blocked", "usage_limited", "budget_limited", "complete"] {
            stream.line(&message(id, status));
            assert_eq!(w.info().goal.as_ref().unwrap().status.as_deref(), Some(status));
            w.st.borrow_mut().meta.goal = crate::agents::codex_goal::snapshot(&message(id, "active"), id).unwrap();
            w.publish_info();
            assert_eq!(w.info().goal.as_ref().unwrap().status.as_deref(), Some(status), "older rollout metadata cannot replace the native state");
        }
        for invalid in ["{}".to_string(), message("other-thread", "active"), format!(r#"{{"threadId":"{id}","goal":{{}}}}"#)] {
            stream.line(&invalid);
            assert_eq!(w.info().goal.as_ref().unwrap().status.as_deref(), Some("complete"));
        }
        stream.line(&format!(r#"{{"threadId":"{id}","goal":null}}"#));
        assert!(w.info().goal.is_none());
        let generation = w.st.borrow().generation;
        w.start_live(&path, generation);
        assert!(stream.killed.get());
        stream.line(&message(id, "active"));
        assert!(w.st.borrow().native_goal.is_none());
        w.stop();
        assert!(w.st.borrow().goal_tail.is_none());
    });
}

#[test]
fn recovered_windows_prompt_precedes_its_answer_in_history_and_live_normalization() {
    let branch = serde_json::from_value(json!({"prefixes":{"answer":{
        "type":"user", "uuid":"missing-user", "message":{"role":"user","content":"Question\n\nAttached files:\n/tmp/example.pdf"}
    }}})).unwrap();
    let answer = json!({"type":"assistant","uuid":"answer", "message":{"role":"assistant","content":[{"type":"text","text":"Answer"}]}});
    let items = ChatWatcher::normalize_branch_entry(false, Some(AgentKind::Claude), &answer, &mut new_meta(), Some(&branch));
    assert_eq!(items.len(), 2);
    assert_match(&items[0], json!({"kind":"user", "uuid":"missing-user", "text":"Question\n\nAttached files:\n/tmp/example.pdf"}));
    assert!(matches!(&items[1], ChatItem::Assistant { .. }));
    assert_eq!(ChatWatcher::normalize_branch_entry(false, Some(AgentKind::Claude), &answer, &mut new_meta(), None).len(), 1);
}

#[test]
fn recovered_windows_final_markdown_is_a_persistent_assistant_item_before_completion() {
    let text = "**Balboa Park**\n\n| Stop | Time |\n| --- | --- |\n| Garden | Morning |\n\n$T = 2 + 3$";
    let branch = serde_json::from_value(json!({"prefixes":{"stop":{
        "type":"assistant", "uuid":"missing-final", "timestamp":"2026-01-01T00:00:03Z",
        "message":{"id":"missing-final","role":"assistant","content":[{"type":"text","text":text}]}
    }}})).unwrap();
    let stop = json!({"type":"system","subtype":"stop_hook_summary","uuid":"stop","parentUuid":"missing-final"});
    let items = ChatWatcher::normalize_branch_entry(false, Some(AgentKind::Claude), &stop, &mut new_meta(), Some(&branch));
    assert_eq!(items.len(), 1);
    assert_match(&items[0], json!({"kind":"assistant","uuid":"missing-final:0","block":{"type":"text","text":text}}));
    assert!(ChatWatcher::normalize_branch_entry(false, Some(AgentKind::Claude), &stop, &mut new_meta(), None).is_empty());
}

#[test]
fn bursts_of_terminal_output_do_not_overlap_screen_reads() {
    run(|| async {
        let (fake, w) = draft_box();
        wait(30).await;
        fake.calls.borrow_mut().clear();
        futures_util::future::join_all([w.poll_screen(), w.poll_screen(), w.poll_screen()]).await;
        assert_eq!(fake.cmds().iter().filter(|s| s.contains("capture-pane")).count(), 1);
        assert!(w.st.borrow().screen_read.is_none());
        w.stop();
    });
}

#[test]
fn transition_reads_share_one_fresh_native_frame_without_the_working_overlay() {
    run(|| async {
        let fake = Fake::install(|_, cmd, _| if cmd.contains("capture-pane") {
            ok(&format!("@@CAP %9\n{}\n❯ \n{}\n? for shortcuts", "─".repeat(100), "─".repeat(100)))
        } else { ok("") });
        machine("native-frame", "local", json!([{ "id":"%9", "width":100,
            "agent":{"kind":"claude","pid":7,"state":"working"} }])).borrow_mut().hold_polls();
        let w = watchers().get("native-frame", "%9");
        wait(30).await;
        fake.calls.borrow_mut().clear();
        let frames = futures_util::future::join_all([w.poll_native_screen(), w.poll_native_screen()]).await;
        for frame in frames {
            let frame = frame.expect("a fresh native capture");
            assert!(!frame.working);
            assert_eq!(frame.input_visible, Some(true));
        }
        assert!(w.screen().working, "the chat overlay remains available independently");
        assert_eq!(fake.cmds().iter().filter(|s| s.contains("capture-pane")).count(), 1);
        w.stop();
        assert!(w.poll_native_screen().await.is_none(), "a stopped reader never returns a cached frame");
    });
}

#[test]
fn native_claude_stream_is_independent_of_screen_polls_and_rejects_old_session_frames() {
    run(|| async {
        use inyon_protocol::claude_stream::{DisplayEvent, DisplaySnapshot};
        let (fake, w) = draft_box();
        let id = "11111111-1111-4111-8111-111111111111";
        let next_id = "22222222-2222-4222-8222-222222222222";
        let now = now_ms();
        let ts = date::to_iso((now - 1000) as f64).unwrap();
        {
            let mut st = w.st.borrow_mut();
            st.info.session_id = Some(id.into());
            st.screen.working = true;
            st.items = vec![with_seq(Base::new("prompt", &ts).user("聊聊吉他", 0), 1)];
        }
        let raw = |sid: &str, text: &str| {
            let event: DisplayEvent = serde_json::from_value(json!({"hook_event_name":"MessageDisplay","session_id":sid,"turn_id":sid,"message_id":sid,"index":0,"delta":text,"final":false})).unwrap();
            serde_json::to_string(&DisplaySnapshot::apply(None, event, now).unwrap()).unwrap()
        };
        w.start_display(id, now - 2000);
        let first = fake.streams.borrow().last().unwrap().clone();
        assert!(first.cmd.contains("claude-display watch"));
        w.start_display(id, now - 2000);
        assert_eq!(fake.streams.borrow().len(), 1, "reuse the existing reader");
        first.line(&raw(id, "连续输出 🎸"));
        assert_eq!(w.st.borrow().screen_live.as_ref().unwrap().text, "连续输出 🎸");
        first.line("{}");
        assert!(w.st.borrow().screen_live.is_some(), "heartbeat is not a clear");
        first.line("null");
        assert!(w.st.borrow().screen_live.is_none());
        w.st.borrow_mut().screen.working = false;
        first.line(&raw(id, "withdrawn reply"));
        assert!(w.st.borrow().screen_live.is_none(), "an idle rewound session cannot replay its old cache");
        w.st.borrow_mut().screen.working = true;
        {
            let mut st = w.st.borrow_mut();
            st.generation += 1;
            st.info.session_id = Some(next_id.into());
        }
        w.start_display(next_id, now - 2000);
        assert!(first.killed.get());
        first.line(&raw(id, "old reply"));
        assert!(w.st.borrow().screen_live.is_none(), "late output from before resume is ignored");
        let second = fake.streams.borrow().last().unwrap().clone();
        second.line(&raw(next_id, "new reply"));
        assert_eq!(w.st.borrow().screen_live.as_ref().unwrap().text, "new reply");
        w.stop();
        assert!(second.killed.get());
        second.line(&raw(next_id, "after stop"));
        assert!(w.st.borrow().screen_live.is_none());
    });
}

#[test]
fn confirmed_claude_controls_are_bound_to_the_current_transcript() {
    run(|| async {
        let (_fake, w) = draft_box();
        {
            let mut st = w.st.borrow_mut();
            st.transcript = Some("/current.jsonl".into());
            super::super::controls::record(&mut st.meta.claude_controls, "Set effort level to low", 2000);
        }
        assert_eq!(w.claude_status("/current.jsonl", None).unwrap().effort.as_deref(), Some("low"));
        assert!(w.claude_status("/resumed.jsonl", None).is_none());
        w.st.borrow_mut().meta = new_meta();
        assert!(w.claude_status("/current.jsonl", None).is_none());
        watchers().stop(KEY);
    });
}

#[test]
fn rename_confirmation_uses_the_record_for_this_session_not_a_pending_ui_title() {
    run(|| async {
        let (_fake, w) = draft_box();
        {
            let mut st = w.st.borrow_mut();
            st.info.session_id = Some("current".into());
            st.info.title = Some("pending rename".into());
        }
        assert_eq!(w.recorded_title("current"), None);
        {
            let mut st = w.st.borrow_mut();
            st.meta.title = Some("automatic title".into());
            st.meta.custom_title = Some("随便聊聊".into());
        }
        assert_eq!(w.recorded_title("current").as_deref(), Some("随便聊聊"));
        assert_eq!(w.recorded_title("another-window"), None);
        watchers().stop(KEY);
    });
}

#[test]
fn manual_reload_discards_only_the_chat_cache_and_keeps_subscribers_and_drafts() {
    run(|| async {
        let fake = Fake::install(|_, cmd, _| {
            if cmd == size_command("/tmp/existing-conversation.jsonl", 0) {
                return ok(&format!("{} 1", TAIL_BYTES * 4));
            }
            ok("")
        });
        machine("reload-test", "local", json!([{ "id": "%9", "agent": { "kind": "claude", "pid": 7, "state": "working", "sessionId":"existing-conversation", "transcriptPath":"/tmp/existing-conversation.jsonl" } }])).borrow_mut().hold_polls();
        let old = watchers().get("reload-test", "%9");
        {
            let mut st = old.st.borrow_mut();
            st.transcript = Some("/tmp/existing-conversation.jsonl".into());
            st.reader = Some(TranscriptReader::new(100));
            st.items = said();
            st.older_from = Some(0);
            st.ready = true;
        }
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        old.subscribe(sub.clone());
        old.track_send("in-flight", "/resume another-session", false);
        old.track_send("confirmed", "/model opus", true);
        old.settle_send("confirmed", Some(SendStatus::Delivered), None);
        old.save();
        set_draft("reload-test:%9", draft("unsent work", now_ms() as f64, None));
        assert!(load_chat("reload-test:%9").is_some());
        watchers().reload("reload-test", "%9").unwrap();
        let fresh = watchers().get("reload-test", "%9");
        assert!(!Rc::ptr_eq(&old, &fresh));
        assert!(old.st.borrow().stopped);
        assert_eq!(fresh.subscribers(), 1);
        assert_eq!(fresh.delivery("in-flight").unwrap().state, SendStatus::Sending);
        assert_eq!(fresh.delivery("confirmed").unwrap().state, SendStatus::Delivered);
        fresh.settle_send("in-flight", Some(SendStatus::Delivered), None);
        assert_eq!(fresh.delivery("in-flight").unwrap().state, SendStatus::Delivered);
        assert!(load_chat("reload-test:%9").is_none());
        assert_eq!(get_draft("reload-test:%9").unwrap().text, "unsent work");
        wait(20).await;
        // Check the actual read boundary, not the one-shot flag consumed when follow starts.
        assert_eq!(fresh.st.borrow().reader.as_ref().unwrap().offset, 0);
        assert!(fake.streams.borrow().iter().any(|s| !s.killed.get() && s.cmd == tail_command("/tmp/existing-conversation.jsonl", 0, false, true)));
        phone.got.borrow_mut().clear();
        old.more(&sub, 10).await;
        assert!(phone.got.borrow().is_empty(), "a retired reader must not republish stale pages");
        assert!(fake.cmds().iter().all(|c| !c.contains("send-keys") && !c.contains("paste-buffer") && !c.contains("kill-pane")));
        watchers().stop("reload-test:%9");
    });
}

#[test]
fn manual_reload_rejects_an_unreadable_pane_without_discarding_its_cached_chat() {
    run(|| async {
        let (_fake, old) = draft_box();
        old.st.borrow_mut().items = said();
        assert!(watchers().reload("draft-test", "%9").is_err());
        assert!(Rc::ptr_eq(&old, &watchers().get("draft-test", "%9")));
        assert_eq!(texts(&old), ["Hello", "Hi Abhash, what are you working on today?"]);
        watchers().stop(KEY);
    });
}

#[test]
fn cached_codex_segments_keep_their_earlier_pages_after_restart_without_duplicate_items() {
    run(|| async {
        let path = "/home/test/.codex/sessions/current.jsonl";
        let previous = "/home/test/.codex/sessions/rollout-00000000-0000-0000-0000-000000000001.jsonl";
        let record = |n: usize| json!({"timestamp":"2026-11-03T00:00:00Z","type":"response_item","payload":{"id":format!("record-{n}"),"type":"message","role":"user","content":[{"type":"input_text","text":format!("message {n}")}]}});
        let history = (0..360).map(|n| stringify(&record(n)) + "\n").collect::<String>();
        let header = stringify(&json!({"type":"session_meta","payload":{"history_base":{"thread_id":"00000000-0000-0000-0000-000000000001","end_byte_offset":history.len()}}}));
        let root_header = stringify(&record(0));
        let _fake = Fake::install(move |_, command, _| {
            if command == crate::agents::codex::codex_history_head_command(path) { return ok(&header); }
            if command.starts_with("find ") { return ok(previous); }
            if command == crate::agents::codex::codex_history_head_command(previous) { return ok(&root_header); }
            if command.starts_with("head -c ") { return ok(&history); }
            ok("")
        });
        machine("history-cache-test", "local", json!([{ "id": "%9", "agent": { "kind": "codex", "pid": 7, "state": "idle", "sessionId":"current" } }])).borrow_mut().hold_polls();
        let w = watchers().get("history-cache-test", "%9");
        let mut meta = new_meta();
        let items = (350..=360).flat_map(|n| normalize_codex(&record(n), &mut meta)).enumerate().map(|(n, item)| with_seq(item, 1000 + n as i64)).collect();
        {
            let mut st = w.st.borrow_mut();
            st.transcript = Some(path.into());
            st.info.session_id = Some("current".into());
            st.reader = Some(TranscriptReader::new(100));
            st.codex = true;
            st.agent = Some(AgentKind::Codex);
            st.items = items;
            st.seq = 1011;
            st.older_from = Some(0);
            st.ready = true;
        }
        // A hub restart loses held_history, but the disk cache must still advertise earlier pages.
        w.save();
        w.restart();
        w.load_cached();
        assert!(w.older_in_file());
        assert!(w.st.borrow().held_history.is_none());
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        let mut before = w.items()[0].seq();
        loop {
            w.more(&sub, before).await;
            let message = phone.got.borrow().last().cloned().unwrap();
            let ServerMsg::ChatMore { items, has_more, .. } = message else { panic!("history page expected") };
            assert!(!items.is_empty());
            before = items[0].seq();
            if !has_more { break; }
        }
        assert_eq!(texts(&w), (0..=360).map(|n| format!("message {n}")).collect::<Vec<_>>());
        assert!(!w.older_in_file());
        // In-memory parking also loses the raw history; resolving it again adds no duplicates.
        let parked = w.park().unwrap();
        w.restart();
        w.unpark(parked);
        w.more(&sub, w.items()[0].seq()).await;
        assert_eq!(w.items().len(), 361);
        assert!(!w.older_in_file());
        // If the cache cut falls among restored items without known file positions,
        // rebuild it on reopening instead of treating its artificial seq as a file index.
        w.save();
        assert!(load_chat("history-cache-test:%9").unwrap().at.unwrap().older.is_none());
        w.restart();
        w.load_cached();
        assert!(w.st.borrow().reader.is_none());
        watchers().stop("history-cache-test:%9");
    });
}

fn draft_box() -> (Rc<Fake>, Rc<ChatWatcher>) {
    let fake = Fake::install(|_, _, _| ok(""));
    machine("draft-test", "local", json!([{ "id": "%9", "agent": { "kind": "claude", "pid": 7, "state": "idle" } }]));
    (fake, watchers().get("draft-test", "%9"))
}

#[test]
fn claude_rewind_waits_through_an_empty_frame_for_the_restored_prompt() {
    run(|| async {
        let lines = Rc::new(RefCell::new("Confirm you want to restore the conversation to the point before this message:\n│ Explain training and test sets.\n│ (1 minute ago)\n❯ 1. Restore conversation\n".to_owned()));
        let current = lines.clone();
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %9\n{}", current.borrow())) } else { ok("") });
        machine("delayed-rewind", "local", json!([{ "id":"%9", "width":100, "agent":{"kind":"claude","pid":7,"startedAt":0,"state":"idle","sessionId":"session","transcriptPath":"/history.jsonl"} }])).borrow_mut().hold_polls();
        let w = watchers().get("delayed-rewind", "%9");
        {
            let mut st = w.st.borrow_mut();
            st.transcript = Some("/history.jsonl".into());
            st.proc = Some("7:0".into());
            st.items = vec![with_seq(Base::new("question", "t").user("Explain training and test sets.", 0), 0)];
        }
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        w.read_screen().await.unwrap();
        assert!(w.st.borrow().claude_rewind.is_some());
        // A fast terminal confirmation can disappear between screen polls. The
        // control connection's pre-Enter snapshot must drive the same selection.
        w.st.borrow_mut().claude_rewind = None;
        w.observe_terminal_confirmation(&lines.borrow().lines().map(str::to_owned).collect::<Vec<_>>());
        assert!(w.st.borrow().claude_rewind.is_some());
        *lines.borrow_mut() = format!("{}\n❯ \n{}\n", "─".repeat(100), "─".repeat(100));
        w.read_screen().await.unwrap();
        assert!(w.st.borrow().claude_rewind.is_some(), "the empty redraw is not cancellation");
        phone.got.borrow_mut().clear();
        *lines.borrow_mut() = format!("{}\n❯ Explain training and test sets.\n{}\n", "─".repeat(100), "─".repeat(100));
        w.read_screen().await.unwrap();
        assert!(super::super::branch::selection("delayed-rewind:%9", "/history.jsonl", Some("7:0"), 0.0).is_some());
        let got = phone.got.borrow();
        let restored = got.iter().position(|m| matches!(m, ServerMsg::ChatDraft { text, source: DraftSource::Terminal, .. } if text == "Explain training and test sets.")).unwrap();
        let reset = got.iter().position(|m| matches!(m, ServerMsg::ChatReset { .. })).unwrap();
        assert!(restored < reset, "the restored draft must arrive before the composer remounts");
        watchers().stop("delayed-rewind:%9");
    });
}

fn draft(text: &str, at: f64, mirrored: Option<&str>) -> Option<Draft> {
    Some(Draft { text: text.into(), source: DraftSource::App, at, mirrored: mirrored.map(str::to_owned) })
}

#[test]
fn slow_draft_writes_are_serial_and_partial_echo_cannot_replace_the_new_draft() {
    run(|| async {
        let (_fake, w) = draft_box();
        let writing = Deferred::new();
        {
            let mut st = w.st.borrow_mut();
            st.mirroring = Some(writing.clone());
            st.screen.input_visible = Some(true);
            st.screen.draft = Some("old partial echo".into());
            st.mirroring_until = 0;
        }
        set_draft(KEY, draft("latest full draft", now_ms() as f64, None));
        w.mirror();
        assert!(w.st.borrow().mirroring.as_ref().unwrap().same(&writing));
        assert!(w.st.borrow().mirror_again);
        w.sync_draft_from_screen();
        assert_eq!(get_draft(KEY).unwrap().text, "latest full draft");
        // Send must still wait for the original writer, even after another edit requested a mirror.
        let began = crate::platform::rt::spawn_task({ let w = w.clone(); async move { w.begin_send().await } });
        assert!(!began.is_settled());
        writing.resolve(());
        began.wait().await;
        assert!(!w.st.borrow().mirror_again);
        watchers().stop(KEY);
    });
}

#[test]
fn a_mirror_reads_the_live_box_and_waits_for_the_paste_to_be_visible() {
    run(|| async {
        let text = "new first line\nnew second line";
        let box_text = Rc::new(RefCell::new("older text already pasted".to_owned()));
        let actual = box_text.clone();
        let after_paste = Rc::new(Cell::new(None::<usize>));
        let reads = after_paste.clone();
        let fake = Fake::install(move |_, cmd, input| {
            if cmd.contains("capture-pane") {
                let visible = match reads.get() {
                    Some(n) => { reads.set(Some(n + 1)); n >= 2 }
                    None => true,
                };
                let shown = if visible { actual.borrow().clone() } else { String::new() };
                return ok(&format!("@@CAP %9\n› {}\n\n  GPT-6-Astra high · ~\n", shown.replace('\n', "\n  ")));
            }
            if cmd.contains("C-u") { actual.borrow_mut().clear(); }
            if cmd.contains("paste-buffer") {
                actual.borrow_mut().push_str(input.unwrap_or(""));
                reads.set(Some(0));
            }
            ok("")
        });
        machine("mirror-live", "local", json!([{ "id":"%9", "width":120, "agent":{"kind":"codex","pid":7,"state":"idle"} }])).borrow_mut().hold_polls();
        let w = watchers().get("mirror-live", "%9");
        // The background poll still says empty, but the earlier paste is already in the TUI.
        w.st.borrow_mut().screen.input_visible = Some(true);
        w.st.borrow_mut().screen.draft = None;
        set_draft(&w.key, draft(text, now_ms() as f64, None));
        w.mirror();
        let pending = w.st.borrow().mirroring.clone().unwrap();
        pending.wait().await;
        assert_eq!(&*box_text.borrow(), text, "replace the actual draft instead of appending: {:?}", fake.cmds());
        assert!(after_paste.get().is_some_and(|n| n >= 3), "do not release Send during the paste redraw");
        assert_eq!(get_draft(&w.key).unwrap().mirrored.as_deref(), Some(text));
        assert_eq!(fake.cmds().iter().filter(|c| c.contains("paste-buffer")).count(), 1);
        w.stop();
    });
}

// draft-sent.test.ts

#[test]
fn returning_subscriber_receives_an_empty_draft_after_send_handover_and_completion() {
    run(|| async {
        let (_fake, w) = draft_box();
        let first = Rc::new(Phone::default());
        let sub: Sub = first.clone();
        w.subscribe(sub.clone());
        w.draft_from_app("Could you suggest", Some(&sub));
        let text = "Could you suggest a quiet cafe?";
        w.track_send("navigation", text, false);
        w.consume_draft();
        assert_eq!(first.drafts().last().unwrap().0, "");
        let returning = Rc::new(Phone::default());
        w.subscribe(returning.clone());
        assert_eq!(returning.drafts().last().unwrap().0, "");
        // A delayed copy of the submitted message cannot revive the draft.
        w.draft_from_app(text, Some(&sub));
        assert!(get_draft(KEY).is_none_or(|d| d.text.is_empty()));
        w.draft_sent(Some(text), now_ms());
        assert_eq!(get_draft(KEY), None);
        let after = Rc::new(Phone::default());
        w.subscribe(after.clone());
        assert_eq!(after.drafts().last().unwrap().0, "");
        watchers().stop(KEY);
    });
}

#[test]
fn draft_handover_preserves_paste_identity_and_subsequent_edits() {
    run(|| async {
        let (_fake, w) = draft_box();
        let text = "Please suggest a coastal walk.";
        set_draft(KEY, draft(text, now_ms() as f64, Some(text)));
        w.track_send("next-draft", text, false);
        let accepted_at = w.delivery("next-draft").unwrap().at;
        w.consume_draft();
        assert_eq!(get_draft(KEY).unwrap().mirrored.as_deref(), Some(text));
        wait(10).await;
        w.draft_from_app("Please", None);
        w.draft_sent(Some(text), accepted_at);
        assert_eq!(get_draft(KEY).unwrap().text, "Please");
        watchers().stop(KEY);
    });
}

#[test]
fn windows_codex_tab_drafts_stay_in_chat_until_explicit_send() {
    run(|| async {
        let fake = Fake::install(|_, cmd, _| {
            if cmd.contains("capture-pane") { return ok("@@CAP %9\n› prior prefix\n\n  GPT-6-Astra high · ~\n"); }
            ok("")
        });
        let rt = machine("tab-draft", "local", json!([{ "id":"%9", "width":120, "agent":{"kind":"codex","pid":7,"state":"idle"} }]));
        rt.borrow_mut().hold_polls();
        rt.borrow_mut().state.os = Some("Windows".into());
        let w = watchers().get("tab-draft", "%9");
        let text = "first\n\t\t中文 customer's text\nlast";
        set_draft(&w.key, draft(text, now_ms() as f64, Some("prior prefix")));
        w.do_mirror().await;
        assert!(fake.cmds().iter().all(|c| !c.contains("send-keys") && !c.contains("paste-buffer") && !c.contains("codex-input-receipts")));
        {
            let mut st = w.st.borrow_mut();
            st.mirroring = None;
            st.mirroring_until = 0;
            st.sending_until = 0;
            st.screen.input_visible = Some(true);
            st.screen.draft = None;
        }
        w.sync_draft_from_screen();
        assert_eq!(get_draft(&w.key).unwrap().text, text, "the empty native composer cannot erase the unmirrored Chat draft");
        w.stop();
    });
}

#[test]
fn a_phone_keyboard_putting_a_sent_message_back_in_the_box_doesnt_make_it_a_draft_again() {
    run(|| async {
        let (_fake, w) = draft_box();
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        w.subscribe(sub.clone());

        w.draft_from_app("I see only problem when I send", Some(&sub));
        w.draft_sent(Some("I see only problem when I send"), now_ms() - 1000);
        assert_eq!(get_draft(KEY), None);

        // a moment later the keyboard puts the message (or its last word) back, and the app passes it on
        phone.got.borrow_mut().clear();
        w.draft_from_app("I see only problem when I send", Some(&sub));
        w.draft_from_app("send", Some(&sub));
        assert_eq!(get_draft(KEY), None);
        // and that app is told the box is empty, so its own copy clears too
        assert_eq!(phone.drafts().into_iter().map(|d| d.0).collect::<Vec<_>>(), ["", ""]);

        // a new message is a draft as usual
        w.draft_from_app("and another thing", Some(&sub));
        assert_eq!(get_draft(KEY).map(|d| d.text).as_deref(), Some("and another thing"));
        watchers().stop(KEY);
    });
}

#[test]
fn finishing_a_send_keeps_a_new_draft_typed_meanwhile_even_one_that_starts_the_same_way() {
    run(|| async {
        let (_fake, w) = draft_box();
        let started_at = now_ms() - 2000;
        set_draft(KEY, draft("Fix", (started_at + 1) as f64, None));
        w.draft_sent(Some("Fix the login bug"), started_at);
        assert_eq!(get_draft(KEY).map(|d| d.text).as_deref(), Some("Fix"));
        // but the message itself, pushed just before the send and arriving after it began, goes
        set_draft(KEY, draft("Fix the login bug", (started_at + 1) as f64, None));
        w.draft_sent(Some("Fix the login bug\n\nAttached files:\n/x/a.png"), started_at);
        assert_eq!(get_draft(KEY), None);
        watchers().stop(KEY);
    });
}

#[test]
fn emptying_the_box_isnt_undone_by_a_screen_read_from_before_the_terminal_caught_up() {
    run(|| async {
        let (_fake, w) = draft_box();
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        set_draft(KEY, draft("old text here", now_ms() as f64, Some("old text here")));
        let read = |d: Option<&str>| {
            // a busy agent redraws all the time, so the screen is read again before the box is cleared
            let mut screen = blank_screen();
            screen.working = true;
            screen.width = 120;
            screen.input_visible = Some(true);
            screen.draft = d.map(str::to_owned);
            {
                let mut st = w.st.borrow_mut();
                st.screen = screen;
                st.mirroring_until = 0;
                st.sending_until = 0;
            }
            w.sync_draft_from_screen();
        };
        w.draft_from_app("", None);
        read(Some("old text here"));
        assert_eq!(get_draft(KEY).map(|d| d.text).unwrap_or_default(), "");
        assert!(phone.drafts().iter().all(|d| d.1 != DraftSource::Terminal));
        // once the terminal's box is empty too, nothing is left over
        read(None);
        assert_eq!(get_draft(KEY), None);
        // and typing at the terminal is still picked up
        read(Some("typed on the laptop"));
        assert_match(&get_draft(KEY), json!({ "text": "typed on the laptop", "source": "terminal" }));
        watchers().stop(KEY);
    });
}

// watcher-limits.test.ts

#[test]
fn in_the_background_an_open_chat_reads_its_screen_rarely_and_again_at_once_on_return() {
    run(|| async {
        let reads = Rc::new(Cell::new(0));
        let r = reads.clone();
        let _fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("capture-pane") {
                r.set(r.get() + 1);
            }
            ok("")
        });
        machine("quiet-test", "local", json!([{ "id": "%7", "agent": { "kind": "claude", "pid": 7, "state": "idle" } }]));
        watchers().get("quiet-test", "%7");
        wait(2300).await;
        // in the foreground it's every 2 s
        assert!(reads.get() >= 2, "{}", reads.get());

        watchers().quiet(true);
        wait(100).await;
        reads.set(0);
        wait(2300).await;
        assert_eq!(reads.get(), 0);

        watchers().quiet(false);
        wait(100).await;
        assert_eq!(reads.get(), 1);
        watchers().stop("quiet-test:%7");
    });
}

#[test]
fn a_very_long_gemini_or_antigravity_chat_keeps_only_its_latest_messages_like_the_others() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        machine("quiet-test", "local", json!([{ "id": "%7", "agent": { "kind": "claude", "pid": 7, "state": "idle" } }]));
        let w = watchers().get("quiet-test", "%7");
        let base = Base::new("u", "t");
        let items: Vec<ChatItem> = (0..5000).map(|i| with_seq(base.with_uuid(format!("u{i}")).user(format!("message {i}"), 0), i)).collect();
        w.publish_snapshot(items);
        let held = w.items();
        assert_eq!(held.len(), 4000);
        assert!(matches!(held.last(), Some(ChatItem::User { text, .. }) if text == "message 4999"));
        watchers().stop("quiet-test:%7");
    });
}

// new-agent.test.ts

const NEW_KEY: &str = "new-agent-test:%5";

/// Claude as it is right after starting: no transcript until something is said.
fn new_agent_box(pid: u32, started_at: u64) {
    machine(
        "new-agent-test",
        "local",
        json!([{ "id": "%5", "title": "claude", "width": 100, "agent": { "kind": "claude", "pid": pid, "startedAt": started_at, "state": "idle" } }]),
    )
    .borrow_mut()
    .hold_polls();
}

fn said() -> Vec<ChatItem> {
    let base = Base::new("u", "t");
    vec![
        with_seq(base.with_uuid("u1").user("Hello", 0), 1),
        with_seq(base.with_uuid("a1").assistant("m1", None, inyon_protocol::AssistantBlock::Text { text: "Hi Abhash, what are you working on today?".into() }), 2),
    ]
}

/// A chat on this pane showing the first Claude's conversation.
fn chat_of_first() -> Rc<ChatWatcher> {
    new_agent_box(100, 1_000);
    let w = watchers().get("new-agent-test", "%5");
    registry().update_pane("new-agent-test", "%5", |p| {
        let a = p.agent.as_mut().unwrap();
        a.session_id = Some("old".into());
        a.transcript_path = Some("/home/abhash/.claude/projects/x/old.jsonl".into());
    });
    {
        let mut st = w.st.borrow_mut();
        st.transcript = Some("/home/abhash/.claude/projects/x/old.jsonl".into());
        st.info.session_id = Some("old".into());
        st.proc = Some("100:1000".into());
        st.reader = Some(crate::claude::transcript_tail::TranscriptReader::new(400));
        st.older_from = Some(0);
        st.items = said();
        st.ready = true;
    }
    w
}

fn texts(w: &ChatWatcher) -> Vec<String> {
    w.items()
        .iter()
        .filter_map(|i| match i {
            ChatItem::User { text, .. } => Some(text.clone()),
            ChatItem::Assistant { block: inyon_protocol::AssistantBlock::Text { text }, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn fresh_new_agent() {
    watchers().stop(NEW_KEY);
    WATCHERS.with(|w| w.parked.borrow_mut().shift_remove(NEW_KEY));
}

#[test]
fn a_chat_left_open_while_claude_exits_and_starts_again_empties_instead_of_showing_the_old_conversation() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        fresh_new_agent();
        let w = chat_of_first();
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        // The same process without a current ID must no longer keep its previous chat.
        registry().update_pane("new-agent-test", "%5", |p| {
            let a = p.agent.as_mut().unwrap();
            a.session_id = None;
            a.transcript_path = None;
        });
        w.sync();
        assert!(texts(&w).is_empty());
        assert!(w.info().session_id.is_none());
        assert!(w.info().transcript_path.is_none());
        // a new Claude in the pane, nothing said to it yet
        new_agent_box(200, 2_000);
        phone.got.borrow_mut().clear();
        w.sync();
        assert!(texts(&w).is_empty());
        let resets: Vec<usize> = phone.got.borrow().iter().filter_map(|m| if let ServerMsg::ChatReset { items, .. } = m { Some(items.len()) } else { None }).collect();
        assert!(resets.is_empty(), "already empty while waiting for identity");
        watchers().stop(NEW_KEY);
    });
}

#[test]
fn clear_in_the_same_claude_process_empties_chat_before_reading_the_new_file() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        fresh_new_agent();
        let w = chat_of_first();
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        w.st.borrow_mut().info.session_id = Some("old-session".into());
        registry().update_pane("new-agent-test", "%5", |p| {
            let a = p.agent.as_mut().unwrap();
            a.session_id = Some("fresh-session".into());
            a.transcript_path = Some(r"C:\Users\user\.claude\projects\work\fresh-session.jsonl".into());
        });
        // Merely being offline is not evidence that the visible conversation should disappear.
        registry().get("new-agent-test").unwrap().borrow_mut().state.status = HostStatus::Connecting;
        w.sync();
        assert_eq!(texts(&w).len(), 2);
        registry().get("new-agent-test").unwrap().borrow_mut().state.status = HostStatus::Online;
        phone.got.borrow_mut().clear();
        w.sync();
        // No async file read has run yet. The empty reset must already have reached clients.
        assert!(texts(&w).is_empty());
        assert!(phone.got.borrow().iter().any(|m| matches!(m, ServerMsg::ChatReset { items, .. } if items.is_empty())));
        assert_eq!(w.info().session_id.as_deref(), Some("fresh-session"));
        watchers().stop(NEW_KEY);
    });
}

#[test]
fn reopening_the_chat_later_shows_the_new_claude_empty_from_the_saved_copy_as_from_a_recently_closed_one() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        for from in ["recently closed", "saved copy"] {
            fresh_new_agent();
            chat_of_first().save();
            watchers().stop(NEW_KEY);
            if from == "saved copy" {
                WATCHERS.with(|w| w.parked.borrow_mut().shift_remove(NEW_KEY));
            }
            new_agent_box(200, 2_000);
            assert_eq!((from, texts(&watchers().get("new-agent-test", "%5"))), (from, vec![]));
            watchers().stop(NEW_KEY);
        }
    });
}

#[test]
fn the_same_claude_reopened_still_shows_its_conversation() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        for from in ["recently closed", "saved copy"] {
            fresh_new_agent();
            chat_of_first().save();
            watchers().stop(NEW_KEY);
            if from == "saved copy" {
                WATCHERS.with(|w| w.parked.borrow_mut().shift_remove(NEW_KEY));
            }
            new_agent_box(100, 1_000);
            registry().update_pane("new-agent-test", "%5", |p| {
                let a = p.agent.as_mut().unwrap();
                a.session_id = Some("old".into());
                a.transcript_path = Some("/home/abhash/.claude/projects/x/old.jsonl".into());
            });
            assert_eq!((from, texts(&watchers().get("new-agent-test", "%5"))), (from, vec!["Hello".to_owned(), "Hi Abhash, what are you working on today?".to_owned()]));
            watchers().stop(NEW_KEY);
        }
    });
}

// ---------- review ----------

#[test]
fn a_tail_that_keeps_ending_waits_at_most_30_seconds_however_often_it_ends() {
    assert_eq!([0, 1, 4, 5, 60, u32::MAX].map(retry_ms), [1000, 2000, 16_000, 30_000, 30_000, 30_000]);
}

/// Simulate a paired link dropping during the size request, before any tail exists.
fn failed_follow_box(kind: &str) -> (Rc<Fake>, Rc<ChatWatcher>) {
    use crate::hosts::host::{set_host_backends, ExecOptions, ExecResult, HostBackend, OnData, OnLine, PtyHandle, StreamHandle, UTF8_TMUX};
    use inyon_protocol::HostConfig;
    struct DropSize {
        fake: Rc<Fake>,
        first: Cell<bool>,
    }
    impl HostBackend for DropSize {
        fn exec(&self, config: &HostConfig, cmd: &str, opts: ExecOptions) -> LocalBoxFuture<'static, HubResult<ExecResult>> {
            if cmd.strip_prefix(UTF8_TMUX).unwrap_or(cmd) == size_command("/tmp/retry.jsonl", 0) && self.first.replace(false) {
                return Box::pin(async {
                    yield_now().await;
                    Err(HubError::plain("test link disconnected"))
                });
            }
            self.fake.exec(config, cmd, opts)
        }
        fn stream(&self, config: &HostConfig, cmd: &str, on_line: OnLine, keep_stdin: bool) -> StreamHandle {
            self.fake.stream(config, cmd, on_line, keep_stdin)
        }
        fn pty(&self, config: &HostConfig, cmd: &str, cols: u16, rows: u16, on_data: OnData) -> HubResult<PtyHandle> {
            self.fake.pty(config, cmd, cols, rows, on_data)
        }
    }
    let fake = Fake::install(|_, cmd, _| {
        if cmd == size_command("/tmp/retry.jsonl", 0) {
            return ok(&format!("{} 1", TAIL_BYTES * 4));
        }
        ok("")
    });
    let backend = Rc::new(DropSize { fake: fake.clone(), first: Cell::new(true) });
    set_host_backends(move |_| backend.clone());
    machine("follow-retry", "local", json!([{ "id":"%9", "agent":{
        "kind":kind, "pid":7, "state":"idle", "sessionId":"retry", "transcriptPath":"/tmp/retry.jsonl"
    }}])).borrow_mut().hold_polls();
    let w = ChatWatcher::new("follow-retry", "%9", None, true);
    (fake, w)
}

#[test]
fn a_failed_initial_follow_reconnects_and_displays_new_messages_without_a_reload() {
    run(|| async {
        for kind in ["codex", "claude"] {
            let (fake, w) = failed_follow_box(kind);
            wait(20).await;
            assert!(w.st.borrow().tail.is_none());
            assert!(w.st.borrow().tail_lost);
            assert!(w.st.borrow().retry_timer.is_some());
            wait(1100).await;
            assert!(w.st.borrow().tail.is_some());
            assert!(!w.st.borrow().tail_lost);
            assert_eq!(w.st.borrow().reader.as_ref().unwrap().offset, 0, "retain the full-read request through a failed setup");
            let tail = fake.streams.borrow().iter().find(|s| s.cmd == tail_command("/tmp/retry.jsonl", 0, false, true)).unwrap().clone();
            let record = if kind == "codex" {
                json!({"type":"response_item","payload":{"id":"recovered","type":"message","role":"assistant","content":[{"type":"output_text","text":"reply after reconnect"}]}})
            } else {
                json!({"type":"assistant","uuid":"recovered","message":{"role":"assistant","content":[{"type":"text","text":"reply after reconnect"}]}})
            };
            tail.line(&record.to_string());
            assert_eq!(texts(&w), vec!["reply after reconnect"]);
            assert_eq!(w.st.borrow().retries, 0);
            // A stream that opens and then immediately exits uses the same recovery path.
            tail.exited.resolve(1);
            wait(1100).await;
            assert!(w.st.borrow().tail.as_ref().is_some_and(|t| !t.exited.same(&tail.exited)));
            w.stop();
        }
    });
}

#[test]
fn a_failed_initial_follow_cannot_restart_a_stopped_or_replaced_reader() {
    run(|| async {
        for stop in [true, false] {
            let (fake, w) = failed_follow_box("codex");
            wait(20).await;
            assert!(w.st.borrow().tail_lost);
            if stop {
                w.stop();
            } else {
                // A different transcript superseded this generation before its retry fired.
                w.st.borrow_mut().generation += 1;
            }
            let calls = fake.calls.borrow().len();
            wait(1100).await;
            assert_eq!(fake.calls.borrow().len(), calls);
            assert!(w.st.borrow().tail.is_none());
            w.stop();
        }
    });
}

#[test]
fn reconnecting_a_codex_transcript_reopens_live_events_for_the_new_generation() {
    run(|| async {
        let fake = Fake::install(|_, _, _| ok("0 1"));
        let id = "11111111-1111-4111-8111-111111111111";
        let path = format!("/home/test/.codex/sessions/2026/11/06/rollout-2026-11-06T00-00-00-{id}.jsonl");
        machine("live-reconnect", "local", json!([{ "id":"%9", "agent":{
            "kind":"codex", "pid":7, "state":"idle", "sessionId":id, "transcriptPath":path
        }}])).borrow_mut().hold_polls();
        let w = ChatWatcher::new("live-reconnect", "%9", None, false);
        wait(20).await;
        let live = fake.streams.borrow().iter().find(|s| s.cmd == codex_live_command(id)).unwrap().clone();
        let tail = w.st.borrow().tail.clone().unwrap();
        assert!(w.st.borrow().ready);
        tail.exited.resolve(1);
        wait(1100).await;
        assert!(live.killed.get());
        assert_eq!(fake.streams.borrow().iter().filter(|s| s.cmd == codex_live_command(id)).count(), 2);
        assert!(w.st.borrow().live_tail.as_ref().is_some_and(|t| !t.exited.same(&live.exited)));
        w.stop();
    });
}

#[test]
fn a_clock_that_ticks_between_two_reads_never_trips_up_the_draft_mirror() {
    run(|| async {
        let (_fake, w) = draft_box();
        let t = now_ms();
        w.st.borrow_mut().sending_until = t + 1;
        // every read is 2 ms on from the last: the send window is open at the first read, over at a second
        let tick = Rc::new(std::cell::Cell::new(t));
        let k = tick.clone();
        crate::clock::set_source(Some(Rc::new(move || {
            let v = k.get();
            k.set(v + 2);
            v
        })));
        w.mirror();
        crate::clock::set_source(None);
        watchers().stop(KEY);
    });
}

// live replies read off the screen

fn live_of(phone: &Phone) -> Option<Vec<inyon_protocol::LiveItem>> {
    phone.got.borrow().iter().rev().find_map(|m| match m {
        ServerMsg::ChatLive { items, .. } => Some(items.clone()),
        _ => None,
    })
}

#[test]
fn codex_screen_text_grows_before_the_record_and_exact_deltas_take_priority() {
    run(|| async {
        let frame = |text: &str| format!("› Explain streaming\n\n• {text}\n\n  1 background terminal running · /ps to view · /stop to close\n\n› Ask Codex to do anything\n\n  GPT-6-Astra xhigh · ~/project\n  tab to queue message");
        let screen = Rc::new(RefCell::new(frame("第一部分正在生成")));
        let s = screen.clone();
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %7\n{}", s.borrow())) } else { ok("") });
        machine("codex-screen-live", "local", json!([{ "id":"%7", "width":120, "agent":{"kind":"codex","pid":7,"state":"working"} }])).borrow_mut().hold_polls();
        let w = watchers().get("codex-screen-live", "%7");
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        w.poll_screen().await;
        wait(100).await;
        let first = live_of(&phone).unwrap();
        assert_eq!(first[0].text, "第一部分正在生成");
        assert!(w.items().is_empty(), "not waiting for a completed transcript record");
        *screen.borrow_mut() = frame("第一部分正在生成，第二部分也出现了。");
        // An open working chat polls soon enough to show incremental output automatically.
        wait(600).await;
        let next = live_of(&phone).unwrap();
        assert_eq!(next[0].id, first[0].id);
        assert_eq!(next[0].text, "第一部分正在生成，第二部分也出现了。");
        w.on_live_line(r#"{"m":"item/agentMessage/delta","p":{"itemId":"exact","delta":"Exact daemon text"}}"#);
        wait(100).await;
        let exact = live_of(&phone).unwrap();
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].text, "Exact daemon text");
        w.st.borrow_mut().live.clear();
        let base = Base::new("u", "t");
        w.st.borrow_mut().items.push(with_seq(base.with_uuid("done").assistant("m", None, inyon_protocol::AssistantBlock::Text { text: next[0].text.clone() }), 1));
        w.settle_screen_live();
        w.live_soon();
        wait(100).await;
        assert_eq!(live_of(&phone), Some(vec![]));
        w.poll_screen().await;
        wait(100).await;
        assert_eq!(live_of(&phone), Some(vec![]));
        watchers().stop("codex-screen-live:%7");
    });
}

#[test]
fn codex_overview_activity_requires_the_current_session_and_process_lifetime() {
    run(|| async {
        let (_fake, w) = draft_box();
        {
            let mut st = w.st.borrow_mut();
            st.info.session_id = Some("current-thread".into());
            st.meta.turn = Some(serde_json::from_value(json!({"id":"turn","startedAt":2000})).unwrap());
        }
        assert!(w.codex_turn_active("current-thread", 1000));
        assert!(!w.codex_turn_active("other-thread", 1000));
        assert!(!w.codex_turn_active("current-thread", 3000));
        w.st.borrow_mut().meta.turn = None;
        assert!(!w.codex_turn_active("current-thread", 1000));
        w.stop();
    });
}

#[test]
fn codex_current_transcript_turn_streams_without_spinner_or_queue_hint() {
    run(|| async {
        let frame = |text: &str| format!("› Explain photography\n\n• {text}\n\n› Ask Codex to do anything\n\n  GPT-6-Astra high · ~/project · Read Only · weekly 27% left\n  ? for shortcuts");
        let captured = Rc::new(RefCell::new(frame("先理解光线")));
        let s = captured.clone();
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %7\n{}", s.borrow())) } else { ok("") });
        machine("codex-turn-live", "local", json!([{ "id":"%7", "width":120, "agent":{"kind":"codex","pid":7,"startedAt":1000,"state":"idle"} }])).borrow_mut().hold_polls();
        let w = watchers().get("codex-turn-live", "%7");
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        // An unfinished old turn from a resumed/forked history is not current activity.
        w.st.borrow_mut().meta.turn = Some(serde_json::from_value(json!({"id":"old","startedAt":500})).unwrap());
        w.poll_screen().await;
        wait(100).await;
        assert!(live_of(&phone).is_none_or(|items| items.is_empty()));
        assert!(!w.screen().working);
        w.st.borrow_mut().meta.turn = Some(serde_json::from_value(json!({"id":"now","startedAt":2000})).unwrap());
        w.poll_screen().await;
        wait(100).await;
        let first = live_of(&phone).unwrap();
        assert_eq!(first[0].text, "先理解光线");
        assert!(w.screen().working);
        *captured.borrow_mut() = frame("先理解光线，再考虑构图。");
        w.poll_screen().await;
        wait(100).await;
        assert_eq!(live_of(&phone).unwrap()[0].text, "先理解光线，再考虑构图。");
        let base = Base::new("u", "t");
        w.st.borrow_mut().items.push(with_seq(base.with_uuid("done").assistant("m", None, inyon_protocol::AssistantBlock::Text { text: "先理解光线，再考虑构图。".into() }), 1));
        w.st.borrow_mut().meta.turn = None;
        w.settle_screen_live();
        w.live_soon();
        wait(100).await;
        assert_eq!(live_of(&phone), Some(vec![]));
        watchers().stop("codex-turn-live:%7");
    });
}

#[test]
fn a_reply_claude_writes_shows_live_until_its_record_lands_and_doesnt_come_back() {
    run(|| async {
        let screen = crate::test_support::fixture("screens/claude/reply-streaming.txt");
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %7\n{screen}")) } else { ok("") });
        machine("live-test", "local", json!([{ "id": "%7", "width": 100, "agent": { "kind": "claude", "pid": 7, "state": "working" } }]));
        let w = watchers().get("live-test", "%7");
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        w.subscribe(sub);
        w.poll_screen().await;
        wait(200).await;
        let live = live_of(&phone).expect("live text");
        assert_eq!(live.len(), 1);
        assert!(live[0].id.starts_with("screen:"), "{}", live[0].id);
        assert!(live[0].text.starts_with("Tea likely began in southwestern China"), "{}", live[0].text);

        // its record lands: the live copy goes
        let base = Base::new("u", "t");
        let text = "Tea likely began in southwestern China, where people chewed or boiled wild leaves. A legend credits the mythical emperor Shennong.";
        w.st.borrow_mut().items.push(with_seq(base.with_uuid("a9").assistant("m9", None, inyon_protocol::AssistantBlock::Text { text: text.into() }), 9));
        assert!(w.settle_screen_live());
        w.live_soon();
        wait(200).await;
        assert_eq!(live_of(&phone), Some(vec![]));

        // the screen still shows it, but it's on record now: it stays gone
        let sent = phone.got.borrow().len();
        w.poll_screen().await;
        wait(200).await;
        assert!(phone.got.borrow()[sent..].iter().all(|m| !matches!(m, ServerMsg::ChatLive { items, .. } if !items.is_empty())));
        watchers().stop("live-test:%7");
    });
}

#[test]
fn claude_keeps_streaming_when_its_spinner_disappears_during_text_output() {
    run(|| async {
        let frame = Rc::new(RefCell::new(crate::test_support::fixture("screens/claude/reply-thinking.txt")));
        let captured = frame.clone();
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %7\n{}", captured.borrow())) } else { ok("") });
        machine("claude-hidden-spinner", "local", json!([{ "id": "%7", "width": 200, "agent": { "kind": "claude", "pid": 7, "state": "working" } }])).borrow_mut().hold_polls();
        let w = watchers().get("claude-hidden-spinner", "%7");
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        w.poll_screen().await;
        assert!(w.screen().working);

        // Claude 2.1.217 hides the spinner before it paints the first token.
        // Several empty captures must not lose the turn before a preview exists.
        *frame.borrow_mut() = "  Thought for 2s (ctrl+o to expand)\n\n────────────────────\n❯\n────────────────────".into();
        w.poll_screen().await;
        assert!(w.screen().working, "Stop and queue stay available while the registry holds the active turn");
        wait(400).await;
        w.poll_screen().await;
        assert!(live_of(&phone).is_none_or(|items| items.is_empty()));

        *frame.borrow_mut() = crate::test_support::fixture("screens/claude/reply-streaming-macos.txt");
        w.poll_screen().await;
        wait(200).await;
        let first = live_of(&phone).expect("partial text before the transcript is written");
        assert_eq!(first.len(), 1);
        assert!(first[0].text.starts_with("欠拟合——只学会了"));

        let longer = frame.borrow().replace("盐 3.2 克、火候中偏大 17", "盐 3.2 克、火候中偏大 17 秒，换一口锅就不灵了。");
        *frame.borrow_mut() = longer;
        w.poll_screen().await;
        wait(200).await;
        let next = live_of(&phone).unwrap();
        assert!(next[0].text.starts_with(&first[0].text));
        assert!(next[0].text.ends_with("换一口锅就不灵了。"));
        assert_eq!(next[0].id, first[0].id);

        // Long answers scroll both the prompt and the assistant marker out of view.
        // Their remaining unmarked paragraphs must extend the preview, not erase it.
        let tail = next[0].text.split("\n\n").last().unwrap();
        *frame.borrow_mut() = format!("  {tail}\n\n  换了食材也能做好，才说明掌握了规律。\n\n────────────────────\n❯\n────────────────────");
        w.poll_screen().await;
        wait(200).await;
        let next = live_of(&phone).unwrap();
        assert_eq!(next[0].id, first[0].id);
        assert!(next[0].text.starts_with(&first[0].text), "{}", next[0].text);
        assert!(next[0].text.ends_with("换了食材也能做好，才说明掌握了规律。"));

        let base = Base::new("u", "t");
        w.st.borrow_mut().items.push(with_seq(base.with_uuid("done").assistant("m", None, inyon_protocol::AssistantBlock::Text { text: next[0].text.clone() }), 1));
        w.settle_screen_live();
        w.live_soon();
        wait(200).await;
        assert_eq!(live_of(&phone), Some(vec![]));
        registry().update_pane("claude-hidden-spinner", "%7", |p| {
            p.agent.as_mut().unwrap().state = inyon_protocol::AgentState::Idle;
        });
        w.poll_screen().await;
        wait(200).await;
        assert!(!w.screen().working, "the completed registry turn releases the controls");
        assert_eq!(live_of(&phone), Some(vec![]));
        watchers().stop("claude-hidden-spinner:%7");
    });
}

#[test]
fn windows_herdr_chat_waits_for_recorded_blocks_instead_of_screen_previews() {
    run(|| async {
        let screen = crate::test_support::fixture("screens/claude/reply-streaming.txt");
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %7\n{screen}")) } else { ok("") });
        machine("herdr-no-live", "local", json!([{ "id":"%7", "width":100, "agent":{"kind":"claude","pid":7,"state":"working"} }])).borrow_mut().hold_polls();
        registry().host("herdr-no-live").unwrap().update_config(|c| c.ssh_mode = Some("windows-herdr".into()));
        let w = watchers().get("herdr-no-live", "%7");
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        w.poll_screen().await;
        wait(200).await;
        assert!(!w.reads_live_reply(AgentKind::Claude));
        assert!(live_of(&phone).unwrap_or_default().is_empty());
        assert!(w.st.borrow().screen_live.is_none());
        watchers().stop("herdr-no-live:%7");
    });
}


#[test]
fn idle_windows_claude_does_not_launch_preview_readers() {
    run(|| async {
        let screen = crate::test_support::fixture("screens/claude/reply-long.txt");
        let _fake = Fake::install(move |_, cmd, _| {
            assert!(!cmd.contains("claude-display read "), "idle panes must not add polling processes");
            if cmd.contains("capture-pane") { ok(&format!("@@CAP %8.10\n{screen}")) } else { ok("") }
        });
        let rt = machine("windows-display-idle", "local", json!([{ "id":"%8.10", "width":120,"agent":{"kind":"claude","pid":7,"state":"idle","sessionId":"11111111-1111-4111-8111-111111111111","startedAt":1000} }]));
        rt.borrow_mut().hold_polls(); rt.borrow_mut().state.os = Some("Windows x64".into());
        let w = watchers().get("windows-display-idle", "%8.10");
        w.poll_screen().await;
        watchers().stop("windows-display-idle:%8.10");
    });
}

#[test]
fn windows_claude_streams_official_batches_while_its_terminal_only_shows_a_spinner() {
    run(|| async {
        use inyon_protocol::claude_stream::{DisplayEvent,DisplaySnapshot};
        let id="11111111-1111-4111-8111-111111111111";
        let now=now_ms();
        let event=|index,delta:&str| DisplayEvent { hook_event_name:"MessageDisplay".into(),session_id:id.into(),turn_id:id.into(),message_id:id.into(),index,delta:delta.into(),finished:false };
        let snapshot=Rc::new(RefCell::new(DisplaySnapshot::apply(None,event(0,"第一段 🎸\n"),now).unwrap()));
        let captured=snapshot.clone();
        let screen=crate::test_support::fixture("screens/claude/reply-thinking.txt");
        let _fake=Fake::install(move |_,cmd,_| {
            if cmd.contains("capture-pane") { ok(&format!("@@CAP %8.10\n{screen}")) }
            else if cmd.contains("claude-display read ") { ok(&serde_json::to_string(&*captured.borrow()).unwrap()) }
            else { ok("") }
        });
        let rt=machine("windows-display","local",json!([{"id":"%8.10","width":120,"agent":{"kind":"claude","pid":7,"state":"working","sessionId":id,"startedAt":now-2000}}]));
        rt.borrow_mut().hold_polls();
        rt.borrow_mut().state.os=Some("Windows x64".into());
        let w=watchers().get("windows-display","%8.10");
        let phone=Rc::new(Phone::default());w.subscribe(phone.clone());
        w.st.borrow_mut().info.session_id=Some(id.into());
        w.st.borrow_mut().items.push(ChatItem::User { seq:1,uuid:"u".into(),ts:crate::js::date::to_iso((now-1000) as f64).unwrap(),text:"练琴".into(),images:0,queued:None,shell:None });
        w.poll_screen().await;wait(100).await;
        assert_eq!(live_of(&phone).unwrap()[0].text,"第一段 🎸\n");
        let before=snapshot.borrow().clone();
        *snapshot.borrow_mut()=DisplaySnapshot::apply(Some(before),event(1,"第二段"),now+1).unwrap();
        w.poll_screen().await;wait(100).await;
        assert_eq!(live_of(&phone).unwrap()[0].text,"第一段 🎸\n第二段");
        let base=Base::new("u","t");
        w.st.borrow_mut().items.push(with_seq(base.with_uuid("done").assistant("api-message",None,inyon_protocol::AssistantBlock::Text{text:"第一段 🎸\n第二段".into()}),2));
        w.settle_screen_live();w.live_soon();wait(100).await;
        assert_eq!(live_of(&phone),Some(vec![]));
        w.poll_screen().await;wait(100).await;
        assert_eq!(live_of(&phone),Some(vec![]));
        watchers().stop("windows-display:%8.10");
    });
}

#[test]
fn subscribed_display_preview_is_cleared_when_record_arrives_before_debounce() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        machine("display-race", "local", json!([])).borrow_mut().hold_polls();
        let w = watchers().get("display-race", "%9");
        {
            let mut st = w.st.borrow_mut();
            st.display_live = true;
            st.live_json = "[]".into();
            st.screen_live = Some(LiveItem { id: "display:hook-uuid".into(), kind: inyon_protocol::LiveKind::Text, text: "San Diego has".into(), turn_id: None });
        }
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        assert_eq!(live_of(&phone).unwrap()[0].text, "San Diego has");
        let base = Base::new("u", "t");
        w.st.borrow_mut().items.push(with_seq(base.assistant("different-api-id", None, inyon_protocol::AssistantBlock::Text { text: "San Diego has mild coastal weather.".into() }), 1));
        assert!(w.settle_screen_live());
        w.live_soon(); wait(150).await;
        assert_eq!(live_of(&phone), Some(vec![]));
        watchers().stop("display-race:%9");
    });
}

#[test]
fn an_earlier_turns_record_landing_late_sends_the_reply_being_written_again() {
    run(|| async {
        let screen = crate::test_support::fixture("screens/claude/reply-streaming.txt");
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %9\n{screen}")) } else { ok("") });
        machine("live-late", "local", json!([{ "id": "%9", "width": 100, "agent": { "kind": "claude", "pid": 7, "state": "working" } }]));
        let w = watchers().get("live-late", "%9");
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        w.subscribe(sub);
        w.poll_screen().await;
        wait(200).await;
        let live = live_of(&phone).expect("live text");

        // the turn before's reply is recorded only now: the app drops the screen's copy on it, so
        // the hub sends that copy again, unchanged
        let sent = phone.got.borrow().len();
        let base = Base::new("u", "t");
        w.st.borrow_mut().items.push(with_seq(base.with_uuid("a8").assistant("m8", None, inyon_protocol::AssistantBlock::Text { text: "Coffee came from Ethiopia.".into() }), 8));
        assert!(w.settle_screen_live());
        w.live_soon();
        wait(200).await;
        let again = phone.got.borrow()[sent..].iter().rev().find_map(|m| match m {
            ServerMsg::ChatLive { items, .. } => Some(items.clone()),
            _ => None,
        });
        assert_eq!(again, Some(live));
        watchers().stop("live-late:%9");
    });
}

#[test]
fn nothing_is_live_while_the_agent_isnt_working() {
    run(|| async {
        // the finished reply, with no spinner: Claude is idle
        let screen = crate::test_support::fixture("screens/claude/reply-long.txt");
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %8\n{screen}")) } else { ok("") });
        machine("live-idle", "local", json!([{ "id": "%8", "width": 100, "agent": { "kind": "claude", "pid": 7, "state": "idle" } }]));
        let w = watchers().get("live-idle", "%8");
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        w.subscribe(sub);
        w.poll_screen().await;
        wait(200).await;
        assert!(live_of(&phone).is_none_or(|l| l.is_empty()));
        watchers().stop("live-idle:%8");
    });
}

#[test]
fn claude_spinner_grace_expires_and_is_discarded_when_the_live_session_stops() {
    run(|| async {
        let rt = machine("spinner-grace", "local", json!([{ "id": "%8", "width": 100, "agent": { "kind": "claude", "pid": 7, "state": "idle" } }]));
        rt.borrow_mut().hold_polls();
        let w = watchers().get("spinner-grace", "%8");
        let rows: Vec<String> = crate::test_support::fixture("screens/claude/reply-long.txt").lines().map(str::to_owned).collect();
        w.st.borrow_mut().screen_working_at = Some(now_ms());
        wait(SCREEN_LIVE_WAIT_MS + 1).await;
        assert!(!w.read_screen_live(&rows, Some(100), AgentKind::Claude, false, false));
        assert!(w.st.borrow().screen_live.is_none(), "an expired spinner cannot revive stale text");
        w.st.borrow_mut().screen_working_at = Some(now_ms());
        w.stop_live();
        assert!(!w.read_screen_live(&rows, Some(100), AgentKind::Claude, false, false));
        assert!(w.st.borrow().screen_live.is_none(), "a clear/resume must not inherit the previous turn's grace");
        watchers().stop("spinner-grace:%8");
    });
}

#[test]
fn after_its_turn_the_screens_copy_waits_for_the_record_then_goes_on_its_own() {
    run(|| async {
        let screen = Rc::new(RefCell::new(crate::test_support::fixture("screens/claude/reply-streaming.txt")));
        let s = screen.clone();
        let _fake = Fake::install(move |_, cmd, _| if cmd.contains("capture-pane") { ok(&format!("@@CAP %6\n{}", s.borrow())) } else { ok("") });
        machine("live-wait", "local", json!([{ "id": "%6", "width": 100, "agent": { "kind": "claude", "pid": 7, "state": "working" } }])).borrow_mut().hold_polls();
        let w = watchers().get("live-wait", "%6");
        let phone = Rc::new(Phone::default());
        let sub: Sub = phone.clone();
        w.subscribe(sub);
        w.poll_screen().await;
        wait(200).await;
        assert!(live_of(&phone).is_some_and(|l| l.len() == 1));

        // the turn ends (no spinner) before the record lands: the reply stays meanwhile
        *screen.borrow_mut() = crate::test_support::fixture("screens/claude/reply-long.txt");
        registry().update_pane("live-wait", "%6", |p| {
            p.agent.as_mut().unwrap().state = inyon_protocol::AgentState::Idle;
        });
        w.poll_screen().await;
        wait(200).await;
        assert!(live_of(&phone).is_some_and(|l| l.len() == 1), "kept until its record");
        // the record comes in a snapshot, as Antigravity's and Gemini's do
        let base = Base::new("u", "t");
        let text = live_of(&phone).unwrap()[0].text.clone();
        w.publish_snapshot(vec![with_seq(base.with_uuid("a1").assistant("m1", None, inyon_protocol::AssistantBlock::Text { text }), 1)]);
        wait(200).await;
        assert_eq!(live_of(&phone), Some(vec![]));

        // a reply whose record never comes goes after a while
        *screen.borrow_mut() = crate::test_support::fixture("screens/claude/reply-streaming.txt");
        w.st.borrow_mut().items.clear();
        w.poll_screen().await;
        wait(200).await;
        assert!(live_of(&phone).is_some_and(|l| l.len() == 1));
        *screen.borrow_mut() = crate::test_support::fixture("screens/claude/reply-long.txt");
        w.poll_screen().await;
        wait(SCREEN_LIVE_WAIT_MS + 300).await;
        assert_eq!(live_of(&phone), Some(vec![]));
        watchers().stop("live-wait:%6");
    });
}

fn blank_codex_same_process() {
    let rt = machine(
        "new-agent-test", "local",
        json!([{ "id": "%5", "title": "work", "width": 100, "agent": { "kind": "codex", "pid": 100, "startedAt": 1000, "state": "idle" } }]),
    );
    let mut r = rt.borrow_mut();
    r.hold_polls();
    r.empty_codex.insert("%5".into());
}

#[test]
fn a_blank_codex_thread_discards_old_chat_even_when_the_process_is_unchanged() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        fresh_new_agent();
        let w = chat_of_first();
        w.st.borrow_mut().info.session_id = Some("other-panes-thread".into());
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        blank_codex_same_process();
        phone.got.borrow_mut().clear();
        w.sync();
        assert!(texts(&w).is_empty());
        assert!(w.info().session_id.is_none());
        assert!(w.info().transcript_path.is_none());
        assert!(phone.got.borrow().iter().any(|m| matches!(m, ServerMsg::ChatReset { items, .. } if items.is_empty())));
        watchers().stop(NEW_KEY);
    });
}

#[test]
fn a_known_blank_codex_id_discards_the_previous_threads_items_before_its_first_file() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        fresh_new_agent();
        let w = chat_of_first();
        let old = "00000000-0000-0000-0000-000000000001";
        let new = "00000000-0000-0000-0000-000000000002";
        w.st.borrow_mut().transcript = Some(format!("/sessions/rollout-{old}.jsonl"));
        // A screen update can publish the new ID before the watcher syncs.
        w.st.borrow_mut().info.session_id = Some(new.into());
        machine("new-agent-test", "local", json!([{ "id":"%5", "agent":{
            "kind":"codex", "pid":100, "startedAt":1000, "state":"idle", "sessionId":new
        }}])).borrow_mut().hold_polls();
        w.sync();
        assert!(texts(&w).is_empty());
        assert_eq!(w.info().session_id.as_deref(), Some(new));
        assert!(w.info().transcript_path.is_none());
        assert!(w.st.borrow().ready);
        watchers().stop(NEW_KEY);
    });
}

#[test]
fn reopening_a_blank_codex_thread_does_not_revive_parked_or_persisted_history() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        for from in ["recently closed", "saved copy"] {
            fresh_new_agent();
            chat_of_first().save();
            watchers().stop(NEW_KEY);
            if from == "saved copy" { WATCHERS.with(|w| w.parked.borrow_mut().shift_remove(NEW_KEY)); }
            blank_codex_same_process();
            assert_eq!((from, texts(&watchers().get("new-agent-test", "%5"))), (from, vec![]));
            watchers().stop(NEW_KEY);
        }
    });
}


#[test]
fn scrolling_a_codex_composer_never_replaces_the_full_app_draft() {
    run(|| async {
        let (_fake, w) = draft_box();
        let full = "first line\nsecond line\nlast line";
        set_draft(KEY, draft(full, now_ms() as f64, Some(full)));
        {
            let mut st = w.st.borrow_mut();
            st.screen.input_visible = Some(true);
            st.screen.draft = Some("last line".into());
            st.screen.draft_clipped = Some("start".into());
        }
        w.sync_draft_from_screen();
        assert_eq!(get_draft(KEY).unwrap().text, full);
        set_draft(KEY, Some(Draft { text: "first line".into(), source: DraftSource::Terminal,
            at: now_ms() as f64, mirrored: Some("first line".into()) }));
        w.sync_draft_from_screen();
        assert!(get_draft(KEY).is_none(), "discard an early native-paste prefix once the draft scrolls");
        set_draft(KEY, None);
        w.sync_draft_from_screen();
        assert!(get_draft(KEY).is_none(), "do not invent a complete draft from a terminal viewport");
        watchers().stop(KEY);
    });
}

#[test]
fn closing_the_page_keeps_a_slow_mirror_and_send_ledger_alive() {
    run(|| async {
        let (_fake, w) = draft_box();
        w.track_send("slow", "complete long text", false);
        w.st.borrow_mut().mirroring = Some(Deferred::new());
        watchers().stop_if_idle(KEY);
        assert!(watchers().peek(&w.host_id, &w.pane_id).is_some());
        assert_eq!(w.delivery("slow").unwrap().state, SendStatus::Sending);
        assert!(!w.st.borrow().stopped);
        w.st.borrow_mut().mirroring = None;
        watchers().stop_if_idle(KEY);
        assert!(watchers().peek(&w.host_id, &w.pane_id).is_none());
    });
}


#[test]
fn codex_startup_animation_clears_a_stale_terminal_draft_and_never_reintroduces_it() {
    run(|| async {
        let (_fake, w) = draft_box();
        let phone = Rc::new(Phone::default());
        w.subscribe(phone.clone());
        let stale = "Ask Codex to do anything \u{2801}\u{2802}".to_owned();
        set_draft(KEY, Some(Draft { text: stale.clone(), source: DraftSource::Terminal, at: 1.0, mirrored: Some(stale) }));
        let frames: Vec<Vec<String>> = serde_json::from_str(include_str!("../../../../fixtures/animations/codex-startup-particles.json")).unwrap();
        for frame in frames {
            w.st.borrow_mut().screen = crate::claude::screen::parse_screen(&frame, Some(200), AgentKind::Codex);
            w.sync_draft_from_screen();
            assert_eq!(get_draft(KEY), None);
        }
        assert!(phone.drafts().last().is_some_and(|(text, _)| text.is_empty()));
        assert!(phone.drafts().iter().all(|(text, _)| text.is_empty()));
        watchers().stop(KEY);
    });
}

#[test]
fn cleared_claude_title_survives_cursor_restore_and_repeated_native_saves() {
    run(|| async {
        let (_fake, w) = draft_box();
        {
            let mut st = w.st.borrow_mut();
            st.info.session_id = Some("clear-child".into());
            for row in [
                json!({"type":"custom-title","customTitle":"Old park"}),
                json!({"type":"derived-from","sessions":[{"type":"claude_code_session","via":"clear"}]}),
                json!({"type":"user","message":{"content":"San Diego weather?"}}),
            ] { normalize(&row, &mut st.meta, false); }
            st.meta = load_meta(&save_meta(&st.meta)).unwrap();
            normalize(&json!({"type":"custom-title","customTitle":"Old park"}), &mut st.meta, false);
        }
        assert_eq!(w.recorded_title("clear-child").as_deref(), Some("San Diego weather?"));
        assert_eq!(w.recorded_title("parent"), None);
        watchers().stop(KEY);
    });
}
