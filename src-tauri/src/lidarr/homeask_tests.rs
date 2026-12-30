//! A device away from home, and the home side doing the whole job: the
//! device's requests against a Bridge beside the same faked Lidarr, every
//! message counted. Nothing real is reached.

use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::json;

use super::api::{DirectRoute, LOOK_EVERY_RELAY, LidarrGet, LidarrRoute, Route};
use super::homeask::HomeAsk;
use super::mbpick::tests::{ARTIST, RG_EP, RG_SECOND};
use super::modes::{ArtistPrefs, ModeSetting};
use super::request::{CATALOG_NOTE, RequestRecord, Speed};
use super::request_tests::{Rig, for_real, input, rig};
use super::status::RequestState;
use super::write::{LidarrWrite, WriteCall};
use super::Lidarr;
use crate::artistinfo::http::HttpResponse;
use crate::error::{AppError, AppResult};
use crate::homeside::route;
use crate::homeside::wire::Msg;
use crate::plex::token::Token;
use crate::web::Method;

/// The way to the Bridge: every message as it would travel.
struct Far {
    bridge: Lidarr,
    home: DirectRoute,
    /// The Bridge takes whole asks (an older one doesn't).
    asks: bool,
    sent: Mutex<Vec<String>>,
    /// The next answers get lost on the way back.
    lost: Mutex<usize>,
}

impl Far {
    async fn talk(&self, m: Msg) -> AppResult<HttpResponse> {
        // There and back as text, as on the relay.
        let m: Msg = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        self.sent.lock().push(m.kind().to_string());
        let answer = match &m {
            Msg::Ask { id, ask } => route::serve_ask(&self.bridge, *id, ask).await,
            m => route::serve(Some(&self.home), "", m).await.unwrap(),
        };
        if std::mem::take(&mut *self.lost.lock()) > 0 {
            return Err(AppError::Network("Your Bridge didn't answer in time.".into()));
        }
        match answer {
            Msg::Answer { status, body, .. } => Ok(route::response(status, &body)),
            Msg::Failed { message, .. } => Err(AppError::Network(message)),
            _ => unreachable!(),
        }
    }
}

#[async_trait]
impl LidarrGet for Far {
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> AppResult<HttpResponse> {
        let query = query.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        self.talk(Msg::Get { id: 1, path: path.into(), query }).await
    }
    fn route(&self) -> Route {
        Route::Bridge
    }
    fn whole_asks(&self) -> bool {
        self.asks
    }
    async fn ask(&self, ask: &HomeAsk) -> Option<AppResult<HttpResponse>> {
        Some(self.talk(Msg::Ask { id: 1, ask: Box::new(ask.clone()) }).await)
    }
    fn pace(&self) -> std::time::Duration {
        LOOK_EVERY_RELAY
    }
}

#[async_trait]
impl LidarrWrite for Far {
    async fn write(&self, call: &WriteCall) -> AppResult<HttpResponse> {
        self.talk(Msg::Write { id: 1, method: call.method().as_str().into(), path: call.path(), body: call.body() }).await
    }
    fn route(&self) -> Route {
        Route::Bridge
    }
}

struct Away {
    r: Rig,
    far: Arc<Far>,
    _dir: tempfile::TempDir,
}

/// The rig's device away from home with no address of its own, and a Bridge
/// at home that knows who is protected when `modes`.
async fn away(asks: bool, modes: bool) -> Away {
    let r = rig();
    for_real(&r);
    let (dir, db, bridge) = r.bridge();
    let mut s = crate::settings::load(&db);
    s.lidarr_practice_until = 0;
    crate::settings::save(&db, &s).unwrap();
    r.db.write(|c| crate::db::store::kv_set(c, "lidarr.typedConfirmed", "1")).unwrap();
    if modes {
        r.lidarr.check_full().await.unwrap();
        super::shared::tests::sync(r.lidarr.shared(), bridge.shared());
        assert!(bridge.has_shared_modes());
    }
    let mut s = crate::settings::load(&r.db);
    s.lidarr_url = String::new();
    crate::settings::save(&r.db, &s).unwrap();
    let home = DirectRoute::new(r.web.clone(), "http://10.20.30.40:8686", Token::new("abc123").unwrap(), vec![], Route::Home).unwrap();
    let far = Arc::new(Far { bridge, home, asks, sent: Mutex::default(), lost: Mutex::default() });
    let f = far.clone();
    r.lidarr.set_bridge_route(Some(Arc::new(move || Some(f.clone() as Arc<dyn LidarrRoute>))));
    r.web.st.lock().releases = vec![json!({"guid": "nzb-1", "indexerId": 3, "title": "Northlight - Second Wind nzb-1", "protocol": "usenet",
        "quality": {"quality": {"id": 6, "name": "FLAC"}}, "approved": true, "rejected": false, "rejections": [], "downloadAllowed": true})];
    r.web.log.lock().clear();
    Away { r, far, _dir: dir }
}

impl Away {
    async fn tap(&self) -> AppResult<RequestRecord> {
        self.r.lidarr.request_with(input(RG_SECOND, "Second Wind", None), Speed::Quick).await
    }

    fn sent(&self) -> Vec<String> {
        std::mem::take(&mut *self.far.sent.lock())
    }

    fn grabbed(&self) -> Vec<String> {
        self.r.web.st.lock().grabbed.clone()
    }
}

#[tokio::test]
async fn a_tap_away_from_home_takes_one_message_and_the_device_keeps_the_request() {
    let a = away(true, true).await;
    let rec = a.tap().await.unwrap();
    assert_eq!(rec.state, RequestState::Downloading, "{:?}", rec.message);
    assert_eq!(a.grabbed(), ["nzb-1"]);
    assert_eq!(a.sent(), ["ask"], "the whole request in one message");
    let mine = a.r.lidarr.requests();
    assert_eq!(mine.len(), 1);
    assert!(mine[0].quick && mine[0].lidarr_album_id.is_some());
    assert!(a.far.bridge.requests().is_empty(), "it's the device's to follow, not the Bridge's");
}

#[tokio::test]
async fn an_older_bridge_still_gets_it_step_by_step() {
    let a = away(false, true).await;
    let rec = a.tap().await.unwrap();
    assert_eq!(rec.state, RequestState::Downloading, "{:?}", rec.message);
    assert_eq!(a.grabbed(), ["nzb-1"]);
    let sent = a.sent();
    assert!(!sent.contains(&"ask".to_string()) && sent.len() > 20, "{}", sent.len());
}

#[tokio::test]
async fn a_bridge_that_doesnt_know_who_is_protected_leaves_it_to_the_device() {
    let a = away(true, false).await;
    let rec = a.tap().await.unwrap();
    assert_eq!(rec.state, RequestState::Downloading, "{:?}", rec.message);
    let sent = a.sent();
    assert_eq!(sent[0], "ask");
    assert!(sent.len() > 20, "then step by step");
    assert_eq!(a.grabbed(), ["nzb-1"]);
}

#[tokio::test]
async fn an_answer_lost_on_the_way_never_gets_it_twice() {
    let a = away(true, true).await;
    *a.far.lost.lock() = 1;
    let rec = a.tap().await.unwrap();
    assert_eq!(rec.state, RequestState::Queued, "it waits here: nobody said how it went");
    assert_eq!(a.grabbed(), ["nzb-1"]);
    a.r.lidarr.retry_queued().await.unwrap();
    let rec = a.r.lidarr.requests().remove(0);
    assert_eq!(rec.state, RequestState::Downloading, "{:?}", rec.message);
    assert!(!rec.already_in_lidarr);
    assert_eq!(a.grabbed(), ["nzb-1"], "answered again, not sent again");
}

#[tokio::test]
async fn an_artist_protected_on_the_device_is_protected_at_home_too() {
    let a = away(true, true).await;
    a.r.lidarr.save_prefs(ARTIST, &ArtistPrefs { mode: ModeSetting::Protected, ..Default::default() }).unwrap();
    let out = a.tap().await;
    assert!(out.is_err(), "{out:?}");
    assert!(a.r.web.writes().is_empty(), "nothing was sent to Lidarr");
}

#[tokio::test]
async fn a_refusal_at_home_reads_the_same_as_one_made_here() {
    let a = away(true, true).await;
    a.r.web.st.lock().lookup_empty = true;
    // Lidarr's catalog doesn't list it yet: the request waits for it.
    let rec = a.tap().await.unwrap();
    assert_eq!(rec.state, RequestState::Queued);
    assert_eq!(rec.message.as_deref(), Some(CATALOG_NOTE));
    assert!(rec.wait_until.is_some());
}

#[tokio::test]
async fn following_a_download_through_home_is_one_message_a_look_with_no_links_in_it() {
    let a = away(true, true).await;
    let rec = a.tap().await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    {
        let mut st = a.r.web.st.lock();
        st.queue = vec![json!({"id": 5, "albumId": id, "status": "downloading", "trackedDownloadState": "downloading", "size": 100.0, "sizeleft": 40.0,
            "downloadId": "D1", "added": "2027-01-15T08:00:05Z"})];
        st.history = vec![json!({"id": 1, "albumId": id, "eventType": "grabbed", "downloadId": "D1", "date": "2027-01-15T08:00:05Z",
            "data": {"downloadUrl": "https://indexer.example/get?apikey=hidden"}})];
    }
    a.sent();
    let p = a.r.lidarr.probe(id, RG_SECOND, &rec).await.unwrap();
    assert_eq!((p.state, p.progress), (Some(RequestState::Downloading), Some(60)));
    assert_eq!(a.sent(), ["ask"]);
    assert_eq!(a.r.lidarr.pace(), LOOK_EVERY_RELAY, "looked at no more often than the relay carries");
    let list = a.r.lidarr.refresh_statuses().await.unwrap();
    assert_eq!((list[0].state, list[0].progress), (RequestState::Downloading, Some(60)));
    assert_eq!(a.sent(), ["ask"]);
    let answer = a.far.bridge.answer_home(&HomeAsk::Look { album_id: id, release_group_id: RG_SECOND.into() }).await.unwrap();
    let text = String::from_utf8_lossy(&answer.body).to_string();
    assert!(!text.contains("hidden") && !text.contains("indexer.example"), "{text}");
}

#[tokio::test]
async fn an_import_that_failed_is_cleared_through_home() {
    let a = away(true, true).await;
    let rec = a.tap().await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    a.r.web.st.lock().queue = vec![json!({"id": 77, "albumId": id, "status": "completed", "trackedDownloadStatus": "warning", "trackedDownloadState": "importFailed",
        "downloadId": "D1", "added": "2027-01-15T08:00:05Z", "statusMessages": [{"title": "x", "messages": ["Has missing tracks"]}]})];
    let list = a.r.lidarr.refresh_statuses().await.unwrap();
    // The fake's whole queue lists no such item, so the Bridge refuses to
    // pass the clear on: it only clears what it sees itself.
    assert!(!a.r.web.writes().iter().any(|(m, _, _)| *m == Method::Delete));
    assert_eq!(list[0].state, RequestState::Importing);
    assert!(list[0].message.as_deref().unwrap().contains("tries again soon"), "{:?}", list[0].message);
}

#[tokio::test]
async fn asks_the_home_side_doesnt_know_are_refused() {
    let a = away(true, true).await;
    let newer: HomeAsk = serde_json::from_value(json!({"do": "somethingNew", "x": 1})).unwrap();
    assert_eq!(newer, HomeAsk::Unknown);
    assert!(a.far.bridge.answer_home(&newer).await.is_err());
    // An unreadable album id never gets as far as Lidarr.
    let bad: HomeAsk = serde_json::from_value(json!({"do": "send", "id": "1", "tryAt": 1, "releaseGroupId": "../x", "title": "t", "artist": "a"})).unwrap();
    let r = a.far.bridge.answer_home(&bad).await.unwrap();
    assert!(String::from_utf8_lossy(&r.body).contains("wasn't readable"));
    assert!(a.r.web.log.lock().is_empty());
}

/// A Get away from home whose new artist Lidarr is still reading, with
/// Lidarr marking another of their albums for download meanwhile. Tries it
/// again once Lidarr is done and gives the request back.
async fn a_new_artist_takes_a_while(lose_the_answer: bool) -> (Away, RequestRecord) {
    let a = away(true, true).await;
    a.r.web.st.lock().refresh_polls = 10_000;
    *a.far.lost.lock() = usize::from(lose_the_answer);
    let rec = a.r.lidarr.request(input(RG_SECOND, "Second Wind", None)).await.unwrap();
    assert_eq!((rec.state, rec.added_artist), (RequestState::Queued, !lose_the_answer), "{:?}", rec.message);
    {
        let mut st = a.r.web.st.lock();
        st.refresh_polls = 0;
        st.albums.iter_mut().for_each(|x| x["duration"] = json!(3_153_000));
        st.albums.iter_mut().find(|x| x["foreignAlbumId"] == RG_EP).unwrap()["monitored"] = json!(true);
    }
    a.r.lidarr.retry_queued().await.unwrap();
    let rec = a.r.lidarr.requests().remove(0);
    (a, rec)
}

#[tokio::test]
async fn a_second_try_through_home_still_keeps_the_rest_of_a_new_artist_off() {
    for lose_the_answer in [false, true] {
        let (a, rec) = a_new_artist_takes_a_while(lose_the_answer).await;
        assert_eq!(rec.state, RequestState::Searching, "{:?}", rec.message);
        assert!(rec.added_artist);
        assert!(rec.notes.iter().any(|n| n.contains("Small Hours")), "{:?}", rec.notes);
        assert!(rec.notes.iter().any(|n| n.starts_with("Added Northlight")) || lose_the_answer, "{:?}", rec.notes);
        let st = a.r.web.st.lock();
        let on: Vec<_> = st.albums.iter().filter(|x| x["monitored"] == true).map(|x| x["foreignAlbumId"].as_str().unwrap()).collect();
        assert_eq!(on, [RG_SECOND], "only the album asked for is marked (answer lost: {lose_the_answer})");
    }
}

#[tokio::test]
async fn an_album_that_isnt_out_yet_costs_a_few_messages_a_day() {
    let a = away(true, true).await;
    a.r.web.st.lock().comes_out = Some("2027-03-15T00:00:00Z".into());
    let rec = a.tap().await.unwrap();
    assert!(rec.comes_out.is_some(), "{:?}", rec.message);
    a.sent();
    // A day of the follow's rounds, one a minute.
    for _ in 0..24 * 60 {
        *a.r.now.lock() += 60;
        a.r.lidarr.follow_due().await.unwrap();
    }
    let n = a.sent().len();
    assert!((3..=5).contains(&n), "{n} looks in a day");
}

#[tokio::test]
async fn an_older_home_side_isnt_asked_to_clear_a_download_waiting_for_a_hand_import() {
    let a = away(false, true).await;
    let rec = a.tap().await.unwrap();
    let id = rec.lidarr_album_id.unwrap();
    a.r.web.st.lock().queue = vec![json!({"id": 77, "albumId": id, "status": "completed", "trackedDownloadStatus": "warning", "trackedDownloadState": "importBlocked",
        "downloadId": "D1", "added": "2027-01-15T08:00:05Z", "statusMessages": [{"title": "x", "messages": ["Has missing tracks"]}]})];
    a.r.lidarr.refresh_statuses().await.unwrap();
    *a.r.now.lock() += super::recover::STUCK_AFTER_S;
    let list = a.r.lidarr.refresh_statuses().await.unwrap();
    assert!(!a.r.web.writes().iter().any(|(m, _, _)| *m == Method::Delete));
    assert_eq!(list[0].state, RequestState::Importing, "waited on, not failed");
    assert!(list[0].message.as_deref().unwrap().contains("Has missing tracks"), "{:?}", list[0].message);
}
