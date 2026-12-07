//! Read-only status/event stream for native background monitors. Uses the same quiet clients,
//! notification journal and session revocation as /ws, without a browser renderer or polling.

use std::{rc::Rc, sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};
use axum::http::{Method, Response};
use bytes::Bytes;
use inyon_protocol::ServerMsg;
use tokio::sync::{mpsc, Notify};
use crate::{clients, http::{Body, Req, Resp, set_header, text}, server::{Routes, api, h, OWNER}};

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESSAGES: usize = 512;

pub fn routes(r: &mut Routes) {
    r.methods("/api/monitor/events", vec![(Method::GET, api(h(|req| async move { Ok(events(req)) }), OWNER))]);
}

#[derive(Clone)]
struct Output {
    tx: mpsc::Sender<Bytes>,
    queued: Arc<AtomicUsize>,
    stop: Arc<Notify>,
}
impl Output {
    fn send(&self, msg: &ServerMsg) {
        let bytes = Bytes::from(format!("data: {}\n\n", clients::wire(msg)));
        let n = bytes.len();
        let before = self.queued.fetch_add(n, Ordering::Relaxed);
        if n > 2 * 1024 * 1024 || before.saturating_add(n) > MAX_BYTES || self.tx.try_send(bytes).is_err() {
            self.queued.fetch_sub(n, Ordering::Relaxed);
            // A slow/disconnected reader must not accumulate unbounded memory or block Hub.
            // Its saved journal cursor will recover notifications on the next connection.
            self.stop.notify_one();
        }
    }
}

fn events(req: Req) -> Resp {
    if !crate::server::same_origin(&req) { return text(403, "Cross-site connection refused"); }
    let (tx, rx) = mpsc::channel(MAX_MESSAGES);
    let out = Output { tx, queued: Arc::new(AtomicUsize::new(0)), stop: Arc::new(Notify::new()) };
    let sink = out.clone();
    let client = clients::new_client(move |msg| sink.send(msg));
    clients::mark_monitor(&client);
    let stop = out.stop.clone();
    let release = crate::auth::hold_socket(&req, Rc::new(move |_, _| stop.notify_one()));
    // Set quiet before registering, so this background stream never requests faster host polls.
    clients::client_message(&client, r#"{"t":"quiet","on":true}"#);
    clients::add(&client);
    clients::client_message(&client, r#"{"t":"sub.overview"}"#);
    let mut sub = serde_json::json!({"t":"sub.notifications"});
    if let Some(after) = req.query_get("after").filter(|s| !s.is_empty()) { sub["after"] = after.into(); }
    clients::client_message(&client, &sub.to_string());

    let queued = out.queued.clone();
    let body = Body::from_stream(futures_util::stream::unfold((rx, queued), |(mut rx, queued)| async move {
        let chunk = rx.recv().await?;
        queued.fetch_sub(chunk.len(), Ordering::Relaxed);
        Some((Ok(chunk), (rx, queued)))
    }));
    tokio::task::spawn_local(async move {
        let mut beat = tokio::time::interval(Duration::from_secs(25));
        beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let lifetime = tokio::time::sleep(Duration::from_secs(3600));
        tokio::pin!(lifetime);
        loop {
            tokio::select! {
                _ = out.tx.closed() => break,
                _ = out.stop.notified() => break,
                _ = &mut lifetime => break, // Recheck auth and refresh its sliding cookie hourly.
                _ = beat.tick() => out.send(&ServerMsg::Pong),
            }
        }
        release();
        clients::close_client(&client);
    });
    let mut res = Response::new(body);
    set_header(&mut res, "content-type", "text/event-stream;charset=utf-8");
    set_header(&mut res, "cache-control", "no-store, no-transform");
    set_header(&mut res, "x-accel-buffering", "no");
    if let Some(cookie) = crate::auth::refresh_cookie(&req, crate::index::secure_request(&req)) {
        set_header(&mut res, "set-cookie", &cookie);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use crate::server::{test_req, dispatch, install_ctx, CtxInit};

    fn setup() -> String {
        inyon_core::platform::store::use_store(Rc::new(inyon_core::platform::store::MemoryStore::new()));
        inyon_core::platform::store::kv::set_value("hub", &json!({"secret":"monitor-test-secret"})).unwrap();
        crate::password::init();crate::auth::init();crate::phones::init();crate::companions::init();
        let mut r=crate::server::hub_routes();routes(&mut r);
        install_ctx(CtxInit {
            data_dir: std::env::temp_dir().join("inyon-monitor-tests"), bind:"127.0.0.1".into(),port:0,tls:false,
            allowed_hosts:Some("hub.test".into()),allowed_origins:None,hostname:"test-box".into(),setup_code:None,
            local_token:"monitor-local".into(),hub_commit:String::new(),core:inyon_backends::core_here(),
        },r);
        crate::auth::issue_cookie(false).split(';').next().unwrap().to_owned()
    }
    async fn open(cookie:&str, after:Option<&str>) -> Resp {
        let path=format!("/api/monitor/events{}",after.map(|s|format!("?after={s}")).unwrap_or_default());
        dispatch(test_req("GET",&path,&[("host","hub.test"),("cookie",cookie)],"")).await
    }
    async fn next(body:&mut Body) -> Value {
        let bytes=tokio::time::timeout(Duration::from_secs(1),body.next_chunk()).await.unwrap().unwrap().unwrap();
        let s=String::from_utf8(bytes.to_vec()).unwrap();
        serde_json::from_str(s.strip_prefix("data: ").unwrap().trim()).unwrap()
    }
    async fn until(body:&mut Body, kind:&str) -> Value {
        for _ in 0..10 { let v=next(body).await;if v["t"]==kind{return v;} }
        panic!("missing {kind}");
    }
    fn done() -> ServerMsg { ServerMsg::PageNotify {host:"laptop".into(),slug:"trip".into(),title:"Done".into(),body:"San Diego itinerary".into()} }

    #[test]
    fn requires_signin_and_same_origin_and_does_not_accept_mutations() {
        crate::test_util::block(async {
            let cookie=setup();
            assert_eq!(open("",None).await.status(),401);
            let req=test_req("GET","/api/monitor/events",&[("host","hub.test"),("cookie",&cookie),("origin","https://elsewhere.test")],"");
            assert_eq!(dispatch(req).await.status(),403);
            assert_ne!(dispatch(test_req("POST","/api/monitor/events",&[("host","hub.test"),("cookie",&cookie)],"{}")).await.status(),200);
        });
    }
    #[test]
    fn quiet_stream_replays_journal_and_releases_client_on_disconnect_and_logout() {
        crate::test_util::block(async {
            let cookie=setup();
            let res=open(&cookie,None).await;assert_eq!(res.status(),200);
            assert_eq!(res.headers()["x-accel-buffering"],"no");
            let mut body=res.into_body();
            assert_eq!(next(&mut body).await["t"],"overview");
            let cursor=until(&mut body,"notification.sync").await["cursor"].as_str().unwrap().to_owned();
            assert!(!clients::watched(),"background reader must not enable foreground polling");
            clients::announce(&done());
            let live=until(&mut body,"notification.event").await;
            assert_eq!(live["replay"],false);
            drop(body);tokio::task::yield_now().await;
            assert!(!clients::any(),"dropping an HTTP body releases the registry subscription");
            let mut body=open(&cookie,Some(&cursor)).await.into_body();
            let replay=until(&mut body,"notification.event").await;
            assert_eq!(replay["cursor"],live["cursor"]);assert_eq!(replay["replay"],true);
            let sync=until(&mut body,"notification.sync").await;
            assert_eq!(sync["cursor"],live["cursor"]);
            crate::auth::close_sockets(None);tokio::task::yield_now().await;
            assert!(!clients::any(),"logout closes status streams as well as WebSockets");
            tokio::time::timeout(Duration::from_secs(1),body.bytes()).await.unwrap().unwrap();
        });
    }
    #[test]
    fn stalled_reader_is_bounded_and_signals_shutdown() {
        crate::test_util::block(async {
            let (tx,_rx)=mpsc::channel(2);
            let out=Output{tx,queued:Arc::new(AtomicUsize::new(0)),stop:Arc::new(Notify::new())};
            out.send(&ServerMsg::Pong);let one=out.queued.load(Ordering::Relaxed);
            out.send(&ServerMsg::Pong);out.send(&ServerMsg::Pong);
            assert_eq!(out.queued.load(Ordering::Relaxed),2*one);
            tokio::time::timeout(Duration::from_secs(1),out.stop.notified()).await.unwrap();
        });
    }
}
