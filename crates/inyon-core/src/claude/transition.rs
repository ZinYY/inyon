//! A correlated refresh after a native conversation operation. Resubscribing alone can
//! return the previous reader's snapshot before the operation has actually finished.
use inyon_protocol::{AgentKind, DraftSource, ScreenState, ServerMsg};
use serde::{Deserialize, Serialize};
use crate::clock::now_ms;
use crate::hosts::http_error::{http, HubResult};
use crate::hosts::registry::registry;
use crate::platform::rt::sleep;
use super::{actions::current_screen, drafts::{get_draft, Draft}, watcher::watchers};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshOptions {
    pub agent: Option<AgentKind>,
    pub session: Option<String>,
    pub different_from: Option<String>,
    #[serde(default)] pub stopped: bool,
    /// A manual reload can finish at a shell if the agent has already exited.
    #[serde(default)] pub allow_stopped: bool,
    #[serde(default)] pub allow_working: bool,
    #[serde(default)] pub allow_prompt: bool,
    /// Reconnect: validate the current reader without discarding its history/cache.
    #[serde(default)] pub read_only: bool,
    /// New pane, with no prior reader to invalidate.
    #[serde(default)] pub fresh_fork: bool,
    /// Message rewind already verified the native picker and restored input.
    #[serde(default)] pub rewound: bool,
}

#[derive(Serialize)]
pub struct RefreshedConversation {
    pub reset: ServerMsg,
    pub screen: ScreenState,
    pub draft: Option<Draft>,
}

fn screen_ready(screen: &ScreenState, options: &RefreshOptions) -> bool {
    (options.allow_working || !screen.working)
        // A reconnect only reads the authoritative conversation snapshot. A tall
        // native draft can hide the composer while that reader remains valid.
        // Mutations must still wait for the native operation to finish/redraw.
        && (options.read_only || (options.allow_prompt && (screen.prompt.is_some() || screen.dialog.is_some()))
            || (screen.input_visible == Some(true) && screen.prompt.is_none() && screen.dialog.is_none()))
}

fn already_refreshing(before: Option<&str>, current: Option<&str>, reading: bool) -> bool {
    reading && before.zip(current).is_some_and(|(before, current)| before != current)
}

fn codex_launch_failed(lines: &[String]) -> bool {
    lines.iter().rev().filter(|line| !line.trim().is_empty()).take(8).any(|line|
        super::screen::unstyle(line).text.trim_start().starts_with("Error: account/read failed:"))
}

fn codex_resume_locked(lines: &[String]) -> bool {
    let tail: Vec<_> = lines.iter().rev().map(|line| super::screen::unstyle(line).text)
        .filter(|s| !s.trim().is_empty()).take(3).collect();
    tail.len() == 3 && tail[0].trim().starts_with("r retry") && tail[0].contains("f fork")
        && tail[1].trim() == "Close it there and press R to continue here."
        && tail[2].trim().trim_start_matches('🔒').trim() == "This conversation is open in another app"
}

pub async fn refresh(host: &str, pane: &str, options: RefreshOptions) -> HubResult<RefreshedConversation> {
    let deadline = now_ms() + 90_000;
    let mut stable = 0;
    let fast = (options.fresh_fork || options.rewound) && options.agent.is_some() && !options.stopped && !options.read_only;
    let mut reloaded = false;
    let mut previous: Option<(AgentKind, u32, Option<String>)> = None;
    // A verified native rewind already sampled the restored composer. Start
    // reading the truncated history while the next screen is being captured.
    if options.rewound && fast && options.session.is_some() && registry().pane_agent(host,pane).is_some_and(|a|
        Some(a.kind) == options.agent && a.session_id == options.session && a.transcript_path.is_some()) {
        watchers().reload(host,pane)?;
        reloaded = true;
        previous = registry().pane_agent(host,pane).map(|a| (a.kind,a.pid,a.session_id));
        stable = 1;
    }
    while now_ms() < deadline {
        let cycle = now_ms();
        // Claude publishes its current conversation in a PID record validated
        // against the live process start token. Confirm this pane directly on
        // every frame; unrelated sessions need not finish a full inventory first.
        // Missing/replaced processes and newly created panes still use discovery.
        let known_claude = registry().find_pane(host, pane).and_then(|p| p.pane.agent)
            .filter(|a| a.kind == AgentKind::Claude && !options.stopped);
        let (confirmed, parallel_native) = if let Some(a) = known_claude {
            let r = registry();
            let w = watchers().get(host, pane);
            let (confirmed, screen) = futures_util::future::join(r.refresh_claude_identity(host, pane, a.pid), w.poll_native_screen()).await;
            (confirmed.unwrap_or(false), screen)
        } else { (false, None) };
        // Once the new agent has been discovered, sample the live terminal
        // directly. Avoid another host-wide inventory for every stable frame.
        let identified = fast && previous.as_ref().is_some_and(|identity| {
            registry().pane_agent(host, pane).is_some_and(|a| {
                Some(a.kind) == options.agent && a.session_id.is_some()
                    && options.session.as_ref().is_none_or(|id| a.session_id.as_ref() == Some(id))
                    && (a.kind, a.pid, a.session_id) == *identity
            })
        });
        let mapped_child = fast && options.fresh_fork && options.session.is_some() &&
            registry().pane_agent(host, pane).is_some_and(|a| Some(a.kind)==options.agent && a.session_id==options.session);
        // After one full inventory a read-only reconnect can sample this
        // same process directly. In particular, each additional full PSmux
        // inventory can cost six seconds on a remote node.
        let reading_same = options.read_only && stable > 0 && previous.as_ref().is_some_and(|(kind, pid, id)| {
            id.is_some() && registry().pane_agent(host,pane).is_some_and(|a|
                a.kind == *kind && a.pid == *pid && a.session_id.as_ref() == id.as_ref())
        });
        if !confirmed && !identified && !mapped_child && !reading_same {
            if fast {
                // A whole-host poll may have a slow tail even after this
                // pane has been published. Wait only for our own identity.
                let target = registry().refresh_generation(host);
                registry().refresh(host, 0);
                let until = now_ms() + 1500;
                while now_ms() < until {
                    if registry().pane_agent(host, pane).is_some_and(|a| {
                        Some(a.kind) == options.agent && options.session.as_ref().is_none_or(|id| a.session_id.as_ref() == Some(id))
                    }) { break; }
                    // The CLI can start after the process list was sampled.
                    // An already finished scan cannot publish another result.
                    if target.is_some_and(|n| registry().reached_generation(host, n)) { break; }
                    sleep(30).await;
                }
            } else { registry().refresh_one(host, 6000).await; }
        }
        if options.read_only && registry().get(host).is_some_and(|r| r.borrow().state.status != inyon_protocol::HostStatus::Online) {
            return Err(http(503, "The machine is still reconnecting."));
        }
        // A fork returns its native pane ID before the next host probe necessarily
        // lists it (especially with PSmux's separate servers). Discovery is part of
        // the transition, not a reason to fail or repeat the fork command.
        let Some(found) = registry().find_pane(host, pane) else {
            // Reconnect observes an existing pane; it cannot create one. A fresh
            // inventory confirming it is gone must stop the 90-second retry loop.
            // Mutations such as fork still wait for their newly created pane.
            if options.read_only {
                return Err(http(404, "This terminal session has been closed."));
            }
            stable = 0;
            previous = None;
            sleep(500u64.saturating_sub(now_ms().saturating_sub(cycle))).await;
            continue;
        };
        let agent = found.pane.agent.as_ref();
        let stopped = options.stopped || (options.read_only || options.allow_stopped) && agent.is_none();
        let identity = agent.map(|a| (a.kind, a.pid, a.session_id.clone()));
        let matches = if stopped { agent.is_none() } else { agent.is_some_and(|a| {
            options.agent.is_none_or(|k| k == a.kind)
                && options.session.as_ref().is_none_or(|s| a.session_id.as_ref() == Some(s))
                && options.different_from.as_ref().is_none_or(|s| a.session_id.as_ref() != Some(s)
                    && (a.session_id.is_some() || (a.kind == AgentKind::Codex && registry().codex_is_empty(host, pane))))
        }) };
        if fast && !matches {
            // The child may have exited before publishing a thread. Only
            // inspect the new shell. Never paste into it or repeat creation.
            if options.fresh_fork && options.agent == Some(AgentKind::Codex)
                && agent.is_none_or(|a| a.kind == AgentKind::Codex && a.session_id.is_none()) {
                let machine = registry().host(host)?;
                if let Ok(frames) = crate::tmux::tmux::capture_panes(&machine, &[pane.to_owned()]).await {
                    if frames.get(pane).is_some_and(|lines| codex_resume_locked(lines)) {
                        return Err(http(422, format!("Fork created in {pane}, but Codex says it is open in another app. Check the new terminal before retrying.")));
                    }
                    if agent.is_none() && frames.get(pane).is_some_and(|lines| codex_launch_failed(lines)) {
                        return Err(http(422, format!("Fork created in {pane}, but Codex could not connect to the account service. Check the new terminal before retrying.")));
                    }
                }
            }
            stable = 0;
            previous = None;
            // Do not hammer a fast machine while the CLI is still starting.
            sleep(350u64.saturating_sub(now_ms().saturating_sub(cycle)).max(40)).await;
            continue;
        }
        let w = watchers().get(host, pane);
        if options.fresh_fork { w.idle_later(); }
        w.sync();
        // This also saves Claude's selected rewind branch and restored input before
        // any replacement reader is created. Never replace it mid-picker.
        let native = match parallel_native { Some(s) if confirmed => Some(s), _ => w.poll_native_screen().await };
        let screen = if stopped { w.screen() } else if let Some(screen) = native { screen }
            else { current_screen(host, pane).await? };
        if matches && (stopped || screen_ready(&screen, &options)) {
            stable = if previous == identity { stable + 1 } else { 1 };
            previous = identity.clone();
            // For a brand new native fork we have two independent observations:
            // discovery by the exact child ID, then a fresh terminal capture.
            // Recheck PID + ID after the reader has caught up below.
            let verified_child = fast && options.fresh_fork && options.session.is_some()
                && options.agent != Some(AgentKind::Antigravity)
                && agent.is_some_and(|a| a.session_id == options.session
                    && a.transcript_path.as_deref().is_some_and(|path| !path.is_empty()))
                && screen.input_visible == Some(true) && screen.prompt.is_none() && screen.dialog.is_none();
            if verified_child || stable >= (if fast { 2 } else { 3 }) {
                let prompt = screen.prompt.is_some() || screen.dialog.is_some();
                let switched_reader = agent.is_some_and(|a| already_refreshing(options.different_from.as_deref(), a.session_id.as_deref(),
                    a.transcript_path.as_deref().is_some_and(|path| w.reading_transcript(path))));
                if !options.read_only && !options.fresh_fork && !reloaded && !prompt && !switched_reader && agent.and_then(|a| a.transcript_path.as_deref()).is_some_and(|s| !s.is_empty()) {
                    watchers().reload(host, pane)?;
                    reloaded = true;
                }
                let fresh = watchers().get(host, pane);
                fresh.sync();
                let readable = agent.and_then(|a| a.transcript_path.as_deref()).is_none_or(|p| p.is_empty() || p.starts_with("codex-side:")) || fresh.following();
                if fast && !stopped && !readable {
                    // Transcript arrival is asynchronous. Do not capture and parse
                    // the terminal repeatedly while the initial read is pending.
                    let until = now_ms() + 900;
                    while now_ms() < until && !fresh.following() { sleep(30).await; }
                }
                if (fast || reading_same) && !registry().pane_agent(host,pane).is_some_and(|a|
                    Some((a.kind,a.pid,a.session_id)) == identity) {
                    stable = 0;
                    previous = None;
                    continue;
                }
                if let Some(reset) = fresh.snapshot().filter(|_| readable || stopped || (fast && fresh.following())) {
                    let draft = if screen.input_visible == Some(true) && screen.draft_clipped.is_none() {
                        Some(Draft { text: screen.draft.clone().unwrap_or_default(), source: DraftSource::Terminal, at: now_ms() as f64, mirrored: screen.draft.clone() })
                    } else { get_draft(&inyon_protocol::chat_key(host, pane)) };
                    return Ok(RefreshedConversation { reset, screen, draft });
                }
            }
        } else {
            stable = 0;
            previous = identity;
        }
        // A slow remote read already spaces consecutive observations. Count it
        // toward the polling interval instead of paying another full delay.
        let interval = if fast && matches { 120u64 } else if fast { 300u64 } else { 500u64 };
        sleep(interval.saturating_sub(now_ms().saturating_sub(cycle))).await;
    }
    Err(http(409, "The conversation has not finished changing. Refresh its status or check the terminal before continuing."))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_failed_codex_launch_is_distinct_from_a_startup_hint() {
        assert!(codex_launch_failed(&["Error: account/read failed: workspace routing discovery failed".to_owned(), "$ ".to_owned()]));
        assert!(!codex_launch_failed(&["› Error: account/read failed:".to_owned()]));
        let mut lock = ["🔒  This conversation is open in another app", "Close it there and press R to continue here.",
            " r retry   f fork   ←/esc command center   ⌃c/q exit"].map(str::to_owned);
        assert!(codex_resume_locked(&lock));
        lock[2] = "› Ask Codex to do anything".into();
        assert!(!codex_resume_locked(&lock));
    }

    #[test]
    fn only_a_changed_identity_with_its_own_reader_skips_reloading() {
        assert!(already_refreshing(Some("old"), Some("new"), true));
        assert!(!already_refreshing(Some("old"), Some("new"), false));
        assert!(!already_refreshing(Some("same"), Some("same"), true), "rewind/compact of the same file still reloads");
        assert!(!already_refreshing(None, Some("new"), true), "a manual refresh still reloads");
        assert!(!already_refreshing(Some("old"), None, true), "an unidentified conversation cannot reuse history");
    }
    #[test]
    fn a_new_pane_can_appear_after_refresh_starts() {
        crate::test_support::rt::run(|| async {
            let fake = crate::test_support::fake::Fake::install(|_, _, _| crate::test_support::fake::ok(""));
            let rt = crate::test_support::machine("discover", "local", serde_json::json!([{ "id": "%9" }]));
            rt.borrow_mut().hold_polls();
            let pane = rt.borrow_mut().state.sessions[0].windows[0].panes.pop().unwrap();
            crate::platform::rt::set_timeout(1500, move || {
                rt.borrow_mut().state.sessions[0].windows[0].panes.push(pane);
            });
            let result = refresh("discover", "%9", RefreshOptions { stopped: true, ..Default::default() }).await.unwrap();
            assert!(matches!(result.reset, ServerMsg::ChatReset { .. }));
            assert!(!fake.cmds().iter().any(|cmd| cmd.contains("send-keys") || cmd.contains("new-window")));
        });
    }
    #[test]
    fn reconnect_to_a_closed_pane_stops_after_one_inventory() {
        crate::test_support::rt::run(|| async {
            let fake = crate::test_support::fake::Fake::install(|_, _, _| crate::test_support::fake::ok(""));
            let rt = crate::test_support::machine("closed-pane", "local", serde_json::json!([]));
            rt.borrow_mut().hold_polls();
            let started = now_ms();
            let error = refresh("closed-pane", "%9", RefreshOptions { read_only: true, ..Default::default() }).await.err().unwrap();
            assert_eq!(error.status, Some(404));
            assert!(now_ms() - started < 1000, "a closed pane must not enter the transition retry loop");
            assert!(!fake.cmds().iter().any(|cmd| cmd.contains("capture-pane") || cmd.contains("send-keys")));
        });
    }

    #[test]
    fn reloading_an_exited_agent_completes_at_the_shell() {
        crate::test_support::rt::run(|| async {
            let fake = crate::test_support::fake::Fake::install(|_, _, _| crate::test_support::fake::ok(""));
            let rt = crate::test_support::machine("shell", "local", serde_json::json!([{ "id": "%9" }]));
            rt.borrow_mut().hold_polls();
            let result = refresh("shell", "%9", RefreshOptions { agent: Some(AgentKind::Codex), allow_stopped: true, ..Default::default() }).await.unwrap();
            assert!(matches!(result.reset, ServerMsg::ChatReset { info, .. } if !info.running));
            assert!(!fake.cmds().iter().any(|cmd| cmd.contains("send-keys")));
        });
    }
    #[test]
    fn redraw_and_working_frames_do_not_unlock() {
        let mut s: ScreenState = serde_json::from_value(serde_json::json!({"working":false,"width":100})).unwrap();
        let o = RefreshOptions::default();
        assert!(!screen_ready(&s, &o));
        s.input_visible = Some(true);
        assert!(screen_ready(&s, &o));
        s.working = true;
        assert!(!screen_ready(&s, &o));
        assert!(screen_ready(&s, &RefreshOptions { allow_working: true, ..o }));
    }
    #[test]
    fn intermediate_picker_requires_explicit_permission() {
        let s: ScreenState = serde_json::from_value(serde_json::json!({"working":false,"width":100,"dialog":"Rewind"})).unwrap();
        assert!(!screen_ready(&s, &RefreshOptions::default()));
        assert!(screen_ready(&s, &RefreshOptions { allow_prompt: true, ..Default::default() }));
    }
    #[test]
    fn reconnect_can_read_a_conversation_whose_native_draft_hides_the_composer() {
        let mut screen: ScreenState = serde_json::from_value(serde_json::json!({"working":false,"width":100})).unwrap();
        let reconnect = RefreshOptions { read_only: true, allow_working: true, allow_prompt: true, ..Default::default() };
        for visible in [None, Some(false)] {
            screen.input_visible = visible;
            assert!(screen_ready(&screen, &reconnect));
            assert!(!screen_ready(&screen, &RefreshOptions::default()));
        }
        screen.working = true;
        assert!(screen_ready(&screen, &reconnect));
        assert!(!screen_ready(&screen, &RefreshOptions { allow_working: true, allow_prompt: true, ..Default::default() }));
    }
}
