//! Bounded notification history for clients that explicitly opt into resumable delivery.
//! Stored by the Hub, not inferred from changes in the phone's overview.
use inyon_core::clock::now_ms;
use inyon_core::platform::{console, store::kv};
use inyon_protocol::{HostState, HostStatus, AgentState, NotifyKind, ServerMsg};
use serde::{Deserialize, Serialize};

const KEY: &str = "notifications/events";
const LIMIT: usize = 256;
const TTL: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Event {
    pub cursor: String,
    pub at: u64,
    pub event: ServerMsg,
}
#[derive(Serialize, Deserialize)]
struct Journal {
    epoch: String,
    seq: u64,
    events: Vec<Event>,
}
impl Journal {
    fn cursor(&self) -> String { format!("{}:{}", self.epoch, self.seq) }
    fn prune(&mut self, now: u64) {
        self.events.retain(|e| now.saturating_sub(e.at) <= TTL);
        let extra = self.events.len().saturating_sub(LIMIT);
        self.events.drain(..extra);
    }
}
fn load() -> Journal {
    kv::get(KEY).unwrap_or_else(|| Journal { epoch: crate::http::random_hex(16), seq: 0, events: vec![] })
}
fn save(j: &Journal) {
    if let Err(e) = kv::set(KEY, j) { console::error(&format!("notification history: {e}")); }
}
pub(crate) fn is_notice(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::Notify { .. } | ServerMsg::PageNotify { .. } | ServerMsg::CompanionReply { .. } | ServerMsg::NativeNotify { .. })
}
pub(crate) fn record(msg: &ServerMsg) -> Option<Event> {
    if !is_notice(msg) || inyon_core::features::organize::notification_muted(msg) { return None; }
    let mut event = msg.clone();
    // A notification is an excerpt, never an unbounded conversation cache.
    fn clip(s: &mut String) { *s = s.chars().take(2048).collect(); }
    match &mut event {
        ServerMsg::Notify { title, body, .. } | ServerMsg::PageNotify { title, body, .. } | ServerMsg::NativeNotify { title, body, .. } => { clip(title); clip(body); }
        ServerMsg::CompanionReply { text, .. } => clip(text),
        _ => unreachable!(),
    }
    let mut j = load();
    j.seq += 1;
    let e = Event { cursor: j.cursor(), at: now_ms(), event };
    j.events.push(e.clone());
    j.prune(e.at); save(&j); Some(e)
}
/// No cursor means a fresh subscription: start now, don't alert about old work.
pub(crate) fn resume(after: Option<&str>) -> (Vec<Event>, String, bool) {
    let mut j = load(); j.prune(now_ms()); save(&j);
    let tip = j.cursor();
    let Some(after) = after.filter(|a| !a.is_empty()) else { return (vec![], tip, false); };
    if after == tip { return (vec![], tip, false); }
    let seq = after.strip_prefix(&format!("{}:", j.epoch)).and_then(|s| s.parse::<u64>().ok());
    let oldest = j.events.first().and_then(|e| e.cursor.rsplit(':').next()?.parse::<u64>().ok()).unwrap_or(j.seq + 1);
    let gap = seq.is_none_or(|s| s > j.seq || s.saturating_add(1) < oldest);
    let events = j.events.into_iter().filter(|e| gap || seq.is_some_and(|s| e.cursor.rsplit(':').next().and_then(|v| v.parse::<u64>().ok()).is_some_and(|n| n > s))).collect();
    (events, tip, gap)
}
pub(crate) fn replayable(m: &ServerMsg, hosts: &[HostState]) -> bool {
    if inyon_core::features::organize::notification_muted(m) || crate::devin_status::suppressed_notice(m, hosts) { return false; }
    if let ServerMsg::Notify { host, pane, kind: NotifyKind::Waiting, .. } = m {
        // A historical question is actionable only when the current snapshot confirms it.
        return hosts.iter().filter(|h| h.config.id == *host && h.status == HostStatus::Online)
            .flat_map(|h| &h.sessions).flat_map(|s| &s.windows).flat_map(|w| &w.panes)
            .any(|p| p.id == *pane && !p.dead && p.agent.as_ref().is_some_and(|a| a.state == AgentState::Waiting));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() { inyon_core::features::organize::reset(); crate::test_util::core(); inyon_core::platform::store::use_store(std::rc::Rc::new(inyon_core::platform::store::MemoryStore::new())); }
    fn done() -> ServerMsg { ServerMsg::Notify { host: "laptop".into(), pane: "%1".into(), kind: NotifyKind::Done, title: "Done".into(), body: "San Diego itinerary".into(), agent: None } }
    #[test]
    fn same_content_has_distinct_ids_and_resumes_once() {
        setup(); let (_, baseline, _) = resume(None);
        let a = record(&done()).unwrap(); let b = record(&done()).unwrap();
        assert_ne!(a.cursor, b.cursor);
        let (rows, tip, gap) = resume(Some(&baseline)); assert_eq!(rows.len(), 2); assert!(!gap); assert_eq!(tip, b.cursor);
        assert_eq!(resume(Some(&a.cursor)).0.len(), 1); assert!(resume(Some(&tip)).0.is_empty());
        assert!(resume(None).0.is_empty()); // restarting a monitor without a cursor doesn't replay
        assert_eq!(load().cursor(), tip); // persisted, not tied to a socket or process-local counter
    }
    #[test]
    fn pre_upgrade_connection_notices_are_not_replayed() {
        setup(); let (_, baseline, _) = resume(None);
        let mut journal = load();
        for kind in [NotifyKind::Offline, NotifyKind::Online] {
            journal.seq += 1;
            journal.events.push(Event { cursor: journal.cursor(), at: now_ms(), event: ServerMsg::Notify {
                host: "laptop".into(), pane: String::new(), kind, title: "Connection changed".into(), body: String::new(), agent: None,
            }});
        }
        save(&journal);
        let completion = record(&done()).unwrap();
        let (rows, tip, gap) = resume(Some(&baseline));
        assert_eq!(rows.len(), 3); assert!(!gap); assert_eq!(tip, completion.cursor);
        let replay: Vec<_> = rows.iter().filter(|e| replayable(&e.event, &[])).collect();
        assert_eq!(replay.len(), 1); assert_eq!(replay[0].cursor, completion.cursor);
    }

    #[test]
    fn history_is_bounded_and_reports_gaps() {
        setup(); let (_, old, _) = resume(None);
        for _ in 0..LIMIT+2 { record(&done()); }
        let (rows, _, gap) = resume(Some(&old)); assert_eq!(rows.len(), LIMIT); assert!(gap);
        assert!(resume(Some("other-hub:1")).2);
        let mut j = load(); for e in &mut j.events { e.at = 0; } j.prune(TTL+1); assert!(j.events.is_empty());
    }
    #[test]
    fn stale_waiting_is_not_replayed_and_companion_is_recorded() {
        setup(); let m = ServerMsg::Notify { host: "laptop".into(), pane: "%1".into(), kind: NotifyKind::Waiting, title: "Choose".into(), body: "Park?".into(), agent: None };
        assert!(!replayable(&m, &[])); assert!(replayable(&done(), &[]));
        let c = ServerMsg::CompanionReply { id: "reply1".into(), host: "laptop".into(), pane: "%1".into(), text: "Beach".into(), error: None, at: 1 };
        assert!(record(&c).is_some()); assert!(record(&ServerMsg::Pong).is_none());
    }
}
