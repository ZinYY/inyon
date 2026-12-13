//! One passive observer per connected Mac, owned by the Hub's existing SSH transport.
use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, rc::Rc};
use inyon_core::{clock::now_ms, hosts::{host::{shq, StreamHandle}, registry::registry}, platform::{rt::{sleep, spawn}, store::kv}};
use inyon_protocol::{AgentState, NativeActivity, HostStatus, ServerMsg};
use serde::{Serialize, Deserialize};
use serde_json::Value;

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint { #[serde(default)] excluded: HashSet<String>, initialized: bool, at: u64, seen: HashMap<String, String>, #[serde(default)] history: Vec<NativeActivity>, #[serde(default)] history_initialized: bool, #[serde(default)] native_only_history: bool }
/// Non-interactive exec is not an independent native App/plugin conversation. This also
/// works after a process exits or the SSH observer restarts, without polling process trees.
fn automated(row: &NativeActivity) -> bool {
    row.agent==Some(inyon_protocol::AgentKind::Codex) && row.source.as_deref().is_some_and(|source| {
        matches!(source,"exec"|"subagent") || serde_json::from_str::<Value>(source).ok().is_some_and(|v| v.get("subagent").is_some())
    })
}
fn visible(row: &NativeActivity, excluded: &HashSet<String>) -> bool {
    row.pane.is_none() && !automated(row) && !excluded.contains(&row.id)
}
impl Checkpoint {
    fn apply(&mut self, rows: &[NativeActivity], now: u64) -> Vec<NativeActivity> {
        let mut done = vec![];
        for row in rows {
            if automated(row) { self.excluded.insert(row.id.clone()); }
            else if row.agent==Some(inyon_protocol::AgentKind::Codex) && row.source.is_some() { self.excluded.remove(&row.id); }
        }
        if self.excluded.len()>4096 { self.excluded.retain(|id| rows.iter().any(|r| r.id==*id)); }
        // Remove prior false native history as soon as the collector supplies its source.
        self.history.retain(|r| visible(r,&self.excluded));
        // History is a journal of observed native completions, not a scan of saved CLI transcripts.
        if !self.native_only_history { self.history.clear(); self.native_only_history=true; }
        self.history_initialized=true;
        self.history.retain(|item| !rows.iter().any(|r| r.id==item.id && r.agent==item.agent && r.pane.is_some()));
        for row in rows {
            let previous = self.seen.get(&row.id);
            if row.state == AgentState::Idle {
                if let Some(token) = &row.completion {
                    let changed = previous.is_some_and(|old| old != "?" && old != token);
                    let new_turn = previous.is_none() && row.updated >= self.at / 1000;
                    if self.initialized && visible(row,&self.excluded) && (changed || new_turn) { done.push(row.clone()); }
                    self.seen.insert(row.id.clone(), token.clone());
                }
            } else if row.state == AgentState::Working {
                let old = self.seen.entry(row.id.clone()).or_default();
                if old == "?" { old.clear(); }
            } else { self.seen.entry(row.id.clone()).or_insert_with(|| "?".into()); }
        }
        // Keep state bounded. Current sessions include live owners even outside the recent list.
        if self.seen.len() > 4096 { self.seen.retain(|id, _| rows.iter().any(|r| r.id == *id)); }
        for row in &done {
            let mut item = row.clone(); if item.updated==0 { item.updated = now / 1000; }
            self.history.retain(|r| r.id!=item.id || r.agent!=item.agent || r.completion!=item.completion);
            self.history.insert(0, item);
        }
        self.history.sort_by_key(|r| std::cmp::Reverse(r.updated));
        self.history.truncate(30);
        self.initialized = true; self.at = now; done
    }
}
struct Watch { stream: Option<StreamHandle>, generation: u64, heard: u64, retry: u64, online: bool, source_rows: Vec<NativeActivity>, rows: Vec<NativeActivity>, checkpoint: Checkpoint }
thread_local! {
    static WATCHES: RefCell<HashMap<String, Rc<RefCell<Watch>>>> = RefCell::new(HashMap::new());
    static STARTED: Cell<bool> = const { Cell::new(false) };
}
fn key(host: &str) -> String { format!("devin-status/{}", inyon_core::platform::store::key_part(host)) }
fn snapshot(host: &str, w: &Watch) -> ServerMsg { ServerMsg::NativeStatus { host: host.into(), online: w.online, sessions: if w.online { w.rows.iter().filter(|r| visible(r,&w.checkpoint.excluded)).cloned().collect() } else { vec![] }, history: Some({ let mut history=w.checkpoint.history.clone(); bind_panes(host,&mut history); history.into_iter().filter(|r| visible(r,&w.checkpoint.excluded)).collect() }), muted: Some(inyon_core::features::organize::native_muted(host)) } }
// A conversation belongs to tmux whenever the same machine/agent/id is present there.
// Keep raw collector rows separate: cached pane bindings must not survive a handoff.
fn bind_from_hosts(host: &str, rows: &mut [NativeActivity], hosts: &[inyon_protocol::HostState]) {
    let Some(h)=hosts.iter().find(|h| h.config.id==host) else { return };
    let panes: Vec<_> = h.sessions.iter().flat_map(|s| &s.windows).flat_map(|w| &w.panes).filter(|p| !p.dead).collect();
    for row in rows {
        row.pane = panes.iter().find(|p| p.agent.as_ref().is_some_and(|a|
            a.kind==row.agent.unwrap_or(inyon_protocol::AgentKind::Devin) && a.session_id.as_deref()==Some(row.id.as_str())))
            .map(|p| p.id.clone())
            .or_else(|| row.pane.as_ref().filter(|id| panes.iter().any(|p| p.id==**id)).cloned());
    }
}
fn bind_panes(host: &str, rows: &mut [NativeActivity]) { bind_from_hosts(host, rows, &registry().overview()); }
pub(crate) fn suppressed_notice(msg: &ServerMsg, hosts: &[inyon_protocol::HostState]) -> bool {
    let ServerMsg::NativeNotify { host, session, .. } = msg else { return false };
    let tmux=hosts.iter().filter(|h| h.config.id==*host).flat_map(|h| &h.sessions).flat_map(|s| &s.windows).flat_map(|w| &w.panes)
        .any(|p| !p.dead && p.agent.as_ref().is_some_and(|a| a.session_id.as_deref()==Some(session.as_str())));
    tmux || WATCHES.with(|all| all.borrow().get(host).map(|w| w.borrow().checkpoint.excluded.contains(session)))
        .unwrap_or_else(|| kv::get::<Checkpoint>(&key(host)).is_some_and(|c| c.excluded.contains(session)))
}
// Registry identity can arrive after a collector update, and can change while the
// transcript is quiet. Reproject on overview changes, without another SSH request.
pub(crate) fn reconcile() {
    let hosts=registry().overview();
    let messages=WATCHES.with(|all| all.borrow().iter().filter_map(|(host,w)| {
        let mut w=w.borrow_mut();
        if !w.online || !hosts.iter().any(|h| h.config.id==*host && h.status==HostStatus::Online) { return None; }
        let mut rows=w.source_rows.clone(); bind_from_hosts(host,&mut rows,&hosts);
        inyon_core::features::recent_work::native(host,&mut rows,true);
        if rows==w.rows { return None; }
        w.checkpoint.history.retain(|item| !rows.iter().any(|r| r.id==item.id && r.agent==item.agent && r.pane.is_some()));
        w.rows=rows;
        let _=kv::set(&key(host),&w.checkpoint);
        Some(snapshot(host,&w))
    }).collect::<Vec<_>>());
    for message in messages { crate::clients::announce(&message); }
}
pub(crate) fn snapshots() -> Vec<ServerMsg> { WATCHES.with(|all| all.borrow().iter().map(|(h,w)| snapshot(h,&w.borrow())).collect()) }
fn disconnected(host: &str, w: &mut Watch) {
    inyon_core::features::recent_work::native(host,&mut w.rows,false);
    if let Some(s) = w.stream.take() { s.kill(); }
    w.generation += 1; w.retry = now_ms() + 10_000;
    if w.online { w.online = false; crate::clients::announce(&snapshot(host,w)); }
}
pub(crate) fn start() {
    if STARTED.with(|s| s.replace(true)) { return; }
    spawn(async {
        loop {
            let hosts = registry().overview();
            WATCHES.with(|all| {
                for (id, w) in all.borrow().iter() {
                    let connected = hosts.iter().any(|h| h.config.id == *id && h.status == HostStatus::Online);
                    let mut w = w.borrow_mut();
                    if (w.stream.is_some() || w.online) && (!connected || now_ms().saturating_sub(w.heard) > 90_000) { disconnected(id, &mut w); }
                }
            });
            for host in hosts.iter().filter(|h| h.status == HostStatus::Online && h.os.as_deref().is_some_and(|os| os.to_lowercase().contains("darwin") || os.to_lowercase().contains("mac"))) {
                let id = host.config.id.clone();
                let w = WATCHES.with(|all| all.borrow_mut().entry(id.clone()).or_insert_with(|| Rc::new(RefCell::new(Watch { stream: None, generation: 0, heard: now_ms(), retry: 0, online: false, source_rows: vec![], rows: vec![], checkpoint: kv::get(&key(&id)).unwrap_or_default() }))).clone());
                if w.borrow().stream.is_some() || now_ms() < w.borrow().retry { continue; }
                let Some(rt) = registry().get(&id) else { continue };
                let machine = rt.borrow().host.clone();
                let base = include_str!("../../inyon-core/src/features/devin_status.py").replace("if __name__ == '__main__':\n    watch()", "");
                let source = format!("{base}\n{}", include_str!("../../inyon-core/src/features/native_status.py"));
                let command = format!("exec python3 -u -c {}", shq(&source));
                let weak = Rc::downgrade(&w); let h = id.clone(); let machine_name = host.config.name.clone();
                w.borrow_mut().generation += 1; let generation = w.borrow().generation;
                let stream = machine.stream(&command, move |line| {
                    let (Some(w), Ok(v)) = (weak.upgrade(), serde_json::from_str::<Value>(&line)) else { return };
                    let mut w = w.borrow_mut();
                    if w.generation != generation { return; }
                    w.heard = now_ms();
                    if v["heartbeat"] == true { return; }
                    if v.get("error").is_some() { if w.online { inyon_core::features::recent_work::native(&h,&mut w.rows,false); w.online=false; crate::clients::announce(&snapshot(&h,&w)); } return; }
                    let mut rows = if let Some(full) = v.get("sessions") {
                        let Ok(rows) = serde_json::from_value::<Vec<NativeActivity>>(full.clone()) else { return }; rows
                    } else {
                        let Ok(updates) = serde_json::from_value::<Vec<NativeActivity>>(v["updates"].clone()) else { return };
                        let Ok(removed) = serde_json::from_value::<Vec<(inyon_protocol::AgentKind,String)>>(v["removed"].clone()) else { return };
                        let mut rows=w.source_rows.clone();
                        rows.retain(|r| !removed.iter().any(|(a,id)| Some(*a)==r.agent && *id==r.id) && !updates.iter().any(|u| u.agent==r.agent && u.id==r.id));
                        rows.extend(updates); rows
                    };
                    w.source_rows=rows.clone();
                    bind_panes(&h, &mut rows);
                    let available = v["available"] == true;
                    inyon_core::features::recent_work::native(&h,&mut rows,available);
                    let notices = if available { w.checkpoint.apply(&rows, now_ms()) } else { vec![] };
                    if available { let _ = kv::set(&key(&h), &w.checkpoint); }
                    let changed = w.rows != rows || w.online != available;
                    w.rows=rows; w.online=available;
                    if changed { crate::clients::announce(&snapshot(&h,&w)); }
                    drop(w);
                    for row in notices { crate::clients::announce(&completion_notice(&h, &machine_name, row)); }
                }, true);
                match stream {
                    Ok(stream) => {
                        w.borrow_mut().heard=now_ms(); w.borrow_mut().stream=Some(stream.clone());
                        let weak=Rc::downgrade(&w); let h=id.clone();
                        spawn(async move { let _=stream.exited.wait().await; if let Some(w)=weak.upgrade() { let mut w=w.borrow_mut(); if w.generation==generation { disconnected(&h,&mut w); } } });
                    }
                    Err(_) => w.borrow_mut().retry=now_ms()+30_000,
                }
            }
            reconcile();
            sleep(5_000).await;
        }
    });
}

fn completion_notice(host: &str, machine: &str, row: NativeActivity) -> ServerMsg {
    let agent = match row.agent { Some(inyon_protocol::AgentKind::Codex)=>"Codex", Some(inyon_protocol::AgentKind::Antigravity)=>"AGY", _=>"Devin" };
    let body = match row.body.filter(|body| !body.is_empty()) {
        Some(body) if row.title.is_empty() || row.title == body => body,
        Some(body) => format!("{}\n{body}", row.title),
        None if !row.title.is_empty() => row.title,
        None => format!("{agent} finished"),
    };
    ServerMsg::NativeNotify { host: host.into(), session: row.id, title: format!("{agent} ({machine}): 完成"), body }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id:&str,state:AgentState,token:Option<&str>) -> NativeActivity { NativeActivity { agent:None,source:None,id:id.into(),title:"San Diego".into(),state,last_working_at:None,updated:3,pane:None,completion:token.map(str::to_owned),body:None } }
    #[test]
    fn completion_title_is_stable_and_conversation_details_and_route_are_preserved() {
        let mut finished = row("park", AgentState::Idle, Some("a"));
        finished.body = Some("Walk ready".into());
        let ServerMsg::NativeNotify { host, session, title, body } = completion_notice("laptop", "Test Mac", finished) else { panic!("expected completion") };
        assert_eq!((host.as_str(), session.as_str()), ("laptop", "park"));
        assert_eq!(title, "Devin (Test Mac): 完成");
        assert_eq!(body, "San Diego\nWalk ready");
    }
    #[test]
    fn baseline_reconnect_and_handoff_do_not_repeat_finishes() {
        let mut c=Checkpoint::default();let a=row("park",AgentState::Idle,Some("a"));
        assert!(c.apply(&[a.clone()],1000).is_empty());
        assert!(c.apply(&[row("park",AgentState::Working,None)],2000).is_empty());
        assert_eq!(c.apply(&[row("park",AgentState::Idle,Some("b"))],3000).len(),1);
        let mut resumed:Checkpoint=serde_json::from_value(serde_json::to_value(c).unwrap()).unwrap();
        let mut b=row("park",AgentState::Idle,Some("b"));b.pane=Some("%2".into());assert!(resumed.apply(&[b],4000).is_empty());
    }
    #[test]
    fn interrupted_is_not_done_and_fast_new_turn_notifies() {
        let mut c=Checkpoint::default();c.apply(&[],1000);
        assert!(c.apply(&[row("park",AgentState::Unknown,None)],2000).is_empty());
        assert_eq!(c.apply(&[row("beach",AgentState::Idle,Some("x"))],3000).len(),1);
        assert!(c.apply(&[row("park",AgentState::Idle,None)],4000).is_empty());
    }
    #[test]
    fn cancelling_a_live_turn_is_idle_without_a_completion_notice() {
        let mut c=Checkpoint::default();
        c.apply(&[row("park",AgentState::Idle,Some("a"))],1000);
        c.apply(&[row("park",AgentState::Working,None)],2000);
        assert!(c.apply(&[row("park",AgentState::Idle,None)],3000).is_empty());
        let mut resumed:Checkpoint=serde_json::from_value(serde_json::to_value(c).unwrap()).unwrap();
        assert!(resumed.apply(&[row("park",AgentState::Idle,None)],4000).is_empty());
        resumed.apply(&[row("park",AgentState::Working,None)],5000);
        assert_eq!(resumed.apply(&[row("park",AgentState::Idle,Some("b"))],6000).len(),1);
    }
    #[test]
    fn reconnect_recovers_active_snapshot_and_history_is_bounded_without_replaying() {
        let mut c=Checkpoint::default();
        let busy=row("park",AgentState::Working,None);
        assert!(c.apply(&[busy.clone()],1000).is_empty());
        let mut c:Checkpoint=serde_json::from_value(serde_json::to_value(c).unwrap()).unwrap();
        assert!(c.apply(&[busy],2000).is_empty());
        for n in 0..35 {
            c.apply(&[row("park",AgentState::Working,None)],3000+n*2000);
            assert_eq!(c.apply(&[row("park",AgentState::Idle,Some(&format!("turn-{n}")))],4000+n*2000).len(),1);
        }
        assert_eq!(c.history.len(),30);
        assert_eq!(c.history[0].completion.as_deref(),Some("turn-34"));
        assert!(c.apply(&[row("park",AgentState::Idle,Some("turn-34"))],100_000).is_empty());
    }

    fn tmux_host() -> inyon_protocol::HostState {
        serde_json::from_value(serde_json::json!({
            "config":{"id":"mac","name":"Test Mac","kind":"ssh"},"status":"online","integration":"unknown","tmux":"ok","agents":[],"updatedAt":0,
            "sessions":[{"id":"$1","name":"San Diego","attached":0,"windows":[{"id":"@1","index":0,"name":"w","active":true,"activity":0,"panes":[
                {"id":"%37","index":0,"active":true,"command":"agy","cwd":"/w","title":"agy","width":100,"height":30,"dead":false,
                 "agent":{"kind":"antigravity","pid":1,"state":"working","sessionId":"park"}}
            ]}]}]
        })).unwrap()
    }
    #[test]
    fn tmux_ownership_is_exact_and_releases_after_pane_removal() {
        crate::test_util::core();
        let mut host=tmux_host();
        let mut raw=row("park",AgentState::Working,None); raw.agent=Some(inyon_protocol::AgentKind::Antigravity);
        let mut rows=vec![raw.clone()]; bind_from_hosts("mac",&mut rows,&[host.clone()]);
        assert_eq!(rows[0].pane.as_deref(),Some("%37"));
        let mut other_agent=raw.clone(); other_agent.agent=Some(inyon_protocol::AgentKind::Codex);
        let mut other=vec![other_agent]; bind_from_hosts("mac",&mut other,&[host.clone()]); assert!(other[0].pane.is_none());
        let mut other=vec![raw.clone()]; bind_from_hosts("another-mac",&mut other,&[host.clone()]); assert!(other[0].pane.is_none());
        let notice=completion_notice("mac","Test Mac",raw.clone());
        assert!(suppressed_notice(&notice,&[host.clone()]));
        host.sessions.clear();
        bind_from_hosts("mac",&mut rows,&[host.clone()]); assert!(rows[0].pane.is_none());
        assert!(!suppressed_notice(&notice,&[host]));
        // Projection never mutates the collector's identity or requires a new transcript update.
        assert!(raw.pane.is_none());
    }
    #[test]
    fn tmux_finishes_are_seen_but_never_native_notices_or_history() {
        let mut c=Checkpoint::default(); c.apply(&[],1000);
        let mut busy=row("park",AgentState::Working,None); busy.pane=Some("%37".into());
        c.apply(&[busy],2000);
        let mut done=row("park",AgentState::Idle,Some("a")); done.pane=Some("%37".into());
        assert!(c.apply(&[done.clone()],3000).is_empty()); assert!(c.history.is_empty());
        done.pane=None;
        assert!(c.apply(&[done],4000).is_empty(),"releasing tmux must not replay its last completion");
        c.apply(&[row("park",AgentState::Working,None)],5000);
        assert_eq!(c.apply(&[row("park",AgentState::Idle,Some("b"))],6000).len(),1);
        let mut taken=row("park",AgentState::Working,None); taken.pane=Some("%38".into());
        c.apply(&[taken],7000); assert!(c.history.is_empty(),"handoff removes native history duplicates");
    }
    #[test]
    fn old_mixed_history_is_migrated_without_replaying_saved_transcripts() {
        let old=serde_json::json!({"initialized":true,"at":1000,"seen":{"park":"a"},"history":[row("park",AgentState::Idle,Some("a"))],"history_initialized":true});
        let mut c:Checkpoint=serde_json::from_value(old).unwrap();
        assert!(c.apply(&[row("park",AgentState::Idle,Some("a"))],2000).is_empty());
        assert!(c.history.is_empty()); assert!(c.native_only_history);
    }

    fn codex_row(id:&str,state:AgentState,token:Option<&str>,source:&str) -> NativeActivity {
        let mut r=row(id,state,token);r.agent=Some(inyon_protocol::AgentKind::Codex);r.source=Some(source.into());r
    }
    #[test]
    fn headless_codex_is_excluded_from_activity_finishes_history_and_replay_after_restart() {
        crate::test_util::core();
        let mut c=Checkpoint::default();c.apply(&[],1000);
        let busy=codex_row("park",AgentState::Working,None,"exec");
        assert!(c.apply(&[busy.clone()],2000).is_empty());
        assert!(!visible(&busy,&c.excluded));
        let done=codex_row("park",AgentState::Idle,Some("a"),"exec");
        // A previous build may have saved this same completion without origin metadata.
        let mut old=done.clone();old.source=None;c.history.push(old);
        assert!(c.apply(&[done.clone()],3000).is_empty());assert!(c.history.is_empty());
        let mut restored:Checkpoint=serde_json::from_value(serde_json::to_value(c).unwrap()).unwrap();
        assert!(restored.apply(&[done],4000).is_empty());assert!(restored.excluded.contains("park"));
        let host="test-headless-replay";kv::set(&key(host),&restored).unwrap();
        assert!(suppressed_notice(&completion_notice(host,"Test Mac",busy),&[]));
        assert!(!suppressed_notice(&completion_notice("another-mac","Test Mac",row("park",AgentState::Idle,Some("a"))),&[]));
        kv::del(&key(host));
    }
    #[test]
    fn interactive_app_and_plugin_conversations_remain_visible_and_notify() {
        for source in ["vscode","cli","appServer","unknown"] {
            let mut c=Checkpoint::default();c.apply(&[],1000);
            let busy=codex_row("park",AgentState::Working,None,source);
            c.apply(&[busy.clone()],2000);assert!(visible(&busy,&c.excluded));
            assert_eq!(c.apply(&[codex_row("park",AgentState::Idle,Some("a"),source)],3000).len(),1);
            assert_eq!(c.history.len(),1);
        }
        let mut c=Checkpoint::default();c.apply(&[],1000);
        for source in ["subagent",r#"{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}"#] {
            let busy=codex_row("park",AgentState::Working,None,source);c.apply(&[busy.clone()],2000);assert!(!visible(&busy,&c.excluded));
        }
        // A new explicit interactive origin restores visibility without replaying the old finish.
        c.apply(&[codex_row("park",AgentState::Idle,Some("old"),"exec")],3000);
        assert!(c.apply(&[codex_row("park",AgentState::Idle,Some("old"),"vscode")],4000).is_empty());
        assert!(!c.excluded.contains("park"));
        let busy=codex_row("park",AgentState::Working,None,"vscode");c.apply(&[busy.clone()],5000);
        assert!(visible(&busy,&c.excluded));
        assert_eq!(c.apply(&[codex_row("park",AgentState::Idle,Some("new"),"vscode")],6000).len(),1);
    }

}
