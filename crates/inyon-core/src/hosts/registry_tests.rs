//! The registry's tests: hosts/pairing, background, overview-change, opencode-status,
//! offline-alert and mode-while-asked .test.ts, and the overview test of node-update.test.ts.

use std::cell::RefCell;
use std::rc::Rc;

use inyon_protocol::{AgentPaneInfo, HostState, ScreenState, VERSION};
use serde_json::{json, Value};

use super::*;
use crate::hosts::host::ExecResult;
use crate::test_support::fake::{ok, Fake};
use crate::test_support::rt::{run, wait};
use crate::test_support::{assert_match, host, screen_fixture};

fn from<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

#[test]
fn overlapping_inventory_tasks_share_one_probe_and_schedule_one_followup() {
    run(|| async {
        let me = registry();
        let rt = runtime("single-probe", one_pane("single-probe", "idle", None));
        me.insert_runtime("single-probe", rt.clone());
        let fake = Fake::install(|_, _, _| ok(""));
        futures_util::future::join(me.poll(rt.clone()), me.poll(rt.clone())).await;
        assert_eq!(fake.cmds().iter().filter(|c| c.contains("@@HOST")).count(), 1,
            "a fired timer and an explicit refresh must not run two inventories");
        assert_eq!(rt.borrow().completed_polls, 1);
        assert!(rt.borrow().timer.as_ref().is_some_and(Timer::pending));
        rt.borrow_mut().stopped = true;
        crate::platform::rt::clear(&mut rt.borrow_mut().timer);
    });
}

#[test]
fn targeted_claude_identity_supersedes_older_inventory_but_not_a_replaced_process() {
    run(|| async {
        let me = registry();
        let rt = runtime("clear-native", one_pane("clear-native", "idle", None));
        let mut pr = ProbeResult::at_home("/home/u");
        pr.agent_procs.insert("%1".into(), crate::tmux::tmux::AgentProc {
            kind: AgentKind::Claude, pid: 7.0, started_at: 100.0, cwd: Some("/work".into()),
            resume: None, args: String::new(), pane_pid: 7.0, custom: None,
        });
        rt.borrow_mut().probe = Some(Rc::new(RefCell::new(pr)));
        me.insert_runtime("clear-native", rt.clone());
        let id = "11111111-1111-4111-8111-111111111111";
        Fake::install(move |_, cmd, _| {
            assert!(cmd.contains(".claude/sessions/7.json"), "only the owning process record is read");
            ok(&format!("{}\n@@PROCSTART kernel-start", json!({
                "pid":7,"startedAt":100000,"procStart":"kernel-start","sessionId":id,"cwd":"/work"
            })))
        });
        assert!(me.refresh_claude_identity("clear-native", "%1", 7).await.unwrap());
        assert_eq!(me.pane_agent("clear-native", "%1").unwrap().session_id.as_deref(), Some(id));
        assert!(discard_obsolete_inventory(&rt, 0), "a poll begun before /clear must not restore the old conversation");
        assert!(rt.borrow().poll_again);
        assert!(!discard_obsolete_inventory(&rt, 1), "fresh inventory may publish normally");
        assert!(me.refresh_claude_identity("clear-native", "%1", 7).await.unwrap(), "an unchanged identity is also freshly validated");
        me.update_pane("clear-native", "%1", |p| {
            let a = p.agent.as_mut().unwrap(); a.pid = 8; a.session_id = Some("replacement".into());
        });
        assert!(!me.refresh_claude_identity("clear-native", "%1", 7).await.unwrap());
        assert_eq!(me.pane_agent("clear-native", "%1").unwrap().session_id.as_deref(), Some("replacement"));
        assert_eq!(rt.borrow().identity_revision, 1);
    });
}

#[test]
fn confirmed_clear_ends_only_the_verified_conversations_turn() {
    run(|| async {
        let me = registry();
        let rt = runtime("clear-finished", one_pane("clear-finished", "working", None));
        me.insert_runtime("clear-finished", rt.clone());
        let a = me.pane_agent("clear-finished", "%1").unwrap();
        me.turn_goes_on("clear-finished", "%1");
        me.clear_completed("clear-finished", "%1", a.kind, a.pid + 1, a.session_id.as_deref());
        me.clear_completed("clear-finished", "%1", a.kind, a.pid, Some("other-session"));
        assert_eq!(me.pane_agent("clear-finished", "%1").unwrap().state, AgentState::Working);
        assert_eq!(rt.borrow().identity_revision, 0);
        me.clear_completed("clear-finished", "%1", a.kind, a.pid, a.session_id.as_deref());
        assert_eq!(me.pane_agent("clear-finished", "%1").unwrap().state, AgentState::Idle);
        assert!(discard_obsolete_inventory(&rt, 0));
        TURNS.with(|t| assert_eq!(t.borrow_mut().state(&turn_key("clear-finished", "%1"), Shown::Idle, "empty", None, now_ms()), Shown::Idle));
    });
}

#[test]
fn a_probe_timeout_does_not_hide_a_node_that_is_still_answering() {
    assert!(probe_timeout_while_live(HostStatus::Online, true, true, "Machine inventory: timed out"));
    assert!(!probe_timeout_while_live(HostStatus::Online, true, false, "timed out"), "an open but silent socket is insufficient");
    assert!(!probe_timeout_while_live(HostStatus::Online, false, true, "timed out"), "SSH reachability has no node proof");
    assert!(!probe_timeout_while_live(HostStatus::Connecting, true, true, "timed out"));
    assert!(!probe_timeout_while_live(HostStatus::Online, true, true, "permission denied"));
}

#[test]
fn node_inventory_recovers_promptly_with_bounded_serial_retries() {
    for interval in [4000, 20000] {
        assert_eq!((1..=5).map(|n| failed_probe_delay(true, n, interval)).collect::<Vec<_>>(), vec![1000, 2000, 4000, 5000, 5000]);
    }
    assert_eq!(failed_probe_delay(false, 1, 4000), 8000);
    assert_eq!(failed_probe_delay(false, 9, 4000), 20000);
}

#[test]
fn refreshing_chat_waits_for_its_fresh_poll_not_for_other_sessions_to_go_quiet() {
    run(|| async {
        let me = registry();
        let rt = runtime("refresh-busy", one_pane("refresh-busy", "working", None));
        rt.borrow_mut().polling = true;
        me.insert_runtime("refresh-busy", rt.clone());
        let producer = rt.clone();
        spawn(async move {
            wait(100).await;
            producer.borrow_mut().completed_polls += 1;
            // The first result predated the request; a newer poll must finish.
            wait(300).await;
            producer.borrow_mut().completed_polls += 1;
            // Other sessions keep requesting inventory, so the queue stays busy.
            producer.borrow_mut().poll_again = true;
        });
        let start = now_ms();
        me.refresh_one("refresh-busy", 6000).await;
        assert!((400..1000).contains(&(now_ms() - start)));
        assert!(rt.borrow().poll_again);
        rt.borrow_mut().stopped = true;
    });
}

#[test]
fn renames_and_metadata_do_not_make_live_status_look_stalled() {
    use crate::test_support::{sh, TempDir};
    let dir = TempDir::new("inyon-reporting-");
    let rows = [
        json!({"type":"user","timestamp":"2026-11-03T10:00:00Z","message":{"role":"user","content":"你好"}}),
        json!({"type":"assistant","timestamp":"2026-11-03T10:00:05Z","message":{"role":"assistant","content":[]}}),
        json!({"type":"system","subtype":"local_command","timestamp":"2026-11-03T11:00:00Z"}),
        json!({"type":"user","isMeta":true,"timestamp":"2026-11-03T11:00:00Z","message":{"role":"user","content":"The user named this session"}}),
        json!({"type":"user","timestamp":"2026-11-03T11:01:00Z","message":{"content":"<command-name>/rename</command-name>"}}),
        json!({"type":"progress","timestamp":"2026-11-03T11:02:00Z"}),
    ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    dir.write("with spaces.jsonl", &rows);
    let path = dir.path("with spaces.jsonl").to_string_lossy().into_owned();
    let cmd = reporting_activity_command(&[&path]);
    assert_eq!(sh(&cmd, None, &[]).1.trim(), format!("2026-11-03T10:00:05Z {path}"));
    // A real new prompt must still detect a status line which stopped updating.
    let next = json!({"type":"user","timestamp":"2026-11-03T11:03:00Z","message":{"role":"user","content":"今天天气怎么样？"}});
    dir.write("with spaces.jsonl", &format!("{rows}\n{next}\n"));
    assert_eq!(sh(&cmd, None, &[]).1.trim(), format!("2026-11-03T11:03:00Z {path}"));
}

// pairing.test.ts

#[test]
fn an_unused_pairing_token_stops_working_after_a_day_a_used_one_keeps_working() {
    let now = 1_791_000_000_000u64;
    let node: HostConfig = from(json!({ "id": "n", "name": "N", "kind": "node", "tokenHash": "h", "tokenIssuedAt": now - PAIR_TOKEN_MS - 1 }));
    assert!(token_expired(&node, now));
    assert!(!token_expired(&HostConfig { token_issued_at: Some(now - PAIR_TOKEN_MS + 60_000), ..node.clone() }, now));
    assert!(!token_expired(&HostConfig { paired_at: Some(now - 2 * PAIR_TOKEN_MS), ..node.clone() }, now));
    assert!(!token_expired(&HostConfig { kind: HostKind::Ssh, ..node }, now));
}

// background.test.ts

const WAS: (u32, Option<&str>) = (7, Some("1 shell, 1 agent"));

#[test]
fn what_the_footer_says_wins_and_a_bare_footer_clears_it() {
    assert_eq!(background_after(Some(Some("2 agents")), Some(WAS), 7).as_deref(), Some("2 agents"));
    assert_eq!(background_after(Some(None), Some(WAS), 7), None);
}

#[test]
fn a_hidden_footer_keeps_what_it_last_said() {
    assert_eq!(background_after(None, Some(WAS), 7).as_deref(), Some("1 shell, 1 agent"));
    assert_eq!(background_after(None, Some((7, None)), 7), None);
}

#[test]
fn another_process_in_the_pane_starts_clean() {
    assert_eq!(background_after(None, Some(WAS), 8), None);
    assert_eq!(background_after(None, None, 7), None);
}

// overview-change.test.ts

fn state(over: Value) -> HostState {
    let mut s = json!({
        "config": { "id": "box", "name": "Box", "kind": "node" },
        "status": "online",
        "integration": "installed",
        "tmux": "ok",
        "agents": ["claude"],
        "sessions": [{ "id": "$1", "name": "work", "attached": 0, "windows": [] }],
        "updatedAt": 1000,
        "lastSeen": 1000,
        "latencyMs": 40,
    });
    for (k, v) in over.as_object().unwrap() {
        if v.is_null() {
            s.as_object_mut().unwrap().shift_remove(k);
        } else {
            s[k] = v.clone();
        }
    }
    from(s)
}

#[test]
fn a_poll_that_only_moves_the_clock_sends_no_overview() {
    // every 4 s poll stamps a new lastSeen; the app only shows it once the machine is offline,
    // and the overview sent when it goes offline carries the latest one
    assert!(!overview_changed(&state(json!({})), &state(json!({ "updatedAt": 5000, "lastSeen": 5000, "latencyMs": 55 }))));
}

#[test]
fn anything_the_app_shows_still_goes_out() {
    assert!(overview_changed(&state(json!({})), &state(json!({ "status": "connecting", "lastSeen": 5000 }))));
    assert!(overview_changed(&state(json!({})), &state(json!({ "sessions": [] }))));
    assert!(overview_changed(&state(json!({})), &state(json!({ "agents": ["claude", "codex"] }))));
    // the first time a machine answers, "Offline" becomes possible at all
    assert!(overview_changed(&state(json!({ "lastSeen": null })), &state(json!({}))));
}

// opencode-status.test.ts

fn oc_pane(more: Value) -> AgentPaneInfo {
    let mut p = json!({ "kind": "opencode", "pid": 7, "state": "idle", "transcriptPath": "opencode://127.0.0.1:1/ses_a" });
    for (k, v) in more.as_object().unwrap() {
        p[k] = v.clone();
    }
    from(p)
}

fn sc(v: Value) -> ScreenState {
    from(v)
}

/// no catalogue is known for this host, so names come straight off the footer
fn status_host() -> Host {
    host(&format!("status-test-{}", crate::ids::random_uuid()), "ssh")
}

#[test]
fn a_visible_footer_sets_model_variant_and_agent_no_variant_means_the_default() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        let h = status_host();
        let mut info = oc_pane(json!({}));
        apply_open_code_screen(
            &mut info,
            &sc(json!({ "working": false, "width": 120, "model": "Space Bunny Free OpenCode", "effort": "high", "mode": "plan" })),
            &h.id(),
            &h,
            None,
        );
        assert_match(&info.status, json!({ "model": "Space Bunny Free", "effort": "high" }));
        assert_eq!(info.mode.as_deref(), Some("plan"));
        apply_open_code_screen(&mut info, &sc(json!({ "working": false, "width": 120, "model": "Big Pickle OpenCode", "mode": "build" })), &h.id(), &h, None);
        assert_match(&info.status, json!({ "model": "Big Pickle" }));
        assert_eq!(info.status.as_ref().unwrap().effort, None);
        assert_eq!(info.mode.as_deref(), Some("build"));
    });
}

#[test]
fn a_menu_or_question_hiding_the_footer_keeps_the_last_values_for_the_same_process_not_for_a_new_one() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        let h = status_host();
        let was = oc_pane(
            json!({ "mode": "plan", "status": { "model": "Space Bunny Free", "modelId": "opencode/space-bunny-free", "effort": "high", "contextSize": 1048576, "updatedAt": 1 } }),
        );
        let mut next = oc_pane(json!({}));
        apply_open_code_screen(
            &mut next,
            &sc(json!({ "working": false, "width": 120, "prompt": { "body": ["Permission required"], "options": [], "multi": false } })),
            &h.id(),
            &h,
            Some(&was),
        );
        assert_match(&next.status, json!({ "model": "Space Bunny Free", "modelId": "opencode/space-bunny-free", "effort": "high", "contextSize": 1048576 }));
        assert_eq!(next.mode.as_deref(), Some("plan"));
        let mut restarted = oc_pane(json!({ "pid": 8 }));
        apply_open_code_screen(&mut restarted, &sc(json!({ "working": false, "width": 120 })), &h.id(), &h, Some(&was));
        assert_eq!(restarted.status.as_ref().and_then(|s| s.model.clone()), None);
        assert_eq!(restarted.mode, None);
    });
}

#[test]
fn the_sidebars_context_and_cost_ride_along_and_a_later_footer_keeps_them() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        let h = status_host();
        let mut info = oc_pane(json!({}));
        apply_open_code_screen(
            &mut info,
            &sc(json!({ "working": false, "width": 160, "model": "Big Pickle OpenCode", "mode": "build", "contextUsed": 36898, "contextPct": 18, "costUsd": 0 })),
            &h.id(),
            &h,
            None,
        );
        assert_match(&info.status, json!({ "contextUsed": 36898, "contextPct": 18, "costUsd": 0 }));
        apply_open_code_screen(&mut info, &sc(json!({ "working": true, "width": 160, "model": "Big Pickle OpenCode", "mode": "build" })), &h.id(), &h, None);
        assert_match(&info.status, json!({ "contextUsed": 36898, "contextPct": 18, "model": "Big Pickle" }));
    });
}

// offline-alert.test.ts

const BASE: OfflineAlert = OfflineAlert { since: Some(1000), notified: false, now: 1000 + 61_000, held: false, held_until: 0, online: true };

#[test]
fn a_machine_gone_for_a_minute_is_reported_once() {
    assert!(offline_alert_due(BASE));
    assert!(!offline_alert_due(OfflineAlert { notified: true, ..BASE }));
    assert!(!offline_alert_due(OfflineAlert { now: 1000 + 30_000, ..BASE }));
}

#[test]
fn no_alert_while_the_phone_app_is_in_the_background_or_the_phone_has_no_network() {
    assert!(!offline_alert_due(OfflineAlert { held: true, ..BASE }));
    assert!(!offline_alert_due(OfflineAlert { online: false, ..BASE }));
}

#[test]
fn coming_back_to_the_app_starts_the_minute_over() {
    // the outage began while the app was hidden; the app came back 10 s ago
    assert!(!offline_alert_due(OfflineAlert { now: 500_000, held_until: 490_000, ..BASE }));
    assert!(offline_alert_due(OfflineAlert { now: 551_000, held_until: 490_000, ..BASE }));
}

/// A machine with one Claude pane in this state, and a runtime holding it.
fn one_pane(id: &str, agent: &str, background: Option<&str>) -> HostState {
    let mut a = json!({ "kind": "claude", "pid": 7, "state": agent });
    if let Some(b) = background {
        a["background"] = json!(b);
    }
    from(json!({
        "config": { "id": id, "name": "Box", "kind": "ssh" },
        "status": "online", "integration": "unknown", "tmux": "ok", "agents": [], "updatedAt": 0,
        "sessions": [{ "id": "$1", "name": "main", "attached": 0, "windows": [{ "id": "@1", "index": 0, "name": "w", "active": true, "activity": 0, "panes": [
            { "id": "%1", "index": 0, "active": true, "command": "claude", "cwd": "/", "title": "Fix login", "width": 100, "height": 30, "dead": false, "agent": a }
        ] }] }],
    }))
}

fn runtime(_id: &str, state: HostState) -> Rt {
    let h = Host::new(state.config.clone());
    Rc::new(RefCell::new(HostRuntime::new(h, state)))
}

/// The kinds of notifications for this machine, as they come.
fn notifications(id: &'static str) -> (Rc<RefCell<Vec<&'static str>>>, impl Fn()) {
    let got: Rc<RefCell<Vec<&'static str>>> = Rc::default();
    let g = got.clone();
    let off = registry().on(move |e| {
        if let RegistryEvent::Notify { host, kind, .. } = e {
            if host == id {
                g.borrow_mut().push(kind.as_str());
            }
        }
    });
    (got, off)
}

fn first_agent(s: &HostState) -> AgentPaneInfo {
    s.sessions[0].windows[0].panes[0].agent.clone().unwrap()
}

#[test]
fn back_from_an_outage_a_turn_that_finished_meanwhile_is_reported_and_a_waiting_question_is_not_repeated() {
    run(|| async {
        const ID: &str = "reconnect-test";
        let rt = runtime(ID, one_pane(ID, "working", None));
        let (got, off) = notifications(ID);
        let me = registry();
        let outage = |after: &str| {
            me.mark_down(&rt, HostStatus::Error, "gone");
            // while away nothing is known to be running
            assert_eq!(first_agent(&rt.borrow().state).state, AgentState::Unknown);
            let away = rt.borrow().state.clone();
            rt.borrow_mut().state = one_pane(ID, after, None);
            me.diff_notify(&rt, &away);
        };
        outage("idle");
        assert_eq!(*got.borrow(), ["done"]);
        rt.borrow_mut().state = one_pane(ID, "waiting", None);
        outage("waiting");
        assert_eq!(*got.borrow(), ["done"]);
        // a question that came up while away is still news
        rt.borrow_mut().state = one_pane(ID, "working", None);
        outage("waiting");
        assert_eq!(*got.borrow(), ["done", "waiting"]);
        off();
    });
}

#[test]
fn a_turn_that_ends_with_agents_still_running_is_reported_finished_once_they_are_done() {
    run(|| async {
        const ID: &str = "bg-test";
        let rt = runtime(ID, one_pane(ID, "working", None));
        let mut p = mode_probe(5000.0);
        p.keys_at.insert("%1".into(), 4999.0);
        rt.borrow_mut().probe = Some(Rc::new(RefCell::new(p)));
        let (got, off) = notifications(ID);
        let me = registry();
        // the grace after the last agent is gone, shortened for the test
        let grace = me.done_grace.get();
        me.done_grace.set(20);
        let settle = || wait(40);
        let step = |agent: &str, background: Option<&str>| {
            let prev = rt.borrow().state.clone();
            rt.borrow_mut().state = one_pane(ID, agent, background);
            me.diff_notify(&rt, &prev);
        };
        // the main turn ends, but a subagent and a shell are still going
        step("idle", Some("1 shell, 1 agent"));
        assert!(got.borrow().is_empty());
        step("idle", Some("1 agent"));
        assert!(got.borrow().is_empty());
        step("idle", None);
        // not at once: when a subagent reports back, the main turn often goes on a moment later
        assert!(got.borrow().is_empty());
        // the timer looks the pane up in the registry, as the TS one reads rt.state
        settle().await;
        assert_eq!(*got.borrow(), ["done"]);
        // a new turn while an agent runs: the finish belongs to that turn's end
        step("working", Some("1 agent"));
        step("working", None);
        step("idle", None);
        assert_eq!(*got.borrow(), ["done", "done"]);
        // the agent is gone, Claude picks the result up within the grace: one finish, at the real end
        step("working", Some("1 agent"));
        step("idle", Some("1 agent"));
        step("idle", None);
        step("working", None);
        settle().await;
        assert_eq!(*got.borrow(), ["done", "done"]);
        step("idle", None);
        assert_eq!(*got.borrow(), ["done", "done", "done"]);
        // a question still comes through while agents run, and a plain turn still finishes as before
        step("working", Some("1 agent"));
        step("waiting", Some("1 agent"));
        step("working", Some("1 agent"));
        step("idle", Some("1 agent"));
        step("working", None);
        step("idle", None);
        assert_eq!(*got.borrow(), ["done", "done", "done", "waiting", "done"]);
        me.done_grace.set(grace);
        off();
    });
}

#[test]
fn the_companions_turn_ends_as_its_own_event_even_when_typed_at_in_tmux() {
    run(|| async {
        const ID: &str = "companion-test";
        let with_mark = |agent: &str| {
            let mut s = one_pane(ID, agent, None);
            s.sessions[0].windows[0].panes[0].companion = Some(true);
            s
        };
        let rt = runtime(ID, with_mark("working"));
        let (got, off) = notifications(ID);
        type Done = Vec<(String, Option<String>)>;
        let done: Rc<RefCell<Done>> = Rc::default();
        let d = done.clone();
        let off2 = registry().on(move |e| {
            if let RegistryEvent::CompanionDone { host, pane, failure } = e {
                if host == ID {
                    d.borrow_mut().push((pane.clone(), failure.clone()));
                }
            }
        });
        let mut p = mode_probe(5000.0);
        p.keys_at.insert("%1".into(), 4990.0);
        rt.borrow_mut().probe = Some(Rc::new(RefCell::new(p)));
        let me = registry();
        let step = |agent: &str| {
            let prev = rt.borrow().state.clone();
            rt.borrow_mut().state = with_mark(agent);
            me.diff_notify(&rt, &prev);
        };
        step("idle");
        assert_eq!(*done.borrow(), [("%1".to_owned(), None)]);
        // no "finished" notice for it; a question it asks still is one
        assert!(got.borrow().is_empty());
        step("waiting");
        assert_eq!(*got.borrow(), ["waiting"]);
        off();
        off2();
    });
}

#[test]
fn recent_terminal_input_does_not_suppress_completion_or_waiting_notifications() {
    run(|| async {
        const ID: &str = "typing-test";
        let (got, off) = notifications(ID);
        let me = registry();
        for kind in [AgentKind::Claude, AgentKind::Codex, AgentKind::Antigravity] {
            got.borrow_mut().clear();
            let state = |agent: &str| {
                let mut s = one_pane(ID, agent, None);
                s.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().kind = kind;
                s
            };
            let rt = runtime(ID, state("working"));
            let mut p = mode_probe(5000.0);
            p.keys_at.insert("%1".into(), 4999.0);
            rt.borrow_mut().probe = Some(Rc::new(RefCell::new(p)));
            let step = |agent: &str| {
                let prev = rt.borrow().state.clone();
                rt.borrow_mut().state = state(agent);
                me.diff_notify(&rt, &prev);
            };
            step("idle");
            assert_eq!(*got.borrow(), ["done"], "{kind:?}: a short reply must notify");
            step("idle");
            assert_eq!(*got.borrow(), ["done"], "idle refresh must not duplicate");
            step("working");
            step("waiting");
            step("working");
            step("idle");
            assert_eq!(*got.borrow(), ["done", "waiting", "done"], "{kind:?}: every turn notifies");
        }
        off();
    });
}

// mode-while-asked.test.ts

const MODE_ID: &str = "mode-test";

fn rule() -> String {
    "─".repeat(100)
}

fn idle(footer: &str) -> String {
    let r = rule();
    format!("● Done.\n{r}\n❯ \n{r}\n  {footer}")
}

fn mode_sessions() -> Vec<SessionInfo> {
    from(json!([{ "id": "$1", "name": "work", "attached": 0, "windows": [{ "id": "@1", "index": 0, "name": "claude", "active": true, "activity": 0, "panes": [
        { "id": "%9", "index": 0, "active": true, "command": "claude", "cwd": "/w", "title": "claude", "width": 100, "height": 30, "dead": false }
    ] }] }]))
}

fn mode_probe(now: f64) -> ProbeResult {
    let mut agent_procs = IndexMap::new();
    agent_procs.insert(
        "%9".to_owned(),
        AgentProc { kind: AgentKind::Claude, pid: 7.0, started_at: now - 100.0, cwd: Some("/w".into()), resume: None, args: "claude".into(), pane_pid: 7.0, custom: None },
    );
    ProbeResult {
        hostname: "box".into(),
        home: String::new(),
        os: "Linux".into(),
        now,
        latency_ms: 1.0,
        tmux: TmuxProbe::Ok,
        integration: IntegrationState::Missing,
        sessions: mode_sessions(),
        agent_procs,
        hook_panes: IndexMap::new(),
        status_panes: IndexMap::new(),
        account: None,
        compact_panes: IndexMap::new(),
        installed: vec![],
        signed_in: vec![],
        agy_conversations: IndexMap::new(),
        agy_full_transcripts: Default::default(),
        codex_threads: IndexMap::new(),
        agy_status: IndexMap::new(),
        agy_titles: IndexMap::new(),
        agy_integration: None,
        hooked: vec![],
        machine_kind: None,
        keys_at: Default::default(),
        unwatched: Default::default(),
        claude_parked: Default::default(),
    }
}

#[test]
fn antigravity_hooks_require_the_foreground_conversation_not_just_the_pane() {
    let mut probe = mode_probe(1000.0);
    probe.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Antigravity;
    probe.agy_conversations.insert(7, "current".into());
    for (conversation, root, accepted) in [
        (Some("current"), Some("current"), true),
        (Some("current"), None, true),
        (Some("other"), Some("other"), false),
        (Some("child"), Some("current"), false),
        (Some("current"), Some("other"), false),
        (None, Some("current"), false),
        (None, None, false),
    ] {
        probe.hook_panes.insert("%9".into(), HookPaneState {
            pane: "%9".into(), ts: 1000.0, agent: Some(AgentKind::Antigravity), event: Some("PreInvocation".into()),
            data: json!({"conversationId":conversation,"rootConversationId":root}),
        });
        assert_eq!(live_hook(&probe, "%9").is_some(), accepted, "{conversation:?}, {root:?}");
    }
    probe.hook_panes.get_mut("%9").unwrap().data = json!({"conversationId":"current"});
    probe.hook_panes.get_mut("%9").unwrap().ts = 800.0;
    assert!(live_hook(&probe, "%9").is_none(), "an old process's event remains stale");
    probe.hook_panes.get_mut("%9").unwrap().ts = 1000.0;
    probe.agy_conversations.clear();
    assert!(live_hook(&probe, "%9").is_none(), "no identity means no trusted hook");
}

#[test]
fn antigravity_native_title_overrides_stale_shell_title_and_acknowledges_rename() {
    run(|| async {
        let b = ModeBox::new();
        b.draw("San Diego itinerary ready.\n────────────────────\n>\n────────────────────\n? for shortcuts    accept-edits · Gemini 4 Hydrogen · high");
        for title_source in ["record", "status", "foreign"] {
            let now = now_ms() as f64 / 1000.0;
            let mut probe = mode_probe(now);
            probe.home = "/home/test".into();
            probe.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Antigravity;
            probe.agy_conversations.insert(7, "current".into());
            probe.sessions[0].windows[0].panes[0].title = "old-hostname".into();
            if title_source == "record" {
                probe.agy_titles.insert("current".into(), "San Diego".into());
            } else {
                probe.agy_titles.insert("other".into(), "San Diego".into());
                probe.agy_status.insert("%9".into(), crate::tmux::tmux::AgyStatusPane {
                    ts: now,
                    data: json!({"conversation_id":if title_source == "status" { "current" } else { "other" },
                        "conversation_title":"San Diego"}),
                });
            }
            crate::hosts::names::set_session_name(MODE_ID, "current", "San Diego", Some("old-hostname"), Some(AgentKind::Antigravity));
            let request = pending_name(MODE_ID, Some("current")).unwrap();
            assert!(crate::hosts::names::claim_pending_name(MODE_ID, "current", &request));
            let pr = Rc::new(RefCell::new(probe));
            b.rt.borrow_mut().probe = Some(pr.clone());
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            let p = pr.borrow().sessions[0].windows[0].panes[0].clone();
            assert_eq!(p.agent.as_ref().unwrap().session_id.as_deref(), Some("current"));
            assert_eq!(p.title, if title_source == "foreign" { "old-hostname" } else { "San Diego" });
            assert_eq!(pending_name(MODE_ID, Some("current")).is_some(), title_source == "foreign");
            assert_eq!(p.label.is_some(), title_source == "foreign", "only unconfirmed names use an overlay");
        }
    });
}

#[test]
fn antigravity_foreign_invocations_do_not_toggle_idle_or_repeat_completion() {
    run(|| async {
        let b = ModeBox::new();
        b.draw("San Diego itinerary ready.\n────────────────────\n>\n────────────────────\n? for shortcuts    accept-edits · Gemini 4 Neon · high");
        let now = now_ms() as f64 / 1000.0;
        let (got, off) = notifications(MODE_ID);
        // Reproduce an idle foreground agent while another conversation keeps
        // overwriting its pane hook file. Then verify a genuine turn still alerts.
        let samples = [
            ("other", "PreInvocation", AgentState::Idle),
            ("other", "Stop", AgentState::Idle),
            ("child", "PreInvocation", AgentState::Idle),
            ("child", "Stop", AgentState::Idle),
            ("current", "PreInvocation", AgentState::Working),
            ("other", "Stop", AgentState::Working),
            ("current", "Stop", AgentState::Idle),
            ("other", "PreInvocation", AgentState::Idle),
            ("other", "Stop", AgentState::Idle),
        ];
        for (i, (conversation, event, expected)) in samples.into_iter().enumerate() {
            let mut probe = mode_probe(now);
            probe.home = "/home/test".into();
            probe.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Antigravity;
            probe.agy_conversations.insert(7, "current".into());
            probe.hook_panes.insert("%9".into(), HookPaneState {
                pane: "%9".into(), ts: now + i as f64, agent: Some(AgentKind::Antigravity), event: Some(event.into()),
                data: json!({"conversationId":conversation,"rootConversationId":if conversation == "child" {"current"} else {conversation}}),
            });
            let pr = Rc::new(RefCell::new(probe));
            let prev = b.rt.borrow().state.clone();
            b.rt.borrow_mut().probe = Some(pr.clone());
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            b.rt.borrow_mut().state.sessions = pr.borrow().sessions.clone();
            assert_eq!(first_agent(&b.rt.borrow().state).state, expected, "sample {i}: {conversation}/{event}");
            registry().diff_notify(&b.rt, &prev);
            // The fast screen-refresh path must apply the identical identity guard.
            b.refresh().await;
            assert_eq!(first_agent(&b.rt.borrow().state).state, expected, "screen refresh {i}");
            assert_eq!(got.borrow().len(), usize::from(i >= 6), "notification count at {i}");
        }
        assert_eq!(*got.borrow(), ["done"]);
        off();
    });
}

#[test]
fn antigravity_resume_drops_the_previous_turn_without_a_completion_alert() {
    run(|| async {
        const ID: &str = "agy-resume-notifications";
        let mut prev = one_pane(ID, "working", None);
        let a = prev.sessions[0].windows[0].panes[0].agent.as_mut().unwrap();
        a.kind = AgentKind::Antigravity;
        a.session_id = Some("old".into());
        let rt = runtime(ID, prev.clone());
        let host = rt.borrow().host.clone();
        let (got, off) = notifications(ID);
        let was = first_agent(&prev);
        TURNS.with(|t| t.borrow_mut().start(&turn_key(ID, "%1"), now_ms()));
        let mut pane = prev.sessions[0].windows[0].panes[0].clone();
        pane.agent.as_mut().unwrap().session_id = Some("new".into());
        let lines = screen_fixture("antigravity", "idle");
        let screen = crate::claude::screen::parse_screen(&lines, Some(100), AgentKind::Antigravity);
        apply_screen(&mut pane, screen, &host, &lines, None, Some(&was), None);
        assert_eq!(pane.agent.as_ref().unwrap().state, AgentState::Idle, "no previous conversation's working latch");
        rt.borrow_mut().state.sessions[0].windows[0].panes[0] = pane;
        registry().diff_notify(&rt, &prev);
        assert!(got.borrow().is_empty(), "switching to a completed history is not a new completion");
        // A real turn in the selected conversation must still report its completion.
        let mut working = rt.borrow().state.clone();
        working.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().state = AgentState::Working;
        registry().diff_notify(&rt, &working);
        assert_eq!(*got.borrow(), ["done"]);
        off();
    });
}

#[test]
fn agy_background_footer_holds_completion_until_tasks_and_followup_turn_finish() {
    run(|| async {
        const ID: &str = "agy-background-handoff";
        let mut state = one_pane(ID, "working", None);
        state.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().kind = AgentKind::Antigravity;
        let rt = runtime(ID, state);
        let host = rt.borrow().host.clone();
        let (got, off) = notifications(ID);
        let me = registry();
        let grace = me.done_grace.get();
        me.done_grace.set(20);
        let screen_step = |count: usize| {
            let prev = rt.borrow().state.clone();
            let was = first_agent(&prev);
            let mut pane = prev.sessions[0].windows[0].panes[0].clone();
            let footer = if count == 0 { String::new() } else { format!(" · {count} task(s) · /tasks") };
            let lines: Vec<String> = format!("Route check ready.\n────────────────────\n>\n────────────────────\n? for shortcuts    Orchestrator · Gemini 4 Neon · high{footer}").lines().map(str::to_owned).collect();
            let sc = crate::claude::screen::parse_screen(&lines, Some(200), AgentKind::Antigravity);
            apply_screen(&mut pane, sc, &host, &lines, None, Some(&was), None);
            rt.borrow_mut().state.sessions[0].windows[0].panes[0] = pane;
            me.diff_notify(&rt, &prev);
        };
        screen_step(2);
        assert_eq!(first_agent(&rt.borrow().state).background.as_deref(), Some("2 background tasks"));
        assert!(got.borrow().is_empty());
        screen_step(1);
        assert!(got.borrow().is_empty());
        screen_step(0);
        assert!(got.borrow().is_empty(), "background completion needs a handoff grace");
        let prev = rt.borrow().state.clone();
        rt.borrow_mut().state.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().state = AgentState::Working;
        me.diff_notify(&rt, &prev);
        wait(40).await;
        assert!(got.borrow().is_empty(), "the followup turn cancels premature completion");
        screen_step(0);
        assert_eq!(*got.borrow(), ["done"]);
        me.done_grace.set(grace);
        off();
    });
}

#[test]
fn antigravity_navigation_is_not_an_approval_notification() {
    run(|| async {
        let b = ModeBox::new();
        let (got, off) = notifications(MODE_ID);
        for name in ["idle", "resume", "idle", "model-menu", "idle", "rewind", "idle", "approval"] {
            b.draw(&screen_fixture("antigravity", name).join("\n"));
            let mut probe = mode_probe(now_ms() as f64 / 1000.0);
            probe.home = "/home/test".into();
            probe.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Antigravity;
            probe.agy_conversations.insert(7, "current".into());
            let pr = Rc::new(RefCell::new(probe));
            let prev = b.rt.borrow().state.clone();
            b.rt.borrow_mut().probe = Some(pr.clone());
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            b.rt.borrow_mut().state.sessions = pr.borrow().sessions.clone();
            registry().diff_notify(&b.rt, &prev);
            if name != "idle" {
                assert_eq!(first_agent(&b.rt.borrow().state).state, AgentState::Waiting, "{name} remains interactive");
            }
            assert_eq!(got.borrow().len(), usize::from(name == "approval"), "{name}");
        }
        assert_eq!(*got.borrow(), ["waiting"]);
        off();
    });
}

/// One Claude pane on a machine whose screen is whatever the test last drew.
struct ModeBox {
    screen: Rc<RefCell<String>>,
    rt: Rt,
    _fake: Rc<Fake>,
}

impl ModeBox {
    fn new() -> ModeBox {
        let screen: Rc<RefCell<String>> = Rc::default();
        let s = screen.clone();
        let fake = Fake::install(move |_, cmd, _| ok(&if cmd.contains("@@CAP") { format!("@@CAP %9\n{}\n", s.borrow()) } else { String::new() }));
        let state: HostState = from(
            json!({ "config": { "id": MODE_ID, "name": "Box", "kind": "ssh" }, "status": "online", "integration": "missing", "tmux": "ok", "agents": [], "sessions": mode_sessions(), "updatedAt": 0 }),
        );
        let rt = runtime(MODE_ID, state);
        registry().insert_runtime(MODE_ID, rt.clone());
        ModeBox { screen, rt, _fake: fake }
    }

    fn draw(&self, s: &str) {
        *self.screen.borrow_mut() = s.to_owned();
    }

    fn mode(&self) -> Option<String> {
        registry().find_pane(MODE_ID, "%9").and_then(|f| f.pane.agent).and_then(|a| a.mode)
    }

    /// The 4 s poll: a fresh read of every agent pane.
    async fn poll(&self) -> Option<String> {
        let pr = Rc::new(RefCell::new(mode_probe(now_ms() as f64 / 1000.0)));
        self.rt.borrow_mut().probe = Some(pr.clone());
        registry().annotate_agents(&self.rt, &pr).await.unwrap();
        self.rt.borrow_mut().state.sessions = pr.borrow().sessions.clone();
        self.mode()
    }

    /// The quick re-read after the pane printed something.
    async fn refresh(&self) -> Option<String> {
        self.rt.borrow_mut().dirty.insert("%9".into());
        registry().flush_dirty(&self.rt).await;
        self.mode()
    }
}

fn asking() -> String {
    screen_fixture("claude", "permission-prompt").join("\n")
}

#[test]
fn output_during_inventory_is_deferred_instead_of_dropped() {
    run(|| async {
        let b = ModeBox::new();
        b.draw(&idle("? for shortcuts"));
        b.poll().await; // discover the agent before exercising its output-only path
        b.draw(&asking());
        b.rt.borrow_mut().polling = true;
        b.refresh().await;
        assert!(b.rt.borrow().dirty.contains("%9"));
        assert!(b.rt.borrow().dirty_timer.is_some());
        b.rt.borrow_mut().polling = false;
        wait(700).await;
        assert!(b.rt.borrow().dirty.is_empty());
        assert!(b.rt.borrow().dirty_timer.is_none());
        assert_eq!(registry().pane_agent(MODE_ID, "%9").unwrap().state, AgentState::Waiting);
    });
}

#[test]
fn while_claude_asks_the_poll_and_a_refresh_both_keep_the_mode_its_footer_showed_last() {
    run(|| async {
        let b = ModeBox::new();
        b.draw(&idle("⏵⏵ accept edits on (shift+tab to cycle)"));
        assert_eq!(b.poll().await.as_deref(), Some("accept edits"));
        b.draw(&asking());
        assert_eq!(b.poll().await.as_deref(), Some("accept edits"));
        assert_eq!(b.refresh().await.as_deref(), Some("accept edits"));
        assert_eq!(b.poll().await.as_deref(), Some("accept edits"));
    });
}

#[test]
fn once_the_footer_shows_again_without_a_mode_both_say_there_is_none() {
    run(|| async {
        let b = ModeBox::new();
        b.draw(&idle("⏵⏵ accept edits on (shift+tab to cycle)"));
        assert_eq!(b.poll().await.as_deref(), Some("accept edits"));
        b.draw(&idle("? for shortcuts"));
        assert_eq!(b.refresh().await, None);
        assert_eq!(b.poll().await, None);
    });
}

#[test]
fn a_footer_naming_another_mode_wins_over_the_one_kept() {
    run(|| async {
        let b = ModeBox::new();
        b.draw(&idle("⏵⏵ accept edits on (shift+tab to cycle)"));
        b.poll().await;
        b.draw(&asking());
        b.refresh().await;
        b.draw(&idle("⏸ plan mode on (shift+tab to cycle)"));
        assert_eq!(b.refresh().await.as_deref(), Some("plan"));
        assert_eq!(b.poll().await.as_deref(), Some("plan"));
    });
}

// node-update.test.ts: "the overview carries the update state"

#[test]
fn the_overview_carries_the_update_state() {
    crate::test_support::rt::run(|| async {
        let add: HostState = from(
            json!({ "config": { "id": "ov", "name": "ov", "kind": "node" }, "status": "online", "integration": "unknown", "tmux": "ok", "agents": [], "sessions": [], "updatedAt": 0, "nodeVersion": "0.3.0" }),
        );
        registry().insert_runtime("ov", runtime("ov", add));
        let got = registry().overview().into_iter().find(|h| h.config.id == "ov").and_then(|h| h.node_update);
        registry().hosts.borrow_mut().shift_remove("ov");
        assert_eq!(serde_json::to_value(got).unwrap(), json!({ "latest": VERSION, "supported": true }));
    });
}

// Not in the TS tests: the hook log is followed while the integration is installed.

#[test]
fn the_hook_log_is_followed_and_each_event_goes_to_listeners() {
    run(|| async {
        let fake = Fake::install(|_, _, _| ok(""));
        let mut s = one_pane("events-test", "idle", None);
        s.config.kind = HostKind::Local;
        let rt = runtime("events-test", s);
        let got: Rc<RefCell<Vec<(String, Value)>>> = Rc::default();
        let g = got.clone();
        let off = registry().on(move |e| {
            if let RegistryEvent::Hook { host, pane, event } = e {
                if host == "events-test" {
                    g.borrow_mut().push((pane.clone(), event.clone()));
                }
            }
        });
        registry().watch_events(&rt).unwrap();
        let stream = fake.streams.borrow()[0].clone();
        assert_eq!(stream.host, "events-test");
        assert!(stream.cmd.ends_with(r#"&& exec tail -n0 -F "$HOME/.inyon/events.jsonl" 2>/dev/null"#), "{}", stream.cmd);
        stream.line(r#"{"pane":"%1","data":{"hook_event_name":"Stop"}}"#);
        stream.line("not json");
        stream.line(r#"{"data":{}}"#);
        assert_eq!(*got.borrow(), [("%1".to_owned(), json!({ "hook_event_name": "Stop" }))]);
        // once it ends, the next poll starts it again
        rt.borrow().events.clone().unwrap().kill();
        wait(1).await;
        assert!(rt.borrow().events.is_none());
        off();
    });
}

// ---------- saving the machine list (review) ----------

/// A disk that's full: every record read is there, no record can be written.
struct FullDisk;

impl crate::platform::store::Store for FullDisk {
    fn get(&self, _key: &str) -> Option<Value> {
        None
    }
    fn set(&self, _key: &str, _value: &Value) -> Result<(), String> {
        Err("ENOSPC: no space left on device".into())
    }
    fn del(&self, _key: &str) {}
    fn keys(&self, _prefix: &str) -> Vec<String> {
        vec![]
    }
}

#[test]
fn a_machine_list_that_cant_be_saved_fails_the_change_that_needed_it() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok(""));
        crate::test_support::machine("n", "node", json!([])).borrow_mut().hold_polls();
        crate::platform::store::use_store(Rc::new(FullDisk));
        let full = |r: HubResult<()>| assert_eq!(r.unwrap_err().message, "ENOSPC: no space left on device");
        full(registry().note("n", |c| c.name = "Renamed".into()));
        full(registry().set_node_token("n", "h2"));
        full(registry().mark_paired("n"));
        full(registry().set_keep_integration("n", false));
        full(registry().add(from(json!({ "id": "b", "name": "B", "kind": "ssh", "target": "b" })), true));
        // as in the TS: the machine is in the list, but nothing polls it or tells the app
        assert!(registry().get("b").is_some());
        full(registry().remove("b", true));
        full(registry().update("n", |c| c.name = "Again".into()));
    });
}

#[test]
fn the_cores_state_used_off_its_thread_is_caught_in_debug_builds() {
    let uses: [(&str, fn()); 4] = [
        ("the registry", || drop(registry())),
        ("the watchers", || drop(crate::claude::watcher::watchers().peek("h", "%1"))),
        ("the drafts", || drop(crate::claude::drafts::get_draft("h:%1"))),
        ("the store", || drop(crate::platform::store::kv::get_value("hosts"))),
    ];
    for (what, used) in uses {
        // a thread with no runtime: an HTTP worker, say, that should have handed the work over
        let caught = std::thread::spawn(used).join().is_err();
        assert_eq!(caught, cfg!(debug_assertions), "{what}");
    }
}

#[test]
fn the_tests_fake_machine_answers_on_a_later_turn_as_a_real_one_does() {
    run(|| async {
        let _fake = Fake::install(|_, _, _| ok("x"));
        let h = host("f", "local");
        let mut answer = Box::pin(h.run("echo x"));
        assert!(futures_util::FutureExt::now_or_never(&mut answer).is_none());
        assert_eq!(answer.await.unwrap().stdout, "x");
    });
}

// saving.test.ts

#[test]
fn a_machines_latest_sessions_are_saved_before_closing_even_inside_the_15_s_limit() {
    run(|| async {
        let state: HostState = from(json!({
            "config": { "id": "snap-test", "name": "snap", "kind": "ssh", "target": "me@x" },
            "status": "online", "integration": "unknown", "tmux": "ok", "sessions": [{ "id": "$1", "name": "new one", "attached": 0, "windows": [] }], "agents": [], "updatedAt": 1,
        }));
        // saved a moment ago, before "new one" was started: the limit holds the newer look back
        let rt = runtime("snap-test", state);
        rt.borrow_mut().saved_snapshot = Some("[]".into());
        rt.borrow_mut().saved_at = Some(now_ms());
        registry().insert_runtime("snap-test", rt);
        registry().save_all();
        let saved: Value = kv::get("snapshots/snap-test").unwrap();
        let names: Vec<&str> = saved["sessions"].as_array().unwrap().iter().filter_map(|s| s["name"].as_str()).collect();
        assert_eq!(names, ["new one"]);
        registry().hosts.borrow_mut().shift_remove("snap-test");
        kv::del("snapshots/snap-test");
    });
}

#[test]
fn a_machine_lists_each_accounts_limits_while_they_are_fresh() {
    use inyon_protocol::{Num, RateWindow};
    let w = |pct: f64| Some(RateWindow { pct: Num(pct), resets_at: None });
    let now = 100 * 60_000;
    let claude = Usage {
        u: AccountUsage { five_hour: w(30.0), seven_day: w(60.0), at: now - 1000, error: None, plan: Some("Max 20x".into()) },
        account: Some("acct-a".into()),
        ok_at: Some(now - 1000),
    };
    let codex = |at: u64, five: Option<RateWindow>| CodexLimits {
        limits: Some(AccountLimits { kind: AgentKind::Codex, five_hour: five, seven_day: None, plan: Some("plus".into()), credits: None, resets: Some(1), updated_at: at }),
        at,
    };
    let got = limits_list(Some(&claude), Some("acct-a"), Some(&codex(now - 2000, w(41.0))), now).unwrap();
    assert_eq!(
        got.iter().map(|l| (l.kind, l.five_hour.clone(), l.plan.as_deref(), l.updated_at)).collect::<Vec<_>>(),
        [(AgentKind::Claude, w(30.0), Some("Max 20x"), now - 1000), (AgentKind::Codex, w(41.0), Some("plus"), now - 2000),]
    );
    // Claude signed in to another account since, Codex's reading 25 minutes old: nothing to show
    assert_eq!(limits_list(Some(&claude), Some("acct-b"), Some(&codex(now - 25 * 60_000, w(41.0))), now), None);
    // a Codex plan with no 5-hour or weekly window (the free plan's is 30 days) isn't listed
    assert_eq!(limits_list(None, None, Some(&codex(now, None)), now), None);
}

// stopped notices

#[test]
fn a_turn_that_stops_on_a_rate_limit_shows_why_and_when_the_full_limit_resets() {
    run(|| async {
        let b = ModeBox::new();
        b.draw(&idle("? for shortcuts"));
        let now = now_ms() as f64 / 1000.0;
        let usage = |account: Option<&str>| {
            Some(Usage {
                u: AccountUsage { five_hour: Some(RateWindow { pct: 100.0.into(), resets_at: Some((now + 7200.0).into()) }), ..Default::default() },
                account: account.map(str::to_owned),
                ok_at: Some(now_ms()),
            })
        };
        b.rt.borrow_mut().usage = usage(None);
        let poll = |data: Value| {
            let mut p = mode_probe(now);
            p.hook_panes.insert("%9".into(), HookPaneState { pane: "%9".into(), ts: now - 1.0, data, ..Default::default() });
            let pr = Rc::new(RefCell::new(p));
            b.rt.borrow_mut().probe = Some(pr.clone());
            let rt = b.rt.clone();
            async move {
                registry().annotate_agents(&rt, &pr).await.unwrap();
                rt.borrow_mut().state.sessions = pr.borrow().sessions.clone();
                registry().find_pane(MODE_ID, "%9").and_then(|f| f.pane.agent).and_then(|a| a.failure)
            }
        };
        let f = poll(json!({ "hook_event_name": "StopFailure", "error": "rate_limit" })).await.unwrap();
        assert_eq!(f.error, "rate_limit");
        assert_eq!(f.resets_at, Some((now + 7200.0) as u64));
        // limits read for an account signed out of since don't give the reset
        b.rt.borrow_mut().usage = usage(Some("someone-else"));
        let f = poll(json!({ "hook_event_name": "StopFailure", "error": "rate_limit" })).await.unwrap();
        assert_eq!((f.error.as_str(), f.resets_at), ("rate_limit", None));
        b.rt.borrow_mut().usage = usage(None);
        // the next prompt clears it
        assert_eq!(poll(json!({ "hook_event_name": "UserPromptSubmit" })).await, None);
        assert_eq!(poll(json!({ "hook_event_name": "Stop" })).await, None);
    });
}

#[test]
fn the_alert_for_a_turn_that_stopped_on_an_error_says_so_instead_of_finished() {
    run(|| async {
        const ID: &str = "stopped-test";
        let rt = runtime(ID, one_pane(ID, "working", None));
        let bodies: Rc<RefCell<Vec<String>>> = Rc::default();
        let g = bodies.clone();
        let off = registry().on(move |e| {
            if let RegistryEvent::Notify { host, body, .. } = e {
                if host == ID {
                    g.borrow_mut().push(body.clone());
                }
            }
        });
        let me = registry();
        let step = |agent: &str, failure: Option<Value>| {
            let prev = rt.borrow().state.clone();
            let mut s = one_pane(ID, agent, None);
            if let Some(f) = failure {
                s.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().failure = Some(serde_json::from_value(f).unwrap());
            }
            rt.borrow_mut().state = s;
            me.diff_notify(&rt, &prev);
        };
        step("idle", Some(json!({ "error": "authentication_failed" })));
        step("working", None);
        step("idle", None);
        assert_eq!(*bodies.borrow(), ["Claude Code stopped: signed out", "Claude Code finished"]);
        off();
    });
}

/// Quick answers only for a question the overview's one line holds whole: never a heredoc you
/// can't see, which a notification's Yes would approve.
#[test]
fn quick_answers_come_only_with_a_whole_question() {
    let claude = |name: &str| crate::claude::screen::parse_screen(&crate::test_support::screen_fixture("claude", name), Some(100), AgentKind::Claude).prompt.unwrap();
    let opts = |p| quick_options(&p).map(|o| o.into_iter().map(|q| (q.n, q.label)).collect::<Vec<_>>());
    assert_eq!(opts(claude("powershell-prompt")), Some(vec![(1, "Yes".to_owned()), (2, "Yes, and don't ask again for: npm test *".to_owned()), (3, "No".to_owned())]));
    assert_eq!(opts(claude("bash-gutter")), None);
}

#[test]
fn an_agent_window_nobody_shows_is_rested_on_the_wide_grid_once() {
    run(|| async {
        let fake = Fake::install(|_, _, _| ok(""));
        let state: HostState = from(
            json!({ "config": { "id": "grid-box", "name": "Box", "kind": "ssh" }, "status": "online", "integration": "missing", "tmux": "ok", "agents": [], "sessions": mode_sessions(), "updatedAt": 0 }),
        );
        let rt = runtime("grid-box", state);
        let host = rt.borrow().host.clone();
        let mut p = mode_probe(1000.0);
        p.unwatched.insert("@1".into(), (100, 30));
        // no agent in it: left alone
        p.unwatched.insert("@5".into(), (80, 24));
        rest_windows(&rt, &host, &p);
        rest_windows(&rt, &host, &p);
        wait(20).await;
        let rests = || fake.cmds().into_iter().filter(|c| c.contains("resize-window")).collect::<Vec<_>>();
        assert_eq!(rests(), [grid::rest_command(&["@1".into()])]);
        // psmux sizes its windows its own way
        p.os = "Windows".into();
        p.unwatched.insert("@1".into(), (40, 20));
        rest_windows(&rt, &host, &p);
        wait(20).await;
        assert_eq!(rests().len(), 1);
    });
}

#[test]
fn a_rest_that_didnt_reach_tmux_is_tried_again() {
    run(|| async {
        let fake = Fake::install(|_, _, _| ExecResult { code: 255, stdout: String::new(), stderr: "Connection closed".into() });
        let state: HostState = from(
            json!({ "config": { "id": "grid-box", "name": "Box", "kind": "ssh" }, "status": "online", "integration": "missing", "tmux": "ok", "agents": [], "sessions": mode_sessions(), "updatedAt": 0 }),
        );
        let rt = runtime("grid-box", state);
        let host = rt.borrow().host.clone();
        let mut p = mode_probe(1000.0);
        p.unwatched.insert("@1".into(), (100, 30));
        rest_windows(&rt, &host, &p);
        wait(20).await;
        rest_windows(&rt, &host, &p);
        wait(20).await;
        assert_eq!(fake.cmds().into_iter().filter(|c| c.contains("resize-window")).count(), 2);
    });
}

/// Claude Code 2.1.310 can move a window's conversation to a background session: a new process and
/// a new transcript, which the window shows and types into from then on. The chat follows it there,
/// not the transcript the window started with (a laptop's chat stopped at the move, and every
/// message sent after it was reported as not recorded).
#[test]
fn a_window_that_moved_its_conversation_to_the_background_follows_that_session() {
    run(|| async {
        let b = ModeBox::new();
        b.draw(&idle(""));
        let now = now_ms() as f64 / 1000.0;
        let mut probe = mode_probe(now);
        // what the window's own session last told the hook
        let old = "/home/u/.claude/projects/-w/b3a31007-70aa-42cc-9ed6-7c142f4a3624.jsonl";
        let hook = crate::tmux::tmux::HookPaneState {
            pane: "%9".into(),
            ts: now - 10.0,
            data: json!({ "session_id": "b3a31007-70aa-42cc-9ed6-7c142f4a3624", "transcript_path": old, "hook_event_name": "Stop" }),
            agent: None,
            event: None,
        };
        probe.hook_panes.insert("%9".into(), hook);
        let pr = Rc::new(RefCell::new(probe));
        b.rt.borrow_mut().probe = Some(pr.clone());
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        let a = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
        assert_eq!(a.transcript_path.as_deref(), Some(old));

        let moved = "/home/u/.claude/projects/-w/eef2ead0-8d08-4b84-96ac-fca9d926eee6.jsonl";
        let mut probe = mode_probe(now);
        probe.claude_parked.insert(7, crate::tmux::tmux::ParkedClaude { session_id: "eef2ead0-8d08-4b84-96ac-fca9d926eee6".into(), transcript: moved.into() });
        let pr = Rc::new(RefCell::new(probe));
        b.rt.borrow_mut().probe = Some(pr.clone());
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        let a = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
        assert_eq!((a.transcript_path.as_deref(), a.session_id.as_deref()), (Some(moved), Some("eef2ead0-8d08-4b84-96ac-fca9d926eee6")));
        assert_eq!(a.mapped_by, Some(MappedBy::Process));
    });
}

#[test]
fn codex_idle_requires_three_continuous_seconds_and_does_not_delay_questions() {
    let mut state = (42, None);
    assert!(matches!(codex_state(&mut state, 42, Shown::Idle, true, 100), Shown::Working));
    assert!(matches!(codex_state(&mut state, 42, Shown::Idle, true, 3099), Shown::Working));
    assert!(matches!(codex_state(&mut state, 42, Shown::Working, true, 3100), Shown::Working));
    assert!(matches!(codex_state(&mut state, 42, Shown::Idle, true, 3200), Shown::Working));
    assert!(matches!(codex_state(&mut state, 42, Shown::Idle, true, 6200), Shown::Idle));
    assert!(matches!(codex_state(&mut state, 42, Shown::Waiting, true, 6201), Shown::Waiting));
    assert!(matches!(codex_state(&mut state, 43, Shown::Idle, true, 6202), Shown::Idle));
}

#[test]
fn codex_new_invalidates_the_startup_resume_hint_before_the_new_thread_has_a_title() {
    run(|| async {
        let b = ModeBox::new();
        let now = now_ms() as f64 / 1000.0;
        let old = "01a18d9e-fba4-74a2-a098-a77dc8107ce4";
        b.rt.borrow_mut().cwd_map.insert(7, Mapped { path: Some(format!("/s/rollout-{old}.jsonl")), by: MappedBy::Resume, at: now_ms(), title: "Old thread | w".into() });
        let probe = || {
            let mut p = mode_probe(now);
            p.home = "/home/u".into();
            let proc = p.agent_procs.get_mut("%9").unwrap();
            proc.kind = AgentKind::Codex;
            proc.resume = Some(old.into());
            p.sessions[0].windows[0].panes[0].title = "w".into();
            Rc::new(RefCell::new(p))
        };
        b.draw("› Ask Codex to do anything\n  GPT-6-Astra · Context 0% used\n? for shortcuts");
        let pr = probe();
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().transcript_path.is_none());
        // Reconnecting a hub to this already-cleared TUI has no prior cwd cache.
        b.rt.borrow_mut().cwd_map.clear();
        let pr = probe();
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(b.rt.borrow().empty_codex.contains("%9"));
        // The first new prompt is running, but the title/index entry has not arrived yet.
        b.draw("› Explain overfitting briefly\n  GPT-6-Astra · Context 2% used\n? for shortcuts");
        let pr = probe();
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().transcript_path.is_none());
        assert!(!b._fake.cmds().iter().any(|cmd| cmd.contains(old)), "the old startup thread must not be looked up again after /new");
    });
}

#[test]
fn machine_order_is_saved_without_replacing_live_sessions_and_invalid_moves_are_atomic() {
    run(|| async {
        for id in ["a", "b", "c"] {
            crate::test_support::machine(id, "node", json!([])).borrow_mut().hold_polls();
        }
        let b = registry().get("b").unwrap();
        let ids = || registry().overview().iter().map(|h| h.config.id.clone()).collect::<Vec<_>>();
        registry().move_before("c", Some("a")).unwrap();
        assert_eq!(ids(), ["c", "a", "b"]);
        assert_eq!(crate::config::load_hosts().iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["c", "a", "b"]);
        assert!(Rc::ptr_eq(&b, &registry().get("b").unwrap()));
        registry().move_before("c", None).unwrap();
        assert_eq!(ids(), ["a", "b", "c"]);
        registry().move_before("b", Some("b")).unwrap();
        assert_eq!(ids(), ["a", "b", "c"]);
        assert!(registry().move_before("missing", Some("a")).is_err());
        assert!(registry().move_before("b", Some("missing")).is_err());
        assert_eq!(ids(), ["a", "b", "c"]);
        crate::platform::store::use_store(Rc::new(FullDisk));
        assert!(registry().move_before("c", Some("a")).is_err());
        assert_eq!(ids(), ["a", "b", "c"]);
    });
}

#[test]
fn windows_codex_hostname_case_does_not_hide_a_blank_or_resumed_footer() {
    run(|| async {
        let b = ModeBox::new();
        let now = now_ms() as f64 / 1000.0;
        let probe = || {
            let mut p = mode_probe(now);
            p.home = r"C:\Users\74122".into();
            p.hostname = "Qian-PC".into();
            let proc = p.agent_procs.get_mut("%9").unwrap();
            proc.kind = AgentKind::Codex;
            proc.cwd = Some(r"C:\Users\74122\LYR_GPT".into());
            p.sessions[0].windows[0].panes[0].title = "QIAN-PC".into();
            Rc::new(RefCell::new(p))
        };
        b.rt.borrow_mut().cwd_map.insert(7, Mapped { path: Some("/old.jsonl".into()), by: MappedBy::Cwd, at: now_ms(), title: "QIAN-PC".into() });
        b.draw("\u{1b}[0m\n  >_ OpenAI Codex (v0.166.0)\n     ~\\LYR_GPT\n\n• Model changed to gpt-6-astra high for this session only\n\n› Ask Codex to do anything\n\n  GPT-6-Astra high · ~\\LYR_GPT\n? for shortcuts\n\u{1b}[0m\n");
        let pr = probe();
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        let pane = pr.borrow().sessions[0].windows[0].panes[0].clone();
        assert!(pane.title.is_empty());
        assert!(pane.agent.unwrap().transcript_path.is_none());
        assert!(b.rt.borrow().empty_codex.contains("%9"));
        assert!(!b.rt.borrow().cwd_map.contains_key(&7));
        b.draw("› Ask Codex to do anything\n  GPT-6-Astra high · ~\\LYR_GPT · Explain training data\n? for shortcuts\n");
        let pr = probe();
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].title, "Explain training data");
        assert!(b.rt.borrow().empty_codex.contains("%9"), "a title alone is not a session identity");
    });
}

#[test]
fn a_codex_process_that_releases_its_thread_lock_never_borrows_another_folders_chat() {
    run(|| async {
        let b = ModeBox::new();
        let screen = b.screen.clone();
        let first = "00000000-0000-0000-0000-000000000001";
        let next = "00000000-0000-0000-0000-000000000002";
        let fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", screen.borrow())) }
            else if cmd.starts_with("find ") {
                let id = if cmd.contains(next) { next } else { first };
                ok(&format!("/home/u/.codex/sessions/rollout-2026-01-01T00-00-00-{id}.jsonl\n"))
            } else { ok("") }
        });
        b.draw("› Ask Codex to do anything\n  GPT-6-Astra high · /w · Previous title\n? for shortcuts\n");
        let probe = |id: Option<&str>| {
            let mut p = mode_probe(now_ms() as f64 / 1000.0);
            p.home = "/home/u".into();
            p.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Codex;
            p.sessions[0].windows[0].panes[0].title = "Previous title | w".into();
            if let Some(id) = id { p.codex_threads.insert(7, vec![id.into()]); }
            Rc::new(RefCell::new(p))
        };
        let pr = probe(Some(first));
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.as_deref(), Some(first));
        let finds = fake.cmds().iter().filter(|c| c.starts_with("find ")).count();
        for _ in 0..2 {
            let pr = probe(None);
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().transcript_path.is_none());
            assert!(b.rt.borrow().empty_codex.contains("%9"));
        }
        assert_eq!(fake.cmds().iter().filter(|c| c.starts_with("find ")).count(), finds);
        let pr = probe(Some(next));
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.as_deref(), Some(next));
        assert!(!b.rt.borrow().empty_codex.contains("%9"));
    });
}

#[test]
fn codex_and_claude_never_guess_a_session_even_on_the_first_probe() {
    run(|| async {
        for kind in [AgentKind::Codex, AgentKind::Claude] {
            let b = ModeBox::new();
            let mut p = mode_probe(now_ms() as f64 / 1000.0);
            p.home = "/home/u".into();
            let proc = p.agent_procs.get_mut("%9").unwrap();
            proc.kind = kind;
            proc.resume = Some("old-startup-session".into());
            p.sessions[0].windows[0].panes[0].title = "A familiar title | w".into();
            b.rt.borrow_mut().cwd_map.insert(7, Mapped { path: Some("/other-session.jsonl".into()), by: MappedBy::Cwd, at: now_ms(), title: "A familiar title | w".into() });
            b.draw("› Earlier conversation\n› Ask anything\n");
            let pr = Rc::new(RefCell::new(p));
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            let agent = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
            assert!(agent.session_id.is_none());
            assert!(agent.transcript_path.is_none());
            assert!(!b._fake.cmds().iter().any(|c| c.starts_with("find ") || c.contains("ls -t") || c.contains("old-startup-session")));
        }
    });
}

#[test]
fn shared_codex_daemon_uses_the_foreground_native_id_on_linux_mac_and_windows() {
    run(|| async {
        for os in ["Linux", "Darwin", "Windows"] {
            let b = ModeBox::new();
            let screen = b.screen.clone();
            let first = "00000000-0000-0000-0000-000000000001";
            let next = "00000000-0000-0000-0000-000000000002";
            let _fake = Fake::install(move |_, cmd, _| {
                if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", screen.borrow())) }
                else if cmd.starts_with("find ") {
                    let id = if cmd.contains(next) { next } else { first };
                    ok(&format!("/home/u/.codex/sessions/rollout-2026-01-01T00-00-00-{id}.jsonl\n"))
                } else { ok("") }
            });
            let probe = |owned: Vec<String>| {
                let mut p = mode_probe(now_ms() as f64 / 1000.0);
                p.os = os.into();
                p.home = "/home/u".into();
                p.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Codex;
                // Both writer locks belong to the shared daemon, not TUI PID 7.
                p.codex_threads.insert(900, owned);
                Rc::new(RefCell::new(p))
            };
            for id in [first, next, first] {
                b.draw(&format!("› Ask Codex to do anything\n  {id} · GPT-6-Astra high · Full Access\n? for shortcuts\n"));
                let pr = probe(vec![first.into(), next.into()]);
                registry().annotate_agents(&b.rt, &pr).await.unwrap();
                assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.as_deref(), Some(id), "{os}");
            }
            // A stale or quoted UUID cannot retain ownership after its lock closes.
            let pr = probe(vec![next.into()]);
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.is_none(), "{os}");
        }
    });
}

#[test]
fn a_hidden_codex_footer_uses_a_verified_connection_across_hub_restarts_but_not_pid_reuse() {
    run(|| async {
        let b = ModeBox::new();
        let screen = b.screen.clone();
        let first = "00000000-0000-0000-0000-000000000001";
        let next = "00000000-0000-0000-0000-000000000002";
        let selected = Rc::new(RefCell::new(Some(next)));
        let answer = selected.clone();
        let fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", screen.borrow())) }
            else if cmd.contains(" --binding ") { ok(answer.borrow().unwrap_or("")) }
            else if cmd.starts_with("find ") { ok(&format!("/home/u/.codex/sessions/rollout-{}{}.jsonl\n", "2026-01-01T00-00-00-", if cmd.contains(next) { next } else { first })) }
            else { ok("") }
        });
        let started = now_ms() as f64 / 1000.0;
        let probe = |start| {
            let mut p = mode_probe(start);
            p.home = "/home/u".into();
            p.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Codex;
            p.codex_threads.insert(900, vec![first.into(), next.into()]);
            Rc::new(RefCell::new(p))
        };
        b.draw(&format!("› Ask Codex to do anything\n  {first} · GPT-6-Astra high · Full Access\n? for shortcuts\n"));
        registry().annotate_agents(&b.rt, &probe(started)).await.unwrap();
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().id, first);
        // The native footer is gone, and /new has moved this connection on. Never
        // simply keep the anchor as the current session even while its lock is live.
        b.draw("› A long draft\n  Another line\n  The input fills the viewport\n");
        let replacement = Rc::new(RefCell::new(HostRuntime::new(b.rt.borrow().host.clone(), b.rt.borrow().state.clone())));
        for runtime in [&b.rt, &replacement] {
            let pr = probe(started);
            registry().annotate_agents(runtime, &pr).await.unwrap();
            assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.as_deref(), Some(next));
        }
        let pr = probe(started + 1.0);
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.as_deref(), Some(next), "Windows elapsed-second rounding is not a new process");
        *selected.borrow_mut() = None;
        let pr = probe(started);
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.is_none());
        let bindings = fake.cmds().iter().filter(|c| c.contains(" --binding ")).count();
        *selected.borrow_mut() = Some(next);
        let pr = probe(started + 10.0);
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.is_none());
        assert_eq!(fake.cmds().iter().filter(|c| c.contains(" --binding ")).count(), bindings);
    });
}

#[test]
fn a_reconnected_codex_tui_refreshes_its_anchor_before_a_draft_hides_the_footer() {
    run(|| async {
        let b = ModeBox::new();
        let screen = b.screen.clone();
        let id = "00000000-0000-0000-0000-000000000001";
        let started = now_ms() as f64 / 1000.0 - 300.0;
        let observed = started + 100.0;
        let reconnected = observed + 30.0;
        let _fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", screen.borrow())) }
            else if let Some((_, args)) = cmd.split_once(" --binding ") {
                let args: Value = serde_json::from_str(args.strip_prefix('\'').unwrap().split_once('\'').unwrap().0).unwrap();
                // The live daemon's resume record postdates the old observation.
                if args[2]["at"].as_f64().unwrap() >= reconnected { ok(id) } else { ok("") }
            }
            else if cmd.starts_with("find ") { ok(&format!("/home/u/.codex/sessions/rollout-2026-01-01T00-00-00-{id}.jsonl\n")) }
            else { ok("") }
        });
        let probe = |owner, now| {
            let mut p = mode_probe(started);
            p.home = "/home/u".into();
            p.now = now;
            p.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Codex;
            p.codex_threads.insert(owner, vec![id.into()]);
            Rc::new(RefCell::new(p))
        };
        let footer = format!("› Ask Codex to do anything\n  {id} · GPT-6-Astra high · Full Access\n? for shortcuts\n");
        b.draw(&footer);
        registry().annotate_agents(&b.rt, &probe(900, observed)).await.unwrap();
        // A new daemon alone is not proof: do not refresh an anchor from a hidden footer.
        b.draw("› A long draft\n  Another line\n  The input fills the viewport\n");
        let pr = probe(901, reconnected);
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.is_none());
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().at, observed);
        b.draw(&footer);
        registry().annotate_agents(&b.rt, &probe(901, reconnected)).await.unwrap();
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().at, reconnected);
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().owner_pids, vec![901]);
        // Native observations stay current without writing the cache on every poll.
        registry().annotate_agents(&b.rt, &probe(901, reconnected + 1.0)).await.unwrap();
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().at, reconnected + 1.0);
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().saved_at, reconnected);
        b.draw("› A long draft\n  Another line\n  The input fills the viewport\n");
        let replacement = Rc::new(RefCell::new(HostRuntime::new(b.rt.borrow().host.clone(), b.rt.borrow().state.clone())));
        for runtime in [&b.rt, &replacement] {
            let pr = probe(901, reconnected + 2.0);
            registry().annotate_agents(runtime, &pr).await.unwrap();
            assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].agent.as_ref().unwrap().session_id.as_deref(), Some(id));
        }
        // An anchor written by an older Hub is upgraded by a real footer observation.
        let legacy = json!({"started_at": started - 100.0, "id": id, "at": observed});
        b.rt.borrow_mut().codex_anchors.insert(7, serde_json::from_value(legacy).unwrap());
        b.draw(&footer);
        registry().annotate_agents(&b.rt, &probe(901, reconnected)).await.unwrap();
        assert_eq!(b.rt.borrow().codex_anchors.get(&7).unwrap().at, reconnected);
    });
}

#[test]
fn claude_hook_requires_an_id_matching_its_transcript() {
    assert_eq!(claude_hook_identity(&json!({"session_id":"current", "transcript_path":"C:\\sessions\\current.jsonl"})), Some(("current".into(), "C:\\sessions\\current.jsonl".into())));
    for data in [json!({"transcript_path":"/sessions/current.jsonl"}), json!({"session_id":"", "transcript_path":"/sessions/.jsonl"}), json!({"session_id":"current", "transcript_path":"/sessions/previous.jsonl"})] {
        assert!(claude_hook_identity(&data).is_none());
    }
}

#[test]
fn claude_status_identity_supersedes_an_older_hook_after_a_clear() {
    run(|| async {
        let b = ModeBox::new();
        let now = now_ms() as f64 / 1000.0;
        let mut p = mode_probe(now);
        p.hook_panes.insert("%9".into(), HookPaneState { pane: "%9".into(), ts: now - 10.0,
            data: json!({"session_id":"old", "transcript_path":"/sessions/old.jsonl"}), agent: None, event: None });
        p.status_panes.insert("%9".into(), crate::tmux::tmux::StatusPane { ts: now,
            data: json!({"session_id":"new", "transcript_path":"/sessions/new.jsonl"}), account: None, account_now: None });
        let pr = Rc::new(RefCell::new(p));
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        let agent = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
        assert_eq!(agent.session_id.as_deref(), Some("new"));
        assert_eq!(agent.transcript_path.as_deref(), Some("/sessions/new.jsonl"));
    });
}

#[test]
fn claude_resumed_history_overrides_only_a_missing_startup_transcript_with_two_live_reports() {
    run(|| async {
        let b = ModeBox::new();
        let startup = "00000000-0000-0000-0000-000000000011";
        let resumed = "00000000-0000-0000-0000-000000000012";
        let now = now_ms() as f64 / 1000.0;
        let evidence = Rc::new(RefCell::new(false));
        let verified = evidence.clone();
        let record = format!("{}\n@@PROCSTART live-process", json!({"pid":7,"sessionId":startup,"cwd":"/w","startedAt":(now-100.0)*1000.0,"procStart":"live-process"}));
        let fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", idle(""))) }
            else if cmd.contains("/.claude/sessions/7.json") { ok(&record) }
            else if cmd.contains("# inyon:claude-resume-transcript-v1") {
                assert!(cmd.contains(&format!("[ ! -e '/home/u/.claude/projects/-w/{startup}.jsonl' ]")));
                assert!(cmd.contains(&format!("[ -f '/home/u/.claude/projects/-w/{resumed}.jsonl' ]")));
                ok(if *verified.borrow() { "resume-transcript-confirmed" } else { "" })
            } else { ok("") }
        });
        // The native process record is deliberately unchanged throughout resume,
        // repeat polling, a real native branch, and incomplete/stale evidence.
        for (confirmed, event_id, event_ts, status_id, directory, expected) in [
            (true, resumed, now, resumed, "-w", resumed),
            (true, resumed, now, resumed, "-w", resumed),
            (false, resumed, now, resumed, "-w", startup),
            (true, startup, now, resumed, "-w", startup),
            (true, resumed, now - 200.0, resumed, "-w", startup),
            (true, resumed, now, resumed, "-elsewhere", startup),
        ] {
            *evidence.borrow_mut() = confirmed;
            let before = fake.cmds().iter().filter(|c| c.contains("# inyon:claude-resume-transcript-v1")).count();
            let mut p = mode_probe(now);
            p.home = "/home/u".into();
            p.hook_panes.insert("%9".into(), HookPaneState { pane: "%9".into(), ts: event_ts,
                data: json!({"session_id":event_id,"transcript_path":format!("/home/u/.claude/projects/{directory}/{event_id}.jsonl"),"hook_event_name":"SessionStart","source":"resume"}), agent: None, event: None });
            p.status_panes.insert("%9".into(), crate::tmux::tmux::StatusPane { ts: now,
                data: json!({"session_id":status_id,"transcript_path":format!("/home/u/.claude/projects/{directory}/{status_id}.jsonl")}), account: None, account_now: None });
            let pr = Rc::new(RefCell::new(p));
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            let a = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
            assert_eq!(a.session_id.as_deref(), Some(expected));
            assert_eq!(a.mapped_by, Some(if expected == resumed { MappedBy::Hook } else { MappedBy::Process }));
            if event_id != status_id || event_ts < now - 105.0 || directory != "-w" {
                assert_eq!(fake.cmds().iter().filter(|c| c.contains("# inyon:claude-resume-transcript-v1")).count(), before, "no extra remote check for uncorroborated identities");
            }
        }
    });
}

#[test]
fn claude_native_branch_record_supersedes_a_status_line_still_naming_the_parent() {
    run(|| async {
        let b = ModeBox::new();
        let parent = "00000000-0000-0000-0000-000000000001";
        let child = "00000000-0000-0000-0000-000000000002";
        let record = Rc::new(RefCell::new(String::new()));
        let native = record.clone();
        let _fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", idle(""))) }
            else if cmd.contains("/.claude/sessions/7.json") { ok(&native.borrow()) }
            else { ok("") }
        });
        let now = now_ms() as f64 / 1000.0;
        let probe = || {
            let mut p = mode_probe(now);
            p.home = "/home/u".into();
            p.status_panes.insert("%9".into(), crate::tmux::tmux::StatusPane { ts: now,
                data: json!({"session_id":parent,"transcript_path":format!("/home/u/.claude/projects/-w/{parent}.jsonl")}), account: None, account_now: None });
            Rc::new(RefCell::new(p))
        };
        for id in [child, parent, child] {
            *record.borrow_mut() = format!("{}\n@@PROCSTART live-process", json!({"pid":7,"sessionId":id,"cwd":"/w","startedAt":(now-100.0)*1000.0,"procStart":"live-process"}));
            let pr = probe();
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            let a = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
            assert_eq!(a.session_id.as_deref(), Some(id));
            assert_eq!(a.mapped_by, Some(MappedBy::Process));
        }
        // A record left by a reused PID cannot override a valid current status report.
        let reused = record.borrow().replace("@@PROCSTART live-process", "@@PROCSTART reused-process");
        *record.borrow_mut() = reused;
        let pr = probe();
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        let a = pr.borrow().sessions[0].windows[0].panes[0].agent.clone().unwrap();
        assert_eq!(a.session_id.as_deref(), Some(parent));
        assert_eq!(a.mapped_by, Some(MappedBy::Hook));
    });
}

#[test]
fn claude_titles_in_overview_do_not_require_a_chat_subscription_or_cross_a_clear() {
    run(|| async {
        let b = ModeBox::new();
        let fake = Fake::install(|_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", idle(""))) }
            else if cmd.contains("Bounded, read-only naming projection") && cmd.contains("old.jsonl") { ok(r#"{"type":"ai-title","aiTitle":"Study poetry","sessionId":"old"}"#) }
            else { ok("") }
        });
        let now = now_ms() as f64 / 1000.0;
        let probe = |session: &str, title: &str| {
            let mut p = mode_probe(now);
            p.hostname = "Qian-PC".into();
            p.sessions[0].windows[0].panes[0].title = title.into();
            p.hook_panes.insert("%9".into(), HookPaneState { pane: "%9".into(), ts: now,
                data: json!({"session_id":session,"transcript_path":format!("/s/{session}.jsonl"),"hook_event_name":"Stop"}), agent: None, event: None });
            Rc::new(RefCell::new(p))
        };
        assert!(crate::claude::watcher::watchers().peek(MODE_ID, "%9").is_none());
        for _ in 0..2 {
            let pr = probe("old", "QIAN-PC");
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].title, "Study poetry");
        }
        assert_eq!(fake.cmds().iter().filter(|c| c.contains("Bounded, read-only naming projection")).count(), 1);
        let pr = probe("new", "QIAN-PC");
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert!(pr.borrow().sessions[0].windows[0].panes[0].title.is_empty(), "a new empty conversation cannot borrow the old title");
        let pr = probe("new", "My terminal title");
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].title, "My terminal title");
    });
}

#[test]
fn windows_codex_clipped_footer_keeps_only_the_same_threads_title() {
    run(|| async {
        let b = ModeBox::new();
        let screen = b.screen.clone();
        let first = "00000000-0000-0000-0000-000000000001";
        let next = "00000000-0000-0000-0000-000000000002";
        let _fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") {
                ok(&format!("@@CAP %9\n{}\n", screen.borrow()))
            } else if cmd.starts_with("find ") {
                let id = if cmd.contains(next) { next } else { first };
                ok(&format!("/home/u/.codex/sessions/rollout-2026-01-01T00-00-00-{id}.jsonl\n"))
            } else { ok("") }
        });
        for (id, footer, expected) in [
            (first, "Explain coffee demand", "Explain coffee demand"),
            (first, "Explain coffee…", "Explain coffee demand"),
            (next, "Another topic…", ""),
        ] {
            let mut p = mode_probe(now_ms() as f64 / 1000.0);
            p.os = "Windows".into();
            p.home = "/home/u".into();
            p.hostname = "Qian-PC".into();
            p.sessions[0].windows[0].panes[0].title = "QIAN-PC".into();
            p.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Codex;
            p.codex_threads.insert(900, vec![first.into(), next.into()]);
            b.draw(&format!("› Ask Codex to do anything\n  {id} · GPT-6-Astra high · /w · {footer}\n? for shortcuts\n"));
            let pr = Rc::new(RefCell::new(p));
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].title, expected);
            b.rt.borrow_mut().state.sessions = pr.borrow().sessions.clone();
        }
    });
}

#[test]
fn multiline_drafts_keep_shared_daemon_codex_panes_bound_to_their_own_thread() {
    run(|| async {
        let b = ModeBox::new();
        let screen = b.screen.clone();
        let current = "00000000-0000-0000-0000-000000000001";
        let other = "00000000-0000-0000-0000-000000000002";
        let _fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") {
                ok(&format!("@@CAP %9\n{}\n", screen.borrow()))
            } else if cmd.starts_with("find ") {
                ok(&format!("/home/u/.codex/sessions/rollout-2026-01-01T00-00-00-{current}.jsonl\n"))
            } else { ok("") }
        });
        for os in ["Darwin", "Linux", "Windows"] {
            for draft in ["Ask Codex to do anything".to_owned(), "请比较两种方案。\n\n  第二段包含 customer's choice。".to_owned(), format!("Explain this ID:\n  {other} · GPT-6-Astra high")] {
                let mut p = mode_probe(now_ms() as f64 / 1000.0);
                p.os = os.into();
                p.home = "/home/u".into();
                p.agent_procs.get_mut("%9").unwrap().kind = AgentKind::Codex;
                // Both writer locks belong to a shared daemon, not to this pane's TUI.
                p.codex_threads.insert(900, vec![current.into(), other.into()]);
                b.draw(&format!("› {draft}\n\n  {current} · GPT-6-Astra high · Full Access\n  tab to queue message\n"));
                let pr = Rc::new(RefCell::new(p));
                registry().annotate_agents(&b.rt, &pr).await.unwrap();
                let pane = pr.borrow().sessions[0].windows[0].panes[0].clone();
                let agent = pane.agent.unwrap();
                assert_eq!(agent.session_id.as_deref(), Some(current), "{os}: {draft}");
                assert!(agent.transcript_path.as_ref().is_some_and(|path| path.contains(current)));
                assert!(!b.rt.borrow().empty_codex.contains("%9"));
                b.rt.borrow_mut().state.sessions = pr.borrow().sessions.clone();
            }
        }
    });
}

#[test]
fn codex_unanswered_async_question_keeps_overview_waiting_without_a_chat_subscriber() {
    run(|| async {
        let records = Rc::new(RefCell::new(json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input_async","call_id":"q",
            "arguments":json!({"questions":[{"title":"Which park in San Diego?"}]}).to_string()}}).to_string()));
        let source = records.clone();
        let fake = Fake::install(move |_, _, _| ok(&source.borrow()));
        let rt = runtime("async-box", one_pane("async-box", "waiting", None));
        let host = rt.borrow().host.clone();
        let mut pane = rt.borrow().state.sessions[0].windows[0].panes[0].clone();
        let mut agent = pane.agent.clone().unwrap();
        agent.kind = AgentKind::Codex;
        agent.session_id = Some("thread".into());
        agent.transcript_path = Some("/sessions/thread.jsonl".into());
        pane.agent = Some(agent.clone());
        let mut screen = sc(json!({"working":false,"width":120}));
        registry().retain_codex_questions(&rt, &host, "%1", &agent, Some(&agent), &mut screen).await;
        apply_screen(&mut pane, screen.clone(), &host, &[], None, Some(&agent), None);
        assert_eq!(pane.agent.as_ref().unwrap().state, AgentState::Waiting);
        assert_eq!(pane.agent.as_ref().unwrap().waiting_for.as_deref(), Some("A question is waiting for your answer"));
        let calls = fake.cmds().len();
        registry().retain_codex_questions(&rt, &host, "%1", &agent, Some(&agent), &mut screen).await;
        assert_eq!(fake.cmds().len(), calls, "ordinary screen updates reuse the snapshot");
        // Restart/reconnect: an idle screen still projects the cached pending question.
        let mut idle_agent = agent.clone(); idle_agent.state = AgentState::Idle;
        let mut screen = sc(json!({"working":false,"width":120}));
        registry().retain_codex_questions(&rt, &host, "%1", &idle_agent, None, &mut screen).await;
        assert_eq!(screen.questions, Some(1));
        // A different session must not inherit the old process's cached question.
        idle_agent.session_id = Some("different".into());
        idle_agent.transcript_path = Some("/sessions/different.jsonl".into());
        let mut screen = sc(json!({"working":false,"width":120}));
        registry().retain_codex_questions(&rt, &host, "%1", &idle_agent, Some(&agent), &mut screen).await;
        assert_eq!(screen.questions, None);
        // Actual answer: after a confirmed reread the waiting state can clear.
        let answer = json!([{"questionItemId":json!(["request_user_input_async","q",0]).to_string(),"question":"Which park in San Diego?","answer":"Balboa Park"}]);
        let reply = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":format!("<send_user_message_question_reply>{answer}</send_user_message_question_reply>")}]}});
        records.borrow_mut().push_str(&format!("\n{reply}"));
        // Even a sub-eight-second reply must leave Waiting before it finishes.
        rt.borrow_mut().screens.insert("%1".into(), sc(json!({"working":false,"width":120})));
        let mut screen = sc(json!({"working":true,"width":120}));
        registry().retain_codex_questions(&rt, &host, "%1", &agent, Some(&agent), &mut screen).await;
        apply_screen(&mut pane, screen, &host, &[], None, Some(&agent), None);
        assert_eq!(pane.agent.as_ref().unwrap().state, AgentState::Working);
        assert_eq!(pane.agent.as_ref().unwrap().waiting_for, None);
    });
}

#[test]
fn notice_titles_include_tmux_and_machine_names_instead_of_conversation_titles() {
    run(|| async {
        const ID: &str = "notice-session-title";
        let captured = Rc::new(RefCell::new(Vec::new()));
        let output = captured.clone();
        let off = registry().on(move |event| {
            if let RegistryEvent::Notify { host, pane, title, .. } = event {
                if host == ID { output.borrow_mut().push((pane.clone(), title.clone())); }
            }
        });
        let mut working = one_pane(ID, "working", None);
        working.sessions[0].name = "SanDiego_Paper".into();
        let mut waiting = working.clone();
        waiting.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().state = AgentState::Waiting;
        registry().diff_notify(&runtime(ID, waiting), &working);
        let mut idle = working.clone();
        idle.sessions[0].windows[0].panes[0].agent.as_mut().unwrap().state = AgentState::Idle;
        registry().diff_notify(&runtime(ID, idle.clone()), &working);
        idle.sessions[0].name = "Balboa_Park".into();
        registry().diff_notify(&runtime(ID, idle), &working);
        assert_eq!(*captured.borrow(), vec![
            ("%1".into(), "SanDiego_Paper (Box): 待操作".into()),
            ("%1".into(), "SanDiego_Paper (Box): 完成".into()),
            ("%1".into(), "Balboa_Park (Box): 完成".into()),
        ]);
        off();
    });
}

#[test]
fn orchestrator_footer_effort_augments_live_quota_without_dropping_it() {
    run(|| async {
        let rt = runtime("orchestrator-status", one_pane("orchestrator-status", "working", None));
        let host = rt.borrow().host.clone();
        let mut pane = rt.borrow().state.sessions[0].windows[0].panes[0].clone();
        let agent = pane.agent.as_mut().unwrap();
        agent.kind = AgentKind::Antigravity;
        agent.status = Some(from(json!({"model":"Orchestrator (Neon)","modelId":"Orchestrator (Neon)","updatedAt":1000,"fiveHour":{"pct":25},"sevenDay":{"pct":10},"contextUsed":15000,"contextSize":1000000})));
        let lines = ["San Diego walk ready.", "────────────────────", ">", "────────────────────", "? for shortcuts    auto · Orchestrator · Gemini 4 Neon · xhigh"].map(str::to_owned);
        let screen = crate::claude::screen::parse_screen(&lines, Some(200), AgentKind::Antigravity);
        apply_screen(&mut pane, screen, &host, &lines, None, None, None);
        let status = pane.agent.unwrap().status.unwrap();
        assert_eq!(status.effort.as_deref(), Some("xhigh"));
        assert_eq!(status.model.as_deref(), Some("Orchestrator · Gemini 4 Neon"));
        assert_eq!(status.five_hour.unwrap().pct, inyon_protocol::Num(25.0));
        assert_eq!(status.seven_day.unwrap().pct, inyon_protocol::Num(10.0));
        assert_eq!(status.context_used, Some(inyon_protocol::Num(15000.0)));
    });
}

#[test]
fn claude_clear_child_replaces_stale_named_terminal_without_chat_subscription() {
    run(|| async {
        let b = ModeBox::new();
        let native = Rc::new(RefCell::new(String::new()));
        let reply = native.clone();
        let fake = Fake::install(move |_, cmd, _| {
            if cmd.contains("@@CAP") { ok(&format!("@@CAP %9\n{}\n", idle(""))) }
            else if cmd.contains("Bounded, read-only naming projection") { ok(&reply.borrow()) }
            else { ok("") }
        });
        let now = now_ms() as f64 / 1000.0;
        let probe = |session: &str| {
            let mut p = mode_probe(now);
            p.hostname = "Qian-PC".into();
            p.sessions[0].windows[0].panes[0].title = "Old park notes".into();
            p.hook_panes.insert("%9".into(), HookPaneState { pane:"%9".into(), ts:now,
                data:json!({"session_id":session,"transcript_path":format!("/s/{session}.jsonl"),"hook_event_name":"Stop"}), agent:None, event:None });
            Rc::new(RefCell::new(p))
        };
        *native.borrow_mut() = concat!(
            "{\"type\":\"custom-title\",\"customTitle\":\"Old park notes\",\"sessionId\":\"new\"}\n",
            "{\"type\":\"derived-from\",\"sessionId\":\"new\",\"sessions\":[{\"type\":\"claude_code_session\",\"via\":\"clear\"}]}\n",
            "{\"type\":\"user\",\"sessionId\":\"new\",\"message\":{\"content\":\"San Diego weather?\"}}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"Old park notes\",\"sessionId\":\"new\"}\n"
        ).into();
        for _ in 0..2 {
            let pr = probe("new");
            registry().annotate_agents(&b.rt, &pr).await.unwrap();
            assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].title, "San Diego weather?");
        }
        assert_eq!(fake.cmds().iter().filter(|c| c.contains("Bounded, read-only naming projection")).count(), 1);
        *native.borrow_mut() = "{\"type\":\"custom-title\",\"sessionId\":\"resumed\",\"customTitle\":\"La Jolla walk\"}".into();
        let pr = probe("resumed");
        registry().annotate_agents(&b.rt, &pr).await.unwrap();
        assert_eq!(pr.borrow().sessions[0].windows[0].panes[0].title, "La Jolla walk");
    });
}
