//! The organize routes, and how a change reaches the apps: in the v1 overview (an older app just
//! sees one field more) and on the `/ws2` organize stream, as snapshot and deltas.

use std::cell::RefCell;
use std::rc::Rc;

use inyon_chat_core::v2::{decode, Organize2};
use inyon_core::features::organize;
use inyon_core::hosts::host::Host;
use inyon_core::hosts::registry::{registry, HostRuntime};
use inyon_core::platform::store::kv;
use inyon_protocol::{HostState, ServerMsg, ServerMsg2, StreamPos};
use serde_json::{json, Value};

use crate::clients::{add as add_client, client_message, close_client, listen, new_client, new_client2, wire};
use crate::http::test_req;
use crate::routes::{dispatch, Routes};
use crate::streams::{client_message2, Wire};

fn machine() -> HostState {
    serde_json::from_value(json!({
        "config": { "id": "h", "name": "h", "kind": "ssh" }, "status": "online", "integration": "unknown", "tmux": "ok", "agents": [], "updatedAt": 0,
        "sessions": [{ "id": "$1", "name": "work", "attached": 0, "windows": [{ "id": "@1", "index": 0, "name": "w", "active": true, "activity": 0, "panes": [
            { "id": "%7", "index": 0, "active": true, "command": "claude", "cwd": "/w/inyon", "title": "claude", "width": 100, "height": 30, "dead": false,
              "agent": { "kind": "claude", "pid": 1, "state": "idle", "sessionId": "conv-7" } },
            { "id": "%8", "index": 1, "active": false, "command": "zsh", "cwd": "/w", "title": "zsh", "width": 100, "height": 30, "dead": false }
        ] }] }],
    }))
    .unwrap()
}

fn setup() -> Routes {
    organize::reset();
    kv::del(organize::KEY);
    let state = machine();
    let rt = Rc::new(RefCell::new(HostRuntime::new(Host::new(state.config.clone()), state)));
    rt.borrow_mut().hold_polls();
    registry().insert_runtime("h", rt);
    listen();
    let mut routes = Routes::default();
    crate::core_routes::add(&mut routes);
    routes
}

async fn ask(routes: &Routes, method: &str, path: &str, body: Value) -> (u16, Value) {
    let res = dispatch(routes, test_req(method, path, &[("content-type", "application/json")], &body.to_string())).await.expect("a route");
    let status = res.status().as_u16();
    let bytes = res.into_body().bytes().await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[test]
fn the_routes_change_what_every_device_reads() {
    crate::test_util::block(async {
        let r = setup();
        let (status, v) = ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({ "pinned": true, "tags": ["Review"], "note": "the menu" })).await;
        assert_eq!(status, 200, "{v}");
        let sid = v["session"]["id"].as_str().unwrap().to_owned();
        assert_eq!((v["session"]["pinned"].clone(), v["session"]["tags"].clone(), v["session"]["conv"].clone()), (json!(0), json!(["review"]), json!("conv-7")));

        let (_, all) = ask(&r, "GET", "/api/organize", json!(null)).await;
        assert_eq!(all["v"], json!(inyon_protocol::ORGANIZE_VERSION));
        assert_eq!(all["sessions"][0]["live"], json!(true));
        // the overview a client reads over HTTP carries it too
        let (_, o) = ask(&r, "GET", "/api/overview", json!(null)).await;
        assert_eq!(o["organize"]["sessions"][0]["id"], json!(sid));

        let (status, v) = ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({ "note": "n".repeat(501) })).await;
        assert_eq!((status, v["error"].as_str()), (400, Some("A note can be at most 500 characters")));
        let (status, _) = ask(&r, "PATCH", "/api/hosts/h/panes/99/organize", json!({ "parked": true })).await;
        assert_eq!(status, 404);

        let (status, p) = ask(&r, "POST", "/api/organize/projects", json!({ "name": "Inyon", "color": "sage", "roots": [{ "host": "h", "path": "/w/inyon" }] })).await;
        assert_eq!(status, 200, "{p}");
        let pid = p["id"].as_str().unwrap().to_owned();
        let (status, p) = ask(&r, "PATCH", &format!("/api/organize/projects/{pid}"), json!({ "color": "teal" })).await;
        assert_eq!((status, p["color"].as_str()), (200, Some("teal")));
        let (_, g) = ask(&r, "POST", "/api/organize/groups", json!({ "name": "Work" })).await;
        let (_, w) = ask(&r, "POST", "/api/organize/spaces", json!({ "name": "Focus", "projects": [pid] })).await;
        let (status, _) = ask(&r, "PUT", "/api/organize/order", json!({ "projects": [pid], "groups": [g["id"]], "spaces": [w["id"]] })).await;
        assert_eq!(status, 200);

        let (status, v) = ask(&r, "PATCH", &format!("/api/organize/sessions/{sid}"), json!({ "pinned": false, "tags": null, "note": null })).await;
        assert_eq!((status, v["session"].clone()), (200, Value::Null), "nothing left on it: forgotten");
        let (status, _) = ask(&r, "DELETE", &format!("/api/organize/sessions/{sid}"), json!(null)).await;
        assert_eq!(status, 404);
        for path in
            [format!("/api/organize/spaces/{}", w["id"].as_str().unwrap()), format!("/api/organize/groups/{}", g["id"].as_str().unwrap()), format!("/api/organize/projects/{pid}")]
        {
            assert_eq!(ask(&r, "DELETE", &path, json!(null)).await.0, 200, "{path}");
        }
        let (_, all) = ask(&r, "GET", "/api/organize", json!(null)).await;
        assert_eq!(all, json!({ "v": inyon_protocol::ORGANIZE_VERSION, "sessions": [], "projects": [], "groups": [], "spaces": [] }));
    });
}

#[test]
fn a_change_reaches_v1_apps_including_quiet_background_monitors() {
    crate::test_util::block(async {
        let r = setup();
        let got = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = got.clone();
        let c = new_client(move |m| g.borrow_mut().push(m.clone()));
        add_client(&c);
        client_message(&c, r#"{"t":"sub.overview"}"#);
        let last_organize = |got: &Rc<RefCell<Vec<ServerMsg>>>| match got.borrow().last() {
            Some(ServerMsg::Overview { organize, .. }) => organize.clone().map(|o| *o),
            other => panic!("not an overview: {other:?}"),
        };
        assert_eq!(last_organize(&got).unwrap().sessions.len(), 0);
        ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({ "parked": true })).await;
        let org = last_organize(&got).unwrap();
        assert_eq!((org.sessions.len(), org.sessions[0].parked), (1, Some(true)));
        assert!(wire(got.borrow().last().unwrap()).starts_with(r#"{"t":"overview","hosts":["#), "hosts first, as an old app reads it");

        client_message(&c, r#"{"t":"quiet","on":true}"#);
        let n = got.borrow().len();
        ask(&r, "PATCH", "/api/hosts/h/panes/8/organize", json!({ "pinned": true })).await;
        assert!(got.borrow().len() > n, "background monitors need immediate organize updates");
        client_message(&c, r#"{"t":"quiet","on":false}"#);
        assert_eq!(last_organize(&got).unwrap().sessions.len(), 2, "back: all of it");
        close_client(&c);
    });
}

/// A `/ws2` app's frames for the organize stream, decoded.
fn frames(got: &Rc<RefCell<Vec<Wire>>>) -> Vec<ServerMsg2> {
    got.borrow_mut()
        .drain(..)
        .filter_map(|w| match w {
            Wire::Text(t) => decode(Some(&t), None).ok(),
            Wire::Binary(b) => decode(None, Some(&b)).ok(),
        })
        .filter(|f| f.stream() == Some("organize"))
        .collect()
}

#[test]
fn the_organize_stream_sends_a_snapshot_then_only_what_changed() {
    crate::test_util::block(async {
        let r = setup();
        ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({ "pinned": true })).await;
        let got = Rc::new(RefCell::new(Vec::<Wire>::new()));
        let g = got.clone();
        let c = new_client2(move |w| g.borrow_mut().push(w));
        add_client(&c);
        client_message2(&c, &json!({ "t": "sub", "stream": "organize" }).to_string());
        let mut view = Organize2::default();
        let f = frames(&got);
        assert!(matches!(f[..], [ServerMsg2::Snapshot(_)]), "{f:?}");
        let (org, _) = view.apply(&f[0]);
        assert_eq!(org.unwrap().sessions[0].pinned, Some(0));

        ask(&r, "PATCH", "/api/hosts/h/panes/8/organize", json!({ "tags": ["shell"] })).await;
        let f = frames(&got);
        let ServerMsg2::Delta(d) = &f[0] else { panic!("{f:?}") };
        assert_eq!((d.append.as_ref().and_then(|a| a.sessions.as_ref()).map(Vec::len), d.replace.is_none()), (Some(1), true), "{d:?}");
        let (org, resync) = view.apply(&f[0]);
        assert_eq!((org.unwrap().sessions.len(), resync), (2, None));
        let at: StreamPos = view.cursor.at().unwrap();
        close_client(&c);

        // away for a while: back with where it was, one delta with what changed
        ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({ "pinned": false })).await;
        let got = Rc::new(RefCell::new(Vec::<Wire>::new()));
        let g = got.clone();
        let c = new_client2(move |w| g.borrow_mut().push(w));
        add_client(&c);
        client_message2(&c, &json!({ "t": "sub", "stream": "organize", "at": at }).to_string());
        let f = frames(&got);
        let ServerMsg2::Delta(d) = &f[0] else { panic!("{f:?}") };
        assert_eq!((d.from, d.remove.as_ref().and_then(|k| k.sessions.clone()).map(|s| s.len())), (at.seq, Some(1)), "{d:?}");
        let (org, _) = view.apply(&f[0]);
        assert_eq!(org.unwrap().sessions.len(), 1);
        close_client(&c);
    });
}

#[test]
fn messages_sent_later_sleep_rules_and_prompts_have_routes_and_prompts_stay_out_of_the_v1_overview() {
    crate::test_util::block(async {
        let r = setup();
        let at = inyon_core::clock::now_ms() + 3_600_000;
        let (status, s) = ask(&r, "POST", "/api/hosts/h/panes/7/sends", json!({ "text": "run the tests", "at": at })).await;
        assert_eq!(status, 200, "{s}");
        let did = s["id"].as_str().unwrap().to_owned();
        assert_eq!((s["conv"].as_str(), s["tmuxId"].as_str()), (Some("conv-7"), Some("$1")));
        let (status, v) = ask(&r, "POST", "/api/hosts/h/panes/8/sends", json!({ "text": "x", "at": at })).await;
        assert_eq!((status, v["error"].as_str()), (409, Some("No agent is running in this pane")));
        let (_, list) = ask(&r, "GET", "/api/hosts/h/sends", json!(null)).await;
        assert_eq!(list.as_array().map(Vec::len), Some(1));
        let (_, list) = ask(&r, "GET", "/api/hosts/elsewhere/sends", json!(null)).await;
        assert_eq!(list, json!([]));
        assert_eq!(ask(&r, "DELETE", &format!("/api/hosts/elsewhere/sends/{did}"), json!(null)).await.0, 404, "only under its own machine");
        let (status, s) = ask(&r, "PATCH", &format!("/api/hosts/h/sends/{did}"), json!({ "text": "run them all" })).await;
        assert_eq!((status, s["text"].as_str()), (200, Some("run them all")));
        assert_eq!(ask(&r, "PUT", "/api/organize/sleep", json!({ "scope": 123, "minutes": 30 })).await.0, 400, "a scope that isn't text");

        // Send now: off the list and into the held queue in one step
        use organize::auto::{self, Act};
        let held = Rc::new(RefCell::new(vec![]));
        let h = held.clone();
        auto::set_actions(Some(Rc::new(move |a: &Act| {
            h.borrow_mut().push(a.clone());
            Ok(())
        })));
        let (_, now) = ask(&r, "POST", "/api/hosts/h/panes/7/sends", json!({ "text": "now please", "at": at })).await;
        let (status, v) = ask(&r, "POST", &format!("/api/hosts/h/sends/{}/now", now["id"].as_str().unwrap()), json!(null)).await;
        assert_eq!((status, v), (200, json!({ "pane": "%7" })));
        assert_eq!(*held.borrow(), vec![Act::Hold { host: "h".into(), pane: "%7".into(), text: "now please".into() }]);
        let (_, list) = ask(&r, "GET", "/api/hosts/h/sends", json!(null)).await;
        assert_eq!(list.as_array().map(Vec::len), Some(1));
        auto::set_actions(None);

        let (status, rules) = ask(&r, "PUT", "/api/organize/sleep", json!({ "scope": "all", "minutes": 30 })).await;
        assert_eq!((status, rules), (200, json!([{ "scope": "all", "minutes": 30 }])));
        let (status, q) = ask(&r, "POST", "/api/organize/prompts", json!({ "name": "Review", "text": "Review the diff", "starred": true })).await;
        assert_eq!(status, 200, "{q}");
        let (status, q2) = ask(&r, "PATCH", &format!("/api/organize/prompts/{}", q["id"].as_str().unwrap()), json!({ "name": "Look over" })).await;
        assert_eq!((status, q2["name"].as_str()), (200, Some("Look over")));

        // all of it on GET; the v1 overview has all but the prompts
        let (_, all) = ask(&r, "GET", "/api/organize", json!(null)).await;
        assert_eq!((all["sends"].as_array().map(Vec::len), all["prompts"].as_array().map(Vec::len)), (Some(1), Some(1)));
        let (_, o) = ask(&r, "GET", "/api/overview", json!(null)).await;
        assert_eq!(
            (o["organize"]["sends"].as_array().map(Vec::len), o["organize"].get("prompts"), o["organize"]["sleep"].clone()),
            (Some(1), None, json!([{ "scope": "all", "minutes": 30 }]))
        );

        // the /ws2 stream has them as rows
        let got = Rc::new(RefCell::new(Vec::<Wire>::new()));
        let g = got.clone();
        let c = new_client2(move |w| g.borrow_mut().push(w));
        add_client(&c);
        client_message2(&c, &json!({ "t": "sub", "stream": "organize" }).to_string());
        let mut view = Organize2::default();
        let (org, _) = view.apply(&frames(&got)[0]);
        let org = org.unwrap();
        assert_eq!((org.sends.map(|l| l.len()), org.prompts.map(|l| l.len()), org.sleep.map(|l| l.len())), (Some(1), Some(1), Some(1)));
        assert_eq!(ask(&r, "DELETE", &format!("/api/hosts/h/sends/{did}"), json!(null)).await.0, 200);
        let f = frames(&got);
        let ServerMsg2::Delta(d) = &f[0] else { panic!("{f:?}") };
        assert_eq!(d.remove.as_ref().and_then(|k| k.sends.clone()), Some(vec![did]));
        let (org, _) = view.apply(&f[0]);
        assert_eq!(org.unwrap().sends, None);
        close_client(&c);
    });
}

#[test]
fn mute_is_hub_owned_filters_all_notice_delivery_and_native_status_but_not_web_overview() {
    crate::test_util::block(async {
        let r = setup();
        let web = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = web.clone(); let wc = new_client(move |m| g.borrow_mut().push(m.clone()));
        add_client(&wc); client_message(&wc, r#"{"t":"sub.overview"}"#);
        let native = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = native.clone(); let nc = new_client(move |m| g.borrow_mut().push(m.clone()));
        add_client(&nc);
        client_message(&nc, r#"{"t":"quiet","on":true}"#);
        client_message(&nc, r#"{"t":"sub.overview"}"#);
        client_message(&nc, r#"{"t":"sub.notifications"}"#);
        let push = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = push.clone(); crate::clients::on_notice(move |m| g.borrow_mut().push(m.clone()));
        let (_, cursor, _) = crate::notifications::resume(None);
        let panes = |messages: &Rc<RefCell<Vec<ServerMsg>>>| -> Vec<String> {
            messages.borrow().iter().rev().find_map(|m| match m {
                ServerMsg::Overview { hosts, .. } => Some(hosts.iter().flat_map(|h| &h.sessions).flat_map(|s| &s.windows).flat_map(|w| &w.panes).map(|p| p.id.clone()).collect()),
                _ => None,
            }).unwrap()
        };
        let (status, saved) = ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({"muted":true})).await;
        assert_eq!(status, 200); assert_eq!(saved["session"]["muted"], true);
        assert_eq!(panes(&web), vec!["%7", "%8"]);
        assert_eq!(panes(&native), vec!["%8"], "native display receives no muted task, even in quiet mode");
        organize::reset(); assert_eq!(organize::get().sessions[0].muted, Some(true), "survives Hub restart");
        let event = |pane: &str, kind| ServerMsg::Notify { host:"h".into(),pane:pane.into(),kind,title:"San Diego".into(),body:"Balboa Park".into(),agent:None };
        let done=event("%7", inyon_protocol::NotifyKind::Done);
        let waiting=event("%7", inyon_protocol::NotifyKind::Waiting);
        let devin=ServerMsg::NativeNotify {host:"h".into(),session:"conv-7".into(),title:"Devin".into(),body:"San Diego itinerary".into()};
        web.borrow_mut().clear();native.borrow_mut().clear();push.borrow_mut().clear();
        for e in [&done,&waiting,&devin] {
            crate::clients::announce(e);
            assert!(!crate::notifications::replayable(e, &[machine()]));
            assert!(crate::notifications::record(e).is_none());
        }
        assert!(web.borrow().is_empty());assert!(native.borrow().is_empty());assert!(push.borrow().is_empty());
        assert!(crate::notifications::resume(Some(&cursor)).0.is_empty(), "mute leaves no replay backlog");
        // Native Devin rows also follow the same conversation mark, even without a live pane.
        let ds:ServerMsg=serde_json::from_value(json!({"t":"native.status","host":"h","online":true,"sessions":[
            {"id":"conv-7","title":"Muted","state":"working","updated":1},
            {"id":"other","title":"Visible","state":"working","updated":1}
        ]})).unwrap();
        crate::clients::announce(&ds);
        match native.borrow().last().unwrap() { ServerMsg::NativeStatus{sessions,..} => assert_eq!(sessions.iter().map(|s|s.id.as_str()).collect::<Vec<_>>(), vec!["other"]),_=>panic!() }
        match web.borrow().last().unwrap() { ServerMsg::NativeStatus{sessions,..} => assert_eq!(sessions.len(),2),_=>panic!() }
        ask(&r,"PATCH","/api/hosts/h/panes/7/organize",json!({"muted":false})).await;
        assert_eq!(panes(&native),vec!["%7","%8"]);
        crate::clients::announce(&done);
        assert!(matches!(native.borrow().last(),Some(ServerMsg::NotificationEvent{..})));
        assert!(matches!(push.borrow().last(),Some(ServerMsg::Notify{..})));
        assert_eq!(crate::notifications::resume(Some(&cursor)).0.len(),1,"only the post-unmute completion replays");
        close_client(&nc);close_client(&wc);
    });
}

#[test]
fn machine_mute_covers_every_channel_future_sessions_offline_hosts_and_preserves_session_marks() {
    crate::test_util::block(async {
        let r = setup();
        ask(&r, "PATCH", "/api/hosts/h/panes/7/organize", json!({"muted":true})).await;
        let web = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = web.clone(); let wc = new_client(move |m| g.borrow_mut().push(m.clone()));
        add_client(&wc); client_message(&wc, r#"{"t":"sub.overview"}"#);
        let native = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = native.clone(); let nc = new_client(move |m| g.borrow_mut().push(m.clone()));
        add_client(&nc); crate::clients::mark_monitor(&nc);
        client_message(&nc, r#"{"t":"quiet","on":true}"#);
        client_message(&nc, r#"{"t":"sub.overview"}"#);
        client_message(&nc, r#"{"t":"sub.notifications"}"#);
        let push = Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g = push.clone(); crate::clients::on_notice(move |m| g.borrow_mut().push(m.clone()));
        assert_eq!(ask(&r, "PUT", "/api/hosts/h/mute", json!({"muted":"true"})).await.0, 400);
        assert_eq!(ask(&r, "PUT", "/api/hosts/missing/mute", json!({"muted":true})).await.0, 404);
        assert_eq!(ask(&r, "PUT", "/api/hosts/h/mute", json!({"muted":true})).await.0, 200);
        let has_host = |messages: &Rc<RefCell<Vec<ServerMsg>>>| messages.borrow().iter().rev().find_map(|m| match m {
            ServerMsg::Overview {hosts,..} => Some(hosts.iter().any(|h|h.config.id=="h")), _=>None,
        }).unwrap();
        assert!(has_host(&web), "the browser can still read and control a muted machine");
        assert!(!has_host(&native), "no activity or waiting count leaks to the capsule");
        organize::reset(); assert!(organize::machine_muted("h"), "persists through restart");
        assert_eq!(organize::get().sessions[0].muted,Some(true));
        let (_, cursor, _) = crate::notifications::resume(None);
        let mut events: Vec<ServerMsg> = ["done","waiting","online","offline"].iter().map(|kind|
            serde_json::from_value(json!({"t":"notify","host":"h","pane":if *kind=="done" || *kind=="waiting" {"%future"} else {""},"kind":kind,"title":"San Diego","body":"Balboa Park"})).unwrap()).collect();
        events.extend([
            serde_json::from_value(json!({"t":"page.notify","host":"h","slug":"trip","title":"San Diego","body":"Ready"})).unwrap(),
            serde_json::from_value(json!({"t":"native.notify","host":"h","session":"future-devin","title":"Devin","body":"Ready"})).unwrap(),
            serde_json::from_value(json!({"t":"companion.reply","host":"h","pane":"%future","id":"reply","at":1,"text":"Ready"})).unwrap(),
        ]);
        web.borrow_mut().clear(); native.borrow_mut().clear(); push.borrow_mut().clear();
        for e in &events {
            assert!(organize::notification_muted(e));
            crate::clients::announce(e);
            assert!(crate::notifications::record(e).is_none());
            assert!(!crate::notifications::replayable(e,&[machine()]));
        }
        assert!(web.borrow().is_empty()); assert!(native.borrow().is_empty()); assert!(push.borrow().is_empty());
        let status: ServerMsg=serde_json::from_value(json!({"t":"native.status","host":"h","online":true,"sessions":[{"id":"future-devin","title":"San Diego","state":"working","updated":1}]})).unwrap();
        crate::clients::announce(&status);
        match native.borrow().last().unwrap() { ServerMsg::NativeStatus{online,sessions,..}=> {assert!(!online);assert!(sessions.is_empty());}, _=>panic!() }
        match web.borrow().last().unwrap() { ServerMsg::NativeStatus{online,sessions,..}=> {assert!(*online);assert_eq!(sessions.len(),1);}, _=>panic!() }
        // No SSH request is needed, including when the muted machine is offline.
        registry().get("h").unwrap().borrow_mut().state.status=inyon_protocol::HostStatus::Error;
        assert_eq!(ask(&r,"PUT","/api/hosts/h/mute",json!({"muted":false})).await.0,200);
        assert!(!organize::machine_muted("h"));
        assert_eq!(organize::get().sessions[0].muted,Some(true),"unmute must not erase individual mute");
        assert!(has_host(&native));
        assert!(crate::notifications::resume(Some(&cursor)).0.is_empty(),"no replay of the muted interval");
        for e in &events {
            let connection = matches!(e, ServerMsg::Notify { kind: inyon_protocol::NotifyKind::Online | inyon_protocol::NotifyKind::Offline, .. });
            assert_eq!(organize::notification_muted(e), connection, "machine connection notices stay disabled after unmute");
        }
        close_client(&nc); close_client(&wc);
    });
}

#[test]
fn machine_mute_round_trips_v2_snapshot_and_delta() {
    crate::test_util::block(async {
        let r=setup();
        ask(&r,"PUT","/api/hosts/h/mute",json!({"muted":true})).await;
        let got=Rc::new(RefCell::new(Vec::<Wire>::new()));
        let g=got.clone(); let c=new_client2(move |w|g.borrow_mut().push(w)); add_client(&c);
        client_message2(&c,r#"{"t":"sub","stream":"organize"}"#);
        let mut view=Organize2::default();
        for f in frames(&got) {view.apply(&f);}
        assert_eq!(view.org.muted_hosts,Some(vec!["h".into()]));
        for muted in [false,true] {
            ask(&r,"PUT","/api/hosts/h/mute",json!({"muted":muted})).await;
            let f=frames(&got); assert!(matches!(f[..],[ServerMsg2::Delta(_)]),"{f:?}");
            view.apply(&f[0]); assert_eq!(view.org.muted_hosts,muted.then(||vec!["h".into()]));
        }
        let wire=serde_json::to_value(&view.org).unwrap(); assert_eq!(wire["mutedHosts"],json!(["h"]));
        close_client(&c);
    });
}

#[test]
fn native_library_mute_filters_all_notice_channels_and_preserves_regular_sessions() {
    crate::test_util::block(async {
        let r=setup();
        let events=Rc::new(RefCell::new(Vec::<ServerMsg>::new()));
        let g=events.clone();let client=new_client(move |m|g.borrow_mut().push(m.clone()));
        add_client(&client);crate::clients::mark_monitor(&client);
        client_message(&client,r#"{"t":"sub.overview"}"#);
        let status:ServerMsg=serde_json::from_value(json!({"t":"native.status","host":"h","online":true,"sessions":[{"id":"park","agent":"codex","title":"San Diego","state":"working","updated":1}]})).unwrap();
        let notice:ServerMsg=serde_json::from_value(json!({"t":"native.notify","host":"h","session":"park","title":"Codex (Test Mac): 完成","body":"Balboa Park"})).unwrap();
        assert_eq!(ask(&r,"PUT","/api/hosts/h/native/mute",json!({"muted":true})).await.0,200);
        assert!(organize::native_muted("h"));assert!(!organize::machine_muted("h"));
        organize::reset();assert!(organize::native_muted("h"));
        assert!(organize::notification_muted(&notice));assert!(crate::notifications::record(&notice).is_none());
        crate::clients::announce(&status);
        match events.borrow().last().unwrap() {ServerMsg::NativeStatus{sessions,muted,..}=>{assert!(sessions.is_empty());assert_eq!(*muted,Some(true));},_=>panic!()}
        assert_eq!(ask(&r,"PUT","/api/hosts/h/native/mute",json!({"muted":false})).await.0,200);
        assert!(!organize::notification_muted(&notice));crate::clients::announce(&status);
        match events.borrow().last().unwrap() {ServerMsg::NativeStatus{sessions,..}=>assert_eq!(sessions.len(),1),_=>panic!()}
        close_client(&client);
    });
}
