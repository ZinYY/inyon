//! Serialise independent mutations of the same pane or native conversation.
//! Same-ID retries join the receipt *before* entering this guard. Never queue a
//! different request: after a rewind its original boundary may no longer exist.
use super::*;
use std::collections::HashSet;

type Key = (String, String, String);
thread_local! {
    static HELD: RefCell<HashSet<Key>> = RefCell::new(HashSet::new());
}
pub struct MessageGuard(Vec<Key>);
impl Drop for MessageGuard {
    fn drop(&mut self) {
        HELD.with(|held| {
            let mut held = held.borrow_mut();
            for k in &self.0 { held.remove(k); }
        });
    }
}
fn conflict() -> HubError {
    http(409, "Another action is already in progress for this conversation. Wait for it to finish, then check the conversation before trying again.")
}
fn keys(host: &str, pane: &str, session: Option<(&str, &str)>) -> Vec<Key> {
    let mut keys = vec![(host.to_owned(), "pane".to_owned(), pane.to_owned())];
    if let Some((agent, id)) = session.filter(|(_, id)| !id.is_empty()) {
        keys.push((host.to_owned(), agent.to_owned(), id.to_owned()));
    }
    keys
}
fn claim(keys: Vec<Key>) -> HubResult<MessageGuard> {
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        if keys.iter().any(|k| held.contains(k)) { return Err(conflict()); }
        held.extend(keys.iter().cloned());
        Ok(MessageGuard(keys))
    })
}
fn live_keys(host: &str, pane: &str) -> Vec<Key> {
    let agent = registry().pane_agent(host, pane);
    keys(host, pane, agent.as_ref().and_then(|a| Some((a.kind.as_str(), a.session_id.as_deref()?))))
}
pub fn check(host: &str, pane: &str) -> HubResult<()> {
    if HELD.with(|h| h.borrow().is_empty()) { return Ok(()); }
    let keys = live_keys(host, pane);
    if HELD.with(|h| keys.iter().any(|k| h.borrow().contains(k))) { return Err(conflict()); }
    Ok(())
}
pub fn acquire(host: &str, pane: &str) -> HubResult<MessageGuard> {
    if crate::features::conversations::switching(host, pane) || typing_in_progress(host, pane) || super::super::driving::is_driving(host, pane) {
        return Err(conflict());
    }
    claim(live_keys(host, pane))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_clients_are_rejected_not_queued_and_unrelated_work_can_continue() {
        let first = claim(keys("mac", "%1", Some(("codex","s")))).unwrap();
        for _ in 0..256 {
            for (p,s) in [("%1","s"),("%1","t"),("%2","s")] {
                assert_eq!(claim(keys("mac",p,Some(("codex",s)))).err().unwrap().status, Some(409));
            }
        }
        let other = claim(keys("mac", "%2", Some(("codex","t")))).unwrap();
        let elsewhere = claim(keys("lab", "%1", Some(("codex","s")))).unwrap();
        drop(first);
        assert!(claim(keys("mac", "%1", Some(("codex","s")))).is_ok());
        drop((other,elsewhere));
    }
}
