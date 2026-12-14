//! Hub-owned activity timestamps for Overview Working and Recent views.
//! These never change agent state, completion delivery, or monitor counts.
use std::{cell::RefCell, collections::{HashMap, HashSet}};
use serde::{Deserialize, Serialize};
use inyon_protocol::{AgentKind, AgentState, HostState, HostStatus, NativeActivity};
use crate::{clock::now_ms, platform::store::kv};

pub const KEEP_MS: u64 = 10 * 60_000;
const KEY: &str = "overview/recent-work";
#[derive(Clone, Default, Serialize, Deserialize)]
struct Entry { at: u64, busy: bool, #[serde(default)] since: u64 }
#[derive(Default)]
struct Tracker { entries: HashMap<String, Entry>, saved: u64, dirty: bool }
impl Tracker {
    fn observe(&mut self, key: String, busy: bool, idle: bool, now: u64) -> Option<u64> {
        if busy {
            let entry=self.entries.entry(key).or_default();
            self.dirty |= !entry.busy;
            if !entry.busy || entry.since==0 { entry.since=now; }
            entry.at=now; entry.busy=true;
            // No changing timestamp in active snapshots: don't send extra deltas for clocks.
            return Some(entry.since);
        }
        let entry=self.entries.get_mut(&key)?;
        if entry.busy {
            // Unknown/offline is not a fresh completion. Keep the last actual observation.
            if idle && now.saturating_sub(entry.at)<KEEP_MS { entry.at=now; }
            entry.busy=false; self.dirty=true;
        }
        Some(entry.at)
    }
    fn finish_scope(&mut self, prefix: &str, observed: &HashSet<String>) {
        for (key, entry) in &mut self.entries {
            if entry.busy && key.starts_with(prefix) && !observed.contains(key) {
                entry.busy=false; self.dirty=true;
            }
        }
    }
    fn save(&mut self, now: u64) {
        if !self.dirty && now.saturating_sub(self.saved)<30_000 { return; }
        // Bound dormant identities, not the age of a currently displayed conversation.
        if self.entries.len()>4096 {
            let mut dormant:Vec<_>=self.entries.iter().filter(|(_,e)| !e.busy).map(|(k,e)| (k.clone(),e.at)).collect();
            dormant.sort_by_key(|(_,at)| *at);
            for (key,_) in dormant.into_iter().take(self.entries.len()-4096) { self.entries.remove(&key); }
        }
        if kv::set(KEY,&self.entries).is_ok() { self.saved=now; self.dirty=false; }
    }
}
thread_local! { static TRACKER: RefCell<Option<Tracker>> = const { RefCell::new(None) }; }
fn with<T>(f: impl FnOnce(&mut Tracker,u64)->T) -> T {
    TRACKER.with(|slot| {
        let mut slot=slot.borrow_mut();
        let tracker=slot.get_or_insert_with(|| {
            let mut entries:HashMap<String,Entry>=kv::get(KEY).unwrap_or_default();
            // A Hub restart must not turn an old busy checkpoint into a new idle transition.
            for entry in entries.values_mut() { entry.busy=false; }
            Tracker { entries, ..Tracker::default() }
        });
        let now=now_ms(); let result=f(tracker,now); tracker.save(now); result
    })
}
fn identity(scope:&str,host:&str,kind:AgentKind,id:&str)->String {
    serde_json::to_string(&(scope,host,kind,id)).unwrap()
}
pub fn hosts(hosts: &mut [HostState]) {
    with(|tracker,now| {
        let mut observed=HashSet::new();
        for h in hosts { for s in &mut h.sessions { for w in &mut s.windows { for p in &mut w.panes {
            let Some(a)=&mut p.agent else { continue };
            let fallback=format!("{}:{}",p.id,a.pid);
            let key=identity("tmux",&h.config.id,a.kind,a.session_id.as_deref().unwrap_or(&fallback));
            // A newly identified conversation inherits only its same-process, unidentified record.
            if a.session_id.is_some() {
                let unknown=identity("tmux",&h.config.id,a.kind,&fallback);
                if let Some(old)=tracker.entries.remove(&unknown) { tracker.entries.entry(key.clone()).or_insert(old); }
            }
            let online=h.status==HostStatus::Online && !p.dead;
            let busy=online && (a.state==AgentState::Working || (a.state==AgentState::Idle && a.background.as_deref().is_some_and(|b| !b.is_empty())));
            observed.insert(key.clone());
            a.last_working_at=tracker.observe(key,busy,online && a.state==AgentState::Idle,now);
        } } } }
        tracker.finish_scope("[\"tmux\",",&observed);
    });
}
pub fn native(host:&str,rows:&mut [NativeActivity],online:bool) {
    with(|tracker,now| {
        let mut observed=HashSet::new();
        for row in rows {
            let key=identity("native",host,row.agent.unwrap_or(AgentKind::Devin),&row.id);
            let eligible=online && row.pane.is_none();
            observed.insert(key.clone());
            row.last_working_at=tracker.observe(key,eligible && row.state==AgentState::Working,eligible && row.state==AgentState::Idle,now);
        }
        tracker.finish_scope(&format!("[\"native\",{},",serde_json::to_string(host).unwrap()),&observed);
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn work_timestamps_remain_stable_and_survive_the_working_filter_deadline() {
        let mut t=Tracker::default();
        assert_eq!(t.observe("park".into(),false,true,1000),None);
        assert_eq!(t.observe("park".into(),true,false,2000),Some(2000));
        assert_eq!(t.observe("park".into(),true,false,8000),Some(2000));
        assert_eq!(t.observe("park".into(),false,true,10000),Some(10000));
        assert_eq!(t.observe("park".into(),false,true,609999),Some(10000));
        assert_eq!(t.observe("park".into(),false,true,610000),Some(10000));
        assert_eq!(t.observe("park".into(),true,false,620000),Some(620000));
        assert_eq!(t.observe("park".into(),false,true,630000),Some(630000));
    }
    #[test]
    fn disconnect_and_restart_do_not_fabricate_recent_work() {
        let mut t=Tracker::default();t.observe("park".into(),true,false,1000);
        assert_eq!(t.observe("park".into(),false,false,2000),Some(1000));
        assert_eq!(t.observe("park".into(),false,true,3000),Some(1000));
        t.observe("park".into(),true,false,4000);
        let mut entries:HashMap<String,Entry>=serde_json::from_value(serde_json::to_value(&t.entries).unwrap()).unwrap();
        for entry in entries.values_mut() { entry.busy=false; }
        let mut restored=Tracker { entries, ..Tracker::default() };
        assert_eq!(restored.observe("park".into(),false,true,605000),Some(4000));
        assert_eq!(restored.observe("park".into(),true,false,606000),Some(606000));
        assert_eq!(restored.observe("park".into(),false,true,607000),Some(607000));
    }
    #[test]
    fn disappearing_rows_cannot_restart_the_idle_timer() {
        let mut t=Tracker::default();let key=identity("native","mac",AgentKind::Codex,"park");
        t.observe(key.clone(),true,false,1000);
        t.finish_scope("[\"native\",\"mac\",",&HashSet::new());
        assert_eq!(t.observe(key.clone(),false,true,3000),Some(1000));
        t.observe(key.clone(),true,false,4000);
        assert_eq!(t.observe(key,false,true,700000),Some(4000));
    }
    #[test]
    fn identities_do_not_transfer_activity_to_another_conversation_or_host() {
        let mut t=Tracker::default();let key=identity("tmux","mac",AgentKind::Codex,"park");
        t.observe(key.clone(),true,false,1000);t.observe(key,false,true,2000);
        for key in [identity("tmux","mac",AgentKind::Codex,"beach"),identity("tmux","other",AgentKind::Codex,"park"),identity("native","mac",AgentKind::Codex,"park")] {
            assert_eq!(t.observe(key,false,true,3000),None);
        }
    }
}
