//! One passive observer per connected Mac, owned by the Hub's existing SSH transport.
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::Rc};
use inyon_core::{clock::now_ms, hosts::{host::{shq, StreamHandle}, registry::registry}, platform::{rt::{sleep, spawn}, store::kv}};
use inyon_protocol::{AgentState, DevinActivity, HostStatus, ServerMsg};
use serde::{Serialize, Deserialize};
use serde_json::Value;

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint { initialized: bool, at: u64, seen: HashMap<String, String> }
impl Checkpoint {
    fn apply(&mut self, rows: &[DevinActivity], now: u64) -> Vec<DevinActivity> {
        let mut done = vec![];
        for row in rows {
            let previous = self.seen.get(&row.id);
            if row.state == AgentState::Idle {
                if let Some(token) = &row.completion {
                    let changed = previous.is_some_and(|old| old != "?" && old != token);
                    let new_turn = previous.is_none() && row.updated >= self.at / 1000;
                    if self.initialized && (changed || new_turn) { done.push(row.clone()); }
                    self.seen.insert(row.id.clone(), token.clone());
                }
            } else if row.state == AgentState::Working {
                let old = self.seen.entry(row.id.clone()).or_default();
                if old == "?" { old.clear(); }
            } else { self.seen.entry(row.id.clone()).or_insert_with(|| "?".into()); }
        }
        // Keep state bounded. Current sessions include live owners even outside the recent list.
        if self.seen.len() > 4096 { self.seen.retain(|id, _| rows.iter().any(|r| r.id == *id)); }
        self.initialized = true; self.at = now; done
    }
}
struct Watch { stream: Option<StreamHandle>, generation: u64, heard: u64, retry: u64, online: bool, rows: Vec<DevinActivity>, checkpoint: Checkpoint }
thread_local! {
    static WATCHES: RefCell<HashMap<String, Rc<RefCell<Watch>>>> = RefCell::new(HashMap::new());
    static STARTED: Cell<bool> = const { Cell::new(false) };
}
fn key(host: &str) -> String { format!("devin-status/{}", inyon_core::platform::store::key_part(host)) }
fn snapshot(host: &str, w: &Watch) -> ServerMsg { ServerMsg::DevinStatus { host: host.into(), online: w.online, sessions: if w.online { w.rows.clone() } else { vec![] } } }
pub(crate) fn owns(host: &str) -> bool { WATCHES.with(|all| all.borrow().get(host).is_some_and(|w| w.borrow().online)) }
pub(crate) fn snapshots() -> Vec<ServerMsg> { WATCHES.with(|all| all.borrow().iter().map(|(h,w)| snapshot(h,&w.borrow())).collect()) }
fn disconnected(host: &str, w: &mut Watch) {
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
                let w = WATCHES.with(|all| all.borrow_mut().entry(id.clone()).or_insert_with(|| Rc::new(RefCell::new(Watch { stream: None, generation: 0, heard: now_ms(), retry: 0, online: false, rows: vec![], checkpoint: kv::get(&key(&id)).unwrap_or_default() }))).clone());
                if w.borrow().stream.is_some() || now_ms() < w.borrow().retry { continue; }
                let Some(rt) = registry().get(&id) else { continue };
                let machine = rt.borrow().host.clone();
                let command = format!("exec python3 -u -c {}", shq(include_str!("../../inyon-core/src/features/devin_status.py")));
                let weak = Rc::downgrade(&w); let h = id.clone(); let machine_name = host.config.name.clone();
                w.borrow_mut().generation += 1; let generation = w.borrow().generation;
                let stream = machine.stream(&command, move |line| {
                    let (Some(w), Ok(v)) = (weak.upgrade(), serde_json::from_str::<Value>(&line)) else { return };
                    let mut w = w.borrow_mut();
                    if w.generation != generation { return; }
                    w.heard = now_ms();
                    if v["heartbeat"] == true { return; }
                    if v.get("error").is_some() { if w.online { w.online=false; crate::clients::announce(&snapshot(&h,&w)); } return; }
                    let Ok(rows) = serde_json::from_value::<Vec<DevinActivity>>(v["sessions"].clone()) else { return };
                    let available = v["available"] == true;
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
            sleep(5_000).await;
        }
    });
}

fn completion_notice(host: &str, machine: &str, row: DevinActivity) -> ServerMsg {
    let body = match row.body.filter(|body| !body.is_empty()) {
        Some(body) if row.title.is_empty() || row.title == body => body,
        Some(body) => format!("{}\n{body}", row.title),
        None if !row.title.is_empty() => row.title,
        None => "Devin finished".into(),
    };
    ServerMsg::DevinNotify { host: host.into(), session: row.id, title: format!("Devin ({machine}): 完成"), body }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id:&str,state:AgentState,token:Option<&str>) -> DevinActivity { DevinActivity { id:id.into(),title:"San Diego".into(),state,updated:3,pane:None,completion:token.map(str::to_owned),body:None } }
    #[test]
    fn completion_title_is_stable_and_conversation_details_and_route_are_preserved() {
        let mut finished = row("park", AgentState::Idle, Some("a"));
        finished.body = Some("Walk ready".into());
        let ServerMsg::DevinNotify { host, session, title, body } = completion_notice("laptop", "Test Mac", finished) else { panic!("expected completion") };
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
}
